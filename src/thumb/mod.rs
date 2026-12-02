//! Thumbnails, cached on disk as PNG.
//!
//! macOS asks QuickLook in process, so pictures and icons match Finder. Linux
//! decodes images itself, uses ffmpeg and pdftoppm when they are installed,
//! reuses the freedesktop thumbnail cache, takes folder icons from the icon
//! theme like Nautilus, and draws file icons.
//!
//! Which picture an entry gets (see [`content`]):
//! - Content thumbnails are cached per file, keyed by path, size, mtime, pixel
//!   size and mode: images, video, PDF, EPUB covers (read by lsd on every
//!   platform, since QuickLook only draws the Books icon), and other formats
//!   QuickLook renders
//!   (office and iWork documents, fonts, audio, ...), plus the folders whose
//!   Finder icon differs: `.app` bundles, special folders (Downloads,
//!   Applications, ...), volumes, home and custom icons.
//! - Everything else shares one icon per type: folders, each extension,
//!   extensionless files, executables. A 5000-entry node_modules costs a
//!   handful of renders, not 5000.
//! - At 64 px and below (list and tree rows) only images, video, PDF and books get
//!   content thumbnails; office documents and the like use the type icon.
//! - Preview mode shows one file at a time, so on macOS every file gets its
//!   content (text included).
//! - Web pages are drawn by a browser engine (see [`web`]), only in preview
//!   mode. One that cannot be drawn gets nothing rather than its type icon, so
//!   callers show its source instead.
//!
//! When content cannot be rendered the entry falls back to its type icon, and
//! if even that fails, to a drawn icon, so `get` only returns None when the
//! cache cannot be written.

mod icon;
#[cfg(any(not(target_os = "macos"), test))]
#[cfg_attr(target_os = "macos", allow(dead_code))]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "macos")]
pub(crate) mod objc;
pub mod web;

#[cfg(not(target_os = "macos"))]
use linux as backend;
#[cfg(target_os = "macos")]
use macos as backend;

use std::collections::HashMap;
use std::hash::Hasher;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU32, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, UNIX_EPOCH};

use crate::entry::Entry;

/// Bump when the look of generated thumbnails changes, to start a fresh cache.
const VERSION: u32 = 2;

/// Largest size that counts as a list or tree row.
const SMALL: u32 = 64;

/// Pages rendered at once in a batch; each is a browser engine of its own.
const PAGES_AT_ONCE: usize = 2;

/// A stuck tool is killed after this long.
const TIMEOUT: Duration = Duration::from_secs(5);

/// How the thumbnail is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Mode {
    /// Finder icon look: page curl on documents, frame on movies, real icons for
    /// folders and apps.
    Icon,
    /// Clean content only, for the preview pane and Quick Look.
    Preview,
}

/// A PNG in the cache directory.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Thumb {
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
}

/// Formats with a real content thumbnail.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Class {
    Image,
    Video,
    Pdf,
    /// EPUB, whose cover lsd reads itself.
    Book,
    /// HTML, drawn by a browser engine.
    Web,
    /// Anything else QuickLook draws per file: documents, fonts, audio, apps.
    Other,
}

/// A picture shared by every entry of one type.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Icon {
    Folder,
    /// A folder the file manager draws with its own icon theme name, like
    /// `folder-download` for the XDG download folder. Linux only.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    Place(&'static str),
    /// A folder that macOS shows as a file, like `.xcodeproj` or `.bundle`.
    Package(String),
    Ext(String),
    /// No extension.
    Plain,
    /// No extension and executable.
    Exec,
}

/// QuickLook picks its own generator and icon, so on macOS only books are
/// told apart; the Linux backend reads every payload.
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub(crate) enum What {
    Content(Class),
    Icon(Icon),
}

/// One picture for a backend to render into `out`.
pub(crate) struct Job {
    /// Absolute path of the file to render.
    pub src: PathBuf,
    pub out: PathBuf,
    pub px: u32,
    /// Only QuickLook draws icon decorations (page curl, movie frame).
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub mode: Mode,
    pub what: What,
}

/// Cheap to clone and safe to share across threads.
#[derive(Clone)]
pub struct Thumbnailer(Arc<Inner>);

struct Inner {
    dir: PathBuf,
    cwd: PathBuf,
    /// Sizes of cache files already seen, so repeated `cached` calls skip the
    /// disk.
    known: Mutex<HashMap<PathBuf, (u32, u32)>>,
}

impl Default for Thumbnailer {
    fn default() -> Thumbnailer {
        Thumbnailer::new()
    }
}

impl Thumbnailer {
    pub fn new() -> Thumbnailer {
        let dir = cache_dir().join("thumbs");
        let _ = std::fs::create_dir_all(&dir);
        Thumbnailer(Arc::new(Inner {
            dir,
            cwd: std::env::current_dir().unwrap_or_default(),
            known: Mutex::default(),
        }))
    }

    /// Returns a cached thumbnail without generating anything. Fast enough to call
    /// on every frame.
    pub fn cached(&self, entry: &Entry, px: u32, mode: Mode) -> Option<Thumb> {
        self.lookup(&self.plan(entry, px, mode, false).out)
    }

    /// Returns the thumbnail, generating it if needed. May block for a while
    /// (hundreds of ms for a large video), so call it off the UI thread.
    /// `px` is the longest side wanted, in pixels.
    pub fn get(&self, entry: &Entry, px: u32, mode: Mode) -> Option<Thumb> {
        let mut thumb = None;
        self.run(std::slice::from_ref(entry), px, mode, &mut |_, t| thumb = t);
        thumb
    }

    /// Generates thumbnails for many entries in parallel. Results arrive as they
    /// finish, tagged with the entry's index; every index is sent exactly once.
    pub fn batch(
        &self,
        entries: &[Entry],
        px: u32,
        mode: Mode,
    ) -> Receiver<(usize, Option<Thumb>)> {
        let (tx, rx) = mpsc::channel();
        let (this, entries) = (self.clone(), entries.to_vec());
        std::thread::spawn(move || {
            this.run(&entries, px, mode, &mut |i, t| {
                let _ = tx.send((i, t));
            });
        });
        rx
    }

    fn run(
        &self,
        entries: &[Entry],
        px: u32,
        mode: Mode,
        emit: &mut dyn FnMut(usize, Option<Thumb>),
    ) {
        let all: Vec<usize> = (0..entries.len()).collect();
        let (content, mut icons): (Vec<_>, Vec<_>) = self
            .round(entries, &all, px, mode, false, emit)
            .into_iter()
            .partition(|&(_, content)| content);
        // Content that could not be rendered gets its type icon instead,
        // except pages, which are better shown as their source.
        let (pages, content): (Vec<usize>, Vec<usize>) = content
            .into_iter()
            .map(|(i, _)| i)
            .partition(|&i| class_of(&ext_of(&entries[i])) == Some(Class::Web));
        for i in pages {
            emit(i, None);
        }
        icons.extend(self.round(entries, &content, px, mode, true, emit));
        for (i, _) in icons {
            emit(i, self.drawn(&entries[i], px));
        }
    }

    /// Emits what is cached right away and renders the rest, once per output
    /// file. Returns the indices that failed, each with whether it wanted
    /// content (rather than a type icon).
    fn round(
        &self,
        entries: &[Entry],
        indices: &[usize],
        px: u32,
        mode: Mode,
        icon_only: bool,
        emit: &mut dyn FnMut(usize, Option<Thumb>),
    ) -> Vec<(usize, bool)> {
        let mut jobs: Vec<Job> = Vec::new();
        let mut waiting: Vec<Vec<usize>> = Vec::new();
        let mut by_out: HashMap<PathBuf, usize> = HashMap::new();
        for &i in indices {
            let job = self.plan(&entries[i], px, mode, icon_only);
            if let Some(t) = self.lookup(&job.out) {
                emit(i, Some(t));
            } else if let Some(&j) = by_out.get(&job.out) {
                waiting[j].push(i);
            } else {
                by_out.insert(job.out.clone(), jobs.len());
                jobs.push(job);
                waiting.push(vec![i]);
            }
        }
        let mut failed = Vec::new();
        if jobs.is_empty() {
            return failed;
        }
        // Pages go last and render on their own threads, next to the backend.
        let mut both: Vec<(Job, Vec<usize>)> = jobs.into_iter().zip(waiting).collect();
        both.sort_by_key(|(job, _)| matches!(job.what, What::Content(Class::Web)));
        let split = both.partition_point(|(job, _)| !matches!(job.what, What::Content(Class::Web)));
        let (jobs, waiting): (Vec<Job>, Vec<Vec<usize>>) = both.into_iter().unzip();
        let mut finish = |j: usize, dims: Option<(u32, u32)>| {
            let job = &jobs[j];
            let Some((width, height)) = dims else {
                let content = matches!(job.what, What::Content(_));
                failed.extend(waiting[j].iter().map(|&i| (i, content)));
                return;
            };
            self.remember(&job.out, (width, height));
            for &i in &waiting[j] {
                let path = job.out.clone();
                emit(
                    i,
                    Some(Thumb {
                        path,
                        width,
                        height,
                    }),
                );
            }
        };
        let (others, pages) = jobs.split_at(split);
        let next = AtomicUsize::new(0);
        std::thread::scope(|s| {
            let (tx, rx) = mpsc::channel();
            for _ in 0..pages.len().min(PAGES_AT_ONCE) {
                let (tx, next) = (tx.clone(), &next);
                s.spawn(move || {
                    loop {
                        let k = next.fetch_add(1, Ordering::Relaxed);
                        let Some(job) = pages.get(k) else { break };
                        let dims = web::render(&job.src, &job.out, job.px);
                        if tx.send((split + k, dims)).is_err() {
                            break;
                        }
                    }
                });
            }
            drop(tx);
            if !others.is_empty() {
                backend::generate(others, &mut |j, dims| finish(j, dims));
            }
            for (j, dims) in rx {
                finish(j, dims);
            }
        });
        failed
    }

    /// Decides what to show for `entry` and where it is cached.
    fn plan(&self, entry: &Entry, px: u32, mode: Mode, icon_only: bool) -> Job {
        // Normalizes `./x` so `lsd`, `lsd .` and `lsd /abs` share cache entries.
        let src: PathBuf = self.0.cwd.join(&entry.path).components().collect();
        let ext = ext_of(entry);
        // Nothing on a server is here to render, so it gets its type's icon.
        // Asked for by path, macOS draws a blank file for what isn't there,
        // which made a server's Documents or Downloads look like a file.
        // Its pictures come here as their local copies.
        let class = if icon_only || crate::remote::is_remote(&src) {
            None
        } else {
            content(entry, &src, &ext, px, mode)
        };
        if let Some(class) = class {
            let key = content_key(&src, entry, px, mode);
            return Job {
                out: self.0.dir.join(format!("{key:016x}.png")),
                src,
                px,
                mode,
                what: What::Content(class),
            };
        }
        #[cfg_attr(target_os = "macos", allow(unused_mut))]
        let mut icon = Icon::of(entry, &ext);
        #[cfg(not(target_os = "macos"))]
        if icon == Icon::Folder
            && let Some(name) = linux::place(&src)
        {
            icon = Icon::Place(name);
        }
        // The generic folder comes from a folder lsd owns, so a custom icon on
        // whichever user folder is rendered first cannot leak into all folders.
        let src = if icon == Icon::Folder {
            self.0.dir.clone()
        } else {
            src
        };
        Job {
            out: self.icon_path(&icon, px, false),
            src,
            px,
            mode: Mode::Icon,
            what: What::Icon(icon),
        }
    }

    /// Type icons come from the platform; `drawn` ones are lsd's own.
    fn icon_path(&self, icon: &Icon, px: u32, drawn: bool) -> PathBuf {
        let kind = if drawn {
            "draw".into()
        } else {
            backend::icon_kind(icon)
        };
        let name = match icon {
            Icon::Folder => "folder".into(),
            Icon::Place(name) => (*name).into(),
            Icon::Package(ext) => format!("pkg-{ext}"),
            Icon::Ext(ext) => format!("ext-{ext}"),
            Icon::Plain => "file".into(),
            Icon::Exec => "exec".into(),
        };
        self.0.dir.join(format!("{kind}{VERSION}-{name}-{px}.png"))
    }

    /// Last resort: a drawn icon, which needs nothing but a writable cache.
    fn drawn(&self, entry: &Entry, px: u32) -> Option<Thumb> {
        let icon = Icon::of(entry, &ext_of(entry));
        let out = self.icon_path(&icon, px, true);
        if let Some(t) = self.lookup(&out) {
            return Some(t);
        }
        let (width, height) = save_png(&out, px, px, &icon::draw(&icon, px))?;
        self.remember(&out, (width, height));
        Some(Thumb {
            path: out,
            width,
            height,
        })
    }

    fn lookup(&self, out: &Path) -> Option<Thumb> {
        let known = self.0.known.lock().ok()?.get(out).copied();
        let (width, height) = match known {
            Some(dims) => dims,
            None => {
                let dims = png_size(out)?;
                self.remember(out, dims);
                dims
            }
        };
        Some(Thumb {
            path: out.to_path_buf(),
            width,
            height,
        })
    }

    fn remember(&self, out: &Path, dims: (u32, u32)) {
        if let Ok(mut known) = self.0.known.lock() {
            known.insert(out.to_path_buf(), dims);
        }
    }
}

/// Folders whose Finder icon differs from the generic one. Matched by name
/// only: a plain folder that happens to share a name costs one extra render.
const SPECIAL_FOLDERS: &[&str] = &[
    "Applications",
    "Desktop",
    "Developer",
    "Documents",
    "Downloads",
    "Library",
    "Movies",
    "Music",
    "Pictures",
    "Public",
    "Sites",
    "System",
    "Users",
    "Utilities",
];

/// Folder extensions macOS shows as a single item with its own icon.
const PACKAGES: &[&str] = &[
    "appex",
    "bundle",
    "dsym",
    "framework",
    "kext",
    "mdimporter",
    "photoslibrary",
    "playground",
    "plugin",
    "prefpane",
    "qlgenerator",
    "saver",
    "scptd",
    "sparsebundle",
    "systemextension",
    "xcarchive",
    "xcodeproj",
    "xcworkspace",
    "xpc",
];

/// The rule from the module docs: Some when `entry` gets its own thumbnail.
fn content(entry: &Entry, src: &Path, ext: &str, px: u32, mode: Mode) -> Option<Class> {
    // A picture of an environment file would show the values its preview hides.
    if !entry.is_dir && crate::doc::env::is_env(&entry.name) {
        return None;
    }
    let class = class_of(ext);
    if entry.is_dir {
        if cfg!(target_os = "macos") && own_icon(src, &entry.name, ext) {
            return Some(Class::Other);
        }
        // Document packages such as `.pages` or `.rtfd` follow the file rules.
        if class != Some(Class::Other) {
            return None;
        }
    }
    let class = match class {
        Some(class) => class,
        None if mode == Mode::Preview && cfg!(target_os = "macos") => Class::Other,
        None => return None,
    };
    if !backend::renders(class, ext) {
        return None;
    }
    match (mode, class) {
        (Mode::Preview, _) | (_, Class::Image | Class::Video | Class::Pdf | Class::Book) => {
            Some(class)
        }
        // A browser engine per file is too slow for a folder of icons.
        (Mode::Icon, Class::Web) => None,
        (Mode::Icon, Class::Other) => (px > SMALL).then_some(class),
    }
}

/// Folders Finder draws with an icon of their own rather than the generic
/// folder: apps, the special folders, volumes, the home folder, and folders
/// with a custom icon (stored in an `Icon\r` file inside). Costs one stat, so
/// plain folders keep sharing one icon.
fn own_icon(src: &Path, name: &str, ext: &str) -> bool {
    ext == "app"
        || SPECIAL_FOLDERS.contains(&name)
        || src.parent().is_none_or(|p| p == Path::new("/Volumes"))
        || crate::places::home_dir().is_some_and(|home| src == home)
        || src.join("Icon\r").exists()
}

pub(crate) fn class_of(ext: &str) -> Option<Class> {
    Some(match ext {
        "png" | "jpg" | "jpeg" | "jpe" | "jfif" | "gif" | "webp" | "bmp" | "tif" | "tiff"
        | "heic" | "heif" | "avif" | "jxl" | "ico" | "icns" | "tga" | "psd" | "svg" | "exr"
        | "hdr" | "dng" | "cr2" | "cr3" | "nef" | "arw" | "raf" | "orf" | "rw2" => Class::Image,
        "mp4" | "m4v" | "mov" | "qt" | "mkv" | "webm" | "avi" | "wmv" | "flv" | "mpg" | "mpeg"
        | "m2ts" | "3gp" | "ogv" => Class::Video,
        "pdf" => Class::Pdf,
        "epub" => Class::Book,
        "html" | "htm" => Class::Web,
        "doc" | "docx" | "xls" | "xlsx" | "ppt" | "pptx" | "odt" | "ods" | "odp" | "rtf"
        | "rtfd" | "pages" | "numbers" | "key" | "ai" | "eps" | "ps" | "sketch" | "ttf" | "otf"
        | "ttc" | "woff" | "woff2" | "mp3" | "m4a" | "aac" | "flac" | "aiff" | "aif" | "usdz"
        | "usd" | "reality" | "obj" | "stl" | "glb" | "gltf" | "dae" | "scn" => Class::Other,
        _ => return None,
    })
}

impl Icon {
    fn of(entry: &Entry, ext: &str) -> Icon {
        // Odd extensions (spaces, version numbers, unicode) are not worth an icon each.
        let simple = !ext.is_empty()
            && ext.len() <= 16
            && ext.bytes().any(|b| b.is_ascii_alphabetic())
            && ext
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"+-_".contains(&b));
        if entry.is_dir {
            if cfg!(target_os = "macos") && simple && PACKAGES.contains(&ext) {
                return Icon::Package(ext.into());
            }
            return Icon::Folder;
        }
        if simple {
            Icon::Ext(ext.into())
        } else if ext.is_empty() && entry.mode & 0o111 != 0 {
            Icon::Exec
        } else {
            Icon::Plain
        }
    }
}

/// Lowercased extension of the name, for folders too (unlike `Entry::ext`).
fn ext_of(entry: &Entry) -> String {
    Path::new(&entry.name)
        .extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
        .unwrap_or_default()
}

/// Stable across runs and Rust versions, unlike `DefaultHasher`.
fn content_key(src: &Path, entry: &Entry, px: u32, mode: Mode) -> u64 {
    let mut h = Fnv::default();
    h.write_u32(VERSION);
    h.write(src.as_os_str().as_encoded_bytes());
    h.write_u8(0);
    h.write_u64(entry.size);
    let mtime = entry
        .modified
        .and_then(|m| m.duration_since(UNIX_EPOCH).ok())
        .unwrap_or_default();
    h.write_u64(mtime.as_secs());
    h.write_u32(mtime.subsec_nanos());
    h.write_u32(px);
    h.write_u8(mode as u8);
    h.finish()
}

/// FNV-1a, 64 bit.
struct Fnv(u64);

impl Default for Fnv {
    fn default() -> Fnv {
        Fnv(0xcbf2_9ce4_8422_2325)
    }
}

impl Hasher for Fnv {
    fn write(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.0 = (self.0 ^ b as u64).wrapping_mul(0x0100_0000_01b3);
        }
    }

    fn finish(&self) -> u64 {
        self.0
    }
}

/// True for a web page this machine can render, so its preview is the page
/// rather than its source.
pub fn page(entry: &Entry) -> bool {
    !entry.is_dir && class_of(&ext_of(entry)) == Some(Class::Web) && web::available()
}

/// Runs a tool quietly, killing it if it takes longer than [`TIMEOUT`].
pub(crate) fn run(cmd: &mut Command) -> bool {
    let Ok(mut child) = cmd
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
    else {
        return false;
    };
    let deadline = Instant::now() + TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => return status.success(),
            Ok(None) if Instant::now() < deadline => std::thread::sleep(Duration::from_millis(5)),
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                return false;
            }
        }
    }
}

/// A book's cover, scaled to fit `job.px`.
pub(crate) fn book_thumb(job: &Job) -> Option<(u32, u32)> {
    let cover = crate::epub::cover(&job.src)?;
    save_scaled(image::load_from_memory(&cover).ok()?, job.px, &job.out)
}

/// Saves `img` no larger than `px` on either side. Never scales up: the
/// terminal does that itself.
pub(crate) fn save_scaled(mut img: image::DynamicImage, px: u32, out: &Path) -> Option<(u32, u32)> {
    if img.width() > px || img.height() > px {
        img = img.thumbnail(px, px);
    }
    let rgba = img.into_rgba8();
    save_png(out, rgba.width(), rgba.height(), &rgba)
}

/// Writes straight RGBA as a fast-compressed PNG, without an alpha channel
/// when nothing is transparent (a seventh smaller and quicker to decode).
/// Atomic: a reader never sees a partial file.
pub(crate) fn save_png(out: &Path, width: u32, height: u32, rgba: &[u8]) -> Option<(u32, u32)> {
    use image::ImageEncoder;
    use image::codecs::png::{CompressionType, FilterType, PngEncoder};
    let opaque = rgba.as_chunks::<4>().0.iter().all(|px| px[3] == 255);
    let rgb: Vec<u8>;
    let (data, color) = if opaque {
        rgb = rgba
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|px| [px[0], px[1], px[2]])
            .collect();
        (&rgb[..], image::ExtendedColorType::Rgb8)
    } else {
        (rgba, image::ExtendedColorType::Rgba8)
    };
    let mut png = Vec::new();
    PngEncoder::new_with_quality(&mut png, CompressionType::Fast, FilterType::Adaptive)
        .write_image(data, width, height, color)
        .ok()?;
    write_atomic(out, &png)?;
    Some((width, height))
}

pub(crate) fn write_atomic(out: &Path, data: &[u8]) -> Option<()> {
    let tmp = tmp_path(out, "tmp");
    if std::fs::write(&tmp, data)
        .and_then(|_| std::fs::rename(&tmp, out))
        .is_err()
    {
        let _ = std::fs::remove_file(&tmp);
        return None;
    }
    Some(())
}

/// A sibling of `out` that no other writer, in this process or another, uses.
pub(crate) fn tmp_path(out: &Path, ext: &str) -> PathBuf {
    static NEXT: AtomicU32 = AtomicU32::new(0);
    let n = NEXT.fetch_add(1, Ordering::Relaxed);
    out.with_extension(format!("{}-{n}.{ext}", std::process::id()))
}

/// Rounds a wanted pixel size up to a few fixed buckets so the cache holds at
/// most a handful of sizes per file. Steps above 512 are small because every
/// extra pixel is decoded by the terminal and, over SSH, sent across.
pub fn bucket(px: u32) -> u32 {
    [64, 128, 256, 512, 768, 1024, 1280, 1536, 2048]
        .into_iter()
        .find(|&b| b >= px)
        .unwrap_or(2048)
}

/// Width and height from a PNG's IHDR chunk, reading only the first 24 bytes.
pub fn png_size(path: &Path) -> Option<(u32, u32)> {
    use std::io::Read;
    let mut head = [0u8; 24];
    std::fs::File::open(path).ok()?.read_exact(&mut head).ok()?;
    if &head[..8] != b"\x89PNG\r\n\x1a\n" {
        return None;
    }
    let w = u32::from_be_bytes(head[16..20].try_into().ok()?);
    let h = u32::from_be_bytes(head[20..24].try_into().ok()?);
    Some((w, h))
}

/// `~/Library/Caches/lsd` on macOS, `$XDG_CACHE_HOME/lsd` or `~/.cache/lsd`
/// elsewhere, and `%LOCALAPPDATA%\lsd\cache` on Windows, where lsd's state
/// is in `%LOCALAPPDATA%\lsd`, so the cache can go without it.
pub fn cache_dir() -> PathBuf {
    if cfg!(windows) {
        let base = crate::sys::base_dir(crate::sys::Base::Cache);
        return base
            .unwrap_or_else(std::env::temp_dir)
            .join("lsd")
            .join("cache");
    }
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir);
    if cfg!(target_os = "macos") {
        return home.join("Library/Caches/lsd");
    }
    std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .unwrap_or_else(|| home.join(".cache"))
        .join("lsd")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{Duration, SystemTime};

    fn entry(name: &str, is_dir: bool) -> Entry {
        Entry {
            name: name.into(),
            path: PathBuf::from("/data").join(name),
            is_dir,
            is_symlink: false,
            size: 1000,
            modified: Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000)),
            created: None,
            mode: 0o644,
            hidden_attr: false,
        }
    }

    fn thumbs() -> Thumbnailer {
        Thumbnailer(Arc::new(Inner {
            dir: PathBuf::from("/cache"),
            cwd: PathBuf::from("/data"),
            known: Mutex::default(),
        }))
    }

    fn wants_content(t: &Thumbnailer, name: &str, is_dir: bool, px: u32, mode: Mode) -> bool {
        matches!(
            t.plan(&entry(name, is_dir), px, mode, false).what,
            What::Content(_)
        )
    }

    #[test]
    fn plain_folders_and_code_share_one_icon_per_type() {
        let t = thumbs();
        let a = t.plan(&entry("node_modules", true), 128, Mode::Icon, false);
        let b = t.plan(&entry("src", true), 128, Mode::Icon, false);
        assert_eq!(a.out, b.out);
        // Dotted folder names are not packages, so they share it too.
        let c = t.plan(&entry("com.apple.Safari", true), 128, Mode::Icon, false);
        assert_eq!(a.out, c.out);
        let js = t.plan(&entry("index.js", false), 256, Mode::Icon, false);
        let js2 = t.plan(&entry("util.JS", false), 256, Mode::Icon, false);
        assert_eq!(js.out, js2.out);
        assert_ne!(js.out, a.out);
    }

    #[test]
    fn content_rule_depends_on_size_and_mode() {
        let t = thumbs();
        for name in ["photo.PNG", "book.epub"] {
            assert!(wants_content(&t, name, false, 64, Mode::Icon), "{name}");
        }
        assert!(!wants_content(&t, "report.docx", false, 64, Mode::Icon));
        assert!(!wants_content(&t, "main.ts", false, 512, Mode::Icon));
        assert!(!wants_content(&t, "notes", false, 512, Mode::Icon));
        if cfg!(target_os = "macos") {
            // On Linux these depend on installed tools, and HEIC isn't decoded.
            for name in ["photo.HEIC", "clip.mov", "paper.pdf"] {
                assert!(wants_content(&t, name, false, 64, Mode::Icon), "{name}");
            }
            assert!(wants_content(&t, "report.docx", false, 128, Mode::Icon));
            assert!(wants_content(&t, "Safari.app", true, 64, Mode::Icon));
            assert!(wants_content(&t, "Downloads", true, 64, Mode::Icon));
            assert!(wants_content(&t, "main.ts", false, 512, Mode::Preview));
        }
        assert!(!wants_content(&t, "src", true, 512, Mode::Preview));
    }

    #[test]
    fn content_key_tracks_the_file_and_the_request() {
        let t = thumbs();
        let base = entry("a.png", false);
        let key = |e: &Entry, px, mode| t.plan(e, px, mode, false).out;
        let k = key(&base, 128, Mode::Icon);

        // Relative and absolute spellings of one file share an entry.
        let mut rel = base.clone();
        rel.path = PathBuf::from("./a.png");
        assert_eq!(key(&rel, 128, Mode::Icon), k);

        let mut touched = base.clone();
        touched.modified = Some(SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_001));
        let mut grown = base.clone();
        grown.size += 1;
        for other in [
            key(&touched, 128, Mode::Icon),
            key(&grown, 128, Mode::Icon),
            key(&base, 256, Mode::Icon),
            key(&base, 128, Mode::Preview),
        ] {
            assert_ne!(other, k);
        }
        // Stable across runs and toolchains: this name is on disk in users'
        // caches. Windows joins the path with a backslash, so its differs.
        let name = if cfg!(windows) {
            "f1346df8650a685d.png"
        } else {
            "f6205b4c3dcfdcc3.png"
        };
        assert_eq!(k.file_name().unwrap(), name);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn folders_with_their_own_finder_icon_render_per_path() {
        let dir = std::env::temp_dir().join(format!("lsd-own-icon-{}", std::process::id()));
        let (custom, plain) = (dir.join("custom"), dir.join("plain"));
        std::fs::create_dir_all(&custom).unwrap();
        std::fs::create_dir_all(&plain).unwrap();
        std::fs::write(custom.join("Icon\r"), b"").unwrap();
        let wants = |path: &Path| {
            let mut e = entry("x", true);
            e.name = path.file_name().unwrap().to_string_lossy().into();
            e.path = path.to_path_buf();
            matches!(
                thumbs().plan(&e, 128, Mode::Icon, false).what,
                What::Content(_)
            )
        };
        let custom_wanted = wants(&custom);
        let plain_wanted = wants(&plain);
        std::fs::remove_dir_all(&dir).unwrap();
        assert!(custom_wanted);
        assert!(!plain_wanted);
        assert!(wants(Path::new("/Volumes/Backup")));
    }

    #[test]
    fn items_on_a_server_get_their_type_icon() {
        let on_server = |name: &str, is_dir| {
            let mut e = entry(name, is_dir);
            e.path = PathBuf::from("/ssh:web/home/me").join(name);
            thumbs().plan(&e, 256, Mode::Preview, false).what
        };
        assert!(matches!(
            on_server("Documents", true),
            What::Icon(Icon::Folder)
        ));
        assert!(matches!(
            on_server("Safari.app", true),
            What::Icon(Icon::Folder)
        ));
        assert!(
            matches!(on_server("report.docx", false), What::Icon(Icon::Ext(ref e)) if e == "docx")
        );
    }

    #[test]
    fn falls_back_to_type_icon_when_forced() {
        let t = thumbs();
        let job = t.plan(&entry("clip.mov", false), 128, Mode::Icon, true);
        assert!(matches!(job.what, What::Icon(Icon::Ext(ref e)) if e == "mov"));
    }
}
