//! `lsd --init <shell>`: a shell function named `lsd` that runs the real lsd
//! and then moves the shell to the folder you browsed to. lsd writes that
//! folder only when you quit the browser with `q`, so printing (`lsd -l`)
//! and quitting with `Q` leave the shell where it was.

use clap::ValueEnum;

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
pub enum Shell {
    Zsh,
    Bash,
    Fish,
}

/// `function lsd` rather than `lsd()`, so an alias named lsd can't break it.
/// `pwd -P` too, since lsd writes the real path and $PWD may go through a
/// symlink: no point moving from /tmp/x to /private/tmp/x.
const POSIX: &str = r#"function lsd {
  local lsd_file lsd_status lsd_dir
  lsd_file=$(mktemp "${TMPDIR:-/tmp}/lsd-cwd.XXXXXX") || return
  command lsd --cwd-file "$lsd_file" "$@"
  lsd_status=$?
  lsd_dir=$(cat -- "$lsd_file" 2>/dev/null)
  rm -f -- "$lsd_file"
  if [ -n "$lsd_dir" ] && [ "$lsd_dir" != "$PWD" ] && [ "$lsd_dir" != "$(pwd -P)" ]; then
    builtin cd -- "$lsd_dir"
  fi
  return $lsd_status
}
"#;

const FISH: &str = r#"function lsd
    set -l lsd_file (mktemp "$TMPDIR/lsd-cwd.XXXXXX" 2>/dev/null; or mktemp /tmp/lsd-cwd.XXXXXX); or return
    command lsd --cwd-file $lsd_file $argv
    set -l lsd_status $status
    set -l lsd_dir (cat -- $lsd_file 2>/dev/null | string collect)
    rm -f -- $lsd_file
    if test -n "$lsd_dir"; and test "$lsd_dir" != "$PWD"; and test "$lsd_dir" != (pwd -P)
        cd -- $lsd_dir
    end
    return $lsd_status
end
"#;

pub fn init(shell: Shell) -> &'static str {
    match shell {
        Shell::Zsh | Shell::Bash => POSIX,
        Shell::Fish => FISH,
    }
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::Path;
    use std::process::Command;

    use super::*;
    use crate::fsops::tests::TempDir;

    /// Runs the function from `init` in a real shell, with a stand-in lsd
    /// that records its arguments, writes `$GOTO` to the cwd file when set,
    /// and exits with 3. Prints the status and the folder the shell ended in.
    fn run(shell: Shell, tmp: &Path, start: &Path, goto: Option<&Path>) -> Option<String> {
        let (program, flags): (&str, &[&str]) = match shell {
            Shell::Zsh => ("zsh", &["-f"]),
            Shell::Bash => ("bash", &["--norc", "--noprofile"]),
            Shell::Fish => ("fish", &["--no-config"]),
        };
        let installed = Command::new(program)
            .args(flags)
            .args(["-c", "true"])
            .output()
            .is_ok_and(|o| o.status.success());
        if !installed {
            eprintln!("skipped: {program} is not installed");
            return None;
        }
        let bin = tmp.join("bin");
        fs::create_dir_all(&bin).unwrap();
        let fake = bin.join("lsd");
        fs::write(
            &fake,
            "#!/bin/sh\n\
             [ \"$1\" = --cwd-file ] || exit 99\n\
             file=$2; shift 2\n\
             printf '%s|' \"$@\" > \"$ARGS\"\n\
             [ -n \"$GOTO\" ] && printf %s \"$GOTO\" > \"$file\"\n\
             exit 3\n",
        )
        .unwrap();
        fs::set_permissions(&fake, fs::Permissions::from_mode(0o755)).unwrap();
        let init_file = tmp.join("init");
        fs::write(&init_file, init(shell)).unwrap();
        let script = match shell {
            Shell::Fish => "source $INIT; cd $START; lsd -l 'two words'; echo $status (pwd)",
            _ => "eval \"$(cat \"$INIT\")\"; cd \"$START\"; lsd -l 'two words'; echo $? \"$(pwd)\"",
        };
        let temp = tmp.join("temp");
        fs::create_dir_all(&temp).unwrap();
        let path = format!("{}:{}", bin.display(), std::env::var("PATH").unwrap());
        let out = Command::new(program)
            .args(flags)
            .args(["-c", script])
            .env("PATH", path)
            .env("INIT", &init_file)
            .env("START", start)
            .env("ARGS", tmp.join("args"))
            .env("GOTO", goto.map(|p| p.as_os_str()).unwrap_or_default())
            .env("TMPDIR", &temp)
            .output()
            .unwrap();
        assert!(out.status.success(), "{program}: {out:?}");
        assert_eq!(
            fs::read_to_string(tmp.join("args")).unwrap(),
            "-l|two words|",
            "{program} passes the arguments through"
        );
        assert_eq!(
            fs::read_dir(&temp).unwrap().count(),
            0,
            "{program} removes its temp file"
        );
        Some(String::from_utf8(out.stdout).unwrap().trim().to_string())
    }

    #[test]
    fn functions_cd_only_when_lsd_wrote_a_folder() {
        for shell in [Shell::Zsh, Shell::Bash, Shell::Fish] {
            let tmp = TempDir::new();
            let root = fs::canonicalize(tmp.path()).unwrap();
            let (start, goto) = (root.join("start"), root.join("with space"));
            fs::create_dir_all(&start).unwrap();
            fs::create_dir_all(&goto).unwrap();

            let Some(moved) = run(shell, &root, &start, Some(&goto)) else {
                continue;
            };
            assert_eq!(moved, format!("3 {}", goto.display()), "{shell:?}");
            // lsd printed, or quit with Q: the file stays empty.
            let stayed = run(shell, &root, &start, None).unwrap();
            assert_eq!(stayed, format!("3 {}", start.display()), "{shell:?}");
        }
    }
}
