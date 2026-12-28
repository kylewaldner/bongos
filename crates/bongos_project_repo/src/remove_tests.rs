use std::path::PathBuf;

use crate::{
    Location, LostItem, LostKind, Part, PartAction, PartKind, Refusal, RemovePlan, RemoveReport,
    fingerprint, render_listing, render_report,
};

fn plan() -> RemovePlan {
    let folder = PathBuf::from("/data/projects/notes");
    let location = Location {
        id: "notes".to_string(),
        repository: folder.join("repository"),
        working_copies: folder.join("working-copies"),
        state: folder.join("state"),
        files: folder.join("files"),
        folder: folder.clone(),
        remote: None,
        converted_from: None,
    };
    let part = |kind, path: &PathBuf, size, present, action| Part {
        kind,
        path: path.clone(),
        size,
        present,
        action,
    };
    let parts = vec![
        part(
            PartKind::State,
            &location.state,
            Some(2048),
            true,
            PartAction::Delete,
        ),
        part(
            PartKind::WorkingCopies,
            &location.working_copies,
            None,
            false,
            PartAction::Delete,
        ),
        part(
            PartKind::Repository,
            &location.repository,
            Some(3 * 1024 * 1024),
            true,
            PartAction::Keep,
        ),
        part(
            PartKind::Files,
            &location.files,
            Some(10),
            true,
            PartAction::Keep,
        ),
    ];
    let fingerprint = fingerprint(&parts, &[], &[]);
    RemovePlan {
        location,
        title: "Notes".to_string(),
        parts,
        refusals: Vec::new(),
        lost: Vec::new(),
        skipped_checks: Vec::new(),
        counts: vec![
            ("open inbox items".to_string(), 3),
            ("pins".to_string(), 0),
            ("chats".to_string(), 2),
        ],
        authority_note: None,
        hosted_lanes: false,
        oneoffs: false,
        fingerprint,
    }
}

#[test]
fn the_listing_of_a_default_plan() {
    assert_eq!(
        render_listing(&plan()),
        "Remove Notes (id notes)\n\
         Delete:\n\
         \x20 /data/projects/notes/state (2.0 KB)\n\
         \x20 /data/projects/notes/working-copies (already missing)\n\
         Keep:\n\
         \x20 /data/projects/notes/repository\n\
         \x20 /data/projects/notes/files\n\
         Forget: the registration of notes in project-repositories.toml\n\
         3 open inbox items, 2 chats\n\
         To hide the project and keep everything, use project: archive.\n\
         This cannot be undone. Deleted files are gone; the registration can be made again by \
         adding the project.\n"
    );
}

#[test]
fn the_listing_with_github_one_offs_refusals_and_lost_work() {
    let mut plan = plan();
    plan.counts.clear();
    plan.authority_note = Some("me/notes".to_string());
    plan.hosted_lanes = true;
    plan.oneoffs = true;
    plan.refusals = vec![
        Refusal::Unpushed {
            branch: "main".to_string(),
            count: 1,
        },
        Refusal::LiveHost {
            pid: 42,
            window: true,
        },
    ];
    plan.lost = vec![
        LostItem {
            kind: LostKind::WorkingCopy,
            name: "fix-typo".to_string(),
            commits: 2,
        },
        LostItem {
            kind: LostKind::Branch,
            name: "main".to_string(),
            commits: 1,
        },
    ];
    plan.skipped_checks = vec!["buffers: no window is open".to_string()];
    assert_eq!(
        render_listing(&plan),
        "Remove Notes (id notes)\n\
         Delete:\n\
         \x20 /data/projects/notes/state (2.0 KB)\n\
         \x20 /data/projects/notes/working-copies (already missing)\n\
         Keep:\n\
         \x20 /data/projects/notes/repository\n\
         \x20 /data/projects/notes/files\n\
         Forget: the registration of notes in project-repositories.toml\n\
         The project on GitHub (`me/notes`) and its state refs are not touched; this \
         machine's copy and registration are.\n\
         Hosted jobs keep running on GitHub.\n\
         This is the one-offs project; the next one-off makes a new, empty one-offs project.\n\
         To hide the project and keep everything, use project: archive.\n\
         Refused: The branch main has 1 commit not pushed. Push the branch. (discard goes ahead \
         anyway)\n\
         Refused: The project is open in a window (process 42). Close the host (the window or \
         process holding the project) first.\n\
         Lost:\n\
         \x20 working copy fix-typo (2 commits)\n\
         \x20 branch main (1 commit)\n\
         Skipped check: buffers: no window is open\n\
         This cannot be undone. Deleted files are gone; the registration can be made again by \
         adding the project.\n"
    );
}

#[test]
fn only_lost_work_refusals_can_be_overridden() {
    let path = PathBuf::from("/p");
    let cases = [
        (Refusal::Running(vec!["run 1".to_string()]), false),
        (
            Refusal::LiveHost {
                pid: 1,
                window: false,
            },
            false,
        ),
        (
            Refusal::UnlandedCopy {
                name: "c".to_string(),
                task: Some("t".to_string()),
                path: path.clone(),
            },
            true,
        ),
        (
            Refusal::Unpushed {
                branch: "b".to_string(),
                count: 2,
            },
            true,
        ),
        (Refusal::UnsavedBuffer(path.clone()), true),
        (
            Refusal::Unsafe {
                path,
                reason: "outside the project".to_string(),
            },
            false,
        ),
        (
            Refusal::CheckFailed {
                check: "unpushed commits".to_string(),
                error: "git failed".to_string(),
            },
            false,
        ),
    ];
    for (refusal, overridable) in cases {
        assert_eq!(refusal.overridable(), overridable, "{refusal:?}");
        assert!(!refusal.how_to_clear().is_empty());
    }
}

#[test]
fn the_report_of_a_partial_failure() {
    let report = RemoveReport {
        removed: false,
        deleted: vec![PathBuf::from("/p/state")],
        missing: vec![PathBuf::from("/p/working-copies")],
        not_deleted: vec![(PathBuf::from("/p/files"), "permission denied".to_string())],
        kept: vec![PathBuf::from("/p/repository")],
        error: None,
    };
    assert_eq!(
        render_report("Notes", &report),
        "Remove did not finish.\n\
         Deleted: /p/state\n\
         Already missing: /p/working-copies\n\
         Not deleted: /p/files: permission denied\n\
         Kept: /p/repository\n\
         The registration was kept.\n\
         Run remove again to finish.\n"
    );

    let done = RemoveReport {
        removed: true,
        deleted: vec![PathBuf::from("/p/state")],
        kept: vec![PathBuf::from("/p/repository")],
        ..RemoveReport::default()
    };
    assert_eq!(
        render_report("Notes", &done),
        "Removed project Notes\nDeleted: /p/state\nKept: /p/repository\n"
    );
}

#[test]
fn the_fingerprint_follows_the_plan() {
    let plan = plan();
    assert_eq!(fingerprint(&plan.parts, &[], &[]), plan.fingerprint);
    let refusals = [Refusal::UnsavedBuffer(PathBuf::from("/p/a"))];
    assert_ne!(fingerprint(&plan.parts, &refusals, &[]), plan.fingerprint);
}
