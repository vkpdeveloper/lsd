//! Anonymous usage counts, and feedback from `:fix`, sent to PostHog.
//!
//! Every event holds lsd's version, the system (macOS, Linux or Windows),
//! its version and the processor, and nothing else about the computer: no
//! names, paths, files, hosts or settings. Feedback adds what was typed and
//! the terminal's name. Each event asks PostHog for no person profile and no
//! location from the IP address, and the project is set to discard the
//! address.
//!
//! The browser counts at most once a day, under a random id kept in the
//! state folder, so PostHog can count users without knowing who they are.
//! It counts nothing the first time, which says it will, nor with
//! `usage-stats = false` or `DO_NOT_TRACK` set. Feedback goes under an id
//! of its own, so it can't be tied to the counts.
//!
//! Only release builds send: the key comes from the build, so `cargo run`
//! and the tests never do.

#[cfg(unix)]
use std::io::Read;
use std::io::{self, Write};
use std::process::{Command, Stdio};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::{Map, Value, json};

use crate::state;

const KEY: Option<&str> = if cfg!(test) {
    None
} else {
    option_env!("LSD_POSTHOG_KEY")
};
const HOST: Option<&str> = option_env!("LSD_POSTHOG_HOST");

/// The project key, when this build has one.
fn key() -> Option<&'static str> {
    KEY.filter(|key| !key.is_empty())
}

/// Whether this build can send anything at all.
pub fn available() -> bool {
    key().is_some()
}

/// The browser opened: counts today, the first time today. True the first
/// time lsd ever opens, when nothing goes and the browser should say what
/// will. That waits until `can_say`, so it is never missed.
pub fn opened(on: bool, can_say: bool) -> bool {
    if !available() || !on || do_not_track() {
        return false;
    }
    let Some(file) = state::dir().map(|dir| dir.join("usage")) else {
        return false;
    };
    let Ok(_lock) = state::lock(&file) else {
        return false;
    };
    let today = today();
    let text = state::read(&file).unwrap_or_default();
    match Record::parse(&String::from_utf8_lossy(&text)) {
        None if can_say => {
            let first = Record {
                id: new_id(),
                day: None,
            };
            state::write(&file, first.to_string().as_bytes()).is_ok()
        }
        None => false,
        Some(record) if record.day == Some(today) => false,
        Some(record) => {
            let sent = Record {
                day: Some(today),
                ..record
            };
            if state::write(&file, sent.to_string().as_bytes()).is_ok() {
                std::thread::spawn(move || send(&event("active", &sent.id, Map::new())));
            }
            false
        }
    }
}

/// Sends `text` from `:fix`. Waits for the answer, so not on the UI thread.
pub fn feedback(text: &str) -> io::Result<()> {
    send(&feedback_event(text))
}

fn feedback_event(text: &str) -> Value {
    let mut extra = Map::new();
    extra.insert("message".into(), text.into());
    let terminal = std::env::var("TERM_PROGRAM").or_else(|_| std::env::var("TERM"));
    let windows_terminal = std::env::var_os("WT_SESSION").map(|_| "Windows Terminal".to_string());
    extra.insert("terminal".into(), terminal.ok().or(windows_terminal).into());
    event("feedback", &new_id(), extra)
}

fn do_not_track() -> bool {
    std::env::var_os("DO_NOT_TRACK").is_some_and(|v| !v.is_empty() && v != "0")
}

/// What the state folder's `usage` file holds: the id, then the day the
/// browser last counted, if it has.
#[derive(Debug, PartialEq)]
struct Record {
    id: String,
    day: Option<u64>,
}

impl Record {
    fn parse(text: &str) -> Option<Record> {
        let mut lines = text.lines();
        let id = lines.next()?.trim();
        let valid = id.len() == 32 && id.bytes().all(|b| b.is_ascii_hexdigit());
        valid.then(|| Record {
            id: id.to_string(),
            day: lines.next().and_then(|day| day.trim().parse().ok()),
        })
    }
}

impl std::fmt::Display for Record {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        writeln!(f, "{}", self.id)?;
        if let Some(day) = self.day {
            writeln!(f, "{day}")?;
        }
        Ok(())
    }
}

/// Days since 1970, in UTC.
fn today() -> u64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH);
    now.map_or(0, |d| d.as_secs() / 86_400)
}

/// 128 random bits, in hex. It says nothing about the computer.
fn new_id() -> String {
    let mut bytes = [0u8; 16];
    #[cfg(unix)]
    if let Ok(mut random) = std::fs::File::open("/dev/urandom") {
        let _ = random.read_exact(&mut bytes);
    }
    #[cfg(windows)]
    crate::win::random(&mut bytes);
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The event as PostHog takes it. Everything sent is here.
fn event(name: &str, id: &str, extra: Map<String, Value>) -> Value {
    let mut properties = Map::new();
    properties.insert("$process_person_profile".into(), false.into());
    properties.insert("$geoip_disable".into(), true.into());
    properties.insert("$os".into(), os().into());
    properties.insert("$os_version".into(), os_version().into());
    properties.insert("version".into(), env!("CARGO_PKG_VERSION").into());
    properties.insert("arch".into(), std::env::consts::ARCH.into());
    properties.extend(extra);
    json!({
        "api_key": key().unwrap_or_default(),
        "event": name,
        "distinct_id": id,
        "properties": properties,
    })
}

fn os() -> &'static str {
    match std::env::consts::OS {
        "macos" => "macOS",
        "linux" => "Linux",
        "windows" => "Windows",
        other => other,
    }
}

/// Like "10.0.26100".
#[cfg(windows)]
fn os_version() -> Option<String> {
    crate::win::os_version()
}

/// Like "26.1" on macOS, or "Ubuntu 24.04.1 LTS" on Linux.
#[cfg(unix)]
fn os_version() -> Option<String> {
    if cfg!(target_os = "macos") {
        let out = Command::new("sw_vers")
            .arg("-productVersion")
            .output()
            .ok()?;
        let version = String::from_utf8_lossy(&out.stdout).trim().to_string();
        (out.status.success() && !version.is_empty()).then_some(version)
    } else {
        let text = std::fs::read_to_string("/etc/os-release").ok()?;
        pretty_name(&text)
    }
}

/// os-release's `PRETTY_NAME`, without its quotes.
#[cfg(unix)]
fn pretty_name(os_release: &str) -> Option<String> {
    let line = os_release
        .lines()
        .find_map(|line| line.strip_prefix("PRETTY_NAME="))?;
    let name = line.trim().trim_matches(['"', '\'']);
    (!name.is_empty()).then(|| name.to_string())
}

fn url() -> String {
    let host = HOST.filter(|host| !host.is_empty());
    let host = host.unwrap_or("https://us.i.posthog.com");
    format!("{}/i/v0/e/", host.trim_end_matches('/'))
}

/// Posts `event` with curl, the body on its stdin so no other program sees
/// it in the process list.
fn send(event: &Value) -> io::Result<()> {
    if !available() {
        return Err(io::Error::other("this build can’t send"));
    }
    let spawned = Command::new("curl")
        .args(["-fsS", "--connect-timeout", "10", "--max-time", "20"])
        .args(["-H", "Content-Type: application/json"])
        .args(["--data-binary", "@-", &url()])
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    let mut curl = match spawned {
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            return Err(io::Error::other("it needs curl"));
        }
        other => other?,
    };
    if let Some(mut stdin) = curl.stdin.take() {
        stdin.write_all(event.to_string().as_bytes())?;
    }
    // curl says 22 when the server answered with an error.
    match curl.wait()?.code() {
        Some(0) => Ok(()),
        Some(22) => Err(io::Error::other("the server turned it down")),
        _ => Err(io::Error::other("no connection")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn events_hold_only_what_the_readme_lists() {
        let sent = feedback_event("previews are blank");
        let mut fields: Vec<&str> = sent
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        fields.sort_unstable();
        assert_eq!(fields, ["api_key", "distinct_id", "event", "properties"]);
        let mut props: Vec<&str> = sent["properties"]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        props.sort_unstable();
        assert_eq!(
            props,
            [
                "$geoip_disable",
                "$os",
                "$os_version",
                "$process_person_profile",
                "arch",
                "message",
                "terminal",
                "version",
            ]
        );
        assert_eq!(sent["properties"]["$geoip_disable"], true);
        assert_eq!(sent["properties"]["$process_person_profile"], false);
    }

    #[test]
    fn ids_are_random() {
        let (a, b) = (new_id(), new_id());
        assert_ne!(a, b);
        assert!(Record::parse(&a).is_some());
    }

    #[test]
    fn the_record_reads_back_and_rejects_anything_else() {
        let id = "0123456789abcdef0123456789abcdef".to_string();
        for day in [None, Some(20_500)] {
            let record = Record {
                id: id.clone(),
                day,
            };
            assert_eq!(Record::parse(&record.to_string()), Some(record));
        }
        assert_eq!(Record::parse(""), None);
        assert_eq!(Record::parse("not an id\n20500\n"), None);
    }

    #[cfg(unix)]
    #[test]
    fn the_linux_version_is_its_pretty_name() {
        let text = "NAME=\"Ubuntu\"\nVERSION_ID=\"24.04\"\nPRETTY_NAME=\"Ubuntu 24.04.1 LTS\"\n";
        assert_eq!(pretty_name(text).as_deref(), Some("Ubuntu 24.04.1 LTS"));
        assert_eq!(
            pretty_name("PRETTY_NAME=Arch Linux"),
            Some("Arch Linux".into())
        );
        assert_eq!(pretty_name("NAME=x\nPRETTY_NAME=\"\""), None);
    }

    #[test]
    fn tests_never_send() {
        assert!(!available());
        assert!(!opened(true, true));
        assert!(send(&event("active", &new_id(), Map::new())).is_err());
    }
}
