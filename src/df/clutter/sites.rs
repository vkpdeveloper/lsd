//! What websites saved in the browser, like YouTube's offline videos: one
//! item per browser with a line per site, so one site's data can go while
//! the rest stays. Read from the profile folders, which the scan skips.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering::Relaxed};

use rayon::prelude::*;
use rusqlite::{Connection, OpenFlags};

use super::apps::children;
use super::{Found, How, OpenApp, Pick, Step, category_of, dir_size};
use crate::df::Category;

/// Sites that saved less aren't worth a line.
const MIN_LINE: u64 = 1_000_000;

const DETAIL: &str =
    "What sites saved, like offline videos and app data. Clearing a site can sign you out of it.";

/// A browser built on Chromium: its item, and where it keeps its profiles
/// on each system, relative to home. Empty where it has none.
pub(super) struct Chromium {
    pub item: &'static str,
    mac: &'static str,
    linux: &'static str,
    pub windows: &'static str,
}

const fn chromium(
    item: &'static str,
    mac: &'static str,
    linux: &'static str,
    windows: &'static str,
) -> Chromium {
    Chromium {
        item,
        mac,
        linux,
        windows,
    }
}

pub(super) const CHROMIUMS: &[Chromium] = &[
    chromium(
        "Chrome site data",
        "Library/Application Support/Google/Chrome",
        ".config/google-chrome",
        "AppData/Local/Google/Chrome/User Data",
    ),
    chromium(
        "Chrome Beta site data",
        "Library/Application Support/Google/Chrome Beta",
        ".config/google-chrome-beta",
        "AppData/Local/Google/Chrome Beta/User Data",
    ),
    chromium(
        "Chrome Canary site data",
        "Library/Application Support/Google/Chrome Canary",
        ".config/google-chrome-canary",
        "AppData/Local/Google/Chrome SxS/User Data",
    ),
    chromium(
        "Chromium site data",
        "Library/Application Support/Chromium",
        ".config/chromium",
        "AppData/Local/Chromium/User Data",
    ),
    chromium(
        "Brave site data",
        "Library/Application Support/BraveSoftware/Brave-Browser",
        ".config/BraveSoftware/Brave-Browser",
        "AppData/Local/BraveSoftware/Brave-Browser/User Data",
    ),
    chromium(
        "Edge site data",
        "Library/Application Support/Microsoft Edge",
        ".config/microsoft-edge",
        "AppData/Local/Microsoft/Edge/User Data",
    ),
    chromium(
        "Arc site data",
        "Library/Application Support/Arc/User Data",
        "",
        "",
    ),
    chromium(
        "Vivaldi site data",
        "Library/Application Support/Vivaldi",
        ".config/vivaldi",
        "AppData/Local/Vivaldi/User Data",
    ),
];

impl Chromium {
    /// Where its profiles are on this system, if it has any here.
    pub fn dir(&self, home: &Path) -> Option<PathBuf> {
        let dir = if cfg!(target_os = "macos") {
            self.mac
        } else if cfg!(windows) {
            self.windows
        } else {
            self.linux
        };
        (!dir.is_empty()).then(|| crate::df::join(home, dir))
    }
}

const FIREFOX: &str = "Firefox site data";

/// Site data is only cleared with its browser closed: an open browser keeps
/// its databases open and would rewrite what was deleted.
pub(super) const OPEN_APPS: &[OpenApp] = &[
    OpenApp {
        name: "Chrome",
        items: &["Chrome site data"],
        processes: &[
            "Google Chrome.app/",
            "/opt/google/chrome/",
            "\\Google\\Chrome\\Application\\",
        ],
    },
    OpenApp {
        name: "Chrome Beta",
        items: &["Chrome Beta site data"],
        processes: &[
            "Google Chrome Beta.app/",
            "/opt/google/chrome-beta/",
            "\\Google\\Chrome Beta\\Application\\",
        ],
    },
    OpenApp {
        name: "Chrome Canary",
        items: &["Chrome Canary site data"],
        processes: &[
            "Google Chrome Canary.app/",
            "/opt/google/chrome-canary/",
            "\\Google\\Chrome SxS\\Application\\",
        ],
    },
    OpenApp {
        name: "Chromium",
        items: &["Chromium site data"],
        processes: &["Chromium.app/", "/chromium", "\\Chromium\\Application\\"],
    },
    OpenApp {
        name: "Brave",
        items: &["Brave site data"],
        processes: &["Brave Browser.app/", "/brave", "\\brave.exe"],
    },
    OpenApp {
        name: "Edge",
        items: &["Edge site data"],
        processes: &[
            "Microsoft Edge.app/",
            "/opt/microsoft/msedge/",
            "\\msedge.exe",
        ],
    },
    OpenApp {
        name: "Arc",
        items: &["Arc site data"],
        processes: &["Arc.app/"],
    },
    OpenApp {
        name: "Vivaldi",
        items: &["Vivaldi site data"],
        processes: &["Vivaldi.app/", "/opt/vivaldi/", "\\vivaldi.exe"],
    },
    OpenApp {
        name: "Firefox",
        items: &[FIREFOX],
        // The other editions share Firefox's profiles folder.
        processes: &[
            "Firefox.app/",
            "Firefox Developer Edition.app/",
            "Firefox Nightly.app/",
            "/firefox",
            "\\firefox.exe",
        ],
    },
];

pub(super) fn find(home: &Path, roots: &[(PathBuf, Category)]) -> Vec<Found> {
    let mut found = Vec::new();
    for browser in CHROMIUMS {
        let Some(dir) = browser.dir(home) else {
            continue;
        };
        found.push(item(
            browser.item,
            &chromium_profiles(&dir),
            category_of(roots, &dir),
        ));
    }
    let firefox: Vec<PathBuf> = if cfg!(target_os = "macos") {
        vec![home.join("Library/Application Support/Firefox/Profiles")]
    } else if cfg!(windows) {
        vec![crate::df::join(
            home,
            "AppData/Roaming/Mozilla/Firefox/Profiles",
        )]
    } else {
        vec![
            home.join(".mozilla/firefox"),
            home.join(".config/mozilla/firefox"),
        ]
    };
    let profiles: Vec<Profile> = firefox.iter().flat_map(|d| firefox_profiles(d)).collect();
    found.push(item(FIREFOX, &profiles, category_of(roots, &firefox[0])));
    found
}

/// A browser profile and the folders sites keep data in.
struct Profile {
    /// As the browser shows it, like "Work".
    name: String,
    /// Tells apart profiles that share a name.
    folder: String,
    stores: Vec<Store>,
}

/// A folder one site keeps data in.
struct Store {
    site: String,
    kinds: Vec<Kind>,
    path: PathBuf,
}

/// All of one site's folders in one profile.
#[derive(Default)]
struct Line {
    paths: Vec<PathBuf>,
    kinds: BTreeSet<Kind>,
    bytes: u64,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Kind {
    Databases,
    Cache,
    Files,
    Other,
}

/// One line per site and profile, merging all the folders it keeps data in.
fn item(name: &str, profiles: &[Profile], category: Category) -> Found {
    let stores: Vec<(usize, &Store)> = profiles
        .iter()
        .enumerate()
        .flat_map(|(i, p)| p.stores.iter().map(move |s| (i, s)))
        .collect();
    // A profile can have a thousand of these, so they're sized together.
    let sizes: Vec<u64> = stores.par_iter().map(|(_, s)| dir_size(&s.path)).collect();

    // By profile and site.
    let mut lines: BTreeMap<(usize, &str), Line> = BTreeMap::new();
    for ((profile, store), bytes) in stores.into_iter().zip(sizes) {
        let line = lines.entry((profile, &store.site)).or_default();
        line.paths.push(store.path.clone());
        line.kinds.extend(&store.kinds);
        line.bytes += bytes;
    }
    lines.retain(|_, line| line.bytes >= MIN_LINE);

    let used: BTreeSet<usize> = lines.keys().map(|(profile, _)| *profile).collect();
    let labels = labels(profiles, &used);
    let mut steps: Vec<Step> = lines
        .into_iter()
        .map(|((profile, site), line)| Step {
            what: match &labels[profile] {
                Some(label) => format!("{site} ({label})"),
                None => site.to_string(),
            },
            how: how(&line.kinds),
            paths: line.paths,
            bytes: line.bytes,
            run: Vec::new(),
        })
        .collect();
    steps.sort_by_key(|s| std::cmp::Reverse(s.bytes));
    Found {
        name: name.into(),
        detail: DETAIL.into(),
        category,
        pick: Pick::Off,
        bytes: steps.iter().map(|s| s.bytes).sum(),
        how: How::Each(steps),
    }
}

/// What each profile is called on its lines: nothing when only one profile
/// has any, else its name, with its folder when another shares the name.
fn labels(profiles: &[Profile], used: &BTreeSet<usize>) -> Vec<Option<String>> {
    if used.len() < 2 {
        return vec![None; profiles.len()];
    }
    profiles
        .iter()
        .enumerate()
        .map(|(i, p)| {
            let shared = used.iter().any(|&j| j != i && profiles[j].name == p.name);
            Some(if shared {
                format!("{}, {}", p.name, p.folder)
            } else {
                p.name.clone()
            })
        })
        .collect()
}

/// What a line deletes, for the confirmation.
fn how(kinds: &BTreeSet<Kind>) -> String {
    let words: Vec<&str> = kinds
        .iter()
        .map(|kind| match kind {
            Kind::Databases => "databases",
            Kind::Cache => "offline cache",
            Kind::Files => "files",
            Kind::Other => "other data",
        })
        .collect();
    match words.split_last() {
        None => "Deleted".into(),
        Some((last, [])) => format!("Deleted: {last}"),
        Some((last, rest)) => format!("Deleted: {} and {last}", rest.join(", ")),
    }
}

/// Default and Profile 1, 2... with what each site keeps in them.
fn chromium_profiles(dir: &Path) -> Vec<Profile> {
    let names = profile_names(&dir.join("Local State"));
    children(dir)
        .into_iter()
        .filter_map(|profile| {
            let folder = profile.file_name()?.to_str()?.to_string();
            if folder != "Default" && !folder.starts_with("Profile ") {
                return None;
            }
            let stores = [
                indexed_db(&profile),
                cache_storage(&profile),
                file_system(&profile),
                buckets(&profile),
            ]
            .into_iter()
            .flatten()
            .collect();
            Some(Profile {
                name: names.get(&folder).unwrap_or(&folder).clone(),
                folder,
                stores,
            })
        })
        .collect()
}

/// Profile names by folder, from the browser's Local State.
fn profile_names(local_state: &Path) -> HashMap<String, String> {
    let Some(state) = fs::read(local_state)
        .ok()
        .and_then(|text| serde_json::from_slice::<serde_json::Value>(&text).ok())
    else {
        return HashMap::new();
    };
    let Some(cache) = state["profile"]["info_cache"].as_object() else {
        return HashMap::new();
    };
    cache
        .iter()
        .filter_map(|(folder, info)| Some((folder.clone(), info["name"].as_str()?.to_string())))
        .collect()
}

/// IndexedDB/https_www.youtube.com_0.indexeddb.leveldb and its .blob twin,
/// named after the origin.
fn indexed_db(profile: &Path) -> Vec<Store> {
    children(&profile.join("IndexedDB"))
        .into_iter()
        .filter_map(|path| {
            let name = path.file_name()?.to_str()?;
            let origin = name
                .strip_suffix(".indexeddb.leveldb")
                .or_else(|| name.strip_suffix(".indexeddb.blob"))?;
            let site = chromium_site(origin)?;
            Some(Store {
                site,
                kinds: vec![Kind::Databases],
                path,
            })
        })
        .collect()
}

/// Service Worker/CacheStorage/<hash>, whose index.txt names the origin.
fn cache_storage(profile: &Path) -> Vec<Store> {
    children(&profile.join("Service Worker/CacheStorage"))
        .into_iter()
        .filter_map(|path| {
            let index = fs::read(path.join("index.txt")).ok()?;
            let site = origin_site(&cache_origin(&index)?)?;
            Some(Store {
                site,
                kinds: vec![Kind::Cache],
                path,
            })
        })
        .collect()
}

/// File System/<number>, mapped to origins by the LevelDB in File
/// System/Origins. A folder can go on its own: the browser makes it again,
/// empty, for an origin it still has a number for.
fn file_system(profile: &Path) -> Vec<Store> {
    let dir = profile.join("File System");
    leveldb_logs(&dir.join("Origins"))
        .into_iter()
        .filter_map(|(key, folder)| {
            let origin = std::str::from_utf8(key.strip_prefix(b"ORIGIN:")?).ok()?;
            let site = chromium_site(origin)?;
            // Only a plain number, so no value can point elsewhere.
            let folder = std::str::from_utf8(&folder).ok()?;
            if folder.is_empty() || !folder.bytes().all(|b| b.is_ascii_digit()) {
                return None;
            }
            let path = dir.join(folder);
            fs::symlink_metadata(&path)
                .is_ok_and(|m| m.is_dir())
                .then(|| Store {
                    site,
                    kinds: vec![Kind::Files],
                    path,
                })
        })
        .collect()
}

/// WebStorage/<bucket id>: where newer Chromium keeps what a site saves
/// while embedded in another, or in a storage bucket it asked for. The
/// QuotaManager database names each bucket's origin. A bucket's folder can
/// go on its own: many buckets have no folder until the site writes to one,
/// so the browser takes a missing folder for an empty bucket.
fn buckets(profile: &Path) -> Vec<Store> {
    let dir = profile.join("WebStorage");
    let keys = bucket_keys(&dir.join("QuotaManager"));
    if keys.is_empty() {
        return Vec::new();
    }
    children(&dir)
        .into_iter()
        .filter_map(|path| {
            let key = keys.get(path.file_name()?.to_str()?)?;
            let site = origin_site(key)?;
            let kinds = kinds_inside(
                &path,
                &[
                    ("IndexedDB", Kind::Databases),
                    ("CacheStorage", Kind::Cache),
                    ("FileSystem", Kind::Files),
                ],
            );
            Some(Store { site, kinds, path })
        })
        .collect()
}

/// Each bucket's storage key, like "https://www.youtube.com/^0https://google.com",
/// by its folder name. Read from a copy, so the browser's file is never opened.
fn bucket_keys(db: &Path) -> HashMap<String, String> {
    if !db.is_file() {
        return HashMap::new();
    }
    let Some(scratch) = Scratch::new() else {
        return HashMap::new();
    };
    read_bucket_keys(db, &scratch.0).unwrap_or_default()
}

fn read_bucket_keys(db: &Path, scratch: &Path) -> Option<HashMap<String, String>> {
    let copy = scratch.join("QuotaManager");
    fs::copy(db, &copy).ok()?;
    // With the journal alongside, SQLite rolls back a write the browser was
    // in the middle of, or refuses the copy, instead of reading it half done.
    let journal = db.with_file_name("QuotaManager-journal");
    if journal.is_file() {
        fs::copy(&journal, scratch.join("QuotaManager-journal")).ok()?;
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    let db = Connection::open_with_flags(&copy, flags).ok()?;
    let mut query = db.prepare("SELECT id, storage_key FROM buckets").ok()?;
    let rows = query
        .query_map([], |row| {
            Ok((row.get::<_, i64>(0)?.to_string(), row.get::<_, String>(1)?))
        })
        .ok()?;
    rows.collect::<Result<_, _>>().ok()
}

/// A folder of our own in the temp folder, removed when dropped.
struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Option<Scratch> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "lsd-sites-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Relaxed)
        ));
        // Fails if anything is already there, so nothing planted is used.
        // Private, since the copy lists the sites you visit.
        #[cfg_attr(windows, allow(unused_mut))]
        let mut builder = fs::DirBuilder::new();
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(&dir).ok()?;
        Some(Scratch(dir))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

/// Profiles holding storage/default, where Firefox keeps a folder for each
/// origin, like https+++www.youtube.com. The whole folder goes: with Firefox
/// closed, it takes a missing folder for a site that saved nothing.
fn firefox_profiles(dir: &Path) -> Vec<Profile> {
    children(dir)
        .into_iter()
        .filter_map(|profile| {
            let folder = profile.file_name()?.to_str()?.to_string();
            // Named like abcd1234.default-release, after the profile.
            let name = folder
                .split_once('.')
                .map_or(&*folder, |(_, n)| n)
                .to_string();
            let stores: Vec<Store> = children(&profile.join("storage/default"))
                .into_iter()
                .filter_map(|path| {
                    let site = firefox_site(path.file_name()?.to_str()?)?;
                    let kinds = kinds_inside(
                        &path,
                        &[
                            ("idb", Kind::Databases),
                            ("cache", Kind::Cache),
                            ("fs", Kind::Files),
                        ],
                    );
                    Some(Store { site, kinds, path })
                })
                .collect();
            (!stores.is_empty()).then_some(Profile {
                name,
                folder,
                stores,
            })
        })
        .collect()
}

/// What a folder holding several kinds of data holds, by its subfolders.
fn kinds_inside(dir: &Path, names: &[(&str, Kind)]) -> Vec<Kind> {
    let kinds: Vec<Kind> = children(dir)
        .iter()
        .map(|child| {
            names
                .iter()
                .find(|(name, _)| child.file_name().is_some_and(|n| n == *name))
                .map_or(Kind::Other, |(_, kind)| *kind)
        })
        .collect();
    if kinds.is_empty() {
        vec![Kind::Other]
    } else {
        kinds
    }
}

/// A site as a line shows it: the host without www, and the port when it
/// isn't the usual one, so each local server is its own line. Only web
/// pages: extensions' data is part of the extension.
fn site(scheme: &str, host: &str, port: &str) -> Option<String> {
    if !matches!(scheme, "http" | "https") || host.is_empty() {
        return None;
    }
    let host = host.strip_prefix("www.").unwrap_or(host);
    Some(match port {
        "" | "0" | "80" | "443" => host.to_string(),
        port => format!("{host}:{port}"),
    })
}

/// The site in Chromium's name for an origin: scheme, host and port, with
/// 0 for the usual port, like https_www.youtube.com_0.
fn chromium_site(origin: &str) -> Option<String> {
    let (scheme, rest) = origin.split_once('_')?;
    let (host, port) = rest.rsplit_once('_')?;
    site(scheme, host, port)
}

/// The site of an origin or storage key, like "https://www.youtube.com/".
/// A storage key adds the site it was embedded in after a ^; the data
/// belongs to the part before.
fn origin_site(key: &str) -> Option<String> {
    let origin = key.split('^').next()?;
    let (scheme, rest) = origin.split_once("://")?;
    let authority = rest.trim_end_matches('/');
    let (host, port) = split_port(authority, ':');
    site(scheme, host, port)
}

/// The site in Firefox's name for an origin folder, like
/// https+++www.youtube.com or http+++localhost+3000. A ^ adds a container
/// or the site it was embedded in, which share the site's line.
fn firefox_site(name: &str) -> Option<String> {
    let origin = name.split('^').next()?;
    let (scheme, rest) = origin.split_once("+++")?;
    let (host, port) = split_port(rest, '+');
    site(scheme, host, port)
}

fn split_port(authority: &str, separator: char) -> (&str, &str) {
    match authority.rsplit_once(separator) {
        Some((host, port)) if !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) => {
            (host, port)
        }
        _ => (authority, ""),
    }
}

/// The origin a CacheStorage index.txt belongs to. The index is a protobuf
/// whose field 2 is the origin and field 3 the storage key.
fn cache_origin(index: &[u8]) -> Option<String> {
    let mut rest = index;
    let mut origin = None;
    while !rest.is_empty() {
        let (key, tail) = varint(rest)?;
        rest = match key & 7 {
            0 => varint(tail)?.1,
            1 => tail.get(8..)?,
            5 => tail.get(4..)?,
            2 => {
                let (value, tail) = bytes(tail)?;
                if matches!(key >> 3, 2 | 3) {
                    origin = Some(value);
                }
                tail
            }
            _ => return None,
        };
    }
    String::from_utf8(origin?.to_vec()).ok()
}

/// What a LevelDB holds, read from its logs alone, since its tables would
/// need a LevelDB reader. The logs are newer than any table, so what they
/// say is current; keys only a table holds are missing. File System/Origins
/// is small and usually all in its log, and a folder number never moves to
/// another origin, so a missing key only leaves that folder out.
fn leveldb_logs(dir: &Path) -> HashMap<Vec<u8>, Vec<u8>> {
    let mut logs: Vec<(u64, PathBuf)> = fs::read_dir(dir)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            let number = path
                .file_name()?
                .to_str()?
                .strip_suffix(".log")?
                .parse()
                .ok()?;
            Some((number, path))
        })
        .collect();
    logs.sort();
    let mut map = HashMap::new();
    for (_, log) in logs {
        let Ok(data) = fs::read(&log) else {
            continue;
        };
        for batch in log_batches(&data) {
            apply_batch(&batch, &mut map);
        }
    }
    map
}

/// The write batches in a LevelDB log: 32 KiB blocks of records, each with
/// a checksum, a length and whether it holds a whole batch or a piece of
/// one. Stops at the first record that doesn't check out, like one still
/// being written.
fn log_batches(data: &[u8]) -> Vec<Vec<u8>> {
    const BLOCK: usize = 32 * 1024;
    const HEADER: usize = 7;
    let mut batches = Vec::new();
    let mut pieces: Option<Vec<u8>> = None;
    let mut at = 0;
    while at < data.len() {
        let left = BLOCK - at % BLOCK;
        let Some(header) = data.get(at..at + HEADER).filter(|_| left >= HEADER) else {
            // The end of a block too short for a header is padding.
            at += left;
            continue;
        };
        let len = usize::from(u16::from_le_bytes([header[4], header[5]]));
        let kind = header[6];
        if kind == 0 && len == 0 {
            // Space set aside but not written yet.
            at += left;
            continue;
        }
        // The checksum covers the kind and the data after the header.
        let Some(record) = data.get(at + HEADER - 1..at + HEADER + len) else {
            break;
        };
        let masked = u32::from_le_bytes([header[0], header[1], header[2], header[3]]);
        if HEADER + len > left || unmask(masked) != crc32c(record) {
            break;
        }
        let body = &record[1..];
        at += HEADER + len;
        match kind {
            1 => batches.push(body.to_vec()),
            2 => pieces = Some(body.to_vec()),
            3 => {
                if let Some(p) = &mut pieces {
                    p.extend_from_slice(body);
                }
            }
            4 => {
                if let Some(mut p) = pieces.take() {
                    p.extend_from_slice(body);
                    batches.push(p);
                }
            }
            _ => break,
        }
    }
    batches
}

/// Applies a write batch: a sequence number, a count, then each put or
/// delete with its key, and a put's value.
fn apply_batch(batch: &[u8], map: &mut HashMap<Vec<u8>, Vec<u8>>) -> Option<()> {
    let count = u32::from_le_bytes(batch.get(8..12)?.try_into().ok()?);
    let mut rest = batch.get(12..)?;
    for _ in 0..count {
        let (&op, tail) = rest.split_first()?;
        let (key, tail) = bytes(tail)?;
        rest = tail;
        match op {
            0 => {
                map.remove(key);
            }
            1 => {
                let (value, tail) = bytes(rest)?;
                rest = tail;
                map.insert(key.to_vec(), value.to_vec());
            }
            _ => return None,
        }
    }
    Some(())
}

/// A varint as protobuf and LevelDB write it, and what follows.
fn varint(data: &[u8]) -> Option<(u64, &[u8])> {
    let mut value = 0;
    for (i, &byte) in data.iter().enumerate().take(10) {
        value |= u64::from(byte & 0x7f) << (7 * i);
        if byte < 0x80 {
            return Some((value, &data[i + 1..]));
        }
    }
    None
}

/// Bytes prefixed with their length as a varint, and what follows.
fn bytes(data: &[u8]) -> Option<(&[u8], &[u8])> {
    let (len, rest) = varint(data)?;
    rest.split_at_checked(usize::try_from(len).ok()?)
}

/// CRC-32C, the checksum LevelDB uses.
fn crc32c(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0x82F6_3B78 & (crc & 1).wrapping_neg());
        }
    }
    !crc
}

/// LevelDB stores checksums rotated and offset, so a checksum of data that
/// itself holds checksums doesn't come out trivially.
fn unmask(masked: u32) -> u32 {
    masked.wrapping_sub(0xa282_ead8).rotate_left(15)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("bd-sites-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A folder holding one file of `bytes`, made of ones so it isn't sparse.
    fn data(dir: &Path, bytes: usize) {
        fs::create_dir_all(dir).unwrap();
        fs::write(dir.join("data"), vec![1u8; bytes]).unwrap();
    }

    const BIG: usize = 1_200_000;

    /// A put with its value, or a delete.
    type Op<'a> = (&'a [u8], Option<&'a [u8]>);

    /// A LevelDB log holding one batch per record, as Chromium writes it.
    fn log(batches: &[&[Op]]) -> Vec<u8> {
        let mut out = Vec::new();
        for (seq, ops) in batches.iter().enumerate() {
            let mut batch = (seq as u64).to_le_bytes().to_vec();
            batch.extend((ops.len() as u32).to_le_bytes());
            for (key, value) in *ops {
                batch.push(u8::from(value.is_some()));
                batch.push(key.len() as u8);
                batch.extend(*key);
                if let Some(value) = value {
                    batch.push(value.len() as u8);
                    batch.extend(*value);
                }
            }
            let mut record = vec![1u8];
            record.extend(&batch);
            let crc = crc32c(&record).rotate_right(15).wrapping_add(0xa282_ead8);
            out.extend(crc.to_le_bytes());
            out.extend((batch.len() as u16).to_le_bytes());
            out.extend(record);
        }
        out
    }

    /// A CacheStorage index.txt: a cache entry, then the origin and key.
    fn cache_index(origin: &str) -> Vec<u8> {
        let mut out = vec![0x0a, 3, 0x0a, 1, b'v'];
        for field in [0x12, 0x1a] {
            out.push(field);
            out.push(origin.len() as u8);
            out.extend(origin.as_bytes());
        }
        out.extend([0x20, 0xeb, 0x17]);
        out
    }

    /// QuotaManager with Chromium's schema and these buckets.
    fn quota_manager(path: &Path, buckets: &[(i64, &str)]) {
        let db = Connection::open(path).unwrap();
        db.execute_batch(
            "CREATE TABLE buckets(id INTEGER PRIMARY KEY AUTOINCREMENT, storage_key TEXT NOT NULL, \
             host TEXT NOT NULL, name TEXT NOT NULL, use_count INTEGER NOT NULL, \
             last_accessed INTEGER NOT NULL, last_modified INTEGER NOT NULL, \
             expiration INTEGER NOT NULL, quota INTEGER NOT NULL, persistent INTEGER NOT NULL, \
             durability INTEGER NOT NULL) STRICT;",
        )
        .unwrap();
        for (id, key) in buckets {
            db.execute(
                "INSERT INTO buckets VALUES (?1, ?2, '', '_default', 0, 0, 0, 0, 0, 0, 0)",
                rusqlite::params![id, key],
            )
            .unwrap();
        }
    }

    fn lines(found: &Found) -> Vec<(&str, Vec<&Path>)> {
        let How::Each(steps) = &found.how else {
            panic!("not one line per site");
        };
        let mut lines: Vec<_> = steps
            .iter()
            .map(|s| {
                let mut paths: Vec<&Path> = s.paths.iter().map(PathBuf::as_path).collect();
                paths.sort();
                (s.what.as_str(), paths)
            })
            .collect();
        lines.sort();
        lines
    }

    #[test]
    fn chromium_data_is_grouped_by_site() {
        let root = temp("chrome");
        let profile = root.join("Default");

        let idb = profile.join("IndexedDB");
        data(&idb.join("https_www.youtube.com_0.indexeddb.leveldb"), BIG);
        data(&idb.join("https_www.youtube.com_0.indexeddb.blob"), 1000);
        data(
            &idb.join("https_music.youtube.com_0.indexeddb.leveldb"),
            BIG,
        );
        data(&idb.join("http_localhost_3000.indexeddb.leveldb"), BIG);
        data(&idb.join("chrome-extension_abc_0.indexeddb.leveldb"), BIG);
        data(&idb.join("https_tiny.com_0.indexeddb.leveldb"), 1000);

        let caches = profile.join("Service Worker/CacheStorage");
        data(&caches.join("aaa"), 1000);
        fs::write(
            caches.join("aaa/index.txt"),
            cache_index("https://www.youtube.com/"),
        )
        .unwrap();
        data(&caches.join("bbb"), BIG);

        let files = profile.join("File System");
        data(&files.join("016/t/00"), BIG);
        data(&files.join("001"), BIG);
        fs::create_dir_all(files.join("Origins")).unwrap();
        let origins = log(&[
            &[
                (b"ORIGIN:https_x.com_0", Some(b"016")),
                (b"LAST_PATH", Some(b"016")),
            ],
            &[(b"ORIGIN:https_gone.com_0", Some(b"001"))],
            &[(b"ORIGIN:https_gone.com_0", None)],
            // A folder name can't lead out of File System.
            &[(b"ORIGIN:https_evil.com_0", Some(b"../IndexedDB"))],
        ]);
        let mut torn = origins.clone();
        // A record cut short by a write in progress is ignored.
        torn.extend(&origins[..20]);
        fs::write(files.join("Origins/000003.log"), torn).unwrap();

        let web = profile.join("WebStorage");
        data(&web.join("3/CacheStorage"), 1000);
        data(&web.join("7/IndexedDB"), BIG);
        data(&web.join("9/IndexedDB"), BIG);
        quota_manager(
            &web.join("QuotaManager"),
            &[
                (3, "https://www.youtube.com/^0https://google.com"),
                (7, "chrome-extension://abc/"),
            ],
        );
        let before = fs::read(web.join("QuotaManager")).unwrap();

        let found = item(
            "Chrome site data",
            &chromium_profiles(&root),
            Category::System,
        );
        let youtube = [
            idb.join("https_www.youtube.com_0.indexeddb.blob"),
            idb.join("https_www.youtube.com_0.indexeddb.leveldb"),
            caches.join("aaa"),
            web.join("3"),
        ];
        let music = idb.join("https_music.youtube.com_0.indexeddb.leveldb");
        let local = idb.join("http_localhost_3000.indexeddb.leveldb");
        let x = files.join("016");
        assert_eq!(
            lines(&found),
            [
                ("localhost:3000", vec![local.as_path()]),
                ("music.youtube.com", vec![music.as_path()]),
                ("x.com", vec![x.as_path()]),
                (
                    "youtube.com",
                    youtube.iter().map(PathBuf::as_path).collect()
                ),
            ]
        );
        assert_eq!(found.pick, Pick::Off);
        let How::Each(steps) = &found.how else {
            unreachable!()
        };
        let youtube = steps.iter().find(|s| s.what == "youtube.com").unwrap();
        assert_eq!(youtube.how, "Deleted: databases and offline cache");
        assert_eq!(fs::read(web.join("QuotaManager")).unwrap(), before);
        assert!(!web.join("QuotaManager-journal").exists());
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn lines_name_the_profile_when_there_are_several() {
        let root = temp("profiles");
        for folder in ["Default", "Profile 1", "Profile 2"] {
            data(
                &root
                    .join(folder)
                    .join("IndexedDB/https_www.youtube.com_0.indexeddb.leveldb"),
                BIG,
            );
        }
        fs::write(
            root.join("Local State"),
            r#"{"profile":{"info_cache":{
                "Default":{"name":"Personal"},
                "Profile 1":{"name":"Work"},
                "Profile 2":{"name":"Work"}}}}"#,
        )
        .unwrap();
        let found = item(
            "Chrome site data",
            &chromium_profiles(&root),
            Category::System,
        );
        let names: Vec<&str> = lines(&found).into_iter().map(|(what, _)| what).collect();
        assert_eq!(
            names,
            [
                "youtube.com (Personal)",
                "youtube.com (Work, Profile 1)",
                "youtube.com (Work, Profile 2)",
            ]
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn firefox_data_is_grouped_by_site() {
        let root = temp("firefox");
        let storage = root.join("abcd1234.default-release/storage/default");
        data(&storage.join("https+++www.youtube.com/idb"), BIG);
        data(
            &storage.join("https+++www.youtube.com^userContextId=1/cache"),
            1000,
        );
        data(&storage.join("http+++localhost+3000/ls"), BIG);
        data(
            &storage.join("moz-extension+++0d1e^userContextId=4294967295/idb"),
            BIG,
        );
        data(&storage.join("file++++Users+me+page.html/idb"), BIG);
        data(&root.join("Crash Reports/pending"), BIG);

        let found = item(FIREFOX, &firefox_profiles(&root), Category::System);
        let youtube = [
            storage.join("https+++www.youtube.com"),
            storage.join("https+++www.youtube.com^userContextId=1"),
        ];
        let local = storage.join("http+++localhost+3000");
        assert_eq!(
            lines(&found),
            [
                ("localhost:3000", vec![local.as_path()]),
                (
                    "youtube.com",
                    youtube.iter().map(PathBuf::as_path).collect()
                ),
            ]
        );
        fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn reads_origins_and_checksums() {
        assert_eq!(crc32c(b"123456789"), 0xE306_9283);
        assert_eq!(
            chromium_site("https_www.youtube.com_0").as_deref(),
            Some("youtube.com")
        );
        assert_eq!(
            chromium_site("http_192.168.1.6_3000").as_deref(),
            Some("192.168.1.6:3000")
        );
        assert_eq!(chromium_site("chrome-extension_abc_0"), None);
        assert_eq!(
            origin_site("https://www.youtube.com/^0https://lablab.ai").as_deref(),
            Some("youtube.com")
        );
        assert_eq!(
            origin_site("http://[::1]:8080/").as_deref(),
            Some("[::1]:8080")
        );
        assert_eq!(origin_site("devtools://devtools/"), None);
        assert_eq!(
            firefox_site("https+++www.youtube.com^partitionKey=%28https%2Cgoogle.com%29")
                .as_deref(),
            Some("youtube.com")
        );
    }

    #[test]
    fn every_browser_waits_until_it_is_closed() {
        for browser in CHROMIUMS {
            assert!(
                super::super::open_app(browser.item).is_some(),
                "{}",
                browser.item
            );
        }
        assert!(super::super::open_app(FIREFOX).is_some());
    }
}
