//! Finding a session id in an agent's own files. The scans read file names and times; they never
//! keep or return anything else, and they never touch a process.

use std::collections::BTreeSet;
use std::fs;
use std::path::Path;
use std::time::SystemTime;

/// What `capture_session_id` is asked.
///
/// These functions keep no state: `claimed` must be up to date before every ask. The match is the
/// newest unclaimed transcript created since the launch.
#[derive(Clone, Copy, Debug)]
pub struct CaptureQuery<'a> {
    /// The bongos chat id.
    pub chat_id: &'a str,
    pub cwd: &'a Path,
    /// The launch time: only files created at or after it count.
    pub since: SystemTime,
    /// Session ids that other chat records already hold.
    pub claimed: &'a BTreeSet<String>,
    /// The home directory the agents keep their files under.
    pub home: &'a Path,
}

pub(crate) struct Candidate {
    pub id: String,
    pub created: SystemTime,
}

pub(crate) fn created_at(path: &Path) -> Option<SystemTime> {
    let meta = fs::metadata(path).ok()?;
    meta.created().or_else(|_| meta.modified()).ok()
}

/// A UUID in its 36 character form.
pub(crate) fn is_uuid(text: &str) -> bool {
    text.len() == 36
        && text.char_indices().all(|(index, c)| match index {
            8 | 13 | 18 | 23 => c == '-',
            _ => c.is_ascii_hexdigit(),
        })
}

/// The newest candidate by creation time.
pub(crate) fn pick_newest(candidates: Vec<Candidate>) -> Option<String> {
    candidates
        .into_iter()
        .max_by_key(|candidate| candidate.created)
        .map(|candidate| candidate.id)
}
