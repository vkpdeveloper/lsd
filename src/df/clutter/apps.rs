//! App data outside the scanned folders: Electron caches, old coding agent
//! versions, Chrome's on-device models, Steam, Flatpak and Snap caches and
//! more. Sized by reading the folders directly, since the scan skips them.

use std::ffi::OsStr;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime};

use super::{DAY, Found, How, Pick, category_of, count, dir_size, run_for, sites};
use crate::df::Category;
use crate::df::access;

/// Folder names Chromium and Electron rebuild on their own. Not Service
/// Worker/ScriptCache: it holds extensions' code, and they break without it.
/// Not Service Worker/CacheStorage either: sites keep what they need offline
/// there, so it goes site by site with the rest of their data.
const CHROMIUM_CACHES: &[&str] = &[
    "Cache",
    "Code Cache",
    "GPUCache",
    "DawnCache",
    "DawnGraphiteCache",
    "DawnWebGPUCache",
    "GraphiteDawnCache",
    "GrShaderCache",
    "ShaderCache",
    "component_crx_cache",
    "extensions_crx_cache",
    "Crashpad/completed",
];

/// Whether the app with data in `dir` is running. A browser holds its lock
/// in the folder above its profiles, as in google-chrome/Default.
pub(super) fn locked(dir: &Path) -> bool {
    dir.ancestors()
        .take(3)
        .any(|dir| chromium_running(dir) || fs::symlink_metadata(dir.join("code.lock")).is_ok())
}

/// Whether a Chromium with its data in `dir` runs. On Windows it holds a
/// file named lockfile there, which Windows deletes as it exits, even when
/// it crashes.
#[cfg(windows)]
fn chromium_running(dir: &Path) -> bool {
    dir.join("lockfile").exists()
}

/// Whether a Chromium with its data in `dir` runs. Its SingletonLock is a
/// link to "hostname-pid", and one left by a crash stays behind, as test
/// browsers often do. One made under another hostname is stale too: a
/// running app would have used this one.
#[cfg(unix)]
fn chromium_running(dir: &Path) -> bool {
    let lock = dir.join("SingletonLock");
    let Ok(target) = fs::read_link(&lock) else {
        // A plain file, or none at all.
        return lock.exists();
    };
    let target = target.to_string_lossy();
    let Some((host, pid)) = target.rsplit_once('-') else {
        return true;
    };
    let Ok(pid) = pid.parse::<libc::pid_t>() else {
        return true;
    };
    let mut name = [0u8; 256];
    let ours = unsafe { libc::gethostname(name.as_mut_ptr().cast(), name.len()) } == 0
        && std::ffi::CStr::from_bytes_until_nul(&name).is_ok_and(|n| n.to_string_lossy() == host);
    // Signal 0 only asks whether the process exists.
    ours && (unsafe { libc::kill(pid, 0) } == 0
        || std::io::Error::last_os_error().raw_os_error() == Some(libc::EPERM))
}

pub(super) fn find(home: &Path, roots: &[(PathBuf, Category)]) -> Vec<Found> {
    let mut found = Vec::new();
    let mac = cfg!(target_os = "macos");
    let support = super::app_support(home);
    let category = |path: &Path| category_of(roots, path);
    // Other apps' containers and Messages are readable only with Full
    // Disk Access; without it, reading them would make macOS ask.
    let full_disk = mac && access::full_disk(home);

    // App Store apps, like Slack, keep their data in their container.
    let mut supports = vec![support.clone()];
    if full_disk {
        supports.extend(
            children(&home.join("Library/Containers"))
                .into_iter()
                .map(|c| c.join("Data/Library/Application Support"))
                .filter(|s| fs::symlink_metadata(s).is_ok_and(|m| m.is_dir())),
        );
    }
    let mut apps: Vec<(String, PathBuf)> = supports
        .iter()
        .flat_map(|s| children(s))
        .filter_map(|app| Some((app.file_name()?.to_string_lossy().into_owned(), app)))
        .collect();
    // Browsers on Windows keep their data deeper, in AppData\Local.
    if cfg!(windows) {
        apps.extend(sites::CHROMIUMS.iter().filter_map(|browser| {
            let name = browser.item.trim_end_matches(" site data");
            Some((name.to_string(), browser.dir(home)?))
        }));
    }
    found.extend(electron(apps, category(&support)));
    found.extend(test_profiles(&support, category(&support)));
    found.extend(agent_versions(home, &support, roots));
    found.extend(codex_runtimes(home, roots));

    let contents = |paths: Vec<PathBuf>| {
        let paths = sized(paths);
        let bytes = paths.iter().map(|(_, b)| b).sum();
        (bytes, How::Contents(paths, Vec::new()))
    };

    let codex = support.join("Codex/Crashpad/pending");
    let (bytes, how) = contents(vec![codex.clone()]);
    found.push(Found {
        name: "Codex crash reports".into(),
        detail: "Crash reports waiting to be sent.".into(),
        category: category(&codex),
        pick: Pick::On,
        bytes,
        how,
    });

    // Chrome downloads these again when a feature needs them.
    let chromes = sites::CHROMIUMS
        .iter()
        .filter(|b| matches!(b.item, "Chrome site data" | "Chromium site data"))
        .filter_map(|b| b.dir(home));
    let models: Vec<(PathBuf, u64)> = chromes
        .flat_map(|c| children(&c))
        .filter(|p| {
            p.file_name().is_some_and(|n| {
                let n = n.to_string_lossy();
                n.starts_with("OptGuideOnDevice") || n == "optimization_guide_model_store"
            })
        })
        .map(|p| {
            let bytes = dir_size(&p);
            (p, bytes)
        })
        .collect();
    found.push(Found {
        name: "Chrome AI models".into(),
        detail: "Models Chrome downloaded for its AI features. Downloaded again when needed."
            .into(),
        category: category(&support),
        pick: Pick::On,
        bytes: models.iter().map(|(_, b)| b).sum(),
        how: How::Paths(models),
    });

    // On Windows Steam is in Program Files, which clearing never touches.
    let steam_roots = if mac {
        vec![support.join("Steam")]
    } else if cfg!(windows) {
        Vec::new()
    } else {
        vec![
            home.join(".local/share/Steam"),
            home.join(".var/app/com.valvesoftware.Steam/.local/share/Steam"),
        ]
    };
    let steam: Vec<PathBuf> = steam_roots
        .iter()
        .flat_map(|root| {
            [
                "appcache/httpcache",
                "config/htmlcache",
                "steamapps/shadercache",
                "depotcache",
                "logs",
            ]
            .map(|p| root.join(p))
        })
        .collect();
    if let Some(steam_root) = steam_roots.first() {
        let (bytes, how) = contents(steam);
        found.push(Found {
            name: "Steam caches".into(),
            detail: "Web pages, shaders and logs. Rebuilt by Steam.".into(),
            category: category(steam_root),
            pick: Pick::On,
            bytes,
            how,
        });
    }

    if mac {
        let updates: Vec<PathBuf> = ["iPhone", "iPad", "iPod", "Apple TV"]
            .iter()
            .map(|d| home.join(format!("Library/iTunes/{d} Software Updates")))
            .collect();
        let (bytes, how) = contents(updates);
        found.push(Found {
            name: "iPhone and iPad updates".into(),
            detail: "Software updates Finder downloaded for your devices.".into(),
            category: Category::System,
            pick: Pick::On,
            bytes,
            how,
        });
        if full_disk {
            found.extend(containers(home));
            let previews: Vec<PathBuf> = [
                "Library/Messages/Caches/Previews/Attachments",
                "Library/Messages/Caches/Previews/StickerCache",
                "Library/Messages/StickerCache",
            ]
            .iter()
            .map(|p| home.join(p))
            .collect();
            let (bytes, how) = contents(previews);
            found.push(Found {
                name: "Messages previews".into(),
                detail: "Thumbnails of attachments. Your attachments are kept.".into(),
                category: Category::System,
                pick: Pick::On,
                bytes,
                how,
            });
        }
    } else if !cfg!(windows) {
        found.extend(sandboxed(home, roots));
    }

    found.extend(brew());
    found
}

/// Each path with its size.
fn sized(paths: Vec<PathBuf>) -> Vec<(PathBuf, u64)> {
    paths
        .into_iter()
        .map(|p| {
            let bytes = dir_size(&p);
            (p, bytes)
        })
        .collect()
}

/// Subfolders of `dir`, or nothing if it can't be read.
pub(super) fn children(dir: &Path) -> Vec<PathBuf> {
    fs::read_dir(dir).map_or(Vec::new(), |entries| {
        entries
            .flatten()
            .filter(|e| e.file_type().is_ok_and(|t| t.is_dir()))
            .map(|e| e.path())
            .collect()
    })
}

/// Chromium caches inside each browser's and Electron app's data folder,
/// named: the folder itself, like discord, or a profile up to two levels
/// down, like google-chrome/Default or BraveSoftware/Brave-Browser/Default.
fn electron(found_apps: Vec<(String, PathBuf)>, category: Category) -> Vec<Found> {
    let mut apps = Vec::new();
    let mut names = Vec::new();
    for (name, app) in found_apps {
        let mut dirs = vec![app.clone()];
        for child in children(&app) {
            dirs.extend(children(&child));
            dirs.push(child);
        }
        let mut found = false;
        for dir in dirs {
            // Only folders that look like Chromium's, so a "Cache" folder of
            // some other app is never mistaken for one. Test browser profiles
            // are their own item.
            let chromium = ["GPUCache", "Code Cache", "GrShaderCache"]
                .iter()
                .any(|m| dir.join(m).is_dir());
            if !chromium || dir.ancestors().any(scoped) {
                continue;
            }
            let leaves: Vec<(PathBuf, u64)> = CHROMIUM_CACHES
                .iter()
                .map(|leaf| crate::df::join(&dir, leaf))
                .filter(|p| p.is_dir())
                .map(|p| {
                    let bytes = dir_size(&p);
                    (p, bytes)
                })
                .filter(|(_, b)| *b > 0)
                .collect();
            if !leaves.is_empty() {
                apps.push((dir, leaves));
                found = true;
            }
        }
        // An app can have data in its container and outside it.
        if found && !names.contains(&name) {
            names.push(name);
        }
    }
    let bytes = apps
        .iter()
        .flat_map(|(_, leaves)| leaves.iter().map(|(_, b)| b))
        .sum();
    let detail = match names.len() {
        0 => String::new(),
        1..=3 => format!("{}. Apps that are open are skipped.", names.join(", ")),
        n => format!(
            "{} and {} more. Apps that are open are skipped.",
            names[..3].join(", "),
            n - 3
        ),
    };
    vec![Found {
        name: "Browser and app caches".into(),
        detail,
        category,
        pick: Pick::On,
        bytes,
        how: How::Unlocked(apps),
    }]
}

/// Whether `dir` is a profile ChromeDriver made for one test run.
fn scoped(dir: &Path) -> bool {
    dir.file_name()
        .is_some_and(|n| n.to_string_lossy().starts_with("scoped_dir"))
}

/// Whole browser profiles ChromeDriver and Selenium made for test runs and
/// left behind, as in google-chrome-headless/scoped_dirAbc123. Ones used in
/// the last two days may belong to a test still running.
fn test_profiles(support: &Path, category: Category) -> Vec<Found> {
    let profiles: Vec<(PathBuf, u64)> = children(support)
        .iter()
        .flat_map(|app| children(app))
        .filter(|p| scoped(p) && !locked(p) && !recent(p))
        .map(|p| {
            let bytes = dir_size(&p);
            (p, bytes)
        })
        .collect();
    vec![Found {
        name: "Test browser profiles".into(),
        detail: format!(
            "{} left by browser tests.",
            count(profiles.len(), "profile", "profiles")
        ),
        category,
        pick: Pick::Dev,
        bytes: profiles.iter().map(|(_, b)| b).sum(),
        how: How::Paths(profiles),
    }]
}

fn recent(dir: &Path) -> bool {
    fs::metadata(dir)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_none_or(|age| age < super::RECENT)
}

/// Coding agents that keep every version they updated to. The one in use
/// and the one before it stay.
fn agent_versions(home: &Path, support: &Path, roots: &[(PathBuf, Category)]) -> Vec<Found> {
    const AGENTS: &[(&str, &str, &str)] = &[
        (
            "Claude Code",
            ".local/share/claude/versions",
            ".local/bin/claude",
        ),
        (
            "Cursor Agent",
            ".local/share/cursor-agent/versions",
            ".local/bin/cursor-agent",
        ),
        (
            "Copilot CLI",
            ".copilot/pkg/universal",
            ".local/bin/copilot",
        ),
        (
            "Codex app server",
            ".codex/packages/app-server-daemon/releases",
            ".codex/packages/app-server-daemon/current",
        ),
    ];
    let mut found = Vec::new();
    for (tool, versions, link) in AGENTS {
        let dir = home.join(versions);
        let all = versions_in(&dir);
        // Without a working link to the one in use, keep them all.
        let Ok(active) = fs::canonicalize(home.join(link)) else {
            continue;
        };
        let in_use = |p: &Path| fs::canonicalize(p).is_ok_and(|p| active.starts_with(p));
        if !all.iter().any(|(p, _)| in_use(p)) {
            continue;
        }
        let old = sized(beyond(all, in_use, 1));
        found.push(versions_found(
            tool,
            "Keeps the one you use and the one before it.",
            old,
            category_of(roots, &dir),
        ));
    }

    // Copies apps download for themselves. Which one an app uses isn't
    // written anywhere we could confirm, so the newest two stay.
    const BUNDLED: &[(&str, &str, &[&str])] = &[
        (
            "Claude Desktop agent",
            "Downloaded by the Claude app. Keeps the newest two.",
            &["Claude/claude-code", "Claude/claude-code-vm"],
        ),
        (
            "Cursor app agent",
            "Downloaded by the Cursor app. Keeps the newest two.",
            &[
                "Cursor/User/globalStorage/anysphere.cursor-agent-worker/agent-cli/.local/share/cursor-agent/versions",
            ],
        ),
    ];
    for (tool, detail, dirs) in BUNDLED {
        let old: Vec<PathBuf> = dirs
            .iter()
            .flat_map(|dir| beyond(versions_in(&support.join(dir)), |_| false, 2))
            .collect();
        found.push(versions_found(
            tool,
            detail,
            sized(old),
            category_of(roots, support),
        ));
    }
    found
}

fn versions_found(tool: &str, keeps: &str, old: Vec<(PathBuf, u64)>, category: Category) -> Found {
    Found {
        name: format!("Old {tool} versions"),
        detail: format!("{}. {keeps}", count(old.len(), "version", "versions")),
        category,
        pick: Pick::On,
        bytes: old.iter().map(|(_, b)| b).sum(),
        how: How::Paths(old),
    }
}

/// Each version in `dir`, file or folder, with when it last changed. Hidden
/// entries like .DS_Store are not versions.
fn versions_in(dir: &Path) -> Vec<(PathBuf, SystemTime)> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter(|e| !e.file_name().to_string_lossy().starts_with('.'))
        .filter_map(|e| Some((e.path(), e.metadata().ok()?.modified().ok()?)))
        .collect()
}

/// What can go of `all`: everything but the ones in use and the `spare`
/// newest of the rest.
fn beyond(
    mut all: Vec<(PathBuf, SystemTime)>,
    in_use: impl Fn(&Path) -> bool,
    spare: usize,
) -> Vec<PathBuf> {
    all.sort_by_key(|(_, modified)| std::cmp::Reverse(*modified));
    let mut spared = 0;
    let mut old = Vec::new();
    for (path, _) in all {
        if in_use(&path) {
            continue;
        }
        if spared < spare {
            spared += 1;
            continue;
        }
        old.push(path);
    }
    old
}

/// Codex runtimes whose download never finished: a finished one has a
/// runtime.json. One touched in the last day may still be downloading.
fn codex_runtimes(home: &Path, roots: &[(PathBuf, Category)]) -> Vec<Found> {
    let dir = home.join(".cache/codex-runtimes");
    let unfinished: Vec<PathBuf> = children(&dir)
        .into_iter()
        .filter(|r| !r.join("runtime.json").exists() && idle_for(r, DAY))
        .collect();
    let unfinished = sized(unfinished);
    vec![Found {
        name: "Old Codex runtimes".into(),
        detail: format!(
            "{} that never finished downloading.",
            count(unfinished.len(), "runtime", "runtimes")
        ),
        category: category_of(roots, &dir),
        pick: Pick::On,
        bytes: unfinished.iter().map(|(_, b)| b).sum(),
        how: How::Paths(unfinished),
    }]
}

/// Whether nothing changed in `path`, or directly inside it, for `age`.
/// Something still being written, like a download, changes in there.
pub(super) fn idle_for(path: &Path, age: Duration) -> bool {
    let inside = fs::read_dir(path)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| e.metadata().ok());
    let newest = fs::symlink_metadata(path)
        .into_iter()
        .chain(inside)
        .filter_map(|md| md.modified().ok())
        .max();
    newest.is_some_and(|t| t.elapsed().is_ok_and(|elapsed| elapsed > age))
}

/// Caches apps keep inside their sandbox containers, outside Library/Caches.
fn containers(home: &Path) -> Vec<Found> {
    let caches: Vec<PathBuf> = children(&home.join("Library/Containers"))
        .into_iter()
        .map(|c| c.join("Data/Library/Caches"))
        .filter(|c| c.is_dir())
        .collect();
    let skip: Vec<PathBuf> = caches
        .iter()
        .flat_map(|c| children(c))
        .filter(|p| {
            p.file_name()
                .is_some_and(|n| super::protected_cache(&n.to_string_lossy()))
        })
        .collect();
    let caches: Vec<(PathBuf, u64)> = caches
        .into_iter()
        .map(|c| {
            let kept: u64 = skip
                .iter()
                .filter(|s| s.starts_with(&c))
                .map(|s| dir_size(s))
                .sum();
            let bytes = dir_size(&c).saturating_sub(kept);
            (c, bytes)
        })
        .collect();
    let bytes = caches.iter().map(|(_, b)| b).sum();
    vec![Found {
        name: "Sandboxed app caches".into(),
        detail: "Caches App Store apps keep in their own folders.".into(),
        category: Category::System,
        pick: Pick::On,
        bytes,
        how: How::Contents(caches, skip),
    }]
}

/// Flatpak and Snap apps keep their caches in their own folders.
fn sandboxed(home: &Path, roots: &[(PathBuf, Category)]) -> Vec<Found> {
    let caches: Vec<PathBuf> = children(&home.join(".var/app"))
        .into_iter()
        .map(|app| app.join("cache"))
        .chain(
            children(&home.join("snap"))
                .into_iter()
                .map(|app| app.join("common/.cache")),
        )
        .filter(|c| c.is_dir())
        .collect();
    let caches = sized(caches);
    let bytes = caches.iter().map(|(_, b)| b).sum();
    vec![Found {
        name: "Flatpak and Snap caches".into(),
        detail: "Caches of apps from Flatpak and Snap.".into(),
        category: category_of(roots, &home.join(".var")),
        pick: Pick::On,
        bytes,
        how: How::Contents(caches, Vec::new()),
    }]
}

/// Old versions of what Homebrew installed, removed by Homebrew itself.
/// Sized by reading the Cellar: `brew cleanup --dry-run` gives the same
/// answer but takes seconds.
fn brew() -> Vec<Found> {
    let Some(brew) = [
        "/opt/homebrew/bin/brew",
        "/usr/local/bin/brew",
        "/home/linuxbrew/.linuxbrew/bin/brew",
    ]
    .into_iter()
    .map(PathBuf::from)
    .find(|p| p.exists()) else {
        return Vec::new();
    };
    let Some(prefix) = brew.parent().and_then(Path::parent) else {
        return Vec::new();
    };
    let bytes = old_kegs(prefix).iter().map(|keg| dir_size(keg)).sum();
    let unused = unused_formulae(&brew, prefix);
    vec![
        Found {
            name: "Old Homebrew versions".into(),
            detail: "Versions Homebrew replaced with newer ones.".into(),
            category: Category::System,
            pick: Pick::Dev,
            bytes,
            how: How::Run(brew, &["cleanup", "--prune=all"], bytes),
        },
        unused,
    ]
}

/// Formulae installed only as a dependency of one you have since removed,
/// which `brew autoremove` uninstalls. Unpicked: you may use one directly.
fn unused_formulae(brew: &Path, prefix: &Path) -> Found {
    let out = run_for(
        Command::new(brew).args(["autoremove", "--dry-run"]),
        Duration::from_secs(20),
    )
    .unwrap_or_default();
    let names = autoremove_names(&out);
    let kegs: Vec<PathBuf> = names
        .iter()
        .map(|name| prefix.join("Cellar").join(name))
        .filter(|keg| keg.is_dir())
        .collect();
    let listed = match names.len() {
        0..=3 => names.join(", "),
        n => format!("{} and {} more", names[..3].join(", "), n - 3),
    };
    let reason = if names.len() == 1 {
        "Installed for something you removed."
    } else {
        "Installed for things you removed."
    };
    Found {
        name: "Unused Homebrew packages".into(),
        detail: format!("{listed}. {reason}"),
        category: Category::System,
        pick: Pick::Off,
        bytes: kegs.iter().map(|keg| dir_size(keg)).sum(),
        how: How::Tool(brew.to_path_buf(), vec!["autoremove".into()], kegs),
    }
}

/// The formulae `brew autoremove --dry-run` lists, one per line under its
/// "==> Would autoremove" heading. A formula from a tap is listed as
/// user/tap/name but kept in the Cellar by its name alone.
fn autoremove_names(out: &str) -> Vec<&str> {
    out.lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with("==>") && !line.contains(' '))
        .map(|line| line.rsplit_once('/').map_or(line, |(_, name)| name))
        .collect()
}

/// Installed versions `brew cleanup` removes: all but the one in use, except
/// linked or pinned ones, ones another keg needs (`.keepme`), and ones
/// without an install receipt, which Homebrew leaves alone.
fn old_kegs(prefix: &Path) -> Vec<PathBuf> {
    let current = |dir: &str, name: &OsStr| fs::canonicalize(prefix.join(dir).join(name)).ok();
    let mut old = Vec::new();
    for formula in children(&prefix.join("Cellar")) {
        let Some(name) = formula.file_name() else {
            continue;
        };
        // Without a version in use, Homebrew can't tell which to keep.
        let Some(in_use) = current("opt", name) else {
            continue;
        };
        let keep = [
            Some(in_use),
            current("var/homebrew/linked", name),
            current("var/homebrew/pinned", name),
        ];
        old.extend(children(&formula).into_iter().filter(|keg| {
            let keg_path = fs::canonicalize(keg).ok();
            !keep.contains(&keg_path)
                && keg.join("INSTALL_RECEIPT.json").is_file()
                && !keg.join(".keepme").exists()
        }));
    }
    old
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn finds_old_homebrew_versions() {
        let prefix = std::env::temp_dir().join(format!("bd-brew-{}", std::process::id()));
        let keg = |name: &str, version: &str, receipt: bool| {
            let dir = prefix.join("Cellar").join(name).join(version);
            fs::create_dir_all(&dir).unwrap();
            if receipt {
                fs::write(dir.join("INSTALL_RECEIPT.json"), "{}").unwrap();
            }
        };
        let link = |dir: &str, name: &str, version: &str| {
            let at = prefix.join(dir);
            fs::create_dir_all(&at).unwrap();
            std::os::unix::fs::symlink(
                prefix.join("Cellar").join(name).join(version),
                at.join(name),
            )
            .unwrap();
        };
        keg("go", "1.21", true);
        keg("go", "1.22", true);
        link("opt", "go", "1.22");
        // No receipt: Homebrew leaves it.
        keg("tailscale", "1.0", false);
        keg("tailscale", "1.1", true);
        link("opt", "tailscale", "1.1");
        keg("node", "20", true);
        keg("node", "22", true);
        link("opt", "node", "22");
        link("var/homebrew/pinned", "node", "20");

        let old = old_kegs(&prefix);
        fs::remove_dir_all(&prefix).unwrap();
        assert_eq!(old, [prefix.join("Cellar/go/1.21")]);
    }

    #[test]
    fn reads_autoremove_output() {
        let out = "==> Would autoremove 3 unneeded formulae:\n\
                   python@3.14\n\
                   openssl@1.1\n\
                   someone/tap/tool\n";
        assert_eq!(
            autoremove_names(out),
            ["python@3.14", "openssl@1.1", "tool"]
        );
        // Nothing to remove prints nothing.
        assert!(autoremove_names("").is_empty());
    }

    #[test]
    fn keeps_the_version_in_use_and_newer_spares() {
        let dir = std::env::temp_dir().join(format!("bd-versions-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let day = Duration::from_secs(86_400);
        let now = SystemTime::now();
        // Oldest first: 1.0 is in use although 1.3 is newer.
        for (i, version) in ["1.0", "1.1", "1.2", "1.3", ".DS_Store"].iter().enumerate() {
            let path = dir.join(version);
            fs::write(&path, "x").unwrap();
            let when = now - day * (10 - i as u32);
            fs::File::options()
                .write(true)
                .open(&path)
                .unwrap()
                .set_modified(when)
                .unwrap();
        }
        let all = versions_in(&dir);
        let in_use = |p: &Path| p.ends_with("1.0");
        let mut old = beyond(all.clone(), in_use, 1);
        old.sort();
        assert_eq!(old, [dir.join("1.1"), dir.join("1.2")]);
        // With none known to be in use, the newest two stay.
        let mut old = beyond(all, |_| false, 2);
        old.sort();
        fs::remove_dir_all(&dir).unwrap();
        assert_eq!(old, [dir.join("1.0"), dir.join("1.1")]);
    }
}
