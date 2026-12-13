//! The life of a review note: the state it counts as, the moves between states, finding its lines
//! again after the code changed, anchoring review threads, and folding the notes whose lines left
//! the diff into a submit body. Pure functions over the model's data; nothing here reads or
//! writes a file.

use crate::notes::{Note, NoteAnchor, NoteState, body_hash};
use crate::types::{PrFile, Side, Thread};

/// The label of a file that stays in the list only for its threads.
pub const OUTDATED_THREADS_ONLY: &str = "outdated threads only";
/// How many trailing lines of a diff hunk anchor an outdated thread.
pub const HUNK_ANCHOR_LINES: usize = 3;

/// The state a note counts as. It is the stored state, except that a draft whose verdict is for
/// the current body is [`NoteStatus::Checked`]; checking is not stored as a state of its own.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NoteStatus {
    Draft,
    Checked,
    Posting(String),
    Posted(String),
    Stale,
    Discarded,
}

/// Why a move between states was refused.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum TransitionError {
    #[error("a {from} note cannot become {to}")]
    Illegal {
        from: &'static str,
        to: &'static str,
    },
    #[error("the note is already discarded; deleting it again removes it")]
    AlreadyDiscarded,
}

impl NoteStatus {
    pub fn name(&self) -> &'static str {
        match self {
            NoteStatus::Draft => "draft",
            NoteStatus::Checked => "checked",
            NoteStatus::Posting(_) => "posting",
            NoteStatus::Posted(_) => "posted",
            NoteStatus::Stale => "stale",
            NoteStatus::Discarded => "discarded",
        }
    }

    /// Whether the note was discarded; a second delete of such a note removes it.
    pub fn is_discarded(&self) -> bool {
        matches!(self, NoteStatus::Discarded)
    }

    /// Whether the note's lines may still be relocated: only a draft or checked note.
    pub fn is_relocatable(&self) -> bool {
        matches!(self, NoteStatus::Draft | NoteStatus::Checked)
    }

    fn illegal(&self, to: &'static str) -> TransitionError {
        TransitionError::Illegal {
            from: self.name(),
            to,
        }
    }

    /// Draft to checked (checked stays checked). The caller writes `body_hash(body)` as the
    /// verdict's `checked:` field.
    pub fn check(&self) -> Result<NoteStatus, TransitionError> {
        match self {
            NoteStatus::Draft | NoteStatus::Checked => Ok(NoteStatus::Checked),
            _ => Err(self.illegal("checked")),
        }
    }

    /// Delete: a draft, checked or stale note becomes discarded. A discarded note gives
    /// [`TransitionError::AlreadyDiscarded`], which means the caller removes it.
    pub fn discard(&self) -> Result<NoteStatus, TransitionError> {
        match self {
            NoteStatus::Draft | NoteStatus::Checked | NoteStatus::Stale => {
                Ok(NoteStatus::Discarded)
            }
            NoteStatus::Discarded => Err(TransitionError::AlreadyDiscarded),
            _ => Err(self.illegal("discarded")),
        }
    }

    /// A draft or checked note whose lines cannot be found any more becomes stale.
    pub fn mark_stale(&self) -> Result<NoteStatus, TransitionError> {
        match self {
            NoteStatus::Draft | NoteStatus::Checked | NoteStatus::Stale => Ok(NoteStatus::Stale),
            _ => Err(self.illegal("stale")),
        }
    }

    /// A checked note starts posting at `time`.
    pub fn start_posting(&self, time: &str) -> Result<NoteStatus, TransitionError> {
        match self {
            NoteStatus::Checked => Ok(NoteStatus::Posting(time.to_string())),
            _ => Err(self.illegal("posting")),
        }
    }

    /// A posting note is posted, at the comment's address `url`.
    pub fn posted(&self, url: &str) -> Result<NoteStatus, TransitionError> {
        match self {
            NoteStatus::Posting(_) => Ok(NoteStatus::Posted(url.to_string())),
            _ => Err(self.illegal("posted")),
        }
    }

    /// The state to store. A checked note is stored as a draft; its verdict says it is checked.
    pub fn stored(&self) -> NoteState {
        match self {
            NoteStatus::Draft | NoteStatus::Checked => NoteState::Draft,
            NoteStatus::Posting(time) => NoteState::Posting(time.clone()),
            NoteStatus::Posted(url) => NoteState::Posted(url.clone()),
            NoteStatus::Stale => NoteState::Stale,
            NoteStatus::Discarded => NoteState::Discarded,
        }
    }
}

/// The state a note counts as. A stored draft (or a note with no `state:`) is checked only while
/// its verdict's `checked:` hash equals `body_hash(body)`, so editing the body makes it a draft
/// again. Posted, posting, stale and discarded stay as stored.
pub fn effective_status(note: &Note) -> NoteStatus {
    match note.state() {
        None | Some(NoteState::Draft) => {
            let checked = note
                .verdict()
                .and_then(|verdict| verdict.checked.as_deref())
                .is_some_and(|hash| hash == body_hash(note.body()));
            if checked {
                NoteStatus::Checked
            } else {
                NoteStatus::Draft
            }
        }
        Some(NoteState::Posting(time)) => NoteStatus::Posting(time.clone()),
        Some(NoteState::Posted(url)) => NoteStatus::Posted(url.clone()),
        Some(NoteState::Stale) => NoteStatus::Stale,
        Some(NoteState::Discarded) => NoteStatus::Discarded,
    }
}

/// What [`relocate`] found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Relocation {
    /// The note is not one to relocate (a pull request note, or a posted, posting, stale or
    /// discarded note); leave it as it is.
    NotRelocated,
    /// The snippet is in the new text exactly once: the note's anchor now.
    Moved(NoteAnchor),
    /// The snippet is gone, ambiguous or empty: the note goes stale.
    Stale,
}

/// Finds a line note's snippet again in `new_text`, the new head text for a note on the new side
/// and the new merge-base text for one on the old side. The snippet's lines must appear once, as
/// consecutive whole lines (line endings aside). `new_sha` is the commit `new_text` is from.
pub fn relocate(
    anchor: &NoteAnchor,
    status: &NoteStatus,
    snippet: &[String],
    new_text: &str,
    new_sha: &str,
) -> Relocation {
    let NoteAnchor::Line { path, side, .. } = anchor else {
        return Relocation::NotRelocated;
    };
    if !status.is_relocatable() {
        return Relocation::NotRelocated;
    }
    let wanted: Vec<&str> = snippet.iter().map(|l| l.trim_end_matches('\r')).collect();
    let Some(first) = find_once(&wanted, new_text) else {
        return Relocation::Stale;
    };
    let line = to_line(first + 1);
    let end = to_line(first + wanted.len());
    Relocation::Moved(NoteAnchor::Line {
        path: path.clone(),
        line,
        end_line: (end > line).then_some(end),
        side: *side,
        sha: new_sha.to_string(),
    })
}

fn to_line(number: usize) -> u32 {
    u32::try_from(number).unwrap_or(u32::MAX)
}

/// The index of the only place `wanted` occurs as consecutive lines of `text`.
fn find_once(wanted: &[&str], text: &str) -> Option<usize> {
    if wanted.is_empty() {
        return None;
    }
    let lines: Vec<&str> = text.lines().collect();
    let mut found = None;
    for (index, window) in lines.windows(wanted.len()).enumerate() {
        if window == wanted {
            if found.is_some() {
                return None;
            }
            found = Some(index);
        }
    }
    found
}

/// Where a review thread is shown.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ThreadAnchor {
    pub path: String,
    pub place: ThreadPlace,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ThreadPlace {
    /// On a line of one side of the file, with a label for an outdated thread.
    Line {
        line: u32,
        side: Side,
        label: Option<String>,
    },
    /// At the top of the file, quoting the diff hunk the thread was made on.
    FileTop { quote: String },
    /// The file is no longer in the diff: the thread is listed on its own under the path, which
    /// is marked [`OUTDATED_THREADS_ONLY`].
    FileOnly { label: &'static str },
}

/// Anchors one thread. `file` is the thread's file in the current diff (`None` when it left the
/// diff); `head_text` and `base_text` are the file's current text at head and at the merge base.
/// A thread is always anchored somewhere.
pub fn anchor_thread(
    thread: &Thread,
    file: Option<&PrFile>,
    head_text: &str,
    base_text: &str,
) -> ThreadAnchor {
    let path = thread.path.clone();
    let place = if file.is_none() {
        ThreadPlace::FileOnly {
            label: OUTDATED_THREADS_ONLY,
        }
    } else if let (Some(line), false) = (thread.line, thread.outdated) {
        ThreadPlace::Line {
            line,
            side: thread.side,
            label: None,
        }
    } else {
        let text = match thread.side {
            Side::Right => head_text,
            Side::Left => base_text,
        };
        match outdated_line(thread, text) {
            Some(place) => place,
            None => ThreadPlace::FileTop {
                quote: thread.diff_hunk.clone(),
            },
        }
    };
    ThreadAnchor { path, place }
}

/// Anchors every thread of a slice, in order: one anchor per thread. `lookup` gives a thread's
/// file in the diff and its texts at head and at the merge base.
pub fn anchor_threads<'a>(
    threads: &[Thread],
    lookup: impl Fn(&Thread) -> (Option<&'a PrFile>, &'a str, &'a str),
) -> Vec<ThreadAnchor> {
    threads
        .iter()
        .map(|thread| {
            let (file, head, base) = lookup(thread);
            anchor_thread(thread, file, head, base)
        })
        .collect()
}

/// The last [`HUNK_ANCHOR_LINES`] lines of the thread's diff hunk, found once in `text`: the line
/// of the hunk's last line.
fn outdated_line(thread: &Thread, text: &str) -> Option<ThreadPlace> {
    let keep = match thread.side {
        Side::Right => '+',
        Side::Left => '-',
    };
    let code: Vec<&str> = thread
        .diff_hunk
        .lines()
        .filter(|line| !line.starts_with("@@") && !line.starts_with('\\'))
        .filter_map(|line| match line.chars().next() {
            Some(' ') | None => Some(line.get(1..).unwrap_or_default()),
            Some(c) if c == keep => line.get(1..),
            _ => None,
        })
        .collect();
    let tail = code.get(code.len().saturating_sub(HUNK_ANCHOR_LINES)..)?;
    let first = find_once(tail, text)?;
    let label = match thread.original_line.or(thread.line) {
        Some(n) => format!("outdated, originally line {n}"),
        None => "outdated".to_string(),
    };
    Some(ThreadPlace::Line {
        line: to_line(first + tail.len()),
        side: thread.side,
        label: Some(label),
    })
}

/// The notes folded into a submit body.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct FoldedNotes {
    /// One line per note, to append to the body: `` `path:line`: text ``.
    pub lines: Vec<String>,
}

impl FoldedNotes {
    pub fn count(&self) -> usize {
        self.lines.len()
    }

    /// The notice the submit step shows, or `None` when nothing is folded.
    pub fn notice(&self) -> Option<String> {
        match self.count() {
            0 => None,
            1 => Some("1 note will be added to the summary".to_string()),
            n => Some(format!("{n} notes will be added to the summary")),
        }
    }
}

/// The line notes that cannot be posted on a line because it left the diff (the note is stale, or
/// its file is not among `files`), as lines for the submit body. Posted, posting and discarded
/// notes and pull request notes are left out. Writes nothing.
pub fn fold_into_body(notes: &[Note], files: &[PrFile]) -> FoldedNotes {
    let lines = notes
        .iter()
        .filter_map(|note| {
            let NoteAnchor::Line { path, line, .. } = note.anchor() else {
                return None;
            };
            let status = effective_status(note);
            let left_diff = match status {
                NoteStatus::Stale => true,
                NoteStatus::Draft | NoteStatus::Checked => !files
                    .iter()
                    .any(|f| f.path == *path || f.old_path.as_deref() == Some(path.as_str())),
                _ => false,
            };
            left_diff.then(|| {
                let text = note.body().lines().collect::<Vec<_>>().join(" ");
                format!("`{path}:{line}`: {text}")
            })
        })
        .collect();
    FoldedNotes { lines }
}
