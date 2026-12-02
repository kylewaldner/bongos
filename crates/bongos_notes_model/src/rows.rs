//! The rows of a notes picker.

use std::time::SystemTime;

use crate::dates::format_modified;
use crate::scan::Listing;

/// Which scope a listing belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Scope {
    Task,
    Project,
    /// A project other than the focused one, shown by its title.
    OtherProject {
        title: String,
    },
}

/// A listing tagged with its scope. `archived` is set by the caller, since it comes from the
/// scope's state, not from the notes folder.
#[derive(Clone, Debug)]
pub struct ScopeListing {
    pub scope: Scope,
    pub archived: bool,
    pub listing: Listing,
}

/// Which scopes the picker shows.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrefixChoice {
    /// The task, the project and other projects.
    All,
    TaskOnly,
    ProjectOnly,
}

/// One picker row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Row {
    /// The note's `notes/...` path.
    pub path: String,
    /// The title, prefixed `<group> / ` for a note in a subfolder.
    pub primary: String,
    /// The scope word, ` archived` when it applies, and the modified date.
    pub secondary: String,
    pub kind: String,
    pub default: bool,
    pub locked: bool,
}

/// Builds the rows for `listings`: the task scope first, then the project, then other projects,
/// each newest first. `filter` is whitespace-separated words; each must be contained, ignoring
/// case, in the row's title, scope word, kind word, or one of `locked`, `archived` and
/// `default` that applies to the row. `choice` limits the scopes. `offset_secs` is the local
/// UTC offset used to word the dates.
pub fn rows(
    listings: &[ScopeListing],
    choice: PrefixChoice,
    filter: &str,
    now: SystemTime,
    offset_secs: i32,
) -> Vec<Row> {
    let terms: Vec<String> = filter.split_whitespace().map(str::to_lowercase).collect();
    let mut found: Vec<(usize, SystemTime, Row)> = Vec::new();
    for scoped in listings {
        let (rank, word) = match (&scoped.scope, choice) {
            (Scope::Task, PrefixChoice::All | PrefixChoice::TaskOnly) => (0, "task".to_string()),
            (Scope::Project, PrefixChoice::All | PrefixChoice::ProjectOnly) => {
                (1, "project".to_string())
            }
            (Scope::OtherProject { title }, PrefixChoice::All) => (2, title.clone()),
            _ => continue,
        };
        for entry in &scoped.listing.entries {
            let primary = match &entry.group {
                Some(group) => format!("{group} / {}", entry.title),
                None => entry.title.clone(),
            };
            let kind = entry.kind.word().to_string();
            let mut words = vec![
                primary.to_lowercase(),
                word.to_lowercase(),
                kind.to_lowercase(),
            ];
            if entry.locked {
                words.push("locked".into());
            }
            if scoped.archived {
                words.push("archived".into());
            }
            if entry.is_default {
                words.push("default".into());
            }
            if !terms
                .iter()
                .all(|term| words.iter().any(|word| word.contains(term.as_str())))
            {
                continue;
            }
            let archived = if scoped.archived { " archived" } else { "" };
            found.push((
                rank,
                entry.modified,
                Row {
                    path: entry.path.clone(),
                    primary,
                    secondary: format!(
                        "{word}{archived} · {}",
                        format_modified(entry.modified, now, offset_secs)
                    ),
                    kind,
                    default: entry.is_default,
                    locked: entry.locked,
                },
            ));
        }
    }
    found.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then(b.1.cmp(&a.1))
            .then(a.2.path.cmp(&b.2.path))
    });
    found.into_iter().map(|(_, _, row)| row).collect()
}
