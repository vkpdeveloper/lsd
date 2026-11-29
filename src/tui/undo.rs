//! Undo and redo (`u`, `Ctrl-r`) for the file operations of this session.
//!
//! Each step holds the action that reverses it. Running that action gives
//! back the action that reverses it in turn, which is what redo runs, and so
//! on. Every action first checks that the files are still where it expects,
//! and changes nothing when they are not.

use std::fs;
use std::path::PathBuf;

use super::work::Done;
use crate::{fsops, rename};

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
    undo: Vec<Step>,
    redo: Vec<Step>,
    /// An undo or redo is running.
    busy: bool,
}

impl Journal {
    /// Records a new operation. What was undone before can't be redone now.
    pub fn record(&mut self, step: Step) {
        self.push(step);
        self.redo.clear();
    }

    fn push(&mut self, step: Step) {
        if self.undo.len() == KEEP {
            self.undo.remove(0);
        }
        self.undo.push(step);
    }

    /// The next step to undo or redo, or why there is none.
    pub fn take(&mut self, redo: bool) -> Result<Step, &'static str> {
        if self.busy {
            return Err("Still working on the last one");
        }
        let stack = if redo { &mut self.redo } else { &mut self.undo };
        let step = stack.pop().ok_or(if redo {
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
                    Some(step) if redo => self.push(step),
                    Some(step) => self.redo.push(step),
                    // Refused: the files no longer match, so the step is dropped.
                    None => {}
                }
                show
            }
        }
    }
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
                    "“{}” is no longer in the Trash",
                    rename::name(original)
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

    #[test]
    fn put_back_refuses_when_the_trash_was_emptied_or_the_spot_taken() {
        let tmp = TempDir::new();
        let dir = tmp.path();
        let trashed = dir.join("trash-files").join("a.txt");
        fs::create_dir(trashed.parent().unwrap()).unwrap();
        let original = dir.join("a.txt");

        let err = apply(Action::PutBack(vec![(trashed.clone(), original.clone())]));
        assert_eq!(err.err().unwrap(), "“a.txt” is no longer in the Trash");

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
