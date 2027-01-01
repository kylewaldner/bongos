use std::path::Path;

use bongos_project_repo::{CheckOutcome, CheckPhase, LandingCheck as _};
use bongos_project_repo_model::{ChangeSummary, CompatibilityMark, FileChange};
use tempfile::TempDir;

use crate::compatibility_mark::{COMPATIBILITY_MARK_CHECK, CompatibilityMarkCheck};
use crate::heal::heal_approval::Switch;

/// A checkout with `files` (relative to `definitions/`).
fn checkout(files: &[(&str, &str)]) -> TempDir {
    let root = TempDir::new().unwrap();
    for (path, text) in files {
        let path = root.path().join("definitions").join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    root
}

fn summary(paths: &[&str]) -> ChangeSummary {
    ChangeSummary {
        files: paths
            .iter()
            .map(|path| (path.to_string(), FileChange::Modified))
            .collect(),
        ..ChangeSummary::default()
    }
}

fn safe() -> CompatibilityMark {
    CompatibilityMark {
        safe: true,
        reason: "nothing a lane reads".to_string(),
    }
}

fn stop() -> CompatibilityMark {
    CompatibilityMark {
        safe: false,
        reason: "the lanes read it".to_string(),
    }
}

fn judge(
    on: bool,
    master: &Path,
    change: &Path,
    paths: &[&str],
    mark: Option<&CompatibilityMark>,
) -> CheckOutcome {
    CompatibilityMarkCheck::new(Switch::new(on)).judge(master, change, &summary(paths), mark)
}

const REFUSAL_TAIL: &str = "; it cannot be marked safe to run beside the old version. Remove the mark; it will need every lane stopped";

#[test]
fn the_compatibility_mark_check_is_named_and_runs_in_the_queue() {
    let check = CompatibilityMarkCheck::new(Switch::new(true));
    assert_eq!(check.name(), COMPATIBILITY_MARK_CHECK);
    assert_eq!(check.name(), "compatibility-mark");
    assert_eq!(check.phase(), CheckPhase::InQueue);
    assert!(check.applies(&summary(&["lanes/lanes.toml"])));
    assert!(!CompatibilityMarkCheck::new(Switch::new(false)).applies(&summary(&["x"])));
}

#[test]
fn a_safe_mark_on_a_lane_file_is_refused_and_an_unmarked_one_passes() {
    let master = checkout(&[("lanes/lanes.toml", "[lanes.a]\n")]);
    let change = checkout(&[("lanes/lanes.toml", "[lanes.b]\n")]);
    let paths = ["lanes/lanes.toml"];
    assert_eq!(
        judge(true, master.path(), change.path(), &paths, Some(&safe())),
        CheckOutcome::fail(format!(
            "this change touches lanes/lanes.toml (lane files){REFUSAL_TAIL}"
        ))
    );
    assert_eq!(
        judge(true, master.path(), change.path(), &paths, None),
        CheckOutcome::Pass
    );
    assert_eq!(
        judge(true, master.path(), change.path(), &paths, Some(&stop())),
        CheckOutcome::Pass
    );
}

#[test]
fn a_safe_mark_on_a_shared_path_is_refused_with_the_glob() {
    let declaration = "shared = [\"state/format.toml\"]\n";
    let master = checkout(&[
        ("supervision/compatibility.toml", declaration),
        ("state/format.toml", "version = 1\n"),
    ]);
    let change = checkout(&[
        ("supervision/compatibility.toml", declaration),
        ("state/format.toml", "version = 2\n"),
    ]);
    let paths = ["state/format.toml"];
    assert_eq!(
        judge(true, master.path(), change.path(), &paths, Some(&safe())),
        CheckOutcome::fail(format!(
            "this change touches state/format.toml (shared by every lane: state/format.toml){REFUSAL_TAIL}"
        ))
    );
    assert_eq!(
        judge(true, master.path(), change.path(), &paths, None),
        CheckOutcome::Pass
    );
}

#[test]
fn a_change_that_unshares_a_path_cannot_mark_itself_safe() {
    let master = checkout(&[
        (
            "supervision/compatibility.toml",
            "shared = [\"state/**\"]\n",
        ),
        ("state/format.toml", "version = 1\n"),
    ]);
    let change = checkout(&[
        ("supervision/compatibility.toml", "shared = []\n"),
        ("state/format.toml", "version = 2\n"),
    ]);
    let outcome = judge(
        true,
        master.path(),
        change.path(),
        &["supervision/compatibility.toml", "state/format.toml"],
        Some(&safe()),
    );
    assert!(
        outcome
            .message()
            .is_some_and(|message| message.starts_with("this change touches state/format.toml")),
        "{outcome:?}"
    );
}

#[test]
fn a_safe_mark_on_a_change_with_nothing_never_safe_passes() {
    let master = checkout(&[("workflows/build/prompts/fix.md", "old\n")]);
    let change = checkout(&[("workflows/build/prompts/fix.md", "new\n")]);
    assert_eq!(
        judge(
            true,
            master.path(),
            change.path(),
            &["workflows/build/prompts/fix.md"],
            Some(&safe())
        ),
        CheckOutcome::Pass
    );
}

#[test]
fn the_compatibility_mark_check_passes_while_supervision_is_off() {
    let master = checkout(&[("lanes/lanes.toml", "[lanes.a]\n")]);
    let change = checkout(&[("lanes/lanes.toml", "[lanes.b]\n")]);
    assert_eq!(
        judge(
            false,
            master.path(),
            change.path(),
            &["lanes/lanes.toml"],
            Some(&safe())
        ),
        CheckOutcome::Pass
    );
}
