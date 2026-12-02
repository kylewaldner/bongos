use std::time::{Duration, SystemTime};

use crate::{Entry, Listing, NoteKind, PrefixChoice, Scope, ScopeListing, rows};

fn base() -> SystemTime {
    SystemTime::UNIX_EPOCH + Duration::from_secs(1_800_000_000)
}

fn entry(path: &str, title: &str, age_hours: u64) -> Entry {
    Entry {
        path: path.to_string(),
        group: None,
        title: title.to_string(),
        kind: NoteKind::Text,
        modified: base() - Duration::from_secs(age_hours * 3600),
        is_default: false,
        locked: false,
    }
}

fn listings() -> Vec<ScopeListing> {
    let mut default = entry("notes/task.md", "Task notes", 5);
    default.is_default = true;
    let mut locked = entry("notes/secret.md", "Secret", 1);
    locked.locked = true;
    let mut grouped = entry("notes/design/a.md", "Layout", 30);
    grouped.group = Some("design".to_string());
    vec![
        ScopeListing {
            scope: Scope::OtherProject {
                title: "Elsewhere".to_string(),
            },
            archived: false,
            listing: Listing {
                entries: vec![entry("notes/o.md", "Other", 0)],
            },
        },
        ScopeListing {
            scope: Scope::Project,
            archived: true,
            listing: Listing {
                entries: vec![entry("notes/p.md", "Project doc", 2)],
            },
        },
        ScopeListing {
            scope: Scope::Task,
            archived: false,
            listing: Listing {
                entries: vec![default, locked, grouped],
            },
        },
    ]
}

fn paths(found: &[crate::Row]) -> Vec<&str> {
    found.iter().map(|row| row.path.as_str()).collect()
}

#[test]
fn rows_order_scopes_then_newest_first() {
    let found = rows(&listings(), PrefixChoice::All, "", base(), 0);
    assert_eq!(
        paths(&found),
        [
            "notes/secret.md",
            "notes/task.md",
            "notes/design/a.md",
            "notes/p.md",
            "notes/o.md"
        ]
    );
    assert_eq!(found[2].primary, "design / Layout");
    assert_eq!(found[2].secondary, "task · Yesterday");
    assert_eq!(found[3].secondary, "project archived · 06:00");
    assert_eq!(found[4].secondary, "Elsewhere · 08:00");
    assert!(found[0].locked && found[1].default);
    assert_eq!(found[1].kind, "text");
    let task_only = rows(&listings(), PrefixChoice::TaskOnly, "", base(), 0);
    assert_eq!(task_only.len(), 3);
    let project_only = rows(&listings(), PrefixChoice::ProjectOnly, "", base(), 0);
    assert_eq!(paths(&project_only), ["notes/p.md"]);
}

#[test]
fn rows_filter_by_words_and_flags() {
    let all = listings();
    let run = |filter: &str| paths(&rows(&all, PrefixChoice::All, filter, base(), 0)).len();
    let names = |filter: &str| {
        rows(&all, PrefixChoice::All, filter, base(), 0)
            .into_iter()
            .map(|row| row.path)
            .collect::<Vec<_>>()
    };
    assert_eq!(names("locked"), ["notes/secret.md"]);
    assert_eq!(names("archived"), ["notes/p.md"]);
    assert_eq!(names("DEFAULT"), ["notes/task.md"]);
    assert_eq!(names("elsewhere"), ["notes/o.md"]);
    assert_eq!(names("task notes"), ["notes/task.md"]);
    assert_eq!(names("design layout"), ["notes/design/a.md"]);
    assert_eq!(names("locked archived"), Vec::<String>::new());
    assert_eq!(run("text"), 5);
}
