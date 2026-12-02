//! Sidebar places: Favorites, Recent and Locations, like Finder's sidebar.
//! Everything here is a few syscalls and small file reads, with no processes
//! spawned.

use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlaceKind {
    Home,
    Desktop,
    Documents,
    Downloads,
    /// macOS only: Linux and Windows have no one folder of apps.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Applications,
    Pictures,
    Music,
    /// Movies on macOS, Videos on Linux and Windows.
    Movies,
    Root,
    Volume,
    Trash,
    /// A tag in the sidebar: its files, found anywhere.
    Tag,
    /// A recent folder.
    Folder,
    /// A host in `~/.ssh/config`.
    Server,
    /// What fills the disk: a view of the browser's own, not a folder.
    Storage,
}

#[derive(Clone, Debug)]
pub struct Place {
    pub name: String,
    pub path: PathBuf,
    pub kind: PlaceKind,
}

/// Existing standard folders, in Finder's order. Home is named "Home"; the
/// others use their folder's name, which on Linux may be localized.
pub fn favorites() -> Vec<Place> {
    let Some(home) = home_dir() else {
        return Vec::new();
    };
    standard_folders(&home)
        .into_iter()
        // A Linux user dir set to the home folder itself means "not used".
        .filter(|(kind, path)| *kind == PlaceKind::Home || *path != home)
        .filter(|(_, path)| path.is_dir())
        .map(|(kind, path)| Place {
            name: if kind == PlaceKind::Home {
                "Home".into()
            } else {
                file_name(&path)
            },
            path,
            kind,
        })
        .collect()
}

/// The root disk, mounted volumes, then the Trash.
pub fn locations() -> Vec<Place> {
    let mut places = disks();
    if let Some(path) = trash_dir().filter(|path| path.is_dir()) {
        places.push(Place {
            name: crate::fsops::TRASH.into(),
            path,
            kind: PlaceKind::Trash,
        });
    }
    places
}

#[cfg(unix)]
fn disks() -> Vec<Place> {
    let mut places = vec![Place {
        name: root_name(),
        path: PathBuf::from("/"),
        kind: PlaceKind::Root,
    }];
    places.extend(volumes());
    places
}

/// The drives, as Explorer names them. The one Windows runs from is the root.
#[cfg(windows)]
fn disks() -> Vec<Place> {
    let system = crate::win::system_root();
    crate::win::drives()
        .into_iter()
        .map(|drive| Place {
            kind: if system.as_ref() == Some(&drive.root) {
                PlaceKind::Root
            } else {
                PlaceKind::Volume
            },
            name: drive.name,
            path: drive.root,
        })
        .collect()
}

/// How many recent folders the sidebar keeps.
const RECENT: usize = 5;

/// Folders visited in earlier runs that still exist, most recent first,
/// leaving out the ones `shown` says the sidebar lists already.
pub fn recent(shown: impl Fn(&Path) -> bool) -> Vec<Place> {
    let text = recent_file()
        .and_then(|file| fs::read(file).ok())
        .unwrap_or_default();
    first_few(lines(&text), |dir| !shown(dir) && dir.is_dir())
        .into_iter()
        .map(folder)
        .collect()
}

/// Puts `dir` first among the `recent` folders and saves them for next time.
pub fn visit(recent: &mut Vec<Place>, dir: &Path) {
    if recent.first().is_some_and(|place| place.path == dir) {
        return;
    }
    let paths = recent.iter().map(|place| place.path.clone());
    *recent = first_few(std::iter::once(dir.to_path_buf()).chain(paths), |_| true)
        .into_iter()
        .map(folder)
        .collect();
    let Some(file) = recent_file() else {
        return;
    };
    let dir = dir.to_path_buf();
    // Off this thread, so a slow disk never holds up going to a folder. The
    // file is read again to keep what other windows saved, and a failure
    // only costs the list.
    let _ = std::thread::Builder::new().spawn(move || {
        let text = fs::read(&file).unwrap_or_default();
        let paths = first_few(std::iter::once(dir).chain(lines(&text)), |_| true);
        let mut out = Vec::new();
        for path in paths {
            out.extend_from_slice(path.as_os_str().as_encoded_bytes());
            out.push(b'\n');
        }
        // Renamed into place, so quitting mid-write never leaves half a list.
        let _ = crate::state::write(&file, &out);
    });
}

/// `$XDG_STATE_HOME/lsd/recent`, else `~/.local/state/lsd/recent`.
fn recent_file() -> Option<PathBuf> {
    // Tests build many browsers, and must leave the real list alone.
    if cfg!(test) {
        return None;
    }
    crate::state::dir().map(|dir| dir.join("recent"))
}

/// The absolute paths in a list saved by `visit`, one per line.
fn lines(text: &[u8]) -> impl Iterator<Item = PathBuf> {
    text.split(|&b| b == b'\n')
        .map(|line| PathBuf::from(crate::sys::os_str(line).into_owned()))
        .filter(|path| path.is_absolute())
}

/// The first few of `paths` that `keep` accepts, each once.
fn first_few(paths: impl Iterator<Item = PathBuf>, keep: impl Fn(&Path) -> bool) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    for path in paths {
        if out.len() == RECENT {
            break;
        }
        if !out.contains(&path) && keep(&path) {
            out.push(path);
        }
    }
    out
}

fn folder(path: PathBuf) -> Place {
    Place {
        name: file_name(&path),
        path,
        kind: PlaceKind::Folder,
    }
}

/// Free bytes on the volume holding `path`, as available to this user.
#[cfg(windows)]
pub fn free_space(path: &Path) -> Option<u64> {
    crate::win::disk_space(path).map(|(_, free)| free)
}

/// Free bytes on the volume holding `path`, as available to this user.
#[cfg(unix)]
pub fn free_space(path: &Path) -> Option<u64> {
    use std::os::unix::ffi::OsStrExt;
    let path = std::ffi::CString::new(path.as_os_str().as_bytes()).ok()?;
    // statvfs on macOS has 32-bit block counts, so ask statfs, which has 64-bit ones.
    #[cfg(target_os = "macos")]
    {
        let mut st = libc::statfs::default();
        // SAFETY: path is NUL-terminated and st is a valid statfs to write into.
        (unsafe { libc::statfs(path.as_ptr(), &mut st) } == 0)
            .then(|| st.f_bavail * u64::from(st.f_bsize))
    }
    #[cfg(not(target_os = "macos"))]
    #[allow(clippy::useless_conversion)] // The fields are only 32-bit on 32-bit targets.
    {
        // Zeroed rather than Default, which musl's libc bindings don't have.
        // SAFETY: statvfs is plain old data, so all zeros is a valid value.
        let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
        // SAFETY: path is NUL-terminated and st is a valid statvfs to write into.
        (unsafe { libc::statvfs(path.as_ptr(), &mut st) } == 0)
            .then(|| u64::from(st.f_bavail) * u64::from(st.f_frsize))
    }
}

/// What comes after `~/` in a typed path (or `~\` on Windows).
pub fn below_home(text: &str) -> Option<&str> {
    text.strip_prefix("~/")
        .or_else(|| text.strip_prefix("~\\").filter(|_| cfg!(windows)))
}

/// $HOME, and on Windows the user's profile folder.
pub fn home_dir() -> Option<PathBuf> {
    #[cfg(unix)]
    let home = std::env::var_os("HOME").map(PathBuf::from);
    #[cfg(windows)]
    let home = std::env::home_dir();
    home.filter(|home| home.is_absolute())
}

fn file_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

#[cfg(target_os = "macos")]
fn standard_folders(home: &Path) -> Vec<(PlaceKind, PathBuf)> {
    use PlaceKind::*;
    vec![
        (Applications, PathBuf::from("/Applications")),
        (Desktop, home.join("Desktop")),
        (Documents, home.join("Documents")),
        (Downloads, home.join("Downloads")),
        (Home, home.to_path_buf()),
        (Pictures, home.join("Pictures")),
        (Music, home.join("Music")),
        (Movies, home.join("Movies")),
    ]
}

#[cfg(windows)]
fn standard_folders(home: &Path) -> Vec<(PlaceKind, PathBuf)> {
    use crate::win::{self, *};
    use PlaceKind::*;
    // Wherever the user moved them, to another drive or into OneDrive.
    let known = |id, default| win::known_folder(id).unwrap_or_else(|| home.join(default));
    vec![
        (Desktop, known(&FOLDERID_Desktop, "Desktop")),
        (Documents, known(&FOLDERID_Documents, "Documents")),
        (Downloads, known(&FOLDERID_Downloads, "Downloads")),
        (Home, home.to_path_buf()),
        (Pictures, known(&FOLDERID_Pictures, "Pictures")),
        (Music, known(&FOLDERID_Music, "Music")),
        (Movies, known(&FOLDERID_Videos, "Videos")),
    ]
}

#[cfg(all(unix, not(target_os = "macos")))]
fn standard_folders(home: &Path) -> Vec<(PlaceKind, PathBuf)> {
    use PlaceKind::*;
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute())
        .unwrap_or_else(|| home.join(".config"));
    let text = fs::read_to_string(config.join("user-dirs.dirs")).unwrap_or_default();
    let dir = |key, default| user_dir(&text, key, home).unwrap_or_else(|| home.join(default));
    vec![
        (Desktop, dir("XDG_DESKTOP_DIR", "Desktop")),
        (Documents, dir("XDG_DOCUMENTS_DIR", "Documents")),
        (Downloads, dir("XDG_DOWNLOAD_DIR", "Downloads")),
        (Home, home.to_path_buf()),
        (Pictures, dir("XDG_PICTURES_DIR", "Pictures")),
        (Music, dir("XDG_MUSIC_DIR", "Music")),
        (Movies, dir("XDG_VIDEOS_DIR", "Videos")),
    ]
}

/// Looks up `key` in a user-dirs.dirs file. Values are quoted, and are either
/// absolute or start with $HOME, which is the only expansion the format has.
#[cfg(all(unix, any(not(target_os = "macos"), test)))]
fn user_dir(text: &str, key: &str, home: &Path) -> Option<PathBuf> {
    text.lines().rev().find_map(|line| {
        let (k, value) = line.trim().split_once('=')?;
        if k.trim() != key {
            return None;
        }
        let value = value.trim().trim_matches('"');
        match value.strip_prefix("$HOME") {
            Some(rest) => Some(home.join(rest.trim_start_matches('/'))),
            None if value.starts_with('/') => Some(PathBuf::from(value)),
            None => None,
        }
    })
}

/// The boot volume's name ("Macintosh HD"). macOS lists it in /Volumes as a
/// symlink to "/".
#[cfg(target_os = "macos")]
fn root_name() -> String {
    fs::read_dir("/Volumes")
        .into_iter()
        .flatten()
        .flatten()
        // The type comes from readdir itself. Calling readlink on the other
        // entries would look into those volumes, which can take milliseconds.
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_symlink()))
        .find(|entry| fs::read_link(entry.path()).is_ok_and(|target| target == Path::new("/")))
        .map(|entry| entry.file_name().to_string_lossy().into_owned())
        .unwrap_or_else(|| "/".into())
}

#[cfg(all(unix, not(target_os = "macos")))]
fn root_name() -> String {
    "File System".into()
}

/// Mounted volumes Finder would show: everything not flagged "don't browse",
/// which hides system volumes, the data volume, and helper mounts.
#[cfg(target_os = "macos")]
fn volumes() -> Vec<Place> {
    use std::ffi::CStr;
    use std::os::raw::c_int;

    // SAFETY: a null buffer asks only for the number of mounts.
    let count = unsafe { libc::getfsstat(std::ptr::null_mut(), 0, libc::MNT_NOWAIT) };
    let Ok(count) = usize::try_from(count) else {
        return Vec::new();
    };
    // Room for a few mounts that appear in between the two calls.
    let mut mounts = vec![libc::statfs::default(); count + 4];
    let size = mounts.len() * std::mem::size_of::<libc::statfs>();
    // SAFETY: the buffer holds `size` bytes of statfs records.
    let count = unsafe { libc::getfsstat(mounts.as_mut_ptr(), size as c_int, libc::MNT_NOWAIT) };
    mounts.truncate(usize::try_from(count).unwrap_or(0));

    mounts
        .iter()
        .filter(|fs| fs.f_flags & libc::MNT_DONTBROWSE as u32 == 0)
        .filter_map(|fs| {
            // SAFETY: the kernel fills f_mntonname with a NUL-terminated path.
            let mount = unsafe { CStr::from_ptr(fs.f_mntonname.as_ptr()) };
            let path = PathBuf::from(crate::sys::os_str(mount.to_bytes()).into_owned());
            (path != Path::new("/")).then(|| Place {
                name: file_name(&path),
                path,
                kind: PlaceKind::Volume,
            })
        })
        .collect()
}

#[cfg(all(unix, not(target_os = "macos")))]
fn volumes() -> Vec<Place> {
    let text = fs::read_to_string("/proc/self/mounts").unwrap_or_default();
    user_mounts(&text, home_dir().as_deref())
}

/// Picks the mounts a person would think of as disks from /proc/self/mounts:
/// removable media and anything under /mnt or the home folder, plus other
/// real block devices unless they hold system folders (/boot, /home, /var).
/// Pseudo file systems (proc, tmpfs, cgroup, overlay) have no /dev device, so
/// they only show up if mounted in one of the user-facing places.
#[cfg(all(unix, any(not(target_os = "macos"), test)))]
fn user_mounts(text: &str, home: Option<&Path>) -> Vec<Place> {
    const SYSTEM: [&str; 21] = [
        "/bin", "/boot", "/dev", "/efi", "/etc", "/gnu", "/home", "/lib", "/lib64", "/nix", "/opt",
        "/proc", "/root", "/run", "/sbin", "/snap", "/srv", "/sys", "/tmp", "/usr", "/var",
    ];
    let mut places: Vec<Place> = Vec::new();
    for line in text.lines() {
        let mut fields = line.split(' ');
        let (Some(device), Some(mount)) = (fields.next(), fields.next()) else {
            continue;
        };
        let path = PathBuf::from(crate::sys::os_string(unescape_octal(mount)));
        let shown = if path == Path::new("/") || mount.contains("/.") {
            // Mounts in hidden folders (snapshots, sandboxes) are internal.
            false
        } else if ["/media", "/run/media", "/mnt"]
            .iter()
            .any(|dir| path.starts_with(dir))
            || home.is_some_and(|home| path.starts_with(home) && path != home)
        {
            true
        } else {
            device.starts_with("/dev/") && !SYSTEM.iter().any(|dir| path.starts_with(dir))
        };
        if !shown {
            continue;
        }
        // A later mount on the same folder hides the earlier one.
        places.retain(|place| place.path != path);
        places.push(Place {
            name: file_name(&path),
            path,
            kind: PlaceKind::Volume,
        });
    }
    places
}

/// /proc/self/mounts writes space, tab, newline and backslash as \ooo.
#[cfg(all(unix, any(not(target_os = "macos"), test)))]
fn unescape_octal(field: &str) -> Vec<u8> {
    let bytes = field.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        let code = bytes
            .get(i + 1..i + 4)
            .filter(|digits| bytes[i] == b'\\' && digits.iter().all(|d| (b'0'..=b'7').contains(d)));
        match code {
            Some(digits) => {
                let value = digits.iter().fold(0u32, |n, d| n * 8 + u32::from(d - b'0'));
                out.push(value as u8);
                i += 4;
            }
            None => {
                out.push(bytes[i]);
                i += 1;
            }
        }
    }
    out
}

/// The home Trash. Listing ~/.Trash needs Full Disk Access for the
/// terminal app; without it, reading the folder fails with "Operation not
/// permitted".
#[cfg(target_os = "macos")]
pub fn trash_dir() -> Option<PathBuf> {
    home_dir().map(|home| home.join(".Trash"))
}

#[cfg(all(unix, not(target_os = "macos")))]
pub fn trash_dir() -> Option<PathBuf> {
    let data = crate::sys::base_dir(crate::sys::Base::Data)?;
    Some(data.join("Trash/files"))
}

/// The Recycle Bin on the drive Windows runs from: the user's own folder in
/// it, which only Explorer and lsd look into.
#[cfg(windows)]
pub fn trash_dir() -> Option<PathBuf> {
    crate::fsops::recycle_bin(&crate::win::system_root()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(places: &[Place]) -> Vec<&str> {
        places.iter().map(|p| p.path.to_str().unwrap()).collect()
    }

    #[test]
    fn recent_folders_go_first_once_and_five_at_most() {
        let mut recent = Vec::new();
        for dir in ["/a", "/b", "/c", "/b", "/d", "/e", "/f", "/f"] {
            visit(&mut recent, Path::new(dir));
        }
        assert_eq!(paths(&recent), ["/f", "/e", "/d", "/b", "/c"]);
        assert_eq!(recent[0].name, "f");
    }

    #[cfg(unix)]
    #[test]
    fn reads_saved_recent_folders() {
        let text = b"/f\n\nrelative\n/e\n/f\n/shown\n/d\n/c\n/b\n/a\n";
        let kept = first_few(lines(text), |dir| dir != Path::new("/shown"));
        assert_eq!(kept, ["/f", "/e", "/d", "/c", "/b"].map(PathBuf::from));
    }

    #[cfg(unix)]
    #[test]
    fn reads_xdg_user_dirs() {
        let home = Path::new("/home/ana");
        let text = r#"
# written by xdg-user-dirs-update
XDG_DESKTOP_DIR="$HOME/Schreibtisch"
XDG_DOWNLOAD_DIR="/data/downloads"
XDG_MUSIC_DIR="$HOME/"
XDG_VIDEOS_DIR="relative/is/ignored"
"#;
        let dir = |key| user_dir(text, key, home);
        assert_eq!(dir("XDG_DESKTOP_DIR"), Some(home.join("Schreibtisch")));
        assert_eq!(
            dir("XDG_DOWNLOAD_DIR"),
            Some(PathBuf::from("/data/downloads"))
        );
        // Set to the home folder itself: favorites() then leaves it out.
        assert_eq!(dir("XDG_MUSIC_DIR"), Some(home.to_path_buf()));
        assert_eq!(dir("XDG_VIDEOS_DIR"), None);
        assert_eq!(dir("XDG_PICTURES_DIR"), None);
    }

    #[cfg(unix)]
    #[test]
    fn keeps_only_user_facing_mounts() {
        let text = "\
/dev/nvme0n1p2 / ext4 rw 0 0
proc /proc proc rw 0 0
tmpfs /run tmpfs rw 0 0
/dev/nvme0n1p1 /boot/efi vfat rw 0 0
/dev/nvme0n1p3 /home ext4 rw 0 0
/dev/loop3 /snap/core22/1380 squashfs ro 0 0
/dev/sdb1 /media/ana/My\\040Stick vfat rw 0 0
/dev/sdc1 /run/media/ana/Backup ext4 rw 0 0
/dev/sdd1 /data xfs rw 0 0
/dev/sdd2 /.snapshots btrfs rw 0 0
nas:/share /mnt/nas nfs4 rw 0 0
sshfs#me@host: /home/ana/remote fuse.sshfs rw 0 0
portal /run/user/1000/doc fuse.portal rw 0 0
/dev/sdd1 /data xfs rw 0 0
";
        let places = user_mounts(text, Some(Path::new("/home/ana")));
        let found: Vec<_> = places
            .iter()
            .map(|p| (p.name.as_str(), p.path.to_str().unwrap()))
            .collect();
        assert_eq!(
            found,
            [
                ("My Stick", "/media/ana/My Stick"),
                ("Backup", "/run/media/ana/Backup"),
                ("nas", "/mnt/nas"),
                ("remote", "/home/ana/remote"),
                ("data", "/data"),
            ]
        );
    }
}
