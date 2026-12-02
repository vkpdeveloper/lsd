//! Undo and redo (`u`, `Ctrl-r`) for file operations.
//!
//! Each step holds the action that reverses it. Running that action gives
//! back the action that reverses it in turn, which is what redo runs, and so
//! on. Every action first checks that the files are still where it expects,
//! and changes nothing when they are not, which is what makes a step from an
//! earlier run, or from another window, safe to try.
//!
//! The journal is kept in lsd's state folder, so it outlives the run, and
//! every lsd window shares it, like the windows of one Finder: each change
//! reads the file again under a lock, so `u` undoes the last thing done in
//! any window, and two windows never both take the same step.

use std::fs;
use std::path::{Path, PathBuf};

use super::work::Done;
use crate::{fsops, rename, state};

/// Steps kept for undo. Older ones are forgotten.
const KEEP: usize = 100;

pub enum Action {
    /// Renames or moves, as (from, to), done as one step so swaps work.
    Move(Vec<(PathBuf, PathBuf)>),
    /// Moves items to the Trash.
    Trash(Vec<PathBuf>),
    /// Moves items out of the Trash, as (in the Trash, where they were).
    PutBack(Vec<(PathBuf, PathBuf)>),
    MakeFolder(PathBuf),
    /// Removes a folder made by lsd, or moves it to the Trash once it has
    /// something in it.
    RemoveFolder(PathBuf),
}

pub struct Step {
    /// What was done, as in "Undid rename of “notes.txt”".
    pub label: String,
    pub action: Action,
}

/// What a finished operation tells the journal.
pub enum Note {
    /// A new operation; the step undoes it.
    Did(Step),
    /// An undo (or a redo) finished, or was refused when `step` is None.
    /// `step` reverses it, and `show` is the item to select.
    Turned {
        redo: bool,
        step: Option<Step>,
        show: Option<PathBuf>,
    },
}

#[derive(Default)]
pub struct Journal {
    stacks: Stacks,
    /// An undo or redo is running.
    busy: bool,
    /// Where the steps are kept. None in tests, or once the file can't be
    /// read or written: then the steps last until quitting.
    file: Option<PathBuf>,
}

#[derive(Default)]
struct Stacks {
    undo: Vec<Step>,
    redo: Vec<Step>,
}

impl Stacks {
    fn push(&mut self, step: Step) {
        if self.undo.len() >= KEEP {
            self.undo.drain(..=self.undo.len() - KEEP);
        }
        self.undo.push(step);
    }
}

impl Journal {
    /// The journal kept in lsd's state folder, which every window shares.
    pub fn saved() -> Journal {
        // Tests build many browsers, and must leave the real journal alone.
        if cfg!(test) {
            return Journal::default();
        }
        Journal {
            file: state::dir().map(|dir| dir.join("undo")),
            ..Journal::default()
        }
    }

    /// Records a new operation. What was undone before can't be redone now.
    pub fn record(&mut self, step: Step) {
        self.change(|stacks| {
            stacks.push(step);
            stacks.redo.clear();
        });
    }

    /// The next step to undo or redo, or why there is none. It leaves the
    /// journal now, so no other window takes it too.
    pub fn take(&mut self, redo: bool) -> Result<Step, &'static str> {
        if self.busy {
            return Err("Still working on the last one");
        }
        let step = self.change(|stacks| {
            if redo {
                stacks.redo.pop()
            } else {
                stacks.undo.pop()
            }
        });
        let step = step.ok_or(if redo {
            "Nothing to redo"
        } else {
            "Nothing to undo"
        })?;
        self.busy = true;
        Ok(step)
    }

    /// Files the step a finished operation reports. Returns the item to select.
    pub fn on_note(&mut self, note: Note) -> Option<PathBuf> {
        match note {
            Note::Did(step) => {
                self.record(step);
                None
            }
            Note::Turned { redo, step, show } => {
                self.busy = false;
                match step {
                    Some(step) if redo => self.change(|stacks| stacks.push(step)),
                    Some(step) => self.change(|stacks| stacks.redo.push(step)),
                    // Refused: the files no longer match, so the step is dropped.
                    None => {}
                }
                show
            }
        }
    }

    /// Changes the steps as they are now, with what other windows did since
    /// the last change, and saves them.
    fn change<T>(&mut self, change: impl FnOnce(&mut Stacks) -> T) -> T {
        let Some(file) = self.file.clone() else {
            return change(&mut self.stacks);
        };
        // Held until the new version is in place. Without it (a disk that
        // can't lock) a change made at the same moment in another window
        // could be lost, but the file still can't be garbled.
        let _lock = state::lock(&file);
        match state::read(&file) {
            Ok(text) => self.stacks = decode(&text),
            Err(_) => self.file = None,
        }
        let out = change(&mut self.stacks);
        if self.file.is_some() && state::write(&file, &encode(&self.stacks)).is_err() {
            self.file = None;
        }
        out
    }
}

/// The first line of the journal file. A file that doesn't start with it,
/// from a later lsd say, is treated as empty and replaced on the next change.
const HEADER: &[u8] = b"lsd undo 1";

/// The journal file: the header, then a line per step, oldest first, undo
/// steps before redo steps:
///
/// `undo|redo  label  kind  path...`
///
/// with tabs between the fields. The kind is `move` and `put-back`, followed
/// by pairs of paths, `trash`, followed by paths, or `make-folder` and
/// `remove-folder`, followed by one path.
fn encode(stacks: &Stacks) -> Vec<u8> {
    let mut out = HEADER.to_vec();
    out.push(b'\n');
    let steps =
        (stacks.undo.iter().map(|s| ("undo", s))).chain(stacks.redo.iter().map(|s| ("redo", s)));
    for (stack, step) in steps {
        let (kind, paths): (&str, Vec<&Path>) = match &step.action {
            Action::Move(pairs) => ("move", flat(pairs)),
            Action::Trash(paths) => ("trash", paths.iter().map(PathBuf::as_path).collect()),
            Action::PutBack(pairs) => ("put-back", flat(pairs)),
            Action::MakeFolder(path) => ("make-folder", vec![path]),
            Action::RemoveFolder(path) => ("remove-folder", vec![path]),
        };
        let head = [stack, &step.label, kind].map(str::as_bytes);
        let paths = paths.into_iter().map(|p| p.as_os_str().as_encoded_bytes());
        state::push_line(&mut out, head.into_iter().chain(paths));
    }
    out
}

fn flat(pairs: &[(PathBuf, PathBuf)]) -> Vec<&Path> {
    pairs
        .iter()
        .flat_map(|(a, b)| [a.as_path(), b.as_path()])
        .collect()
}

/// The steps in a journal file. A line that can't be read is skipped, and
/// so is one with a relative path, which would act on wherever lsd runs.
fn decode(text: &[u8]) -> Stacks {
    let mut lines = text.split(|&b| b == b'\n');
    let mut stacks = Stacks::default();
    if lines.next() != Some(HEADER) {
        return stacks;
    }
    for line in lines {
        let Some(fields) = state::split_line(line) else {
            continue;
        };
        let [stack, label, kind, paths @ ..] = fields.as_slice() else {
            continue;
        };
        let paths: Vec<PathBuf> = paths
            .iter()
            .map(|p| PathBuf::from(&*crate::sys::os_str(p)))
            .collect();
        if !paths.iter().all(|p| p.is_absolute()) {
            continue;
        }
        let Some(action) = action(kind, paths) else {
            continue;
        };
        let step = Step {
            label: String::from_utf8_lossy(label).into_owned(),
            action,
        };
        match stack.as_slice() {
            b"undo" => stacks.push(step),
            b"redo" => stacks.redo.push(step),
            _ => {}
        }
    }
    stacks
}

fn action(kind: &[u8], paths: Vec<PathBuf>) -> Option<Action> {
    let pairs = |paths: Vec<PathBuf>| {
        if paths.is_empty() || !paths.len().is_multiple_of(2) {
            return None;
        }
        let mut paths = paths.into_iter();
        Some(std::iter::from_fn(|| Some((paths.next()?, paths.next()?))).collect())
    };
    let one = |paths: Vec<PathBuf>| <[PathBuf; 1]>::try_from(paths).ok().map(|[p]| p);
    Some(match kind {
        b"move" => Action::Move(pairs(paths)?),
        b"trash" if !paths.is_empty() => Action::Trash(paths),
        b"put-back" => Action::PutBack(pairs(paths)?),
        b"make-folder" => Action::MakeFolder(one(paths)?),
        b"remove-folder" => Action::RemoveFolder(one(paths)?),
        _ => return None,
    })
}

/// Undoes (or redoes) a step. Runs off the UI thread.
pub fn run(step: Step, redo: bool) -> Done {
    let Step { label, action } = step;
    match apply(action) {
        Ok((action, show)) => Done {
            text: format!("{} {label}", if redo { "Redid" } else { "Undid" }),
            error: false,
            select: None,
            journal: Some(Note::Turned {
                redo,
                step: Some(Step { label, action }),
                show,
            }),
        },
        Err(why) => Done {
            text: format!(
                "Can't {} {label}: {why}",
                if redo { "redo" } else { "undo" }
            ),
            error: true,
            select: None,
            journal: Some(Note::Turned {
                redo,
                step: None,
                show: None,
            }),
        },
    }
}

/// Does `action`. Returns the action that reverses it and the item to
/// select, or why nothing was done.
fn apply(action: Action) -> Result<(Action, Option<PathBuf>), String> {
    let failed = |err: std::io::Error| fsops::describe(&err);
    match action {
        Action::Move(pairs) => {
            rename::check(&pairs)?;
            rename::apply(&pairs).map_err(failed)?;
            let show = pairs.first().map(|(_, to)| to.clone());
            Ok((Action::Move(swap(pairs)), show))
        }
        Action::Trash(paths) => {
            if let Some(path) = paths.iter().find(|p| fs::symlink_metadata(p).is_err()) {
                return Err(format!("“{}” is no longer there", rename::name(path)));
            }
            let mut done = Vec::new();
            for path in paths {
                match fsops::trash(&path) {
                    Ok(trashed) => done.push((trashed, path)),
                    Err(err) => {
                        // All or nothing: the ones already trashed go back.
                        put_back(&done).ok();
                        return Err(failed(err));
                    }
                }
            }
            Ok((Action::PutBack(done), None))
        }
        Action::PutBack(pairs) => {
            // Emptied from the Trash, or put back by hand.
            if let Some((_, original)) =
                pairs.iter().find(|(t, _)| fs::symlink_metadata(t).is_err())
            {
                return Err(format!(
                    "“{}” is no longer in the {}",
                    rename::name(original),
                    fsops::TRASH
                ));
            }
            rename::check(&pairs)?;
            put_back(&pairs).map_err(failed)?;
            let show = pairs.first().map(|(_, original)| original.clone());
            let originals = pairs.into_iter().map(|(_, original)| original).collect();
            Ok((Action::Trash(originals), show))
        }
        Action::MakeFolder(path) => {
            if fs::symlink_metadata(&path).is_ok() {
                return Err(format!("“{}” already exists", rename::name(&path)));
            }
            fs::create_dir(&path).map_err(failed)?;
            Ok((Action::RemoveFolder(path.clone()), Some(path)))
        }
        Action::RemoveFolder(path) => {
            if !fs::symlink_metadata(&path).is_ok_and(|m| m.is_dir()) {
                return Err(format!("“{}” is no longer there", rename::name(&path)));
            }
            // Only an empty folder goes for good. Anything put in it since
            // stays safe in the Trash.
            if fs::remove_dir(&path).is_ok() {
                return Ok((Action::MakeFolder(path), None));
            }
            let trashed = fsops::trash(&path).map_err(failed)?;
            Ok((Action::PutBack(vec![(trashed, path)]), None))
        }
    }
}

fn put_back(pairs: &[(PathBuf, PathBuf)]) -> std::io::Result<()> {
    rename::apply(pairs)?;
    for (trashed, _) in pairs {
        fsops::untrashed(trashed);
    }
    Ok(())
}

fn swap(pairs: Vec<(PathBuf, PathBuf)>) -> Vec<(PathBuf, PathBuf)> {
    pairs.into_iter().map(|(a, b)| (b, a)).collect()
}

#[cfg(test)]
mod tests {
    use std::path::Path;

    use super::*;
    use crate::fsops::tests::TempDir;

    fn step(action: Action) -> Step {
        Step {
            label: "rename of “a”".into(),
            action,
        }
    }

    /// Undoes (or redoes) the next step the way the browser does.
    fn turn(journal: &mut Journal, redo: bool) -> Done {
        let step = journal.take(redo).unwrap();
        let mut done = run(step, redo);
        journal.on_note(done.journal.take().unwrap());
        done
    }

    #[test]
    fn undo_and_redo_a_rename() {
        let tmp = TempDir::new();
        let (a, b) = (tmp.path().join("a"), tmp.path().join("b"));
        fs::write(&b, "x").unwrap();
        // "a" was renamed to "b": the step renames it back.
        let mut journal = Journal::default();
        journal.record(step(Action::Move(vec![(b.clone(), a.clone())])));

        let done = turn(&mut journal, false);
        assert_eq!(done.text, "Undid rename of “a”");
        assert!(a.exists() && !b.exists());
        let done = turn(&mut journal, true);
        assert_eq!(done.text, "Redid rename of “a”");
        assert!(b.exists() && !a.exists());
        assert_eq!(journal.take(true).err(), Some("Nothing to redo"));
    }

    #[test]
    fn undo_refuses_when_the_files_changed() {
        let tmp = TempDir::new();
        let (a, b) = (tmp.path().join("a"), tmp.path().join("b"));
        let mut journal = Journal::default();

        // The renamed item is gone.
        journal.record(step(Action::Move(vec![(b.clone(), a.clone())])));
        let done = turn(&mut journal, false);
        assert!(done.error);
        assert_eq!(
            done.text,
            "Can't undo rename of “a”: “b” is no longer there"
        );

        // Something else took the old name: both stay as they are.
        fs::write(&a, "new").unwrap();
        fs::write(&b, "renamed").unwrap();
        journal.record(step(Action::Move(vec![(b.clone(), a.clone())])));
        let done = turn(&mut journal, false);
        assert_eq!(done.text, "Can't undo rename of “a”: “a” already exists");
        assert_eq!(fs::read_to_string(&a).unwrap(), "new");
        assert_eq!(fs::read_to_string(&b).unwrap(), "renamed");
        // The refused step is dropped, and the journal is free again.
        assert_eq!(journal.take(false).err(), Some("Nothing to undo"));
    }

    #[test]
    fn one_at_a_time() {
        let mut journal = Journal::default();
        journal.record(step(Action::MakeFolder(PathBuf::from("/x/1"))));
        journal.record(step(Action::MakeFolder(PathBuf::from("/x/2"))));
        let _running = journal.take(false).unwrap();
        assert_eq!(
            journal.take(false).err(),
            Some("Still working on the last one")
        );
    }

    #[test]
    fn undo_of_a_new_folder_keeps_what_was_put_in_it() {
        let tmp = TempDir::new();
        let empty = tmp.path().join("untitled folder");
        fs::create_dir(&empty).unwrap();
        let (action, _) = apply(Action::RemoveFolder(empty.clone())).unwrap();
        assert!(!empty.exists());
        assert!(matches!(action, Action::MakeFolder(_)));
        // Redo makes it again.
        apply(action).unwrap();
        assert!(empty.is_dir());
        // A folder with something in it would go to the Trash, which the
        // tests leave alone; refusing a missing one is checked instead.
        let gone = tmp.path().join("gone");
        let err = apply(Action::RemoveFolder(gone)).err().unwrap();
        assert_eq!(err, "“gone” is no longer there");
    }

    /// A journal kept in `file`, as a window keeps the real one.
    fn kept(file: &Path) -> Journal {
        Journal {
            file: Some(file.to_path_buf()),
            ..Journal::default()
        }
    }

    fn folder(label: &str) -> Step {
        Step {
            label: label.into(),
            action: Action::MakeFolder(abs("/x").join(label)),
        }
    }

    /// `path` from the top of a disk: on Windows, of C:.
    fn abs(path: &str) -> PathBuf {
        PathBuf::from(if cfg!(windows) {
            format!("C:{path}")
        } else {
            path.into()
        })
    }

    fn labels(file: &Path) -> Vec<String> {
        let stacks = decode(&fs::read(file).unwrap());
        stacks.undo.into_iter().map(|s| s.label).collect()
    }

    #[test]
    fn steps_outlive_the_run() {
        let tmp = TempDir::new();
        let file = tmp.path().join("state/undo");
        let (a, b) = (tmp.path().join("a"), tmp.path().join("b"));
        fs::write(&b, "x").unwrap();
        // An earlier run renamed "a" to "b", after more steps than are kept.
        let mut before = kept(&file);
        for i in 0..KEEP {
            before.record(folder(&i.to_string()));
        }
        before.record(step(Action::Move(vec![(b.clone(), a.clone())])));
        drop(before);

        let done = turn(&mut kept(&file), false);
        assert_eq!(done.text, "Undid rename of “a”");
        assert!(a.exists() && !b.exists());
        let done = turn(&mut kept(&file), true);
        assert_eq!(done.text, "Redid rename of “a”");
        assert!(b.exists() && !a.exists());
        // The oldest steps went to keep the limit.
        let kept_labels = labels(&file);
        assert_eq!(kept_labels.len(), KEEP);
        assert_eq!(kept_labels[0], "1");
    }

    #[test]
    fn a_step_from_an_earlier_run_is_refused_when_the_files_changed() {
        let tmp = TempDir::new();
        let file = tmp.path().join("undo");
        let (a, b) = (tmp.path().join("a"), tmp.path().join("b"));
        kept(&file).record(step(Action::Move(vec![(b.clone(), a.clone())])));
        // Meanwhile "b" went, and something else is called "a".
        fs::write(&a, "new").unwrap();

        let mut journal = kept(&file);
        let done = turn(&mut journal, false);
        assert!(done.error);
        assert_eq!(
            done.text,
            "Can't undo rename of “a”: “b” is no longer there"
        );
        assert_eq!(fs::read_to_string(&a).unwrap(), "new");
        // Dropped for good, not left for the next run to try.
        assert!(labels(&file).is_empty());
        assert_eq!(kept(&file).take(false).err(), Some("Nothing to undo"));
    }

    #[test]
    fn windows_share_one_journal() {
        let tmp = TempDir::new();
        let file = tmp.path().join("undo");
        let (mut one, mut two) = (kept(&file), kept(&file));
        one.record(folder("first"));
        two.record(folder("second"));
        // The last thing done in any window goes first, and no step is
        // taken twice.
        assert_eq!(one.take(false).unwrap().label, "second");
        assert_eq!(two.take(false).unwrap().label, "first");
        one.on_note(Note::Turned {
            redo: false,
            step: Some(folder("undid second")),
            show: None,
        });
        assert_eq!(one.take(false).err(), Some("Nothing to undo"));
        // A new step in one window ends what the other could redo.
        two.on_note(Note::Did(folder("third")));
        assert_eq!(one.take(true).err(), Some("Nothing to redo"));
    }

    #[test]
    fn windows_writing_at_once_lose_nothing() {
        let tmp = TempDir::new();
        let file = tmp.path().join("undo");
        let mut all = Vec::new();
        std::thread::scope(|s| {
            for window in 0..4 {
                let names: Vec<String> = (0..KEEP / 4).map(|i| format!("{window}-{i}")).collect();
                all.extend(names.clone());
                let file = &file;
                s.spawn(move || {
                    let mut journal = kept(file);
                    for name in names {
                        journal.record(folder(&name));
                    }
                });
            }
        });
        let mut saved = labels(&file);
        saved.sort();
        all.sort();
        assert_eq!(saved, all);
        // Nothing half written left behind.
        let mut left: Vec<_> = fs::read_dir(tmp.path())
            .unwrap()
            .map(|e| e.unwrap().file_name())
            .collect();
        left.sort();
        assert_eq!(left, ["undo", "undo.lock"]);
    }

    #[test]
    fn the_file_keeps_every_kind_of_step_and_skips_lines_it_cant_trust() {
        let odd = abs("/x/tab\there/new\nline %20/\u{e9}");
        let pair = (odd.clone(), abs("/y"));
        let stacks = Stacks {
            undo: vec![
                step(Action::Move(vec![pair.clone(), pair.clone()])),
                step(Action::Trash(vec![odd.clone(), abs("/z")])),
                step(Action::PutBack(vec![pair])),
                step(Action::MakeFolder(odd.clone())),
            ],
            redo: vec![step(Action::RemoveFolder(odd))],
        };
        let text = encode(&stacks);
        assert_eq!(encode(&decode(&text)), text);

        let mut bad = text.clone();
        for line in [
            "undo\tl\ttrash\trelative/path",
            "undo\tl\tmove\t/odd/number/of/paths",
            "undo\tl\tmake-folder\t/a\t/b",
            "undo\tl\twhat\t/a",
            "sideways\tl\ttrash\t/a",
            "undo\tbroken %2\ttrash\t/a",
        ] {
            bad.extend_from_slice(line.as_bytes());
            bad.push(b'\n');
        }
        assert_eq!(encode(&decode(&bad)), text);
        // Another version's file is not read at all.
        let other = [b"lsd undo 2".as_slice(), &text[HEADER.len()..]].concat();
        assert!(decode(&other).undo.is_empty());
    }

    #[test]
    fn put_back_refuses_when_the_trash_was_emptied_or_the_spot_taken() {
        let tmp = TempDir::new();
        let dir = tmp.path();
        let trashed = dir.join("trash-files").join("a.txt");
        fs::create_dir(trashed.parent().unwrap()).unwrap();
        let original = dir.join("a.txt");

        let err = apply(Action::PutBack(vec![(trashed.clone(), original.clone())]));
        assert_eq!(
            err.err().unwrap(),
            format!("“a.txt” is no longer in the {}", crate::fsops::TRASH)
        );

        fs::write(&trashed, "old").unwrap();
        fs::write(&original, "new").unwrap();
        let err = apply(Action::PutBack(vec![(trashed.clone(), original.clone())]));
        assert_eq!(err.err().unwrap(), "“a.txt” already exists");
        assert_eq!(fs::read_to_string(&trashed).unwrap(), "old");

        fs::remove_file(&original).unwrap();
        let (action, show) =
            apply(Action::PutBack(vec![(trashed.clone(), original.clone())])).unwrap();
        assert_eq!(fs::read_to_string(&original).unwrap(), "old");
        assert_eq!(show.as_deref(), Some(original.as_path()));
        assert!(matches!(action, Action::Trash(ref p) if p == std::slice::from_ref(&original)));
        assert!(!Path::new(&trashed).exists());
    }
}
