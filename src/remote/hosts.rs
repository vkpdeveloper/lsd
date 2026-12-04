//! The hosts in `~/.ssh/config`, for the sidebar: every name a `Host` line
//! gives that isn't a pattern, in the file's order, following `Include`s the
//! way ssh does.

use std::fs;
use std::path::{Component, Path, PathBuf};

/// ssh stops at 16 levels of Include, and so does this.
const DEPTH: usize = 16;

/// Hosts in `~/.ssh/config` and what it includes, first seen first.
pub fn hosts(home: &Path) -> Vec<String> {
    let ssh = home.join(".ssh");
    let mut out = Vec::new();
    read(&ssh.join("config"), &ssh, home, 0, &mut out);
    out
}

fn read(file: &Path, ssh: &Path, home: &Path, depth: usize, out: &mut Vec<String>) {
    let Ok(text) = fs::read_to_string(file) else {
        return;
    };
    for line in text.lines() {
        let words = words(line);
        let Some((keyword, args)) = words.split_first() else {
            continue;
        };
        if keyword.eq_ignore_ascii_case("host") {
            // `Host web web.example.com` names one machine twice: the first
            // name is enough.
            let name = args.iter().find(|a| !a.contains(['*', '?', '!']));
            if let Some(name) = name
                && !out.contains(name)
            {
                out.push(name.clone());
            }
        } else if keyword.eq_ignore_ascii_case("include") && depth < DEPTH {
            for arg in args {
                for path in glob(&expand(arg, ssh, home)) {
                    read(&path, ssh, home, depth + 1, out);
                }
            }
        }
    }
}

/// A line's keyword and arguments. ssh splits on spaces or one `=`, allows
/// double quotes around an argument, and ignores everything after `#`.
fn words(line: &str) -> Vec<String> {
    let line = line.trim();
    if line.starts_with('#') {
        return Vec::new();
    }
    let (keyword, rest) = match line.find(|c: char| c.is_whitespace() || c == '=') {
        Some(at) => (&line[..at], line[at..].trim_start()),
        None => (line, ""),
    };
    let rest = rest.strip_prefix('=').unwrap_or(rest);
    let mut words = vec![keyword.to_string()];
    let mut chars = rest.chars().peekable();
    loop {
        while chars.next_if(|c| c.is_whitespace()).is_some() {}
        let Some(&c) = chars.peek() else { break };
        if c == '#' {
            break;
        }
        let mut word = String::new();
        if c == '"' {
            chars.next();
            word.extend(chars.by_ref().take_while(|&c| c != '"'));
        } else {
            while let Some(c) = chars.next_if(|c| !c.is_whitespace()) {
                word.push(c);
            }
        }
        words.push(word);
    }
    words
}

/// An Include path: `~` is the home folder, and a relative path is inside
/// `~/.ssh`.
fn expand(arg: &str, ssh: &Path, home: &Path) -> PathBuf {
    if let Some(rest) = arg.strip_prefix("~/") {
        home.join(rest)
    } else if Path::new(arg).is_absolute() {
        PathBuf::from(arg)
    } else {
        ssh.join(arg)
    }
}

/// The files `pattern` names, sorted, where any part may hold `*` or `?`.
/// It starts from the pattern's own top, which on Windows names the drive.
fn glob(pattern: &Path) -> Vec<PathBuf> {
    let mut found = vec![PathBuf::new()];
    for component in pattern.components() {
        let part = component.as_os_str().to_string_lossy();
        if !matches!(component, Component::Normal(_)) || !part.contains(['*', '?']) {
            found.iter_mut().for_each(|p| p.push(component));
            continue;
        }
        let mut next = Vec::new();
        for dir in &found {
            let Ok(entries) = fs::read_dir(dir) else {
                continue;
            };
            for e in entries.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                // Like a shell glob, `*` doesn't match hidden files.
                if !name.starts_with('.') && matches(&part, &name) {
                    next.push(e.path());
                }
            }
        }
        next.sort();
        found = next;
    }
    found.retain(|p| p.is_file());
    found
}

/// Whether `name` matches `pattern`, where `*` is any run and `?` any one
/// character.
fn matches(pattern: &str, name: &str) -> bool {
    let (p, n): (Vec<char>, Vec<char>) = (pattern.chars().collect(), name.chars().collect());
    // Backtracking to the last `*`, the usual way.
    let (mut i, mut j, mut star, mut mark) = (0, 0, None, 0);
    while j < n.len() {
        if i < p.len() && (p[i] == '?' || p[i] == n[j]) {
            i += 1;
            j += 1;
        } else if i < p.len() && p[i] == '*' {
            star = Some(i);
            mark = j;
            i += 1;
        } else if let Some(s) = star {
            i = s + 1;
            mark += 1;
            j = mark;
        } else {
            return false;
        }
    }
    p[i..].iter().all(|&c| c == '*')
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fsops::tests::TempDir;

    #[test]
    fn hosts_skip_patterns_and_follow_includes() {
        let tmp = TempDir::new();
        let home = tmp.path();
        let ssh = home.join(".ssh");
        fs::create_dir_all(ssh.join("config.d")).unwrap();
        fs::create_dir_all(home.join(".orb")).unwrap();
        fs::write(
            ssh.join("config"),
            "# mine\n\
             Host web web.example.com\n  HostName 10.0.0.1\n\
             Host *\n  ServerAliveInterval 30\n\
             Include \"config.d/*\" ~/.orb/ssh_config\n\
             Host=db\n\
             Host *.dev !skip.dev\n\
             Match host x\n\
             host web\n\
             Host build # the CI box\n",
        )
        .unwrap();
        fs::write(ssh.join("config.d/b"), "Host second\n").unwrap();
        fs::write(ssh.join("config.d/a"), "Host first\nInclude nested\n").unwrap();
        fs::write(ssh.join("nested"), "Host deep\n").unwrap();
        fs::write(ssh.join("config.d/.hidden"), "Host hidden\n").unwrap();
        fs::write(home.join(".orb/ssh_config"), "Host orb\n").unwrap();

        assert_eq!(
            hosts(home),
            ["web", "first", "deep", "second", "orb", "db", "build"]
        );
    }

    #[test]
    fn an_include_of_itself_stops() {
        let tmp = TempDir::new();
        let ssh = tmp.path().join(".ssh");
        fs::create_dir_all(&ssh).unwrap();
        fs::write(ssh.join("config"), "Host a\nInclude config\n").unwrap();
        assert_eq!(hosts(tmp.path()), ["a"]);
    }

    #[test]
    fn wildcards_match_like_ssh() {
        assert!(matches("*", "anything"));
        assert!(matches("conf*.d", "config.d"));
        assert!(matches("a?c", "abc"));
        assert!(!matches("a?c", "ac"));
        assert!(!matches("*.conf", "x.config"));
    }
}
