//! Making archives (Compress): a zip, locked with a password if asked, or a
//! tar compressed with gzip, xz, zstd or bzip2.
//!
//! Folders keep their tree, links are stored as links and never followed,
//! and permissions and modified times go along. Finder's clutter inside
//! folders is left out. The archive never replaces anything: it takes the
//! first free name. Stopped or failed, it is removed, so nothing half made
//! is left behind.

use std::ffi::OsStr;
use std::fs::{self, File, Metadata};
use std::io::{self, BufWriter, Read, Write};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};

use zip::write::SimpleFileOptions;
use zip::{AesMode, DateTime, ZipWriter};

use crate::archive::{self, Codec, Kind};
use crate::fsops::{Progress, Size};

/// The formats Compress offers, in the order it shows them.
pub const FORMATS: [Kind; 5] = [
    Kind::Zip,
    Kind::Tar(Codec::Gzip),
    Kind::Tar(Codec::Xz),
    Kind::Tar(Codec::Zstd),
    Kind::Tar(Codec::Bzip2),
];

/// ".zip", ".tar.gz", and so on.
pub fn extension(kind: Kind) -> &'static str {
    match kind {
        Kind::Zip => ".zip",
        Kind::Tar(Codec::Plain) => ".tar",
        Kind::Tar(Codec::Gzip) => ".tar.gz",
        Kind::Tar(Codec::Xz) => ".tar.xz",
        Kind::Tar(Codec::Zstd) => ".tar.zst",
        Kind::Tar(Codec::Bzip2) => ".tar.bz2",
    }
}

/// `name` with `kind`'s extension in place of any archive extension it had:
/// "photos.zip" becomes "photos.tar.gz", and "photos" "photos.zip". A name
/// that fits already, like "photos.tgz", stays.
pub fn with_extension(name: &str, kind: Kind) -> String {
    if archive::kind(name) == Some(kind) {
        return name.to_string();
    }
    format!("{}{}", archive::stem(name), extension(kind))
}

/// The name Finder gives an archive of `items`: the item's own name for one
/// ("photos.zip", "notes.txt.zip"), "Archive.zip" for several, numbered past
/// any name taken in `dir` ("Archive 2.zip").
pub fn suggest(dir: &Path, items: &[PathBuf], kind: Kind) -> String {
    let base = match items {
        [one] => one.file_name().map(|n| n.to_string_lossy().into_owned()),
        _ => None,
    };
    let name = format!(
        "{}{}",
        base.as_deref().unwrap_or("Archive"),
        extension(kind)
    );
    (1..)
        .map(|n| numbered(&name, n))
        .find(|n| fs::symlink_metadata(dir.join(n)).is_err())
        .unwrap_or(name)
}

/// "Archive.zip", "Archive 2.zip", "Archive 3.zip", ...
fn numbered(name: &str, n: u32) -> String {
    if n == 1 {
        return name.to_string();
    }
    let stem = archive::stem(name);
    format!("{stem} {n}{}", &name[stem.len()..])
}

/// How a job reports: told how far it got, it answers whether to go on.
pub type Report<'a> = &'a mut dyn FnMut(&Progress) -> bool;

/// Makes an archive of `items` in `dir`, named `name` or, when that is
/// taken, the first free "name 2", "name 3", and so on. A `password` locks a
/// zip with AES-256. Returns the archive made.
///
/// When `report` says to stop, or anything fails, the archive is removed. A
/// stop comes back as `ErrorKind::Interrupted`.
pub fn compress(
    items: &[PathBuf],
    dir: &Path,
    name: &str,
    kind: Kind,
    password: Option<&str>,
    report: Report,
) -> io::Result<PathBuf> {
    if password.is_some() && kind != Kind::Zip {
        return Err(invalid("Only a zip can have a password."));
    }
    let mut meter = Meter {
        progress: Progress::default(),
        report,
        stopped: false,
    };
    // Everything is listed before the archive exists, so it can never end
    // up holding itself.
    let list = walk(items, &mut meter).map_err(|err| meter.why(err))?;
    meter.progress.total = Some(measure(&list));
    let (path, file) = create(dir, name)?;
    let written = match kind {
        Kind::Zip => write_zip(file, &list, password, &mut meter),
        Kind::Tar(codec) => write_tar(file, codec, &list, &mut meter),
    };
    match written {
        Ok(()) => Ok(path),
        Err(err) => {
            let _ = fs::remove_file(&path);
            Err(meter.why(err))
        }
    }
}

/// How far the archive has got, which `report` hears and answers.
struct Meter<'a> {
    progress: Progress,
    report: Report<'a>,
    stopped: bool,
}

impl Meter<'_> {
    /// Reports, and fails once told to stop.
    fn tell(&mut self) -> io::Result<()> {
        if !self.stopped && !(self.report)(&self.progress) {
            self.stopped = true;
        }
        if self.stopped {
            // Not `Interrupted`, which `io::copy` takes as a cue to read again.
            return Err(io::Error::other("Stopped."));
        }
        Ok(())
    }

    fn start(&mut self, item: &Item) -> io::Result<()> {
        let name = item.path.file_name().unwrap_or_default();
        self.progress.file = name.to_string_lossy().into_owned();
        self.tell()
    }

    fn done(&mut self, item: &Item) {
        if !item.meta.is_dir() {
            self.progress.done.files += 1;
        }
    }

    /// `err`, or after a stop, the stop, whatever error it led to.
    fn why(&self, err: io::Error) -> io::Error {
        if self.stopped {
            io::Error::new(io::ErrorKind::Interrupted, "Stopped.")
        } else {
            err
        }
    }
}

/// Something to store: where it is, and its path in the archive.
struct Item {
    path: PathBuf,
    /// "photos/2024/a.jpg".
    name: PathBuf,
    meta: Metadata,
}

/// `items` and everything in them, each folder before what it holds, in
/// name order. Links are not followed. Sockets and pipes hold nothing to
/// keep, so they are skipped.
fn walk(items: &[PathBuf], meter: &mut Meter) -> io::Result<Vec<Item>> {
    let mut stack = Vec::new();
    for path in items.iter().rev() {
        let name = path
            .file_name()
            .ok_or_else(|| invalid("Pick files or folders to compress."))?;
        stack.push((path.clone(), PathBuf::from(name)));
    }
    let mut list = Vec::new();
    while let Some((path, name)) = stack.pop() {
        meter.tell()?;
        let meta = fs::symlink_metadata(&path).map_err(|err| about(&path, err))?;
        let kind = meta.file_type();
        if kind.is_dir() {
            let mut children = Vec::new();
            for entry in fs::read_dir(&path).map_err(|err| about(&path, err))? {
                let child = entry.map_err(|err| about(&path, err))?.file_name();
                if !junk(&child) {
                    children.push(child);
                }
            }
            children.sort();
            let children = children.into_iter().rev();
            stack.extend(children.map(|c| (path.join(&c), name.join(&c))));
        } else if !kind.is_file() && !kind.is_symlink() {
            continue;
        }
        list.push(Item { path, name, meta });
    }
    Ok(list)
}

/// Files macOS makes for itself: Finder's view settings, the AppleDouble
/// files it leaves on other disks, and a disk's own indexes. Left out of
/// folders, but compressed when picked on their own.
fn junk(name: &OsStr) -> bool {
    matches!(
        name.as_encoded_bytes(),
        b".DS_Store" | b"__MACOSX" | b".Spotlight-V100" | b".fseventsd" | b".Trashes"
    ) || name.as_encoded_bytes().starts_with(b"._")
}

/// When the item was last modified, in seconds since 1970.
#[cfg(unix)]
fn mtime(meta: &Metadata) -> i64 {
    meta.mtime()
}

#[cfg(windows)]
fn mtime(meta: &Metadata) -> i64 {
    match meta
        .modified()
        .map(|t| t.duration_since(std::time::UNIX_EPOCH))
    {
        Ok(Ok(since)) => since.as_secs() as i64,
        Ok(Err(before)) => -(before.duration().as_secs() as i64),
        Err(_) => 0,
    }
}

/// A path as a zip keeps it: with `/` between the parts, also on Windows.
fn zip_path(path: &Path) -> String {
    let text = path.to_string_lossy();
    if cfg!(windows) {
        text.replace('\\', "/")
    } else {
        text.into_owned()
    }
}

/// The bytes of the files, and the files and links, as progress counts them.
fn measure(list: &[Item]) -> Size {
    let mut size = Size::default();
    for item in list {
        if item.meta.is_file() {
            size.bytes += item.meta.len();
        }
        if !item.meta.is_dir() {
            size.files += 1;
        }
    }
    size
}

/// Creates `dir/name`, or the first free numbered name. `create_new` claims
/// the name, so nothing already there is ever opened, let alone replaced.
fn create(dir: &Path, name: &str) -> io::Result<(PathBuf, File)> {
    for n in 1.. {
        let path = dir.join(numbered(name, n));
        match File::options().write(true).create_new(true).open(&path) {
            Ok(file) => return Ok((path, file)),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => {}
            Err(err) => return Err(err),
        }
    }
    unreachable!("names ran out")
}

fn write_zip(
    file: File,
    list: &[Item],
    password: Option<&str>,
    meter: &mut Meter,
) -> io::Result<()> {
    let mut zip = ZipWriter::new(BufWriter::new(file));
    for item in list {
        meter.start(item)?;
        let meta = &item.meta;
        let mut opts = SimpleFileOptions::default()
            .unix_permissions(crate::sys::mode(meta))
            .last_modified_time(dos_time(mtime(meta)))
            .large_file(meta.len() >= u64::from(u32::MAX));
        if let Some(password) = password {
            opts = opts.with_aes_encryption(AesMode::Aes256, password);
        }
        // The zip's own date is local time to two seconds, so the exact one
        // goes along too, where Info-ZIP and lsd look for it.
        let opts = match u32::try_from(mtime(meta)) {
            Ok(secs) => opts.with_extended_timestamp(Some(secs), None, None)?,
            Err(_) => opts.into_full_options(),
        };
        let name = zip_path(&item.name);
        let kind = meta.file_type();
        if kind.is_dir() {
            zip.add_directory(name, opts)?;
        } else if kind.is_symlink() {
            let target = fs::read_link(&item.path).map_err(|err| about(&item.path, err))?;
            zip.add_symlink(name, zip_path(&target), opts)?;
        } else {
            zip.start_file(name, opts)?;
            io::copy(&mut Counted::open(item, meter)?, &mut zip)?;
        }
        meter.done(item);
    }
    zip.finish()?.into_inner().map_err(|err| err.into_error())?;
    Ok(())
}

/// The date a zip keeps for itself: local time, to two seconds, from 1980 to
/// 2107. Outside those years it says 1980.
fn dos_time(secs: i64) -> DateTime {
    let since = std::time::Duration::from_secs(secs.unsigned_abs());
    let t = if secs >= 0 {
        std::time::UNIX_EPOCH + since
    } else {
        std::time::UNIX_EPOCH - since
    };
    let Some(t) = crate::fmt::Local::at(t) else {
        return DateTime::DEFAULT;
    };
    u16::try_from(t.year)
        .ok()
        .and_then(|year| {
            DateTime::from_date_and_time(year, t.month, t.day, t.hour, t.minute, t.second).ok()
        })
        .unwrap_or(DateTime::DEFAULT)
}

fn write_tar(file: File, codec: Codec, list: &[Item], meter: &mut Meter) -> io::Result<()> {
    let out = BufWriter::new(file);
    let out = match codec {
        Codec::Plain => tar_into(out, list, meter)?,
        Codec::Gzip => {
            let gz = flate2::write::GzEncoder::new(out, flate2::Compression::default());
            tar_into(gz, list, meter)?.finish()?
        }
        Codec::Bzip2 => {
            let bz = bzip2::write::BzEncoder::new(out, bzip2::Compression::default());
            tar_into(bz, list, meter)?.finish()?
        }
        Codec::Xz => {
            let xz = lzma_rust2::XzWriter::new(out, lzma_rust2::XzOptions::with_preset(6))?;
            tar_into(xz, list, meter)?.finish()?
        }
        Codec::Zstd => {
            let zst = zstd::stream::write::Encoder::new(out, 0)?;
            tar_into(zst, list, meter)?.finish()?
        }
    };
    out.into_inner().map_err(|err| err.into_error())?;
    Ok(())
}

/// Writes the tar of `list` into `out`, and hands `out` back to be finished.
fn tar_into<W: Write>(out: W, list: &[Item], meter: &mut Meter) -> io::Result<W> {
    let mut tar = tar::Builder::new(out);
    for item in list {
        meter.start(item)?;
        let meta = &item.meta;
        let mut h = tar::Header::new_gnu();
        h.set_mode(crate::sys::mode(meta));
        #[cfg(unix)]
        {
            h.set_uid(meta.uid().into());
            h.set_gid(meta.gid().into());
        }
        h.set_mtime(u64::try_from(mtime(meta)).unwrap_or(0));
        h.set_size(0);
        let kind = meta.file_type();
        if kind.is_dir() {
            h.set_entry_type(tar::EntryType::Directory);
            tar.append_data(&mut h, &item.name, io::empty())?;
        } else if kind.is_symlink() {
            h.set_entry_type(tar::EntryType::Symlink);
            let target = fs::read_link(&item.path).map_err(|err| about(&item.path, err))?;
            tar.append_link(&mut h, &item.name, target)?;
        } else {
            h.set_entry_type(tar::EntryType::Regular);
            h.set_size(meta.len());
            tar.append_data(&mut h, &item.name, Counted::open(item, meter)?)?;
        }
        meter.done(item);
    }
    tar.into_inner()
}

/// A file's bytes, counted as they are read, and only as many as it had when
/// listed: a tar has said how long it is by then. It fails when told to stop,
/// or when the file got shorter.
struct Counted<'m, 'r> {
    file: File,
    path: &'m Path,
    left: u64,
    meter: &'m mut Meter<'r>,
}

impl<'m, 'r> Counted<'m, 'r> {
    fn open(item: &'m Item, meter: &'m mut Meter<'r>) -> io::Result<Self> {
        let file = File::open(&item.path).map_err(|err| about(&item.path, err))?;
        Ok(Counted {
            file,
            path: &item.path,
            left: item.meta.len(),
            meter,
        })
    }
}

impl Read for Counted<'_, '_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.left == 0 {
            return Ok(0);
        }
        let max = buf
            .len()
            .min(usize::try_from(self.left).unwrap_or(usize::MAX));
        let n = self
            .file
            .read(&mut buf[..max])
            .map_err(|err| about(self.path, err))?;
        if n == 0 {
            let err = io::Error::other("It changed while being compressed.");
            return Err(about(self.path, err));
        }
        self.left -= n as u64;
        self.meter.progress.done.bytes += n as u64;
        self.meter.tell()?;
        Ok(n)
    }
}

/// The error, with the name of the item it is about.
fn about(path: &Path, err: io::Error) -> io::Error {
    let name = path.file_name().unwrap_or(path.as_os_str());
    io::Error::new(err.kind(), format!("{}: {err}", name.to_string_lossy()))
}

fn invalid(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidInput, msg)
}

#[cfg(test)]
mod tests {
    use std::fs::FileTimes;
    #[cfg(unix)]
    use std::os::unix::fs::{PermissionsExt, symlink};
    use std::sync::atomic::AtomicBool;
    use std::time::{Duration, UNIX_EPOCH};

    use super::*;
    use crate::fsops::tests::TempDir;

    const MTIME: u64 = 1_600_000_000;

    /// "photos", a folder with a script, a nested file, a link and Finder's
    /// clutter, and "notes.txt" beside it.
    fn sample(tmp: &TempDir) -> Vec<PathBuf> {
        let photos = tmp.path().join("photos");
        fs::create_dir_all(photos.join("2024")).unwrap();
        fs::write(photos.join("run.sh"), "#!/bin/sh\necho hi\n").unwrap();
        fs::write(photos.join("2024/a.txt"), "hello").unwrap();
        fs::write(photos.join(".DS_Store"), "junk").unwrap();
        // Windows has no executable bit, and makes links only for an admin.
        #[cfg(unix)]
        {
            fs::set_permissions(photos.join("run.sh"), fs::Permissions::from_mode(0o755)).unwrap();
            symlink("run.sh", photos.join("link")).unwrap();
        }
        let old = UNIX_EPOCH + Duration::from_secs(MTIME);
        File::options()
            .write(true)
            .open(photos.join("run.sh"))
            .unwrap()
            .set_times(FileTimes::new().set_modified(old))
            .unwrap();
        let notes = tmp.path().join("notes.txt");
        fs::write(&notes, "notes").unwrap();
        vec![photos, notes]
    }

    fn make(items: &[PathBuf], dir: &Path, name: &str, kind: Kind) -> io::Result<PathBuf> {
        compress(items, dir, name, kind, None, &mut |_| true)
    }

    /// Unpacked with lsd's own Extract.
    fn unpack(archive: &Path) -> PathBuf {
        let mut into = archive.as_os_str().to_owned();
        into.push(".out");
        let into = PathBuf::from(into);
        fs::create_dir(&into).unwrap();
        archive::unpack(
            archive,
            &into,
            archive::UNLIMITED,
            &AtomicBool::new(false),
            &mut |_, _| {},
        )
        .unwrap();
        into
    }

    #[test]
    fn every_format_round_trips_folders_links_modes_and_times() {
        let tmp = TempDir::new();
        let items = sample(&tmp);
        let out = tmp.path().join("out");
        fs::create_dir(&out).unwrap();
        for kind in FORMATS {
            let made = make(&items, &out, &suggest(&out, &items, kind), kind).unwrap();
            let name = made.file_name().unwrap().to_string_lossy().into_owned();
            assert_eq!(archive::kind(&name), Some(kind), "{name}");
            let back = unpack(&made);
            let photos = back.join("photos");
            assert_eq!(fs::read(photos.join("2024/a.txt")).unwrap(), b"hello");
            assert_eq!(fs::read(back.join("notes.txt")).unwrap(), b"notes");
            let run = fs::metadata(photos.join("run.sh")).unwrap();
            let mtime = run.modified().unwrap();
            assert_eq!(mtime, UNIX_EPOCH + Duration::from_secs(MTIME), "{name}");
            #[cfg(unix)]
            {
                assert_eq!(run.permissions().mode() & 0o777, 0o755, "{name}");
                assert_eq!(
                    fs::read_link(photos.join("link")).unwrap(),
                    Path::new("run.sh"),
                    "{name}: a link, not a copy"
                );
            }
            assert!(!photos.join(".DS_Store").exists(), "{name}");
        }
    }

    #[test]
    fn a_password_zip_opens_only_with_the_password() {
        let tmp = TempDir::new();
        let items = sample(&tmp);
        let password = "correct horse";
        let made = compress(
            &items,
            tmp.path(),
            "locked.zip",
            Kind::Zip,
            Some(password),
            &mut |_| true,
        )
        .unwrap();
        let bytes = fs::read(&made).unwrap();
        assert!(
            !bytes
                .windows(password.len())
                .any(|w| w == password.as_bytes())
        );

        let mut zip = zip::ZipArchive::new(File::open(&made).unwrap()).unwrap();
        let mut read = |pw: &[u8]| -> zip::result::ZipResult<String> {
            let mut text = String::new();
            zip.by_name_decrypt("photos/2024/a.txt", pw)?
                .read_to_string(&mut text)?;
            Ok(text)
        };
        assert_eq!(read(password.as_bytes()).unwrap(), "hello");
        assert!(read(b"wrong").is_err());
        assert!(zip.by_name("notes.txt").is_err(), "locked without one");
        assert!(
            compress(
                &items,
                tmp.path(),
                "a.tar.gz",
                Kind::Tar(Codec::Gzip),
                Some("x"),
                &mut |_| true
            )
            .is_err(),
            "a tar can't keep a password, so it isn't made"
        );
    }

    #[test]
    fn names_are_finders_and_never_replace_anything() {
        let tmp = TempDir::new();
        let dir = tmp.path();
        let items = sample(&tmp);
        let zip = Kind::Zip;
        assert_eq!(suggest(dir, &items[..1], zip), "photos.zip");
        assert_eq!(suggest(dir, &items[1..], zip), "notes.txt.zip");
        assert_eq!(suggest(dir, &items, Kind::Tar(Codec::Xz)), "Archive.tar.xz");
        fs::write(dir.join("Archive.zip"), "mine").unwrap();
        assert_eq!(suggest(dir, &items, zip), "Archive 2.zip");

        // Made under a taken name, it takes the next free one.
        let made = make(&items, dir, "Archive.zip", zip).unwrap();
        assert_eq!(made, dir.join("Archive 2.zip"));
        assert_eq!(fs::read(dir.join("Archive.zip")).unwrap(), b"mine");

        assert_eq!(
            with_extension("photos.zip", Kind::Tar(Codec::Gzip)),
            "photos.tar.gz"
        );
        assert_eq!(with_extension("photos", zip), "photos.zip");
        assert_eq!(
            with_extension("photos.tgz", Kind::Tar(Codec::Gzip)),
            "photos.tgz"
        );
    }

    #[test]
    fn an_archive_made_inside_a_folder_it_holds_leaves_itself_out() {
        let tmp = TempDir::new();
        let items = sample(&tmp);
        let photos = &items[..1];
        let made = make(photos, &photos[0], "photos.zip", Kind::Zip).unwrap();
        let zip = zip::ZipArchive::new(File::open(&made).unwrap()).unwrap();
        let names: Vec<_> = zip.file_names().map(|n| n.unwrap().into_owned()).collect();
        assert!(
            names.contains(&"photos/2024/a.txt".to_string()),
            "{names:?}"
        );
        assert!(
            !names.iter().any(|n| n.ends_with("photos.zip")),
            "{names:?}"
        );
    }

    #[test]
    fn a_stopped_or_failed_archive_is_removed() {
        let tmp = TempDir::new();
        let items = sample(&tmp);
        let out = tmp.path().join("out");
        fs::create_dir(&out).unwrap();
        for kind in [Kind::Zip, Kind::Tar(Codec::Zstd)] {
            // Asked to stop once a file is in.
            let mut report = |p: &Progress| p.done.files < 1;
            let err = compress(&items, &out, "a.zip", kind, None, &mut report).unwrap_err();
            assert_eq!(err.kind(), io::ErrorKind::Interrupted);
            assert_eq!(fs::read_dir(&out).unwrap().count(), 0);
        }
        #[cfg(unix)]
        {
            let secret = tmp.path().join("photos/2024/a.txt");
            fs::set_permissions(&secret, fs::Permissions::from_mode(0o000)).unwrap();
            let err = make(&items, &out, "a.zip", Kind::Zip).unwrap_err();
            assert!(err.to_string().starts_with("a.txt: "), "{err}");
            assert_eq!(fs::read_dir(&out).unwrap().count(), 0);
        }
    }
}
