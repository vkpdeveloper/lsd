mod actions;
mod archive;
mod compress;
mod config;
mod df;
mod diacritics;
mod doc;
mod editor;
mod entry;
mod epub;
mod fixes;
mod fmt;
mod fsops;
mod git;
mod glyph;
mod halfblock;
mod iterm;
mod kitty;
mod leaf;
mod meta;
mod places;
mod remote;
mod rename;
mod setup;
mod sftp;
mod shell;
mod sixel;
mod state;
mod sys;
mod tags;
mod term;
mod thumb;
mod tui;
mod usage;
mod view;
#[cfg(windows)]
mod win;
mod zoxide;

use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use clap::Parser;

use entry::{Entry, Sort, SortKey};
use glyph::Icons;
use term::Term;
use thumb::Thumbnailer;
use view::{Ctx, IconSize};

/// ls + display: browse files like Finder, or list them with real thumbnails.
#[derive(Parser, Debug)]
#[command(version, about)]
struct Cli {
    /// Files or folders to show (default: the current folder).
    paths: Vec<PathBuf>,

    /// Browse, even when lsd would print (the default for a folder in a terminal).
    #[arg(short, long)]
    interactive: bool,

    /// Print the icon view instead of browsing.
    #[arg(short, long, group = "view")]
    print: bool,

    /// List view: small icons with Date Modified, Size and Kind columns.
    #[arg(short, long, group = "view")]
    list: bool,

    /// Tree view: folders expanded recursively.
    #[arg(short = 'T', long, group = "view")]
    tree: bool,

    /// Gallery view: a large preview of each item with its details.
    #[arg(short, long, group = "view")]
    gallery: bool,

    /// One name per line, no images.
    #[arg(short = '1', group = "view")]
    one: bool,

    /// With --tree: how many levels deep to go.
    #[arg(short = 'L', long, value_name = "N")]
    depth: Option<usize>,

    /// Show hidden files.
    #[arg(short, long)]
    all: bool,

    /// Sort by date modified, newest first.
    #[arg(short = 't')]
    by_date: bool,

    /// Sort by size, largest first.
    #[arg(short = 'S')]
    by_size: bool,

    /// Sort by kind (extension).
    #[arg(short = 'X')]
    by_kind: bool,

    /// Sort order.
    #[arg(long, value_enum)]
    sort: Option<SortKey>,

    /// Reverse the sort order.
    #[arg(short, long)]
    reverse: bool,

    /// Put folders before files.
    #[arg(long)]
    dirs_first: bool,

    /// Icon size.
    #[arg(short, long, value_enum, default_value_t)]
    size: IconSize,

    /// Text icons for terminals without images [default: emoji, or $LSD_ICONS].
    #[arg(long, value_enum)]
    icons: Option<Icons>,

    /// Open Storage: what fills the disk and what can be cleared.
    #[arg(long)]
    df: bool,

    /// When browsing: write the final folder to this file on quit with `q` (see --init).
    #[arg(long, value_name = "FILE")]
    cwd_file: Option<PathBuf>,

    /// Pick files: Enter on a file (or on the marked ones) prints their paths,
    /// one per line, and quits, for `vim "$(lsd --picker)"`.
    #[arg(long)]
    picker: bool,

    // The tasks below can't be `exclusive`: the function from --init adds
    // --cwd-file to every command, `lsd --update` too. Only one runs.
    /// Print a shell function that moves your shell to the folder you browsed
    /// to, for `eval "$(lsd --init zsh)"` in ~/.zshrc.
    #[arg(long, value_enum, value_name = "SHELL", group = "task")]
    init: Option<shell::Shell>,

    /// Update lsd to the latest release.
    #[arg(long, group = "task")]
    update: bool,

    /// Remove lsd and its thumbnail cache from this machine.
    #[arg(long, group = "task")]
    uninstall: bool,
}

impl Cli {
    /// Browse unless asked for a printed view, given several paths or a file
    /// (`lsd data.json` shows the file), or printing to a pipe.
    fn browse(&self, term: &Term) -> bool {
        if self.interactive || self.df || self.picker {
            return true;
        }
        let printed = self.list || self.tree || self.gallery || self.one || self.print;
        let folder = match self.paths.as_slice() {
            [] => true,
            [path] => path.is_dir(),
            _ => false,
        };
        term.tty && !printed && folder
    }

    /// The config's settings, where no flag says otherwise. A flag can only
    /// turn one on.
    fn configure(&mut self, prefs: &config::Prefs) {
        self.all |= prefs.hidden;
        self.reverse |= prefs.reverse;
        self.dirs_first |= prefs.folders_first;
        if !(self.by_date || self.by_size || self.by_kind) {
            self.sort = self.sort.or(Some(prefs.sort));
        }
        self.icons = Some(Icons::resolve(self.icons, prefs.icons));
    }

    fn sort(&self) -> Sort {
        let key = self.sort.unwrap_or(if self.by_date {
            SortKey::Date
        } else if self.by_size {
            SortKey::Size
        } else if self.by_kind {
            SortKey::Kind
        } else {
            SortKey::Name
        });
        Sort {
            key,
            reverse: self.reverse,
            dirs_first: self.dirs_first,
        }
    }
}

fn main() -> ExitCode {
    #[cfg(windows)]
    win::enable_vt();
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.first().is_some_and(|a| a == thumb::web::HELPER) {
        return thumb::web::helper(&args[1..]);
    }
    let mut cli = Cli::parse();
    if let Some(shell) = cli.init {
        print!("{}", shell::init(shell));
        return ExitCode::SUCCESS;
    }
    if cli.update {
        return setup::update();
    }
    if cli.uninstall {
        return setup::uninstall();
    }
    // Before anything looks at the terminal.
    let picked_out = if cli.picker {
        match picker_stdout() {
            Ok(out) => Some(out),
            Err(_) => {
                eprintln!("lsd: --picker needs a terminal");
                return ExitCode::FAILURE;
            }
        }
    } else {
        None
    };
    let config = config::load();
    cli.configure(&config.prefs);
    let term = Term::detect();
    // The browser asks to fix it instead.
    if term.tmux_hint && !cli.browse(&term) && !fixes::Store::open().dismissed(fixes::PASSTHROUGH) {
        eprintln!("{}", term::TMUX_HINT);
    }

    if cli.df && !df::AVAILABLE {
        eprintln!("lsd: {}", df::UNAVAILABLE);
        return ExitCode::FAILURE;
    }
    if cli.df && !term.tty {
        eprintln!("lsd: --df needs a terminal");
        return ExitCode::FAILURE;
    }
    if cli.browse(&term) {
        let start = cli
            .paths
            .first()
            .cloned()
            .unwrap_or_else(|| PathBuf::from("."));
        let opts = tui::Options {
            start,
            show_hidden: cli.all,
            sort: cli.sort(),
            icons: cli.icons.unwrap_or_default(),
            config,
            cwd_file: cli.cwd_file.clone(),
            storage: cli.df,
            picker: cli.picker,
        };
        return match tui::run(&term, opts) {
            Ok(picked) => match picked_out {
                Some(out) => print_picked(out, &picked),
                None => ExitCode::SUCCESS,
            },
            Err(err) => {
                eprintln!("lsd: {err:#}");
                ExitCode::FAILURE
            }
        };
    }

    // The browser shows these itself.
    if let Some((why, true)) = &config.note {
        eprintln!("lsd: {why}");
    }
    for (n, why) in &config.errors {
        let path = config.file.path().unwrap_or(Path::new("config.toml"));
        eprintln!("lsd: {} line {n}: {why}", path.display());
    }
    match list(&cli, &term) {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        // A closed pipe (`lsd | head`) is not an error.
        Err(err) if err.kind() == io::ErrorKind::BrokenPipe => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("lsd: {err}");
            ExitCode::FAILURE
        }
    }
}

/// `--picker` prints what was picked, which `$(lsd --picker)` captures, so
/// the browser can't draw on stdout. Stdout becomes the terminal, for the
/// browser and any program it hands the terminal to (Leaf, the editor), and
/// the real stdout is kept for the paths.
#[cfg(unix)]
fn picker_stdout() -> io::Result<File> {
    use std::os::fd::{AsFd, AsRawFd};

    let tty = OpenOptions::new().read(true).write(true).open("/dev/tty")?;
    let out = io::stdout().as_fd().try_clone_to_owned()?;
    // SAFETY: both are open descriptors. fd 1 is replaced, not closed.
    if unsafe { libc::dup2(tty.as_raw_fd(), libc::STDOUT_FILENO) } < 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(File::from(out))
}

/// On Windows the console is `CONOUT$`, made the standard output handle.
/// std, crossterm and child processes all look that handle up when they
/// use it.
#[cfg(windows)]
fn picker_stdout() -> io::Result<File> {
    use std::os::windows::io::{AsHandle, IntoRawHandle};
    use windows_sys::Win32::System::Console::{STD_OUTPUT_HANDLE, SetStdHandle};

    let console = OpenOptions::new().read(true).write(true).open("CONOUT$")?;
    let out = io::stdout().as_handle().try_clone_to_owned()?;
    // SAFETY: an open console handle, which stays open as stdout until exit.
    if unsafe { SetStdHandle(STD_OUTPUT_HANDLE, console.into_raw_handle()) } == 0 {
        return Err(io::Error::last_os_error());
    }
    // `main` turned on escape sequences for the old stdout, a pipe.
    win::enable_vt();
    Ok(File::from(out))
}

/// One path per line. Quitting without picking fails, like fzf, so
/// `f=$(lsd --picker) && vim "$f"` does nothing then.
fn print_picked(mut out: File, picked: &[PathBuf]) -> ExitCode {
    if picked.is_empty() {
        return ExitCode::FAILURE;
    }
    let mut lines = Vec::new();
    for path in picked {
        lines.extend_from_slice(path.as_os_str().as_encoded_bytes());
        lines.push(b'\n');
    }
    match out.write_all(&lines) {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("lsd: {err}");
            ExitCode::FAILURE
        }
    }
}

/// Prints like `ls`: loose files first as one group, then each folder with a
/// heading when there is more than one thing to show. Returns false if any path
/// could not be read.
fn list(cli: &Cli, term: &Term) -> io::Result<bool> {
    let paths = if cli.paths.is_empty() {
        vec![PathBuf::from(".")]
    } else {
        cli.paths.clone()
    };
    let sort = cli.sort();
    let mut ok = true;
    let mut files = Vec::new();
    let mut dirs = Vec::new();
    for path in &paths {
        match Entry::from_path(path) {
            Ok(e) if e.is_dir => dirs.push(e),
            Ok(mut e) => {
                // Show the path as typed, like ls.
                e.name = path.to_string_lossy().into_owned();
                files.push(e);
            }
            Err(err) => {
                eprintln!("lsd: {}: {}", path.display(), fsops::describe(&err));
                ok = false;
            }
        }
    }
    entry::sort(&mut files, sort);
    entry::sort(
        &mut dirs,
        Sort {
            key: SortKey::Name,
            ..sort
        },
    );

    let single_file = paths.len() == 1 && files.len() == 1;
    let ctx = Ctx {
        term,
        thumbs: Thumbnailer::new(),
        size: cli.size,
        icons: cli.icons.unwrap_or_default(),
    };
    let stdout = io::stdout();
    let mut out = io::BufWriter::new(stdout.lock());
    if cli.tree && ctx.term.tty {
        let mut roots = files;
        roots.extend(dirs);
        let opts = view::tree::TreeOpts {
            show_hidden: cli.all,
            sort,
            depth: cli.depth,
        };
        view::tree::render(&ctx, &roots, &opts, &mut out)?;
        out.flush()?;
        return Ok(ok);
    }
    // `lsd data.json` shows the file itself, like Quick Look. Other files,
    // or any file with -g, show their card: a bigger picture with details.
    // A web page shows as the page when it renders, else as its source.
    if single_file && ctx.term.tty && !(cli.list || cli.one || cli.tree) {
        let page = ctx.term.protocol.has_images()
            && thumb::page(&files[0])
            && ctx
                .thumbs
                .get(&files[0], view::gallery::px(&ctx), thumb::Mode::Preview)
                .is_some();
        if cli.gallery || page || !view::quicklook::render(&ctx, &files[0], &mut out)? {
            view::gallery::render(&ctx, &files, &mut out)?;
        }
        out.flush()?;
        return Ok(ok);
    }
    let headings = paths.len() > 1;
    let mut first = true;

    if !files.is_empty() {
        show(cli, &ctx, &files, &mut out)?;
        first = false;
    }
    for dir in &dirs {
        let mut entries = match entry::read_dir(&dir.path, cli.all) {
            Ok(entries) => entries,
            Err(err) => {
                eprintln!("lsd: {}: {}", dir.path.display(), fsops::describe(&err));
                ok = false;
                continue;
            }
        };
        entry::sort(&mut entries, sort);
        if headings {
            if !first {
                writeln!(out)?;
            }
            writeln!(out, "{}:", dir.path.display())?;
        }
        show(cli, &ctx, &entries, &mut out)?;
        first = false;
    }
    out.flush()?;
    Ok(ok)
}

fn show(cli: &Cli, ctx: &Ctx, entries: &[Entry], out: &mut impl Write) -> io::Result<()> {
    if cli.one || !ctx.term.tty {
        view::plain::lines(entries, out)
    } else if cli.list {
        view::list::render(ctx, entries, out)
    } else if cli.gallery {
        view::gallery::render(ctx, entries, out)
    } else {
        view::icons::render(ctx, entries, out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    #[test]
    fn cli_is_well_formed() {
        Cli::command().debug_assert();
    }

    /// The function from --init passes --cwd-file to every command.
    #[test]
    fn cwd_file_does_not_force_browsing() {
        let term = Term {
            cols: 80,
            rows: 24,
            cell: (10, 20),
            protocol: term::Protocol::Text,
            truecolor: false,
            tmux_hint: false,
            tty: true,
        };
        let parse = |args: &[&str]| {
            let wrapped = ["lsd", "--cwd-file", "/tmp/x"].iter().chain(args);
            Cli::try_parse_from(wrapped).unwrap()
        };
        assert!(parse(&[]).browse(&term));
        assert!(!parse(&["-l"]).browse(&term));
        assert!(!parse(&["Cargo.toml"]).browse(&term));
        assert!(!parse(&[]).browse(&Term { tty: false, ..term }));
        assert!(parse(&["--update"]).update);
        assert!(Cli::try_parse_from(["lsd", "--update", "--uninstall"]).is_err());
    }
}
