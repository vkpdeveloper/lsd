//! What differs between Unix and Windows, for code that is otherwise the
//! same on both.

use std::borrow::Cow;
use std::ffi::{OsStr, OsString};
use std::fs::Metadata;
use std::path::{Path, PathBuf};

/// Bytes back into a name. On Unix any bytes are a name. On Windows a name
/// is UTF-16, which may hold half a character, so `as_encoded_bytes` writes
/// it as UTF-8 that may also hold those halves (WTF-8). That comes back
/// whole, and anything else is replaced.
pub fn os_str(bytes: &[u8]) -> Cow<'_, OsStr> {
    #[cfg(unix)]
    {
        Cow::Borrowed(std::os::unix::ffi::OsStrExt::from_bytes(bytes))
    }
    #[cfg(windows)]
    match std::str::from_utf8(bytes) {
        Ok(text) => Cow::Borrowed(OsStr::new(text)),
        Err(_) => Cow::Owned(wtf8(bytes)),
    }
}

/// Owned bytes back into a name, as [`os_str`] does.
pub fn os_string(bytes: Vec<u8>) -> OsString {
    #[cfg(unix)]
    {
        std::os::unix::ffi::OsStringExt::from_vec(bytes)
    }
    #[cfg(windows)]
    match String::from_utf8(bytes) {
        Ok(text) => text.into(),
        Err(err) => wtf8(err.as_bytes()),
    }
}

/// WTF-8 back into a name, with U+FFFD for what isn't WTF-8.
#[cfg(windows)]
fn wtf8(mut bytes: &[u8]) -> OsString {
    use std::os::windows::ffi::OsStringExt;
    let mut wide = Vec::with_capacity(bytes.len());
    loop {
        let err = match std::str::from_utf8(bytes) {
            Ok(text) => {
                wide.extend(text.encode_utf16());
                break;
            }
            Err(err) => err,
        };
        let (text, rest) = bytes.split_at(err.valid_up_to());
        wide.extend(String::from_utf8_lossy(text).encode_utf16());
        bytes = match *rest {
            // Half a character, U+D800 to U+DFFF, which UTF-8 can't hold.
            [0xED, b1 @ 0xA0..=0xBF, b2 @ 0x80..=0xBF, ..] => {
                wide.push(0xD000 | (u16::from(b1 & 0x3F) << 6) | u16::from(b2 & 0x3F));
                &rest[3..]
            }
            _ => {
                wide.push(0xFFFD);
                &rest[err.error_len().unwrap_or(rest.len())..]
            }
        };
    }
    OsString::from_wide(&wide)
}

/// A kind of file lsd keeps for the user.
#[derive(Clone, Copy)]
pub enum Base {
    Config,
    State,
    Cache,
    Data,
}

/// Where files of a `base` kind go: `$XDG_CONFIG_HOME` and the like, when
/// set to a full path. Else ~/.config, ~/.local/state, ~/.cache or
/// ~/.local/share, and on Windows %APPDATA% for settings and data and
/// %LOCALAPPDATA% for state and caches.
pub fn base_dir(base: Base) -> Option<PathBuf> {
    let (var, _unix) = match base {
        Base::Config => ("XDG_CONFIG_HOME", ".config"),
        Base::State => ("XDG_STATE_HOME", ".local/state"),
        Base::Cache => ("XDG_CACHE_HOME", ".cache"),
        Base::Data => ("XDG_DATA_HOME", ".local/share"),
    };
    let set = std::env::var_os(var)
        .map(PathBuf::from)
        .filter(|dir| dir.is_absolute());
    if set.is_some() {
        return set;
    }
    #[cfg(unix)]
    {
        crate::places::home_dir().map(|home| home.join(_unix))
    }
    #[cfg(windows)]
    {
        use crate::win;
        win::known_folder(match base {
            Base::Config | Base::Data => &win::FOLDERID_RoamingAppData,
            Base::State | Base::Cache => &win::FOLDERID_LocalAppData,
        })
    }
}

/// The disk space a file takes. Windows says it only when the file is
/// opened, so there it is the file's length, or nothing for a file kept
/// only online, as OneDrive does until it is opened.
pub fn allocated(md: &Metadata) -> u64 {
    #[cfg(unix)]
    {
        std::os::unix::fs::MetadataExt::blocks(md) * 512
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        // FILE_ATTRIBUTE_OFFLINE, RECALL_ON_OPEN and RECALL_ON_DATA_ACCESS.
        const ONLINE_ONLY: u32 = 0x1000 | 0x4_0000 | 0x40_0000;
        if md.file_attributes() & ONLINE_ONLY != 0 {
            0
        } else {
            md.len()
        }
    }
}

/// The disk space a file takes, its share when hard links share it, as
/// [`allocated`] counts it.
pub fn disk_bytes(md: &Metadata) -> u64 {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        md.blocks() * 512 / md.nlink().max(1)
    }
    #[cfg(windows)]
    {
        allocated(md)
    }
}

/// The disk a file is on, so walks stay on one. On Windows a walk only
/// reaches another disk through a junction or a symlink, which walks never
/// follow, so every file there is on the same one.
pub fn device(md: &Metadata) -> u64 {
    #[cfg(unix)]
    {
        std::os::unix::fs::MetadataExt::dev(md)
    }
    #[cfg(windows)]
    {
        let _ = md;
        0
    }
}

/// (device, inode) for a file with more than one hard link, so a walk counts
/// it once. None on Windows, which only tells by opening each file.
pub fn hard_link(md: &Metadata) -> Option<(u64, u64)> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        (md.nlink() > 1).then(|| (md.dev(), md.ino()))
    }
    #[cfg(windows)]
    {
        let _ = md;
        None
    }
}

/// A file's Unix permission bits. Windows has only a read-only flag, so
/// there a folder is 0o755, and a file 0o644, or 0o444 when read-only.
pub fn mode(md: &Metadata) -> u32 {
    #[cfg(unix)]
    {
        std::os::unix::fs::PermissionsExt::mode(&md.permissions()) & 0o7777
    }
    #[cfg(windows)]
    {
        if md.is_dir() {
            0o755
        } else if md.permissions().readonly() {
            0o444
        } else {
            0o644
        }
    }
}

/// Makes a symlink. Windows makes a link to a folder and one to a file
/// differently, so there the target must already be there to tell which.
pub fn symlink(target: &Path, link: &Path) -> std::io::Result<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)
    }
    #[cfg(windows)]
    {
        let dir = link
            .parent()
            .is_some_and(|parent| parent.join(target).is_dir());
        symlink_as(target, link, dir)
    }
}

/// Makes a Windows symlink to a folder (`dir`) or to a file. The target may
/// come from Unix, and Windows follows a link only through backslashes.
#[cfg(windows)]
pub fn symlink_as(target: &Path, link: &Path, dir: bool) -> std::io::Result<()> {
    use std::os::windows::fs::{symlink_dir, symlink_file};
    let target: PathBuf = target.components().collect();
    if dir {
        symlink_dir(target, link)
    } else {
        symlink_file(target, link)
    }
}

/// Whether a file can run as a program: on Unix one marked executable, on
/// Windows a program or script by its extension.
pub fn runs(path: &Path, md: &Metadata) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = path;
        md.is_file() && md.permissions().mode() & 0o111 != 0
    }
    #[cfg(windows)]
    {
        const PROGRAMS: [&str; 5] = ["exe", "com", "bat", "cmd", "ps1"];
        md.is_file()
            && path
                .extension()
                .is_some_and(|ext| PROGRAMS.iter().any(|p| ext.eq_ignore_ascii_case(p)))
    }
}

/// The program `name` in `dir`, if it is there: `name` itself on Unix,
/// `name.exe` on Windows.
pub fn program_in(dir: &Path, name: &str) -> Option<PathBuf> {
    let path = if cfg!(windows) {
        dir.join(format!("{name}.exe"))
    } else {
        dir.join(name)
    };
    path.metadata()
        .is_ok_and(|md| runs(&path, &md))
        .then_some(path)
}

#[cfg(all(test, windows))]
mod tests {
    use std::ffi::{OsStr, OsString};
    use std::os::windows::ffi::OsStringExt;

    #[test]
    fn names_with_half_a_character_come_back_whole() {
        let name = OsString::from_wide(&[0x61, 0xD800, 0x62, 0xDFFF]);
        let bytes = name.as_encoded_bytes();
        assert_eq!(&*super::os_str(bytes), name.as_os_str());
        assert_eq!(super::os_string(bytes.to_vec()), name);
        // What isn't WTF-8 is replaced, as it was before.
        let bad = b"a\xFFb\xED\xA0";
        let lossy = String::from_utf8_lossy(bad);
        assert_eq!(&*super::os_str(bad), OsStr::new(&*lossy));
    }
}
