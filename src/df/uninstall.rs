//! Removing an app together with the files it keeps. On macOS everything goes
//! to the Trash, so it can be put back. On Linux, Flatpak and Snap remove
//! their own apps and data.

use std::fs;
use std::path::{Path, PathBuf};

use crate::df::clutter::{dir_size, run_for};

#[derive(Clone)]
pub struct App {
    pub name: String,
    /// Bundle ID, Flatpak ID or snap name.
    id: String,
    kind: Kind,
    /// The app, then the files it keeps, with their sizes.
    pub files: Vec<(PathBuf, u64)>,
}

#[derive(Clone, Copy)]
enum Kind {
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Mac,
    Flatpak {
        user: bool,
    },
    Snap,
}

/// How an app goes.
pub enum Removal {
    /// Its bundle and files move to the Trash.
    Trash(Vec<PathBuf>),
    /// Its package manager removes it, asking for a password when it must.
    Command(Vec<String>),
}

impl App {
    pub fn bytes(&self) -> u64 {
        self.files.iter().map(|(_, b)| b).sum()
    }

    /// Whether the app is running, and so can't be removed yet.
    pub fn is_open(&self) -> bool {
        match self.kind {
            Kind::Mac => mac::is_open(&self.id),
            Kind::Flatpak { .. } => command("flatpak", &["ps", "--columns=application"])
                .is_some_and(|out| out.lines().any(|l| l.trim() == self.id)),
            Kind::Snap => false,
        }
    }

    pub fn removal(&self) -> Removal {
        match self.kind {
            Kind::Mac => Removal::Trash(self.files.iter().map(|(p, _)| p.clone()).collect()),
            Kind::Flatpak { user } => {
                let scope = if user { "--user" } else { "--system" };
                Removal::Command(
                    [
                        "flatpak",
                        "uninstall",
                        "-y",
                        "--delete-data",
                        scope,
                        &self.id,
                    ]
                    .map(String::from)
                    .to_vec(),
                )
            }
            Kind::Snap => Removal::Command(
                ["pkexec", "snap", "remove", "--purge", &self.id]
                    .map(String::from)
                    .to_vec(),
            ),
        }
    }
}

/// Apps you can remove, largest first.
pub fn list(home: &Path) -> Vec<App> {
    let mut apps = if cfg!(target_os = "macos") {
        mac::list(home)
    } else {
        linux::list(home)
    };
    apps.sort_by_key(|app| std::cmp::Reverse(app.bytes()));
    apps
}

fn command(program: &str, args: &[&str]) -> Option<String> {
    run_for(
        std::process::Command::new(program).args(args),
        std::time::Duration::from_secs(10),
    )
}

/// The paths among `paths` that exist, with their sizes.
fn sized(paths: impl IntoIterator<Item = PathBuf>) -> Vec<(PathBuf, u64)> {
    paths
        .into_iter()
        .filter(|p| fs::symlink_metadata(p).is_ok())
        .map(|p| {
            let size = dir_size(&p);
            (p, size)
        })
        .collect()
}

#[cfg(target_os = "macos")]
mod mac {
    use super::*;
    use crate::df::mac;
    use rayon::prelude::*;
    use std::os::unix::fs::MetadataExt;

    pub(super) fn list(home: &Path) -> Vec<App> {
        let found: Vec<(PathBuf, String)> =
            [PathBuf::from("/Applications"), home.join("Applications")]
                .iter()
                .flat_map(|dir| fs::read_dir(dir).into_iter().flatten().flatten())
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|e| e == "app") && removable(p))
                .filter_map(|p| {
                    let id = mac::bundle_id(&p)?;
                    Some((p, id))
                })
                .filter(|(_, id)| !id.starts_with("com.apple."))
                .collect();
        let library = home.join("Library");
        let full_disk = crate::df::access::full_disk(home);
        found
            .into_par_iter()
            .map(|(path, id)| {
                let name = path.file_stem().unwrap().to_string_lossy().into_owned();
                let files = sized(
                    std::iter::once(path.clone()).chain(kept(&library, &id, &name, full_disk)),
                );
                App {
                    name,
                    id,
                    kind: Kind::Mac,
                    files,
                }
            })
            .collect()
    }

    /// Apps you own, so moving one to the Trash needs no password. App Store
    /// and installer apps belong to the system.
    fn removable(app: &Path) -> bool {
        let uid = unsafe { libc::getuid() };
        fs::symlink_metadata(app).is_ok_and(|md| md.is_dir() && md.uid() == uid)
    }

    /// Where an app keeps its files, by bundle ID or by its own name.
    fn kept(library: &Path, id: &str, name: &str, full_disk: bool) -> Vec<PathBuf> {
        let mut paths = Vec::new();
        // Electron apps name their folders after the app, often in lowercase.
        for dir in ["Application Support", "Caches", "Logs"] {
            let entries = fs::read_dir(library.join(dir))
                .into_iter()
                .flatten()
                .flatten();
            paths.extend(entries.map(|e| e.path()).filter(|p| {
                p.file_name()
                    .and_then(|n| n.to_str())
                    .is_some_and(|n| n.eq_ignore_ascii_case(id) || n.eq_ignore_ascii_case(name))
            }));
        }
        // Like Application Support/Google/Chrome for Google Chrome.
        if let Some((vendor, app)) = name.split_once(' ') {
            for dir in ["Application Support", "Caches"] {
                paths.push(library.join(dir).join(vendor).join(app));
            }
        }
        paths.extend([
            library.join("HTTPStorages").join(id),
            library
                .join("HTTPStorages")
                .join(format!("{id}.binarycookies")),
            library.join("WebKit").join(id),
            library.join("Cookies").join(format!("{id}.binarycookies")),
            library.join("Preferences").join(format!("{id}.plist")),
            library
                .join("Saved Application State")
                .join(format!("{id}.savedState")),
        ]);
        // Reading Containers without Full Disk Access asks for permission.
        if full_disk {
            paths.push(library.join("Containers").join(id));
        }
        paths
    }

    pub(super) fn is_open(id: &str) -> bool {
        mac::running(id)
    }
}

#[cfg(not(target_os = "macos"))]
mod mac {
    use super::*;

    pub(super) fn list(_home: &Path) -> Vec<App> {
        Vec::new()
    }

    pub(super) fn is_open(_id: &str) -> bool {
        false
    }
}

mod linux {
    use super::*;

    pub(super) fn list(home: &Path) -> Vec<App> {
        let mut apps = Vec::new();
        let flatpaks = command(
            "flatpak",
            &["list", "--app", "--columns=application,name,installation"],
        );
        for line in flatpaks.iter().flat_map(|out| out.lines()) {
            let mut cols = line.split('\t');
            let (Some(id), Some(name), Some(place)) = (cols.next(), cols.next(), cols.next())
            else {
                continue;
            };
            let user = place.trim() == "user";
            let installed = if user {
                home.join(".local/share/flatpak/app").join(id)
            } else {
                Path::new("/var/lib/flatpak/app").join(id)
            };
            apps.push(App {
                name: name.trim().to_owned(),
                id: id.trim().to_owned(),
                kind: Kind::Flatpak { user },
                files: sized([installed, home.join(".var/app").join(id)]),
            });
        }
        // Snaps with a menu entry are apps; the rest are runtimes and themes.
        let desktop = Path::new("/var/lib/snapd/desktop/applications");
        let mut entries: Vec<(String, String)> = fs::read_dir(desktop)
            .into_iter()
            .flatten()
            .flatten()
            .filter_map(|e| {
                let file = e.file_name().into_string().ok()?;
                let entry = file.strip_suffix(".desktop")?;
                let snap = entry.split('_').next()?.to_owned();
                Some((snap, file))
            })
            .collect();
        // The snap's main entry (slack_slack.desktop) first, over helpers
        // like an updater it also ships.
        entries
            .sort_by_key(|(snap, file)| (snap.clone(), *file != format!("{snap}_{snap}.desktop")));
        entries.dedup_by(|a, b| a.0 == b.0);
        for (snap, file) in entries {
            let text = fs::read_to_string(desktop.join(file)).unwrap_or_default();
            let field = |key: &str| {
                text.lines()
                    .find_map(|l| l.strip_prefix(key))
                    .map(str::to_owned)
            };
            let name = field("Name=").unwrap_or_else(|| snap.clone());
            let images = fs::read_dir("/var/lib/snapd/snaps")
                .into_iter()
                .flatten()
                .flatten()
                .map(|e| e.path())
                .filter(|p| {
                    p.file_name()
                        .and_then(|n| n.to_str())
                        .is_some_and(|n| n.starts_with(&format!("{snap}_")) && n.ends_with(".snap"))
                });
            let files = sized(images.chain([home.join("snap").join(&snap)]));
            apps.push(App {
                name,
                id: snap,
                kind: Kind::Snap,
                files,
            });
        }
        apps
    }
}
