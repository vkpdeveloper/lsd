//! Developer tools' data outside the scanned folders: simulators and their
//! runtimes, old Android SDK packages and emulator data, old toolchain
//! versions, conda and Gradle leftovers, editor leftovers and Hugging Face
//! caches. Sized by reading the folders directly.

use std::collections::{BTreeMap, HashSet};
use std::ffi::OsString;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use rayon::prelude::*;
use serde_json::Value;

use super::apps::children;
use super::{
    AGAIN, DAY, Found, How, OpenApp, Pick, REBUILT, Step, category_of, count, dir_size, program,
    run_for,
};
use crate::df::Category;

type Roots = [(PathBuf, Category)];

/// Lines smaller than this, like an emulator that never saved a Quick Boot
/// state, are left out.
const MIN_LINE_BYTES: u64 = 1_000_000;

/// How long detection waits for a tool to answer.
const WAIT: Duration = Duration::from_secs(5);

pub(super) const OPEN_APPS: &[OpenApp] = &[
    OpenApp {
        name: "Simulator",
        items: &["Simulator device caches"],
        processes: &["Simulator.app/"],
    },
    OpenApp {
        name: "xcodebuild",
        items: &["Test device clones"],
        processes: &["xcodebuild"],
    },
    // Not "emulator" alone: adb's "-s emulator-5554" outlives the emulator.
    OpenApp {
        name: "Android Emulator",
        items: &["Emulator snapshots and data"],
        processes: &[
            "qemu-system",
            "/emulator/emulator",
            "\\emulator\\emulator.exe",
        ],
    },
    OpenApp {
        name: "Gradle",
        items: &["Gradle", "Gradle extras"],
        processes: &["GradleDaemon", "GradleWorkerMain"],
    },
    OpenApp {
        name: "Cursor",
        items: &["Cursor caches"],
        processes: &[
            "Cursor.app/",
            "/usr/share/cursor/",
            ".mount_Cursor",
            "\\Cursor.exe",
        ],
    },
    OpenApp {
        name: "VS Code Insiders",
        items: &["VS Code Insiders caches"],
        processes: &[
            "Visual Studio Code - Insiders.app/",
            "/usr/share/code-insiders/",
            "\\Code - Insiders.exe",
        ],
    },
    OpenApp {
        name: "VSCodium",
        items: &["VSCodium caches"],
        processes: &[
            "VSCodium.app/",
            "/usr/share/codium/",
            "/opt/vscodium",
            "\\VSCodium.exe",
        ],
    },
    OpenApp {
        name: "Windsurf",
        items: &["Windsurf caches"],
        processes: &["Windsurf.app/", "/usr/share/windsurf/", "\\Windsurf.exe"],
    },
];

pub(super) fn find(home: &Path, roots: &Roots) -> Vec<Found> {
    let mut found = Vec::new();
    if cfg!(target_os = "macos") {
        found.extend(simulators(home, roots));
    }
    found.extend(android(home, roots));
    found.extend(rust(home, roots));
    found.extend(python(home, roots));
    found.extend(node(home, roots));
    found.extend(conda(home, roots));
    found.push(gradle(home, roots));
    found.extend(editors(home, roots));
    found.extend(hugging_face(home, roots));
    found
}

/// A program and its arguments, for [`Step::run`].
fn command(program: &Path, args: &[&str]) -> Vec<OsString> {
    let mut line = vec![program.as_os_str().to_owned()];
    line.extend(args.iter().map(OsString::from));
    line
}

/// A line that deletes `paths`, or with a command, runs it. Sized by
/// [`lines`].
fn step(what: String, paths: Vec<PathBuf>, run: Vec<OsString>, how: &str) -> Step {
    Step {
        what,
        paths,
        bytes: 0,
        run,
        how: how.into(),
    }
}

/// An item of lines picked one by one. Lines not sized yet are sized on
/// every core, since SDK packages and toolchains run to gigabytes.
fn lines(
    name: &str,
    detail: String,
    category: Category,
    pick: Pick,
    mut steps: Vec<Step>,
) -> Found {
    steps
        .par_iter_mut()
        .filter(|s| s.bytes == 0)
        .for_each(|s| s.bytes = s.paths.iter().map(|p| dir_size(p)).sum());
    steps.retain(|s| s.bytes >= MIN_LINE_BYTES);
    Found {
        name: name.into(),
        detail,
        category,
        pick,
        bytes: steps.iter().map(|s| s.bytes).sum(),
        how: How::Each(steps),
    }
}

fn sized(paths: impl IntoIterator<Item = PathBuf>) -> Vec<(PathBuf, u64)> {
    paths
        .into_iter()
        .map(|p| {
            let bytes = dir_size(&p);
            (p, bytes)
        })
        .collect()
}

fn name_of(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

fn env_path(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

type Version = (Vec<u64>, bool);

/// Orders versions like 27.1.12297006, 37.0.0-rc1 or 3.12.7 by their
/// numbers, a release after its previews. None if it doesn't start with one.
fn version(name: &str) -> Option<Version> {
    if !name.starts_with(|c: char| c.is_ascii_digit()) {
        return None;
    }
    let end = name
        .find(|c: char| c.is_ascii_alphabetic())
        .unwrap_or(name.len());
    let numbers = name[..end]
        .split(|c: char| !c.is_ascii_digit())
        .filter(|n| !n.is_empty())
        .map(|n| n.parse().ok())
        .collect::<Option<Vec<u64>>>()?;
    Some((numbers, end == name.len()))
}

/// All but the newest.
fn all_but_newest<T>(mut list: Vec<(T, Version)>) -> Vec<T> {
    list.sort_by(|a, b| a.1.cmp(&b.1));
    list.pop();
    list.into_iter().map(|(t, _)| t).collect()
}

/// What a simulator rebuilds, inside its data folder.
const SIMULATOR_CACHES: &[&str] = &[
    "Library/Caches",
    "tmp",
    "var/db/diagnostics",
    "var/db/uuidtext",
    "private/var/MobileAsset/AssetsV2",
];

fn simulators(home: &Path, roots: &Roots) -> Vec<Found> {
    let core = home.join("Library/Developer/CoreSimulator");
    // Without it the simulators were never used, and simctl would only
    // start its service for nothing.
    let Some(xcrun) = program(home, "xcrun").filter(|_| core.is_dir()) else {
        return Vec::new();
    };
    let devices_dir = core.join("Devices");
    let category = category_of(roots, &devices_dir);
    let mut found = Vec::new();

    let devices = run_for(
        Command::new(&xcrun).args(["simctl", "list", "devices", "-j"]),
        WAIT,
    )
    .map_or(Vec::new(), |json| devices(&json));
    let broken: Vec<PathBuf> = devices
        .iter()
        .filter(|d| !d.available)
        .map(|d| devices_dir.join(&d.udid))
        .collect();
    found.push(Found {
        name: "Broken simulators".into(),
        detail: format!(
            "{} whose system version is no longer installed.",
            count(broken.len(), "simulator", "simulators")
        ),
        category,
        pick: Pick::On,
        bytes: broken.iter().map(|p| dir_size(p)).sum(),
        how: How::Tool(
            xcrun.clone(),
            ["simctl", "delete", "unavailable"]
                .map(OsString::from)
                .to_vec(),
            broken,
        ),
    });

    let caches = sized(
        devices
            .iter()
            .filter(|d| d.available && d.shut_down)
            .flat_map(|d| {
                let data = devices_dir.join(&d.udid).join("data");
                SIMULATOR_CACHES.iter().map(move |c| data.join(c))
            })
            .filter(|p| p.is_dir()),
    );
    found.push(Found {
        name: "Simulator device caches".into(),
        detail: "Caches and temporary files of simulators that aren't running.".into(),
        category,
        pick: Pick::On,
        bytes: caches.iter().map(|(_, b)| b).sum(),
        how: How::Contents(caches, Vec::new()),
    });

    let today = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
        / DAY.as_secs();
    let runtimes = run_for(
        Command::new(&xcrun).args(["simctl", "runtime", "list", "-j"]),
        WAIT,
    )
    .map_or(Vec::new(), |json| stale_runtimes(&json, today as i64))
    .into_iter()
    .map(|r| Step {
        run: command(&xcrun, &["simctl", "runtime", "delete", &r.identifier]),
        what: r.name,
        paths: vec![r.path],
        bytes: r.bytes,
        how: "Deleted with simctl".into(),
    })
    .collect();
    found.push(lines(
        "Simulator runtimes",
        "System versions for simulators, unused for 30 days. Xcode downloads them again.".into(),
        category,
        Pick::On,
        runtimes,
    ));

    let clones = sized(children(&home.join("Library/Developer/XCTestDevices")));
    found.push(Found {
        name: "Test device clones".into(),
        detail: "Copies of simulators Xcode made to run tests side by side.".into(),
        category,
        pick: Pick::On,
        bytes: clones.iter().map(|(_, b)| b).sum(),
        how: How::Paths(clones),
    });
    found
}

struct Device {
    udid: String,
    /// False when its system version is gone.
    available: bool,
    shut_down: bool,
}

/// Simulators from `simctl list devices -j`, grouped there by runtime.
fn devices(json: &str) -> Vec<Device> {
    let Ok(root) = serde_json::from_str::<Value>(json) else {
        return Vec::new();
    };
    let Some(runtimes) = root["devices"].as_object() else {
        return Vec::new();
    };
    runtimes
        .values()
        .filter_map(Value::as_array)
        .flatten()
        .filter_map(|d| {
            // It names the device's folder, so nothing that could leave it.
            let udid = d["udid"].as_str().filter(|u| {
                u.len() == 36 && u.chars().all(|c| c.is_ascii_hexdigit() || c == '-')
            })?;
            Some(Device {
                udid: udid.into(),
                // Unknown counts as available, so it is never deleted.
                available: d["isAvailable"].as_bool() != Some(false),
                shut_down: d["state"].as_str() == Some("Shutdown"),
            })
        })
        .collect()
}

struct Runtime {
    identifier: String,
    name: String,
    /// Its disk image, which shrinking shows what was freed.
    path: PathBuf,
    bytes: u64,
}

/// Runtimes from `simctl runtime list -j` that may be deleted and weren't
/// used for 30 days before `today` (days since 1970). One without a last
/// use was never used or just installed, so it stays, as does one missing
/// anything else.
fn stale_runtimes(json: &str, today: i64) -> Vec<Runtime> {
    let Ok(root) = serde_json::from_str::<Value>(json) else {
        return Vec::new();
    };
    let Some(images) = root.as_object() else {
        return Vec::new();
    };
    images
        .values()
        .filter_map(|r| {
            let last_used = iso_day(r["lastUsedAt"].as_str()?)?;
            if r["deletable"].as_bool() != Some(true) || today - last_used <= 30 {
                return None;
            }
            // com.apple.CoreSimulator.SimRuntime.iOS-18-0 runs iOS.
            let platform = r["runtimeIdentifier"]
                .as_str()?
                .rsplit('.')
                .next()?
                .split('-')
                .next()?;
            let version = r["version"].as_str()?;
            let build = r["build"].as_str()?;
            Some(Runtime {
                identifier: r["identifier"].as_str()?.into(),
                name: format!("{platform} {version} ({build})"),
                path: PathBuf::from(r["path"].as_str()?),
                bytes: r["sizeBytes"].as_u64()?,
            })
        })
        .collect()
}

/// Days since 1970 of an ISO 8601 date like 2025-03-01T12:00:00Z. The time
/// of day doesn't matter against a 30 day limit.
fn iso_day(s: &str) -> Option<i64> {
    let mut parts = s.get(..10)?.split('-').map(|p| p.parse::<i64>().ok());
    let (y, m, d) = (parts.next()??, parts.next()??, parts.next()??);
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
        return None;
    }
    // Howard Hinnant's days_from_civil.
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let year_of_era = y - era * 400;
    let day_of_year = (153 * ((m + 9) % 12) + 2) / 5 + d - 1;
    let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
    Some(era * 146_097 + day_of_era - 719_468)
}

/// What wiping an emulator's data deletes. It copies them fresh from its
/// system image on the next start. The encryption key goes with the data
/// it encrypts, as when the emulator wipes it itself.
const EMULATOR_DATA: &[&str] = &[
    "userdata-qemu.img",
    "userdata-qemu.img.qcow2",
    "cache.img",
    "cache.img.qcow2",
    "encryptionkey.img",
    "encryptionkey.img.qcow2",
];

fn android(home: &Path, roots: &Roots) -> Vec<Found> {
    let avds = home.join(".android/avd");
    let mut found = Vec::new();
    let sdk = ["ANDROID_HOME", "ANDROID_SDK_ROOT"]
        .into_iter()
        .filter_map(env_path)
        .chain(
            [
                "Library/Android/sdk",
                "Android/Sdk",
                "AppData/Local/Android/Sdk",
            ]
            .map(|p| crate::df::join(home, p)),
        )
        .find(|p| p.is_dir());
    if let Some(sdk) = sdk {
        let steps = old_packages(&sdk, &avds)
            .into_iter()
            .map(|(what, path)| step(what, vec![path], Vec::new(), "Deleted"))
            .collect();
        found.push(lines(
            "Old Android SDK versions",
            "Keeps the newest of each, and system images your emulators use.".into(),
            category_of(roots, &sdk),
            Pick::Off,
            steps,
        ));
    }

    let steps = avd_dirs(&avds)
        .into_iter()
        .flat_map(|avd| {
            let name = avd.file_stem().unwrap_or_default().to_string_lossy();
            let data = EMULATOR_DATA
                .iter()
                .map(|f| avd.join(f))
                .filter(|p| p.exists())
                .collect();
            [
                step(
                    format!("{name} snapshots"),
                    vec![avd.join("snapshots")],
                    Vec::new(),
                    "Deleted, starts without Quick Boot next time",
                ),
                step(
                    format!("{name} data"),
                    data,
                    Vec::new(),
                    "Wiped, like Wipe Data in Android Studio",
                ),
            ]
        })
        .collect();
    found.push(lines(
        "Emulator snapshots and data",
        "Quick Boot states, and the apps and data on each emulator. The emulators stay.".into(),
        category_of(roots, &avds),
        Pick::Off,
        steps,
    ));
    found
}

fn avd_dirs(avds: &Path) -> Vec<PathBuf> {
    children(avds)
        .into_iter()
        .filter(|p| p.extension().is_some_and(|e| e == "avd"))
        .collect()
}

/// Every SDK package but the newest of its kind, named for its line.
/// System images an emulator uses stay too.
fn old_packages(sdk: &Path, avds: &Path) -> Vec<(String, PathBuf)> {
    let mut old = Vec::new();
    for (dir, label) in [
        ("ndk", "NDK"),
        ("build-tools", "Build tools"),
        ("cmake", "CMake"),
        ("platforms", "Platform"),
    ] {
        let versions = children(&sdk.join(dir))
            .into_iter()
            .filter_map(|p| {
                let name = name_of(&p);
                // Platforms are named like android-36 or android-36.1.
                let v = version(name.strip_prefix("android-").unwrap_or(&name))?;
                Some(((format!("{label} {name}"), p), v))
            })
            .collect();
        old.extend(all_but_newest(versions));
    }

    // system-images/android-35/google_apis/arm64-v8a: the newest API of
    // each kind and processor stays.
    let images = sdk.join("system-images");
    let mut kinds: BTreeMap<(String, String), Vec<(PathBuf, Version)>> = BTreeMap::new();
    for api in children(&images) {
        let Some(v) = version(name_of(&api).trim_start_matches("android-")) else {
            continue;
        };
        for tag in children(&api) {
            for abi in children(&tag) {
                kinds
                    .entry((name_of(&tag), name_of(&abi)))
                    .or_default()
                    .push((abi, v.clone()));
            }
        }
    }
    let used = used_images(sdk, avds);
    for image in kinds.into_values().flat_map(all_but_newest) {
        if used.contains(&image) {
            continue;
        }
        let Ok(parts) = image.strip_prefix(&images) else {
            continue;
        };
        let name = parts.display().to_string().replace('/', ", ");
        old.push((format!("System image {name}"), image));
    }
    old
}

/// System image folders the emulators in `avds` start from.
fn used_images(sdk: &Path, avds: &Path) -> HashSet<PathBuf> {
    avd_dirs(avds)
        .iter()
        .filter_map(|avd| fs::read_to_string(avd.join("config.ini")).ok())
        .flat_map(|config| {
            config
                .lines()
                .filter_map(|line| {
                    let (key, value) = line.split_once('=')?;
                    let dir = value.trim().trim_end_matches('/');
                    key.trim()
                        .starts_with("image.sysdir.")
                        .then(|| sdk.join(dir))
                })
                .collect::<Vec<_>>()
        })
        .collect()
}

fn rust(home: &Path, roots: &Roots) -> Option<Found> {
    let rustup = program(home, "rustup")?;
    let toolchains = env_path("RUSTUP_HOME")
        .unwrap_or_else(|| home.join(".rustup"))
        .join("toolchains");
    let list = run_for(Command::new(&rustup).args(["toolchain", "list"]), WAIT)?;
    let steps = unused_toolchains(&list)
        .into_iter()
        .map(|name| (name, toolchains.join(name)))
        // A linked toolchain is someone's own build; only the link would go.
        .filter(|(_, dir)| fs::symlink_metadata(dir).is_ok_and(|m| m.is_dir()))
        .map(|(name, dir)| {
            let run = command(&rustup, &["toolchain", "uninstall", name]);
            step(name.into(), vec![dir], run, "Removed with rustup")
        })
        .collect();
    Some(lines(
        "Old Rust toolchains",
        "Keeps the default one.".into(),
        category_of(roots, &toolchains),
        Pick::Off,
        steps,
    ))
}

/// Toolchains `rustup toolchain list` shows without a mark like (default),
/// (active) or (override).
fn unused_toolchains(list: &str) -> Vec<&str> {
    list.lines()
        .filter(|line| !line.contains('('))
        .filter_map(|line| line.split_whitespace().next())
        .collect()
}

fn python(home: &Path, roots: &Roots) -> Option<Found> {
    let mut steps = Vec::new();
    let mut kept = Vec::new();
    let mut category = None;

    let pyenv_root = env_path("PYENV_ROOT").unwrap_or_else(|| home.join(".pyenv"));
    let versions = pyenv_root.join("versions");
    // Not symlinks: those are pyenv-virtualenv's environments.
    let installed: Vec<String> = children(&versions).iter().map(|p| name_of(p)).collect();
    if !installed.is_empty() {
        let global = fs::read_to_string(pyenv_root.join("version")).unwrap_or_default();
        let shell = std::env::var("PYENV_VERSION").unwrap_or_default();
        let keep = pyenv_kept(&installed, &format!("{global} {}", shell.replace(':', " ")));
        let pyenv = program(home, "pyenv")
            .or_else(|| Some(pyenv_root.join("bin/pyenv")).filter(|p| p.is_file()));
        for v in installed.iter().filter(|v| !keep.contains(&v.as_str())) {
            let (run, how) = match &pyenv {
                Some(pyenv) => (
                    command(pyenv, &["uninstall", "-f", v]),
                    "Removed with pyenv",
                ),
                None => (Vec::new(), "Deleted"),
            };
            steps.push(step(
                format!("Python {v} (pyenv)"),
                vec![versions.join(v)],
                run,
                how,
            ));
        }
        kept.push("pyenv's global version");
        category = Some(category_of(roots, &versions));
    }

    if let Some(uv) = program(home, "uv")
        && let Some(dir) = run_for(Command::new(&uv).args(["python", "dir"]), WAIT)
    {
        let dir = PathBuf::from(dir.trim());
        let installed: Vec<String> = children(&dir).iter().map(|p| name_of(p)).collect();
        for key in uv_old(&installed) {
            steps.push(step(
                format!("{key} (uv)"),
                vec![dir.join(key)],
                command(&uv, &["python", "uninstall", key]),
                "Removed with uv",
            ));
        }
        if !installed.is_empty() {
            kept.push("the newest uv Python of each version");
            category.get_or_insert_with(|| category_of(roots, &dir));
        }
    }

    Some(lines(
        "Old Python versions",
        format!("Keeps {}.", kept.join(" and ")),
        category?,
        Pick::Off,
        steps,
    ))
}

/// The installed versions pyenv's global setting names: each a version, or
/// a prefix like 3.12 for the newest 3.12 installed.
fn pyenv_kept<'a>(installed: &'a [String], global: &str) -> Vec<&'a str> {
    global
        .split_whitespace()
        .filter_map(|want| {
            let prefix = format!("{want}.");
            installed.iter().find(|v| *v == want).or_else(|| {
                installed
                    .iter()
                    .filter(|v| v.starts_with(&prefix))
                    .max_by_key(|v| version(v))
            })
        })
        .map(String::as_str)
        .collect()
}

/// uv Pythons but the newest of each line, like cpython-3.12 for this
/// machine: what projects find when they ask for 3.12.
fn uv_old(installed: &[String]) -> Vec<&str> {
    let mut groups: BTreeMap<String, Vec<(&str, Version)>> = BTreeMap::new();
    for key in installed {
        // Like cpython-3.13.1+freethreaded-macos-aarch64-none.
        let mut parts = key.splitn(3, '-');
        let (Some(implementation), Some(full), Some(platform)) =
            (parts.next(), parts.next(), parts.next())
        else {
            continue;
        };
        let (number, variant) = full.split_once('+').unwrap_or((full, ""));
        let Some(v) = version(number) else {
            continue;
        };
        let [major, minor, ..] = v.0[..] else {
            continue;
        };
        groups
            .entry(format!(
                "{implementation}-{major}.{minor}+{variant}-{platform}"
            ))
            .or_default()
            .push((key.as_str(), v));
    }
    groups.into_values().flat_map(all_but_newest).collect()
}

fn node(home: &Path, roots: &Roots) -> Option<Found> {
    let mut steps = Vec::new();
    let mut category = None;

    let nvm = env_path("NVM_DIR").unwrap_or_else(|| home.join(".nvm"));
    let versions = nvm.join("versions/node");
    let installed: Vec<String> = children(&versions).iter().map(|p| name_of(p)).collect();
    if !installed.is_empty() {
        let keep = [
            nvm_default(&nvm, &installed),
            newest_node(installed.iter().map(String::as_str)),
        ];
        for v in installed
            .iter()
            .filter(|v| !keep.contains(&Some(v.as_str())))
        {
            steps.push(step(
                format!("Node {v} (nvm)"),
                vec![versions.join(v)],
                Vec::new(),
                "Deleted",
            ));
        }
        category = Some(category_of(roots, &versions));
    }

    let fnm = env_path("FNM_DIR")
        .into_iter()
        .chain(
            [
                ".local/share/fnm",
                "Library/Application Support/fnm",
                ".fnm",
            ]
            .map(|p| home.join(p)),
        )
        .find(|p| p.is_dir());
    if let Some(dir) = fnm {
        let versions = dir.join("node-versions");
        let installed: Vec<String> = children(&versions).iter().map(|p| name_of(p)).collect();
        // Each alias, like default, links into the folder of its version.
        let aliased: Vec<PathBuf> = fs::read_dir(dir.join("aliases"))
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| fs::canonicalize(e.path()).ok())
            .collect();
        let real = fs::canonicalize(&versions).unwrap_or_else(|_| versions.clone());
        let newest = newest_node(installed.iter().map(String::as_str));
        let program = program(home, "fnm");
        for v in &installed {
            if newest == Some(v.as_str()) || aliased.iter().any(|a| a.starts_with(real.join(v))) {
                continue;
            }
            let (run, how) = match &program {
                Some(fnm) => (command(fnm, &["uninstall", v]), "Removed with fnm"),
                None => (Vec::new(), "Deleted"),
            };
            steps.push(step(
                format!("Node {v} (fnm)"),
                vec![versions.join(v)],
                run,
                how,
            ));
        }
        category.get_or_insert_with(|| category_of(roots, &versions));
    }

    Some(lines(
        "Old Node versions",
        "Keeps the default one and the newest.".into(),
        category?,
        Pick::Off,
        steps,
    ))
}

fn newest_node<'a>(versions: impl Iterator<Item = &'a str>) -> Option<&'a str> {
    versions.max_by_key(|v| version(v.trim_start_matches('v')))
}

/// The installed version nvm's default alias names. An alias can name
/// another, as lts/* names lts/iron, and ends at a version like 22, which
/// means the newest 22, or at node, the newest of all.
fn nvm_default<'a>(nvm: &Path, installed: &'a [String]) -> Option<&'a str> {
    let aliases = nvm.join("alias");
    let mut name = fs::read_to_string(aliases.join("default"))
        .ok()?
        .trim()
        .to_owned();
    for _ in 0..10 {
        if name.contains("..") || name.starts_with('/') {
            return None;
        }
        match fs::read_to_string(aliases.join(&name)) {
            Ok(next) => name = next.trim().to_owned(),
            Err(_) => break,
        }
    }
    let installed = installed.iter().map(String::as_str);
    if name == "node" || name == "stable" {
        return newest_node(installed);
    }
    let want = name.trim_start_matches('v');
    let prefix = format!("{want}.");
    newest_node(installed.filter(|v| {
        let v = v.trim_start_matches('v');
        v == want || v.starts_with(&prefix)
    }))
}

/// Where conda is installed when the shell that started lsd didn't set it up.
const CONDA_HOMES: &[&str] = &["miniconda3", "anaconda3", "miniforge3", "mambaforge"];

fn conda(home: &Path, roots: &Roots) -> Option<Found> {
    let tool = ["conda", "mamba", "micromamba"]
        .into_iter()
        .find_map(|name| program(home, name))
        .or_else(|| {
            CONDA_HOMES
                .iter()
                .map(|d| home.join(d).join("bin/conda"))
                .find(|p| p.is_file())
        })?;
    // The install's own packages, and the ones kept per user.
    let base = fs::canonicalize(&tool)
        .ok()
        .and_then(|p| Some(p.parent()?.parent()?.join("pkgs")));
    let mut dirs: Vec<PathBuf> = base
        .into_iter()
        .chain(env_path("MAMBA_ROOT_PREFIX").map(|p| p.join("pkgs")))
        .chain([".conda/pkgs", "micromamba/pkgs", ".local/share/mamba/pkgs"].map(|p| home.join(p)))
        .filter(|d| d.is_dir())
        .collect();
    dirs.sort();
    dirs.dedup();
    let category = category_of(roots, dirs.first()?);
    Some(Found {
        name: "Conda packages".into(),
        detail: format!(
            "{} removes downloads and packages no environment uses.",
            name_of(&tool)
        ),
        category,
        pick: Pick::Dev,
        bytes: dirs.iter().map(|d| dir_size(d)).sum(),
        how: How::Tool(
            tool,
            ["clean", "--all", "-y"].map(OsString::from).to_vec(),
            dirs,
        ),
    })
}

fn gradle(home: &Path, roots: &Roots) -> Found {
    let gradle = home.join(".gradle");
    let dirs = sized(
        ["daemon", "native", ".tmp", "workers", "notifications"]
            .map(|d| gradle.join(d))
            .into_iter()
            .filter(|d| d.is_dir()),
    );
    Found {
        name: "Gradle extras".into(),
        detail: format!("Daemon logs and temporary files. {REBUILT}"),
        category: category_of(roots, &gradle),
        pick: Pick::Dev,
        bytes: dirs.iter().map(|(_, b)| b).sum(),
        how: How::Contents(dirs, Vec::new()),
    }
}

/// VS Code and editors built from it: their data folder, their own folder
/// in home with their extensions, and the item for their caches. The VS
/// Code caches item covers Code's.
const EDITORS: &[(&str, &str, Option<&str>)] = &[
    ("Code", ".vscode", None),
    (
        "Code - Insiders",
        ".vscode-insiders",
        Some("VS Code Insiders caches"),
    ),
    ("Cursor", ".cursor", Some("Cursor caches")),
    ("Windsurf", ".windsurf", Some("Windsurf caches")),
    ("VSCodium", ".vscode-oss", Some("VSCodium caches")),
];

fn editors(home: &Path, roots: &Roots) -> Vec<Found> {
    let support = super::app_support(home);
    let mut found = Vec::new();

    let old = sized(
        EDITORS
            .iter()
            .flat_map(|(_, own, _)| obsolete_extensions(&home.join(own).join("extensions"))),
    );
    found.push(Found {
        name: "Old editor extensions".into(),
        detail: format!(
            "{} VS Code, Cursor and others already replaced.",
            count(old.len(), "extension version", "extension versions")
        ),
        category: category_of(roots, old.first().map_or(home, |(p, _)| p.as_path())),
        pick: Pick::On,
        bytes: old.iter().map(|(_, b)| b).sum(),
        how: How::Paths(old),
    });

    let storages: Vec<PathBuf> = EDITORS
        .iter()
        .map(|(data, ..)| support.join(data).join("User/workspaceStorage"))
        .collect();
    let steps = deleted_folders(&storages);
    found.push(lines(
        "Editor data for deleted folders",
        format!(
            "What VS Code, Cursor and others saved for {} that no longer exist.",
            count(steps.len(), "folder", "folders")
        ),
        category_of(roots, &support),
        Pick::On,
        steps,
    ));

    for (data, _, item) in EDITORS {
        let Some(item) = item else {
            continue;
        };
        let dirs = sized(
            ["CachedData", "CachedExtensionVSIXs"]
                .map(|c| support.join(data).join(c))
                .into_iter()
                .filter(|d| d.is_dir()),
        );
        found.push(Found {
            name: (*item).into(),
            detail: AGAIN.into(),
            category: category_of(roots, &support),
            pick: Pick::Dev,
            bytes: dirs.iter().map(|(_, b)| b).sum(),
            how: How::Contents(dirs, Vec::new()),
        });
    }
    found
}

/// Extension folders an editor listed in its .obsolete file, a map of
/// folder names to true, after installing newer versions. It deletes them
/// only now and then.
fn obsolete_extensions(dir: &Path) -> Vec<PathBuf> {
    let Ok(text) = fs::read_to_string(dir.join(".obsolete")) else {
        return Vec::new();
    };
    let Ok(Value::Object(listed)) = serde_json::from_str(&text) else {
        return Vec::new();
    };
    listed
        .into_iter()
        .filter(|(name, value)| {
            value.as_bool() == Some(true) && !name.contains('/') && !name.starts_with('.')
        })
        .map(|(name, _)| dir.join(name))
        .filter(|p| fs::symlink_metadata(p).is_ok_and(|m| m.is_dir()))
        .collect()
}

/// One line per folder that no longer exists, with what editors saved for
/// it: each workspaceStorage entry whose workspace.json names it.
fn deleted_folders(storages: &[PathBuf]) -> Vec<Step> {
    let mut gone: BTreeMap<PathBuf, Vec<PathBuf>> = BTreeMap::new();
    for entry in storages.iter().flat_map(|s| children(s)) {
        let Ok(text) = fs::read_to_string(entry.join("workspace.json")) else {
            continue;
        };
        let Ok(json) = serde_json::from_str::<Value>(&text) else {
            continue;
        };
        // A folder, or a .code-workspace file for several.
        let Some(path) = ["folder", "workspace"]
            .iter()
            .find_map(|key| json[key].as_str())
            .and_then(file_path)
        else {
            continue;
        };
        // Only when it's surely gone: a folder we may not read still exists.
        let missing =
            matches!(fs::symlink_metadata(&path), Err(e) if e.kind() == ErrorKind::NotFound);
        if missing && !unplugged(&path) {
            gone.entry(path).or_default().push(entry);
        }
    }
    gone.into_iter()
        .map(|(folder, saved)| step(folder.display().to_string(), saved, Vec::new(), "Deleted"))
        .collect()
}

/// The path a file:// URI names, percent-decoded. None for other schemes,
/// and for files on another machine.
fn file_path(uri: &str) -> Option<PathBuf> {
    let rest = uri.strip_prefix("file://")?;
    if !rest.starts_with('/') {
        return None;
    }
    let bytes = rest.as_bytes();
    let mut path = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let hex = bytes
            .get(i + 1..i + 3)
            .filter(|h| h.iter().all(u8::is_ascii_hexdigit));
        match hex {
            Some(hex) if bytes[i] == b'%' => {
                let hex = std::str::from_utf8(hex).ok()?;
                path.push(u8::from_str_radix(hex, 16).ok()?);
                i += 3;
            }
            _ => {
                path.push(bytes[i]);
                i += 1;
            }
        }
    }
    Some(PathBuf::from(crate::sys::os_string(path)))
}

/// Whether `path` is on a disk that isn't plugged in, so the folder may
/// come back: /Volumes/Disk on macOS, /media/you/Disk or /mnt/disk on Linux.
fn unplugged(path: &Path) -> bool {
    [
        ("/Volumes", 1),
        ("/mnt", 1),
        ("/media", 2),
        ("/run/media", 2),
    ]
    .iter()
    .any(|(root, depth)| {
        path.strip_prefix(root).is_ok_and(|rest| {
            let mount: PathBuf = rest.iter().take(*depth).collect();
            !Path::new(root).join(mount).exists()
        })
    })
}

fn hugging_face(home: &Path, roots: &Roots) -> Vec<Found> {
    let hf_home = env_path("HF_HOME").unwrap_or_else(|| home.join(".cache/huggingface"));
    let hub = env_path("HF_HUB_CACHE").unwrap_or_else(|| hf_home.join("hub"));
    let xet = env_path("HF_XET_CACHE").unwrap_or_else(|| hf_home.join("xet"));
    let category = category_of(roots, &hf_home);
    let mut found = Vec::new();

    if let Some(hf) = program(home, "hf")
        && hub.is_dir()
    {
        let bytes = prunable(&hub);
        // Only huggingface_hub 1.x has prune. Asking takes a second, so
        // only when there is something to free.
        let has_prune =
            || run_for(Command::new(&hf).args(["cache", "prune", "--help"]), WAIT).is_some();
        if bytes > 0 && has_prune() {
            let mut args = ["cache", "prune", "--yes", "--cache-dir"]
                .map(OsString::from)
                .to_vec();
            args.push(hub.clone().into_os_string());
            found.push(Found {
                name: "Hugging Face old revisions".into(),
                detail: "Model versions no branch or tag points to, and unfinished downloads. \
                         hf removes them."
                    .into(),
                category,
                pick: Pick::Dev,
                bytes,
                how: How::Tool(hf, args, vec![hub]),
            });
        }
    }

    let xet = sized([xet].into_iter().filter(|d| d.is_dir()));
    found.push(Found {
        name: "Hugging Face upload cache".into(),
        detail: "Makes uploads faster. Rebuilt when needed.".into(),
        category,
        pick: Pick::Dev,
        bytes: xet.iter().map(|(_, b)| b).sum(),
        how: How::Contents(xet, Vec::new()),
    });
    found
}

/// About what `hf cache prune` frees: files only revisions no ref points
/// to use, and unfinished downloads. Shared files no repo uses any more
/// are left out, so it errs low.
fn prunable(hub: &Path) -> u64 {
    let mut bytes = 0;
    for repo in children(hub) {
        let mut refs = HashSet::new();
        file_contents(&repo.join("refs"), &mut refs);
        let (mut kept, mut detached) = (HashSet::new(), HashSet::new());
        for snapshot in children(&repo.join("snapshots")) {
            let blobs = if refs.contains(&name_of(&snapshot)) {
                &mut kept
            } else {
                &mut detached
            };
            link_targets(&snapshot, blobs);
        }
        let blobs = repo.join("blobs");
        bytes += detached
            .difference(&kept)
            .map(|b| dir_size(&blobs.join(b)))
            .sum::<u64>();
        bytes += fs::read_dir(&blobs)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().ends_with(".incomplete"))
            .map(|e| dir_size(&e.path()))
            .sum::<u64>();
    }
    bytes
}

/// The trimmed contents of every file under `dir`.
fn file_contents(dir: &Path, into: &mut HashSet<String>) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        match entry.file_type() {
            Ok(t) if t.is_dir() => file_contents(&entry.path(), into),
            Ok(t) if t.is_file() => {
                if let Ok(text) = fs::read_to_string(entry.path()) {
                    into.insert(text.trim().to_owned());
                }
            }
            _ => {}
        }
    }
}

/// The names of the files the symlinks under `dir` point to.
fn link_targets(dir: &Path, into: &mut HashSet<OsString>) {
    for entry in fs::read_dir(dir).into_iter().flatten().flatten() {
        match entry.file_type() {
            Ok(t) if t.is_dir() => link_targets(&entry.path(), into),
            Ok(t) if t.is_symlink() => {
                if let Some(name) = fs::read_link(entry.path())
                    .ok()
                    .and_then(|t| t.file_name().map(OsString::from))
                {
                    into.insert(name);
                }
            }
            _ => {}
        }
    }
}

// They make symlinks and age folders, which Windows does differently.
#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("bd-dev-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir
    }

    fn dirs(root: &Path, list: &[&str]) {
        for d in list {
            fs::create_dir_all(root.join(d)).unwrap();
        }
    }

    #[test]
    fn keeps_the_newest_sdk_packages_and_used_images() {
        let root = temp("sdk");
        let (sdk, avds) = (root.join("sdk"), root.join("avd"));
        dirs(
            &sdk,
            &[
                "ndk/27.1.12297006",
                "ndk/28.2.13676358",
                "build-tools/36.0.0",
                "build-tools/37.0.0-rc1",
                "build-tools/37.0.0",
                "platforms/android-9",
                "platforms/android-36",
                "platforms/android-37.0",
                "cmake/3.22.1",
                "system-images/android-34/google_apis/arm64-v8a",
                "system-images/android-35/google_apis/arm64-v8a",
                "system-images/android-36/google_apis/arm64-v8a",
                "system-images/android-33/default/x86_64",
            ],
        );
        dirs(&avds, &["Pixel.avd"]);
        fs::write(
            avds.join("Pixel.avd/config.ini"),
            "abi.type=arm64-v8a\nimage.sysdir.1=system-images/android-34/google_apis/arm64-v8a/\n",
        )
        .unwrap();

        let mut old: Vec<String> = old_packages(&sdk, &avds)
            .into_iter()
            .map(|(name, _)| name)
            .collect();
        old.sort();
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(
            old,
            [
                "Build tools 36.0.0",
                "Build tools 37.0.0-rc1",
                "NDK 27.1.12297006",
                "Platform android-36",
                "Platform android-9",
                "System image android-35, google_apis, arm64-v8a",
            ]
        );
    }

    #[test]
    fn keeps_default_pythons_and_toolchains() {
        let installed = |list: &[&str]| list.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let pyenv = installed(&["3.10.15", "3.12.1", "3.12.7", "3.13.0"]);
        assert_eq!(pyenv_kept(&pyenv, "3.12\n"), ["3.12.7"]);
        assert_eq!(pyenv_kept(&pyenv, "3.10.15 system"), ["3.10.15"]);

        let uv = installed(&[
            "cpython-3.12.1-macos-aarch64-none",
            "cpython-3.12.7-macos-aarch64-none",
            "cpython-3.13.0rc1-macos-aarch64-none",
            "cpython-3.13.0-macos-aarch64-none",
            "cpython-3.13.1+freethreaded-macos-aarch64-none",
            ".temp",
        ]);
        let mut old = uv_old(&uv);
        old.sort();
        assert_eq!(
            old,
            [
                "cpython-3.12.1-macos-aarch64-none",
                "cpython-3.13.0rc1-macos-aarch64-none",
            ]
        );

        let rustup = "stable-aarch64-apple-darwin (active, default)\n\
                      nightly-aarch64-apple-darwin\n\
                      1.80.0-aarch64-apple-darwin (override)\n";
        assert_eq!(unused_toolchains(rustup), ["nightly-aarch64-apple-darwin"]);
    }

    #[test]
    fn follows_nvm_aliases_to_the_default_version() {
        let nvm = temp("nvm");
        dirs(&nvm, &["alias/lts"]);
        let installed: Vec<String> = ["v18.20.8", "v20.1.0", "v20.9.0", "v22.4.0"]
            .map(String::from)
            .to_vec();
        let default = |alias: &str| {
            fs::write(nvm.join("alias/default"), alias).unwrap();
            nvm_default(&nvm, &installed)
        };
        fs::write(nvm.join("alias/lts/*"), "lts/iron\n").unwrap();
        fs::write(nvm.join("alias/lts/iron"), "v20.9.0\n").unwrap();
        assert_eq!(default("lts/*"), Some("v20.9.0"));
        assert_eq!(default("20\n"), Some("v20.9.0"));
        assert_eq!(default("v18.20.8"), Some("v18.20.8"));
        assert_eq!(default("node"), Some("v22.4.0"));
        assert_eq!(default("system"), None);
        assert_eq!(default("lts/gallium"), None);
        fs::remove_dir_all(&nvm).unwrap();
        assert_eq!(nvm_default(&nvm, &installed), None);
    }

    #[test]
    fn finds_replaced_extensions_and_data_for_deleted_folders() {
        let root = temp("editors");
        let extensions = root.join("extensions");
        dirs(&extensions, &["a.ext-1.0.0", "a.ext-2.0.0", "b.ext-1.0.0"]);
        fs::write(
            extensions.join(".obsolete"),
            r#"{"a.ext-1.0.0":true,"b.ext-1.0.0":false,"gone.ext-1.0.0":true,"../x":true}"#,
        )
        .unwrap();
        assert_eq!(
            obsolete_extensions(&extensions),
            [extensions.join("a.ext-1.0.0")]
        );

        assert_eq!(
            file_path("file:///Users/me/My%20Project/caf%C3%A9"),
            Some(PathBuf::from("/Users/me/My Project/café"))
        );
        assert_eq!(file_path("file:///a/100%"), Some(PathBuf::from("/a/100%")));
        assert_eq!(file_path("vscode-remote://ssh-remote+box/home/me"), None);
        assert_eq!(file_path("file://server/share"), None);

        let storage = root.join("workspaceStorage");
        let saved = |hash: &str, json: String| {
            dirs(&storage, &[hash]);
            fs::write(storage.join(hash).join("workspace.json"), json).unwrap();
        };
        let missing = root.join("old project");
        let missing_uri = format!("file://{}", missing.display()).replace(' ', "%20");
        saved("1", format!(r#"{{"folder":"file://{}"}}"#, root.display()));
        saved("2", format!(r#"{{"folder":"{missing_uri}"}}"#));
        saved("3", format!(r#"{{"workspace":"{missing_uri}"}}"#));
        saved(
            "4",
            r#"{"folder":"vscode-remote://wsl+Ubuntu/home/me"}"#.into(),
        );
        saved(
            "5",
            r#"{"folder":"file:///Volumes/Unplugged-lsd-test/x"}"#.into(),
        );

        let steps = deleted_folders(std::slice::from_ref(&storage));
        fs::remove_dir_all(&root).unwrap();
        assert_eq!(steps.len(), 1);
        assert_eq!(steps[0].what, missing.display().to_string());
        let mut paths = steps[0].paths.clone();
        paths.sort();
        assert_eq!(paths, [storage.join("2"), storage.join("3")]);
    }

    #[test]
    fn reads_simulators_and_stale_runtimes() {
        let udid = "6E2C1A3B-0000-4000-8000-00000000000";
        let list = format!(
            r#"{{"devices":{{
                "com.apple.CoreSimulator.SimRuntime.iOS-17-0":[
                    {{"udid":"{udid}1","isAvailable":false,"state":"Shutdown"}},
                    {{"udid":"{udid}2","isAvailable":true,"state":"Booted"}},
                    {{"udid":"../../escape","isAvailable":false}}
                ],
                "com.apple.CoreSimulator.SimRuntime.iOS-18-0":[
                    {{"udid":"{udid}3","isAvailable":true,"state":"Shutdown"}}
                ]}}}}"#
        );
        let found: Vec<_> = devices(&list)
            .into_iter()
            .map(|d| (d.udid.chars().last().unwrap(), d.available, d.shut_down))
            .collect();
        assert_eq!(
            found,
            [('1', false, true), ('2', true, false), ('3', true, true)]
        );

        assert_eq!(iso_day("1970-01-01T00:00:00Z"), Some(0));
        assert_eq!(iso_day("2024-03-01T23:59:59.5+02:00"), Some(19_783));
        let today = iso_day("2026-12-02").unwrap();
        let runtimes = r#"{
            "A": {"identifier":"A","runtimeIdentifier":"com.apple.CoreSimulator.SimRuntime.iOS-17-0",
                  "version":"17.0","build":"21A328","deletable":true,"sizeBytes":7000000000,
                  "lastUsedAt":"2026-09-01T10:00:00Z","path":"/Library/Developer/CoreSimulator/Images/A.dmg"},
            "B": {"identifier":"B","runtimeIdentifier":"com.apple.CoreSimulator.SimRuntime.iOS-18-0",
                  "version":"18.0","build":"22A3351","deletable":true,"sizeBytes":8000000000,
                  "lastUsedAt":"2026-11-20T10:00:00Z","path":"/x/B.dmg"},
            "C": {"identifier":"C","runtimeIdentifier":"com.apple.CoreSimulator.SimRuntime.iOS-16-0",
                  "version":"16.0","build":"20A360","deletable":false,"sizeBytes":6000000000,
                  "lastUsedAt":"2025-01-01T10:00:00Z","path":"/x/C.dmg"},
            "D": {"identifier":"D","runtimeIdentifier":"com.apple.CoreSimulator.SimRuntime.iOS-15-0",
                  "version":"15.0","build":"19A339","deletable":true,"sizeBytes":5000000000,
                  "path":"/x/D.dmg"}
        }"#;
        let stale = stale_runtimes(runtimes, today);
        assert_eq!(stale.len(), 1);
        assert_eq!(stale[0].identifier, "A");
        assert_eq!(stale[0].name, "iOS 17.0 (21A328)");
        assert_eq!(stale[0].bytes, 7_000_000_000);
    }

    #[cfg(unix)]
    #[test]
    fn counts_what_hugging_face_prune_frees() {
        let hub = temp("hf");
        let repo = hub.join("models--org--model");
        dirs(&repo, &["refs", "blobs", "snapshots/aaa", "snapshots/bbb"]);
        fs::write(repo.join("refs/main"), "aaa\n").unwrap();
        for (blob, size) in [("shared", 1), ("old", 300_000), ("x.incomplete", 200_000)] {
            fs::write(repo.join("blobs").join(blob), vec![1; size]).unwrap();
        }
        let link = |snapshot: &str, file: &str, blob: &str| {
            std::os::unix::fs::symlink(
                format!("../../blobs/{blob}"),
                repo.join("snapshots").join(snapshot).join(file),
            )
            .unwrap();
        };
        link("aaa", "config.json", "shared");
        link("bbb", "config.json", "shared");
        link("bbb", "model.bin", "old");

        let freed = prunable(&hub);
        let want = dir_size(&repo.join("blobs/old")) + dir_size(&repo.join("blobs/x.incomplete"));
        fs::remove_dir_all(&hub).unwrap();
        assert_eq!(freed, want);
        assert!(freed >= 500_000);
    }
}
