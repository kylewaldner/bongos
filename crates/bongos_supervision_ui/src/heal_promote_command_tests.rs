//! Tests of the pieces of the `heal: promote` action, over temporary folders.

use std::fs;
use std::path::Path;

use bongos_supervision_model::FileSet;
use bongos_supervision_model::heal::HealLogRow;
use bongos_workflow_model::{Layer, LayerDirs};
use tempfile::TempDir;

use crate::heal_promote_command::{
    COPY_QUESTION, copy_diff, copy_diff_path, heal_in_front, parse_choice, parse_yes,
    promote_heal_of, read_tree, run_promote,
};
use bongos_supervision::heal::heal_promote::{PromoteChoice, PromoteOutcome};

fn landed(workflow: &str, commit: &str) -> HealLogRow {
    HealLogRow {
        workflow: workflow.to_string(),
        outcome: "landed".to_string(),
        action: "revise".to_string(),
        commit: Some(commit.to_string()),
        ..HealLogRow::default()
    }
}

fn definition(root: &Path, dir: &str, name: &str, extra: &str) {
    let folder = root.join(dir);
    fs::create_dir_all(&folder).unwrap();
    fs::write(
        folder.join("workflow.toml"),
        format!("name = \"{name}\"\n{extra}"),
    )
    .unwrap();
}

#[test]
fn the_heal_in_front_is_the_newest_landed_one() {
    let mut proposal = landed("b", "2222222222");
    proposal.outcome = "proposal".to_string();
    let log = vec![
        (1, landed("a", "1111111111")),
        (3, landed("c", "3333333333")),
        (2, proposal),
    ];
    assert_eq!(heal_in_front(&log).unwrap().workflow, "c");
    assert!(heal_in_front(&log[2..]).is_none());
    assert!(heal_in_front(&[]).is_none());
}

#[test]
fn the_answer_is_copy_or_patch() {
    assert_eq!(parse_choice(" Copy "), Some(PromoteChoice::Copy));
    assert_eq!(parse_choice("p"), Some(PromoteChoice::Patch));
    assert_eq!(parse_choice("maybe"), None);
}

#[test]
fn the_layer_is_where_the_workflow_came_from_outside_the_project() {
    let dir = TempDir::new().unwrap();
    let shipped = dir.path().join("shipped");
    let profile = dir.path().join("profile");
    definition(&shipped, "build", "build", "");
    definition(&shipped, "ship", "ship", "");
    definition(&profile, "ship-mine", "ship", "");
    let dirs = LayerDirs {
        shipped: Some(shipped),
        profile: Some(profile),
        project: Some(dir.path().join("project")),
    };
    let (build, folder) = promote_heal_of(&landed("build", "abcdef0123456"), &dirs);
    assert_eq!((build.layer, folder.as_str()), (Layer::Shipped, "build"));
    let (ship, folder) = promote_heal_of(&landed("ship", "abcdef0123456"), &dirs);
    assert_eq!((ship.layer, folder.as_str()), (Layer::Profile, "ship-mine"));
    let (own, _) = promote_heal_of(&landed("own", "abcdef0123456"), &dirs);
    assert_eq!(own.layer, Layer::Project);
}

#[test]
fn copy_writes_the_project_files_under_the_user_level_folder() {
    let dir = TempDir::new().unwrap();
    let shipped = dir.path().join("shipped");
    let profile = dir.path().join("profile");
    definition(&shipped, "build", "build", "");
    let dirs = LayerDirs {
        shipped: Some(shipped),
        profile: Some(profile.clone()),
        project: None,
    };
    let (heal, _) = promote_heal_of(&landed("build", "abcdef0123456"), &dirs);
    let project = FileSet::new([
        ("workflow.toml", "name = \"build\"\nhealed = true\n"),
        ("prompts/a.md", "hi\n"),
    ]);
    let (outcome, opened) = run_promote(
        &heal,
        project,
        &dirs,
        &dir.path().join("data"),
        PromoteChoice::Copy,
        true,
    )
    .unwrap();
    assert!(matches!(outcome, PromoteOutcome::Copied(files) if files.len() == 2));
    assert!(opened.is_none());
    assert_eq!(
        fs::read_to_string(profile.join("build/prompts/a.md")).unwrap(),
        "hi\n"
    );
    assert_eq!(read_tree(&profile.join("build")).paths().count(), 2);
}

#[test]
fn patch_writes_the_diff_against_the_shipped_default_and_opens_it() {
    let dir = TempDir::new().unwrap();
    let shipped = dir.path().join("shipped");
    definition(&shipped, "build", "build", "");
    let dirs = LayerDirs {
        shipped: Some(shipped),
        profile: None,
        project: None,
    };
    let (heal, _) = promote_heal_of(&landed("build", "abcdef0123456"), &dirs);
    let project = FileSet::new([("workflow.toml", "name = \"build\"\nhealed = true\n")]);
    let data = dir.path().join("data");
    let (outcome, opened) =
        run_promote(&heal, project, &dirs, &data, PromoteChoice::Patch, true).unwrap();
    let PromoteOutcome::Patched(file) = outcome else {
        panic!("expected a patch");
    };
    assert_eq!(opened.as_deref(), Some(file.as_path()));
    assert!(file.starts_with(&data));
    assert!(
        fs::read_to_string(&file)
            .unwrap()
            .contains("+healed = true")
    );
}

#[test]
fn a_project_workflow_is_not_offered() {
    let dir = TempDir::new().unwrap();
    let dirs = LayerDirs::default();
    let (heal, _) = promote_heal_of(&landed("own", "abcdef0123456"), &dirs);
    let (outcome, _) = run_promote(
        &heal,
        FileSet::default(),
        &dirs,
        dir.path(),
        PromoteChoice::Copy,
        true,
    )
    .unwrap();
    assert!(matches!(outcome, PromoteOutcome::NotOffered(_)));
}

#[test]
fn a_copy_shows_its_diff_and_writes_nothing_unless_the_person_says_yes() {
    let dir = TempDir::new().unwrap();
    let shipped = dir.path().join("shipped");
    let profile = dir.path().join("profile");
    definition(&shipped, "build", "build", "");
    let dirs = LayerDirs {
        shipped: Some(shipped),
        profile: Some(profile.clone()),
        project: None,
    };
    let (heal, _) = promote_heal_of(&landed("build", "abcdef0123456"), &dirs);
    let project = FileSet::new([("workflow.toml", "name = \"build\"\nhealed = true\n")]);

    let shown = copy_diff(&heal, &project, &dirs).unwrap();
    assert!(shown.contains("+healed = true"), "{shown}");
    let data = dir.path().join("data");
    let path = copy_diff_path(&data, &heal);
    assert!(path.starts_with(&data));
    assert!(path.to_string_lossy().ends_with("build-abcdef01.copy.diff"));
    assert!(COPY_QUESTION.contains("yes or no"));
    assert_eq!(parse_yes(" Yes "), Some(true));
    assert_eq!(parse_yes("n"), Some(false));
    assert_eq!(parse_yes("copy"), None);

    let (outcome, _) = run_promote(
        &heal,
        project.clone(),
        &dirs,
        &data,
        PromoteChoice::Copy,
        false,
    )
    .unwrap();
    assert_eq!(outcome, PromoteOutcome::Declined);
    assert!(
        !profile.join("build").exists(),
        "a declined copy writes nothing"
    );

    let (outcome, _) =
        run_promote(&heal, project, &dirs, &data, PromoteChoice::Copy, true).unwrap();
    assert!(matches!(outcome, PromoteOutcome::Copied(files) if files.len() == 1));
}
