//! The watch for proposal files. The store already watches the `diagrams` directory of a task and
//! reads it again after a change; a proposal (`diagrams/<slug>.proposed.json`, see
//! [`crate::proposals`]) is no canvas, so the store also takes a [`Stamp`] of each one on every
//! read and tells the open tabs when the stamps differ, which makes a tab read its proposal again.

use std::path::Path;
use std::time::SystemTime;

use gpui::App;

use crate::proposals::slug_of_proposal;
use crate::store::disk::diagrams_dir;

/// What a proposal file looked like when last seen: its slug, size and modification time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Stamp {
    pub slug: String,
    pub len: u64,
    pub modified: Option<SystemTime>,
}

/// The stamp of every proposal file in the `diagrams` directory of the task in `task_dir`, sorted
/// by slug. A missing or unreadable directory has none.
pub fn stamps(task_dir: &Path) -> Vec<Stamp> {
    let Ok(entries) = std::fs::read_dir(diagrams_dir(task_dir)) else {
        return Vec::new();
    };
    let mut found: Vec<Stamp> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name();
            let slug = slug_of_proposal(name.to_str()?)?.to_string();
            let meta = std::fs::symlink_metadata(entry.path()).ok()?;
            Some(Stamp {
                slug,
                len: meta.len(),
                modified: meta.modified().ok(),
            })
        })
        .collect();
    found.sort_by(|a, b| a.slug.cmp(&b.slug));
    found
}

/// Registers this part of diagrams; nothing to register: the store takes the stamps.
pub fn register(_cx: &mut App) {}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn stamps_list_proposal_files_only_and_change_with_their_content() {
        let temp = TempDir::new().unwrap();
        let dir = diagrams_dir(temp.path());
        assert!(stamps(temp.path()).is_empty(), "no directory, no stamps");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join("flow.canvas"), "{}").unwrap();
        std::fs::write(dir.join(".flow.proposed.json"), "{}").unwrap();
        assert!(stamps(temp.path()).is_empty(), "a canvas is not a proposal");

        std::fs::write(dir.join("flow.proposed.json"), "{}").unwrap();
        let first = stamps(temp.path());
        assert_eq!(first.len(), 1);
        assert_eq!(first[0].slug, "flow");
        std::fs::write(dir.join("flow.proposed.json"), "{\"a\": 1}").unwrap();
        assert_ne!(stamps(temp.path()), first, "a longer file is another stamp");
    }
}
