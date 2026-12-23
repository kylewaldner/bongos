use crate::setup::*;

fn write(target: Target, path: &str, change: FileChange) -> PlannedWrite {
    PlannedWrite {
        target,
        path: path.to_string(),
        change,
    }
}

#[test]
fn files_are_listed_per_repository_in_order_of_first_appearance() {
    let listing = SetupListing {
        writes: vec![
            write(Target::WorkflowHost, "a.yml", FileChange::New),
            write(Target::ProjectRepository, "p.toml", FileChange::Changed),
            write(Target::WorkflowHost, "b.yml", FileChange::Unchanged),
        ],
    };
    assert!(!listing.nothing_to_change());
    assert_eq!(
        listing.lines(),
        vec![
            "workflow host: a.yml (new)",
            "workflow host: b.yml (unchanged)",
            "project repository: p.toml (changed)",
        ]
    );
}

#[test]
fn nothing_to_change_is_one_line() {
    assert_eq!(SetupListing::default().lines(), vec!["Nothing to change."]);
    let listing = SetupListing {
        writes: vec![write(Target::WorkflowHost, "a.yml", FileChange::Unchanged)],
    };
    assert!(listing.nothing_to_change());
    assert_eq!(listing.lines(), vec!["Nothing to change."]);
}

#[test]
fn exit_classes_have_their_codes() {
    let classes = [
        (ExitClass::Done, 0),
        (ExitClass::Refused, 1),
        (ExitClass::Usage, 2),
        (ExitClass::Host, 3),
        (ExitClass::Pending, 5),
    ];
    for (class, code) in classes {
        assert_eq!(class.code(), code);
        assert_eq!(ExitClass::from_code(code), Some(class));
    }
    assert_eq!(ExitClass::from_code(4), None);
}

#[test]
fn protected_verbs_have_words() {
    assert_eq!(ProtectedVerb::Enable.as_word(), "enable");
    assert_eq!(ProtectedVerb::Disable.as_word(), "disable");
    assert_eq!(ProtectedVerb::Regenerate.as_word(), "regenerate");
}

#[test]
fn an_edited_file_and_a_kept_file_are_not_unchanged() {
    for change in [FileChange::EditedByHand, FileChange::Kept] {
        let listing = SetupListing {
            writes: vec![write(Target::WorkflowHost, "a.yml", change)],
        };
        assert!(!listing.nothing_to_change());
    }
    let listing = SetupListing {
        writes: vec![
            write(Target::WorkflowHost, "a.yml", FileChange::EditedByHand),
            write(Target::WorkflowHost, "old.yml", FileChange::Kept),
        ],
    };
    assert_eq!(
        listing.lines(),
        vec![
            "workflow host: a.yml (edited by hand)",
            "workflow host: old.yml (kept; use github: regenerate workflows in a window, or edit by hand)",
        ]
    );
}

#[test]
fn a_failed_read_is_a_line_with_its_error_and_never_nothing_to_change() {
    let listing = SetupListing {
        writes: vec![
            write(Target::WorkflowHost, "a.yml", FileChange::Unchanged),
            write(
                Target::ProjectRepository,
                "b.yml",
                FileChange::ReadFailed("offline".into()),
            ),
        ],
    };
    assert!(!listing.nothing_to_change());
    assert_eq!(
        listing.lines(),
        vec![
            "workflow host: a.yml (unchanged)",
            "project repository: b.yml (read failed: offline)",
        ]
    );
}
