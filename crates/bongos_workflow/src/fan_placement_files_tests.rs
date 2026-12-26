//! The files of a placed key: the hosted branch's reports land in the run's folder after any
//! adoption and before the key's finish, checked again as the local collection would read them,
//! and the key's worktree is never read.

use std::fs;
use std::path::{Path, PathBuf};

use bongos_hosted::fan::FinishedFile;
use bongos_hosted_model::fan::FileReport;
use bongos_workflow_model::branch_files::FileDecl;
use bongos_workflow_model::{Event, FailureReason, Limits, NodeKey};
use serde_json::json;
use tempfile::TempDir;

use super::{FakePlacement, LimitGuard, RUN, each, events, runner, settle, spec};
use crate::branch_files::{hosted_collected, land};
use crate::fan_placement::FanNews;
use crate::runtime::Runtime;
use crate::runtime::fake::FakeRunner;

/// [`super::SPREAD`] with `each` declaring a report and optional notes.
fn with_files() -> String {
    let text = super::SPREAD.replace(
        "[nodes.each]\nkind = \"agent\"\n",
        "[nodes.each]\nkind = \"agent\"\nfiles = [\n  { name = \"report\", path = \"out/report.md\" },\n  \
         { name = \"notes\", path = \"out/notes.md\", optional = true, max_bytes = 16 },\n]\n",
    );
    assert_ne!(text, super::SPREAD);
    text
}

/// A report of `slot` with `body`, missing when it has none.
fn reported(slot: u8, name: &str, path: &str, body: Option<&str>) -> FinishedFile {
    FinishedFile {
        report: FileReport {
            slot,
            name: name.to_string(),
            path: path.to_string(),
            bytes: body.map_or(0, |body| body.len() as u64),
            missing: body.is_none(),
            sha256: String::new(),
            record: body.map(|_| format!("hosted/fan-req-0-r1-file-{slot}")),
        },
        body: body.map(str::to_string),
    }
}

fn both(report: &str, notes: Option<&str>) -> Vec<FinishedFile> {
    vec![
        reported(0, "report", "out/report.md", Some(report)),
        reported(1, "notes", "out/notes.md", notes),
    ]
}

fn finished_with(key: NodeKey, bundle: Option<&str>, files: Vec<FinishedFile>) -> FanNews {
    FanNews::Finished {
        run: RUN.to_string(),
        key,
        outcome: Ok(json!({ "summary": "from the branch" })),
        cost_usd: 0.0,
        elapsed_ms: 0,
        bundle: bundle.map(str::to_string),
        files,
    }
}

/// A runtime running [`with_files`] bound to a run folder under `root`, its fan placed.
fn placed(root: &Path, placement: &FakePlacement) -> Runtime<FakeRunner> {
    let mut runtime = Runtime::new(Limits::default(), runner());
    runtime.set_fan_placement(Box::new(placement.clone()));
    runtime.add(spec(root, &with_files())).unwrap();
    runtime.bind(RUN, crate::dispatch_tests::binding(root, "spread"));
    settle(&mut runtime);
    runtime
}

fn files_dir(root: &Path) -> PathBuf {
    root.join("task/runs/r/attempts/1/files/each")
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

/// The positions of `key`'s `FilesLanded` and `NodeFinished` in the log.
fn landings_and_finishes(events: &[Event], key: &NodeKey) -> (Vec<usize>, Vec<usize>) {
    let at = |landing: bool| {
        events
            .iter()
            .enumerate()
            .filter(|(_, event)| match event {
                Event::FilesLanded { key: of, .. } => landing && of == key,
                Event::NodeFinished { key: of, .. } => !landing && of == key,
                _ => false,
            })
            .map(|(at, _)| at)
            .collect()
    };
    (at(true), at(false))
}

fn failure_of(events: &[Event], key: &NodeKey) -> Option<FailureReason> {
    events.iter().find_map(|event| match event {
        Event::NodeFinished {
            key: of,
            failure: Some(failure),
            ..
        } if of == key => Some(failure.reason),
        _ => None,
    })
}

/// Writes `content` at `path` in the worktree a local run of branch `index` would read.
fn worktree_file(root: &Path, index: u32, path: &str, content: &str) {
    let path = crate::worktrees::branch_worktree_path(&root.join("wt"), "split", index).join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

#[test]
fn a_placed_keys_reported_files_land_just_before_its_finish() {
    let _limit = LimitGuard::none();
    let temp = TempDir::new().unwrap();
    let placement = FakePlacement::default();
    let mut runtime = placed(temp.path(), &placement);
    assert_eq!(
        placement.seam().specs[0].files["each"],
        vec!["report".to_string(), "notes".to_string()]
    );
    placement.tell(finished_with(each(1), None, both("one", Some("noted"))));
    settle(&mut runtime);

    let events = events(&runtime);
    let (landed, finished) = landings_and_finishes(&events, &each(1));
    assert_eq!(landed.len(), 1);
    assert_eq!(finished, vec![landed[0] + 1]);
    let Event::FilesLanded { files, round, .. } = &events[landed[0]] else {
        unreachable!()
    };
    assert_eq!(*round, 1);
    assert_eq!(files[0].bytes, 3);
    assert_eq!(files[0].sha256.len(), 64);
    assert_eq!(files[1].branch, Some(1));
    assert_eq!(read(&files_dir(temp.path()).join("1/report")), "one");
    assert_eq!(read(&files_dir(temp.path()).join("1/notes")), "noted");
}

#[test]
fn a_placed_key_lands_what_it_reported_and_never_reads_its_worktree() {
    let _limit = LimitGuard::none();
    let temp = TempDir::new().unwrap();
    worktree_file(temp.path(), 0, "out/report.md", "the local copy");
    let placement = FakePlacement::default();
    let mut runtime = placed(temp.path(), &placement);
    // Branch 2 has no worktree at all; a collect of it would fail.
    placement.tell(finished_with(each(0), None, both("hosted", None)));
    placement.tell(finished_with(each(2), None, both("two", None)));
    settle(&mut runtime);

    let events = events(&runtime);
    for index in [0, 2] {
        assert_eq!(failure_of(&events, &each(index)), None);
        assert_eq!(landings_and_finishes(&events, &each(index)).0.len(), 1);
    }
    assert_eq!(read(&files_dir(temp.path()).join("0/report")), "hosted");
    assert!(!files_dir(temp.path()).join("0/notes").exists());
    assert_eq!(read(&files_dir(temp.path()).join("2/report")), "two");
}

#[test]
fn fewer_reports_than_declared_files_fail_the_key_and_land_nothing() {
    let _limit = LimitGuard::none();
    let temp = TempDir::new().unwrap();
    // A retry runs here and reads its worktree, which has none of the files.
    let placement = FakePlacement::default();
    let mut runtime = placed(temp.path(), &placement);
    let one = vec![reported(0, "report", "out/report.md", Some("zero"))];
    placement.tell(finished_with(each(0), None, one));
    placement.tell(finished_with(each(1), None, Vec::new()));
    settle(&mut runtime);

    let events = events(&runtime);
    for index in [0, 1] {
        assert_eq!(
            failure_of(&events, &each(index)),
            Some(FailureReason::OutputFileInvalid)
        );
        assert!(landings_and_finishes(&events, &each(index)).0.is_empty());
    }
    assert!(!files_dir(temp.path()).join("0").exists());
    assert!(!files_dir(temp.path()).join("1").exists());
}

#[test]
fn a_landing_error_fails_the_placed_key_with_its_result_dropped() {
    let _limit = LimitGuard::none();
    let temp = TempDir::new().unwrap();
    let attempt = temp.path().join("task/runs/r/attempts/1");
    fs::create_dir_all(&attempt).unwrap();
    fs::write(attempt.join("files"), "in the way").unwrap();
    let placement = FakePlacement::default();
    let mut runtime = placed(temp.path(), &placement);
    placement.tell(finished_with(each(0), None, both("zero", None)));
    settle(&mut runtime);

    let events = events(&runtime);
    assert_eq!(
        failure_of(&events, &each(0)),
        Some(FailureReason::OutputFileInvalid)
    );
    assert!(landings_and_finishes(&events, &each(0)).0.is_empty());
    let dropped = events.iter().any(
        |event| matches!(event, Event::NodeFinished { key, result: None, .. } if *key == each(0)),
    );
    assert!(dropped, "the result is dropped");
}

#[test]
fn files_land_after_the_adoption_with_the_adopted_result() {
    let _limit = LimitGuard::none();
    let temp = TempDir::new().unwrap();
    let placement = FakePlacement::default();
    let mut runtime = placed(temp.path(), &placement);
    placement.tell(finished_with(each(0), Some("bundle-0"), both("zero", None)));
    settle(&mut runtime);
    assert!(
        !files_dir(temp.path()).join("0").exists(),
        "nothing lands before the adoption"
    );
    let adoptions = runtime.take_adoptions();
    assert_eq!(adoptions.len(), 1);
    runtime.adopted(&adoptions[0], Ok(json!({ "summary": "adopted" })));
    settle(&mut runtime);

    let events = events(&runtime);
    let (landed, finished) = landings_and_finishes(&events, &each(0));
    assert_eq!(landed.len(), 1);
    assert_eq!(finished, vec![landed[0] + 1]);
    assert_eq!(read(&files_dir(temp.path()).join("0/report")), "zero");
}

#[test]
fn a_crash_between_the_adoption_and_its_landing_lands_once_on_replay() {
    let _limit = LimitGuard::none();
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    let placement = FakePlacement::default();
    let mut runtime = placed(root, &placement);
    placement.tell(finished_with(
        each(2),
        Some("bundle-2"),
        both("two", Some("first")),
    ));
    settle(&mut runtime);
    assert_eq!(runtime.take_adoptions().len(), 1);
    // The adoption ran and its landing wrote part of the files, then the process died before
    // the landing and the finish were logged.
    let attempt = root.join("task/runs/r/attempts/1");
    let staging = files_dir(root).join(".staging-split-2-1");
    fs::create_dir_all(&staging).unwrap();
    fs::write(staging.join("report"), "half").unwrap();
    fs::write(files_dir(root).join(".round"), "1").unwrap();
    land(
        &attempt,
        &each(2),
        1,
        Some(2),
        &hosted_collected(&decls(), &both("stale", Some("stale"))).unwrap(),
    )
    .unwrap();
    drop(runtime);

    let mut reloaded = Runtime::new(Limits::default(), runner());
    reloaded.set_fan_placement(Box::new(placement.clone()));
    reloaded.load(spec(root, &with_files())).unwrap();
    reloaded.bind(RUN, crate::dispatch_tests::binding(root, "spread"));
    settle(&mut reloaded);
    assert!(
        landings_and_finishes(&events(&reloaded), &each(2))
            .1
            .is_empty()
    );
    placement.tell(finished_with(each(2), Some("bundle-2"), both("two", None)));
    placement.tell(finished_with(each(2), Some("bundle-2"), both("two", None)));
    settle(&mut reloaded);
    let adoptions = reloaded.take_adoptions();
    assert_eq!(adoptions.len(), 1, "adopted again exactly once");
    reloaded.adopted(&adoptions[0], Ok(json!({ "summary": "adopted" })));
    settle(&mut reloaded);

    let events = events(&reloaded);
    let (landed, finished) = landings_and_finishes(&events, &each(2));
    assert_eq!(landed.len(), 1, "landed once");
    assert_eq!(finished, vec![landed[0] + 1], "finished once, just after");
    assert_eq!(read(&files_dir(root).join("2/report")), "two");
    assert!(!files_dir(root).join("2/notes").exists());
    assert!(!staging.exists());
}

fn decls() -> Vec<FileDecl> {
    let definition = bongos_workflow_model::parse(&with_files()).unwrap();
    definition.node("each").unwrap().files.clone()
}

#[test]
fn hosted_reports_are_held_to_their_declared_size_and_name() {
    let decls = decls();
    let ok = hosted_collected(&decls, &both("fine", Some("small"))).unwrap();
    assert_eq!(ok[1].bytes, 5);
    assert_eq!(ok[1].text.as_deref(), Some("small"));

    let refused = |files: Vec<FinishedFile>, says: &str| {
        let error = hosted_collected(&decls, &files).unwrap_err();
        assert!(error.contains(says), "{error}");
    };
    // Above the notes' `max_bytes` of 16.
    refused(both("fine", Some(&"x".repeat(17))), "above max_bytes");
    // A name other than its slot declares, or the slots swapped.
    let mut renamed = both("fine", None);
    renamed[0].report.name = "other".to_string();
    refused(renamed, "report: slot 0 was reported as other");
    let mut swapped = both("fine", None);
    swapped.swap(0, 1);
    refused(swapped, "report: slot 0");
    let mut moved = both("fine", None);
    moved[0].report.path = "elsewhere.md".to_string();
    refused(moved, "at elsewhere.md");
    // A required file missing, a missing file with a body, a present one without.
    refused(
        vec![
            reported(0, "report", "out/report.md", None),
            reported(1, "notes", "out/notes.md", None),
        ],
        "missing and not marked optional",
    );
    let mut bodied = both("fine", None);
    bodied[1].body = Some("ghost".to_string());
    refused(bodied, "reported missing with a body");
    let mut bodiless = both("fine", None);
    bodiless[0].body = None;
    refused(bodiless, "reported with no body");
    // One report too many.
    let mut extra = both("fine", None);
    extra.push(reported(2, "more", "out/more.md", Some("x")));
    refused(extra, "3 of 2 declared files were reported");
}
