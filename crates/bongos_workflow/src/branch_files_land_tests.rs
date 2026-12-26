//! Landing declared branch files in the run's folder: [`land`] on its own, and the runtime
//! landing a finished try's files before its finish.

use std::fs;
use std::path::Path;

use bongos_workflow_model::branch_files::{CollectedFile, FileEntry};
use bongos_workflow_model::record::{EndState, Lifecycle};
use bongos_workflow_model::{Event, FailureReason, Limits, NodeKey, parse};
use serde_json::json;
use tempfile::TempDir;

use super::land;
use crate::runtime::fake::FakeRunner;
use crate::runtime::{RunSpec, Runtime};

const RUN: &str = "01890a5d-ac96-774b-bcce-b30200000001";

/// `split` lists three items; `each` runs once per item and `perf` once beside them, both
/// declaring files, and `gather` joins them.
const SIDED: &str = r#"
schema = 1
name = "spread"
start = "split"

[nodes.split]
kind = "agent"
output = { items = { type = "list", of = "text" } }
routes = [{ fan_out = { over = "items", to = "each", spread = true, beside = ["perf"] } }]

[nodes.each]
kind = "agent"
files = [
  { name = "report", path = "out/report.md" },
  { name = "notes", path = "out/notes.md", optional = true },
]
output = { summary = { type = "text" } }
routes = [{ to = "gather" }]

[nodes.perf]
kind = "agent"
retries = 0
files = [{ name = "timings", path = "perf/timings.txt", max_bytes = 64 }]
output = { summary = { type = "text" } }
routes = [{ to = "gather" }]

[nodes.gather]
kind = "agent"
join = { wait = "all" }
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

/// `split` fans `each` out over its items, and `check` after the join sends the run round again
/// while it says so.
const LOOPING: &str = r#"
schema = 1
name = "spread"
start = "split"

[nodes.split]
kind = "agent"
output = { items = { type = "list", of = "text" } }
routes = [{ fan_out = { over = "items", to = "each", spread = true } }]

[nodes.each]
kind = "agent"
files = [{ name = "report", path = "out/report.md" }]
output = { summary = { type = "text" } }
routes = [{ to = "gather" }]

[nodes.gather]
kind = "agent"
join = { wait = "all" }
output = { summary = { type = "text" } }
routes = [{ to = "check" }]

[nodes.check]
kind = "agent"
output = { status = { type = "choice", values = ["again", "ok"] } }
routes = [
  { when = { status = "again" }, to = "split", max_passes = 3 },
  { when = { status = "ok" }, to = "done" },
]

[ends.done]
kind = "success"
"#;

fn present(name: &str, text: &str) -> CollectedFile {
    CollectedFile {
        name: name.to_string(),
        path: format!("out/{name}"),
        bytes: text.len() as u64,
        missing: false,
        sha256: format!("sha-of-{text}"),
        text: Some(text.to_string()),
    }
}

fn absent(name: &str) -> CollectedFile {
    CollectedFile {
        name: name.to_string(),
        path: format!("out/{name}"),
        bytes: 0,
        missing: true,
        sha256: String::new(),
        text: None,
    }
}

fn item_key(node: &str, index: u32) -> NodeKey {
    NodeKey::new(node, 1).in_branch("split", index)
}

fn read(path: &Path) -> String {
    fs::read_to_string(path).unwrap_or_else(|error| panic!("{}: {error}", path.display()))
}

#[test]
fn land_creates_the_files_folder_with_the_first_landing() {
    let temp = TempDir::new().unwrap();
    let run_dir = temp.path();
    assert!(!run_dir.join("files").exists());

    let entries = land(
        run_dir,
        &item_key("perf", 3),
        1,
        None,
        &[present("timings", "fast")],
    )
    .unwrap();

    assert_eq!(read(&run_dir.join("files/perf/timings")), "fast");
    assert_eq!(read(&run_dir.join("files/perf/.round")), "1");
    assert_eq!(
        entries,
        vec![FileEntry {
            name: "timings".to_string(),
            path: "out/timings".to_string(),
            bytes: 4,
            missing: false,
            sha256: "sha-of-fast".to_string(),
            branch: None,
        }]
    );
}

#[test]
fn land_puts_an_item_branch_under_its_index() {
    let temp = TempDir::new().unwrap();
    let run_dir = temp.path();
    let entries = land(
        run_dir,
        &item_key("each", 2),
        1,
        Some(2),
        &[present("report", "two"), absent("notes")],
    )
    .unwrap();

    assert_eq!(read(&run_dir.join("files/each/2/report")), "two");
    assert!(!run_dir.join("files/each/2/notes").exists());
    assert_eq!(entries[0].branch, Some(2));
    assert!(entries[1].missing);
    assert_eq!(entries[1].bytes, 0);
    assert_eq!(entries[1].branch, Some(2));
}

#[test]
fn land_fails_when_the_files_folder_is_a_file() {
    let temp = TempDir::new().unwrap();
    fs::write(temp.path().join("files"), "not a folder").unwrap();
    let landed = land(
        temp.path(),
        &item_key("each", 0),
        1,
        Some(0),
        &[present("report", "zero")],
    );
    assert!(landed.is_err(), "{landed:?}");
}

#[test]
fn land_fails_when_a_target_cannot_be_replaced() {
    let temp = TempDir::new().unwrap();
    let folder = temp.path().join("files/perf");
    fs::create_dir_all(folder.join("timings/inside")).unwrap();
    fs::write(folder.join(".round"), "1").unwrap();
    let landed = land(
        temp.path(),
        &item_key("perf", 3),
        1,
        None,
        &[present("timings", "fast")],
    );
    assert!(landed.is_err(), "{landed:?}");
}

#[test]
fn land_refuses_a_name_that_is_not_one_plain_component() {
    let temp = TempDir::new().unwrap();
    for name in ["", ".round", "a/b", "..", "."] {
        let landed = land(
            temp.path(),
            &item_key("perf", 3),
            1,
            None,
            &[present(name, "x")],
        );
        assert!(landed.is_err(), "{name:?}: {landed:?}");
    }
}

#[test]
fn land_sweeps_leftover_old_and_staging_folders() {
    let temp = TempDir::new().unwrap();
    let files = temp.path().join("files");
    fs::create_dir_all(files.join(".old-each-1/0")).unwrap();
    fs::create_dir_all(files.join("each/.staging-split-0-1")).unwrap();
    fs::write(files.join("each/.staging-split-0-1/report"), "half").unwrap();
    fs::write(files.join("each/.round"), "1").unwrap();

    land(
        temp.path(),
        &item_key("each", 1),
        1,
        Some(1),
        &[present("report", "one")],
    )
    .unwrap();

    let mut names: Vec<String> = fs::read_dir(files.join("each"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .collect();
    names.sort();
    assert_eq!(names, vec![".round", "1"]);
    assert!(!files.join(".old-each-1").exists());
}

#[test]
fn land_clears_the_node_folder_only_for_a_higher_round() {
    let temp = TempDir::new().unwrap();
    let run_dir = temp.path();
    let folder = run_dir.join("files/each");
    let one = |index: u32, round: u32| {
        land(
            run_dir,
            &item_key("each", index),
            round,
            Some(index),
            &[present("report", &format!("{index} of {round}"))],
        )
        .unwrap();
    };

    one(0, 1);
    one(1, 1);
    assert!(folder.join("0/report").exists());
    assert!(folder.join("1/report").exists());

    one(0, 2);
    assert_eq!(read(&folder.join("0/report")), "0 of 2");
    assert!(!folder.join("1").exists());
    assert_eq!(read(&folder.join(".round")), "2");

    // A lower round never clears what a higher one landed.
    one(1, 1);
    assert!(folder.join("0/report").exists());
    assert_eq!(read(&folder.join(".round")), "2");

    // A folder without its marker is from an unknown round: it is cleared.
    fs::remove_file(folder.join(".round")).unwrap();
    one(2, 2);
    assert!(!folder.join("0").exists());
    assert!(folder.join("2/report").exists());
    assert_eq!(read(&folder.join(".round")), "2");
}

#[test]
fn land_removes_the_stale_file_of_a_missing_optional_file() {
    let temp = TempDir::new().unwrap();
    let run_dir = temp.path();
    let key = item_key("perf", 3);
    land(
        run_dir,
        &key,
        1,
        None,
        &[present("timings", "slow"), present("notes", "old")],
    )
    .unwrap();
    assert!(run_dir.join("files/perf/notes").exists());

    let entries = land(
        run_dir,
        &key,
        1,
        None,
        &[present("timings", "fast"), absent("notes")],
    )
    .unwrap();
    assert_eq!(read(&run_dir.join("files/perf/timings")), "fast");
    assert!(!run_dir.join("files/perf/notes").exists());
    assert!(entries[1].missing);

    // An item branch's folder is replaced whole.
    land(
        run_dir,
        &item_key("each", 0),
        1,
        Some(0),
        &[present("report", "a"), present("notes", "b")],
    )
    .unwrap();
    land(
        run_dir,
        &item_key("each", 0),
        1,
        Some(0),
        &[present("report", "c"), absent("notes")],
    )
    .unwrap();
    assert_eq!(read(&run_dir.join("files/each/0/report")), "c");
    assert!(!run_dir.join("files/each/0/notes").exists());
}

fn spec(root: &Path, text: &str, attempt: u32) -> RunSpec {
    RunSpec {
        id: RUN.to_string(),
        definition: parse(text).unwrap(),
        attempt_dir: root.join(format!("runs/{RUN}/attempts/{attempt}")),
        loop_bound: 5,
    }
}

fn runner() -> FakeRunner {
    let mut runner = FakeRunner::new();
    runner.auto_finish = true;
    runner
        .script("split", json!({ "items": ["a", "b", "c"] }))
        .script("each", json!({ "summary": "did it" }))
        .script("perf", json!({ "summary": "measured" }))
        .script("gather", json!({ "summary": "joined" }));
    runner
}

/// A runtime running `text` as run [`RUN`], bound to worktrees and a run folder under `root`.
fn runtime(root: &Path, text: &str, runner: FakeRunner) -> Runtime<FakeRunner> {
    let mut runtime = Runtime::new(Limits::default(), runner);
    runtime.add(spec(root, text, 1)).unwrap();
    runtime.bind(RUN, crate::dispatch_tests::binding(root, "spread"));
    runtime
}

fn settle(runtime: &mut Runtime<FakeRunner>) {
    for _ in 0..12 {
        runtime.tick();
    }
}

/// The attempt folder of [`crate::dispatch_tests::binding`], where its files land.
fn run_dir(root: &Path) -> std::path::PathBuf {
    root.join("task/runs/r/attempts/1")
}

/// Writes `content` at `path` in the worktree of branch `index` of `split`.
fn branch_file(root: &Path, index: u32, path: &str, content: &str) {
    let path = crate::worktrees::branch_worktree_path(&root.join("wt"), "split", index).join(path);
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, content).unwrap();
}

/// Every branch worktree of [`SIDED`] with its files: reports for the items, timings beside.
fn sided_trees(root: &Path) {
    for index in 0..3 {
        branch_file(root, index, "out/report.md", &format!("report {index}"));
    }
    branch_file(root, 3, "perf/timings.txt", "12ms");
}

fn landed(runtime: &Runtime<FakeRunner>) -> Vec<(NodeKey, u32, u32, Vec<FileEntry>)> {
    runtime
        .events(RUN)
        .unwrap()
        .iter()
        .filter_map(|event| match event {
            Event::FilesLanded {
                key,
                try_number,
                round,
                files,
            } => Some((key.clone(), *try_number, *round, files.clone())),
            _ => None,
        })
        .collect()
}

fn failure_of(runtime: &Runtime<FakeRunner>, node: &str) -> Option<FailureReason> {
    runtime
        .events(RUN)
        .unwrap()
        .iter()
        .find_map(|event| match event {
            Event::NodeFinished {
                key,
                failure: Some(failure),
                ..
            } if key.node == node => Some(failure.reason),
            _ => None,
        })
}

#[test]
fn a_side_nodes_file_lands_in_the_run_folder_and_not_in_any_worktree() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    sided_trees(root);
    let mut runtime = runtime(root, SIDED, runner());
    settle(&mut runtime);

    assert_eq!(
        runtime.state(RUN).unwrap().lifecycle(),
        Lifecycle::Ended(EndState::Succeeded)
    );
    let timings = run_dir(root).join("files/perf/timings");
    assert_eq!(read(&timings), "12ms");
    // The run folder is outside the run's worktree and its branches, so the join merges none of
    // it into the run branch.
    assert!(!timings.starts_with(root.join("wt")));
    assert!(!root.join("wt/tree/files").exists());

    let landed = landed(&runtime);
    let side = landed
        .iter()
        .find(|(key, ..)| key.node == "perf")
        .expect("perf landed its files");
    assert_eq!(side.0, item_key("perf", 3));
    assert_eq!((side.1, side.2), (1, 1));
    assert_eq!(side.3[0].name, "timings");
    assert_eq!(side.3[0].bytes, 4);
    assert_eq!(side.3[0].branch, None);
    assert_eq!(side.3[0].sha256.len(), 64);
}

#[test]
fn item_branches_land_under_their_index_before_their_finish() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    sided_trees(root);
    branch_file(root, 1, "out/notes.md", "noted");
    let mut runtime = runtime(root, SIDED, runner());
    settle(&mut runtime);

    let files = run_dir(root).join("files/each");
    for index in 0..3 {
        assert_eq!(
            read(&files.join(format!("{index}/report"))),
            format!("report {index}")
        );
    }
    assert_eq!(read(&files.join("1/notes")), "noted");
    assert!(!files.join("0/notes").exists());

    let events = runtime.events(RUN).unwrap();
    for index in 0..3 {
        let key = item_key("each", index);
        let landed_at = events
            .iter()
            .position(
                |event| matches!(event, Event::FilesLanded { key: landed, .. } if *landed == key),
            )
            .expect("the branch landed its files");
        assert!(
            matches!(&events[landed_at + 1], Event::NodeFinished { key: finished, .. } if *finished == key),
            "{:?}",
            events[landed_at + 1]
        );
        let Event::FilesLanded { files, .. } = &events[landed_at] else {
            unreachable!()
        };
        assert_eq!(files.len(), 2);
        assert!(files.iter().all(|file| file.branch == Some(index)));
        assert_eq!(files[1].missing, index != 1);
    }
}

#[test]
fn a_too_big_side_file_fails_the_side_node_and_then_the_run() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    sided_trees(root);
    branch_file(root, 3, "perf/timings.txt", &"x".repeat(100));
    let mut runtime = runtime(root, SIDED, runner());
    settle(&mut runtime);

    assert_eq!(
        failure_of(&runtime, "perf"),
        Some(FailureReason::OutputFileInvalid)
    );
    let landed = landed(&runtime);
    assert!(landed.iter().all(|(key, ..)| key.node != "perf"));
    assert_eq!(
        landed.iter().filter(|(key, ..)| key.node == "each").count(),
        3
    );
    assert!(!run_dir(root).join("files/perf").exists());
    let started = &runtime.runner().started;
    assert!(started.iter().all(|(_, key)| key.node != "gather"));
    assert_eq!(
        runtime.state(RUN).unwrap().lifecycle(),
        Lifecycle::Ended(EndState::Failed)
    );
}

#[test]
fn a_landing_that_cannot_write_fails_the_try_without_files_landed() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    sided_trees(root);
    fs::create_dir_all(run_dir(root)).unwrap();
    fs::write(run_dir(root).join("files"), "in the way").unwrap();
    let mut runtime = runtime(root, SIDED, runner());
    settle(&mut runtime);

    assert!(landed(&runtime).is_empty());
    assert_eq!(
        failure_of(&runtime, "each"),
        Some(FailureReason::OutputFileInvalid)
    );
    assert_eq!(
        runtime.state(RUN).unwrap().lifecycle(),
        Lifecycle::Ended(EndState::Failed)
    );
}

#[test]
fn a_retry_replaces_a_branchs_files() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    sided_trees(root);
    branch_file(root, 0, "out/notes.md", "first notes");
    let mut runner = runner();
    runner.auto_finish = false;
    let mut runtime = runtime(root, SIDED, runner);
    for _ in 0..4 {
        runtime.runner_mut().release_node(RUN, "split");
        runtime.tick();
    }
    for _ in 0..4 {
        runtime.runner_mut().release_node(RUN, "each");
        runtime.tick();
    }
    let files = run_dir(root).join("files/each/0");
    assert_eq!(read(&files.join("notes")), "first notes");

    branch_file(root, 0, "out/report.md", "second report");
    fs::remove_file(
        crate::worktrees::branch_worktree_path(&root.join("wt"), "split", 0).join("out/notes.md"),
    )
    .unwrap();
    runtime.rerun(RUN, item_key("each", 0)).unwrap();
    for _ in 0..4 {
        runtime.runner_mut().release_node(RUN, "each");
        runtime.tick();
    }

    assert_eq!(read(&files.join("report")), "second report");
    assert!(!files.join("notes").exists());
    let tries: Vec<u32> = landed(&runtime)
        .into_iter()
        .filter(|(key, ..)| *key == item_key("each", 0))
        .map(|(_, try_number, ..)| try_number)
        .collect();
    assert_eq!(tries, vec![1, 2]);
}

#[test]
fn a_loop_back_fan_clears_the_node_folder_for_its_new_round() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    for index in 0..3 {
        branch_file(root, index, "out/report.md", &format!("report {index}"));
    }
    let mut runner = runner();
    runner
        .script_next("split", json!({ "items": ["a", "b", "c"] }))
        .script("split", json!({ "items": ["x"] }))
        .script_next("check", json!({ "status": "again" }))
        .script("check", json!({ "status": "ok" }));
    let mut runtime = runtime(root, LOOPING, runner);
    settle(&mut runtime);

    assert_eq!(
        runtime.state(RUN).unwrap().lifecycle(),
        Lifecycle::Ended(EndState::Succeeded)
    );
    let files = run_dir(root).join("files/each");
    assert!(files.join("0/report").exists());
    assert!(!files.join("1").exists());
    assert!(!files.join("2").exists());
    assert_eq!(read(&files.join(".round")), "2");
    let rounds: Vec<u32> = landed(&runtime)
        .into_iter()
        .map(|(_, _, round, _)| round)
        .collect();
    assert_eq!(rounds, vec![1, 1, 1, 2]);
}

#[test]
fn a_definition_without_files_writes_no_event_and_no_folder() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    sided_trees(root);
    let text = SIDED
        .replace(
            "files = [\n  { name = \"report\", path = \"out/report.md\" },\n  { name = \"notes\", path = \"out/notes.md\", optional = true },\n]\n",
            "",
        )
        .replace(
            "files = [{ name = \"timings\", path = \"perf/timings.txt\", max_bytes = 64 }]\n",
            "",
        );
    assert!(!text.contains("files"));
    let mut runtime = runtime(root, &text, runner());
    settle(&mut runtime);

    assert_eq!(
        runtime.state(RUN).unwrap().lifecycle(),
        Lifecycle::Ended(EndState::Succeeded)
    );
    assert!(landed(&runtime).is_empty());
    assert!(!run_dir(root).join("files").exists());
}

#[test]
fn a_new_attempt_lands_in_its_own_folder_and_inherits_no_branch() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    for index in 0..3 {
        branch_file(root, index, "out/report.md", &format!("report {index}"));
    }
    let mut first = runtime(root, LOOPING, {
        let mut runner = runner();
        runner.script("check", json!({ "status": "ok" }));
        runner
    });
    settle(&mut first);
    assert!(run_dir(root).join("files/each/2/report").exists());

    // The restart: a fresh log whose rounds start at 1 again, with one item.
    let mut runner = runner();
    runner
        .script("split", json!({ "items": ["x"] }))
        .script("check", json!({ "status": "ok" }));
    let mut second = Runtime::new(Limits::default(), runner);
    second.add(spec(root, LOOPING, 2)).unwrap();
    let mut binding = crate::dispatch_tests::binding(root, "spread");
    binding.attempt_dir = root.join("task/runs/r/attempts/2");
    second.bind(RUN, binding);
    settle(&mut second);

    assert_eq!(
        second.state(RUN).unwrap().lifecycle(),
        Lifecycle::Ended(EndState::Succeeded)
    );
    let files = root.join("task/runs/r/attempts/2/files/each");
    assert_eq!(read(&files.join("0/report")), "report 0");
    assert!(!files.join("1").exists());
    assert!(!files.join("2").exists());
    assert_eq!(read(&files.join(".round")), "1");
    // The first attempt's files stay with it.
    assert!(run_dir(root).join("files/each/2/report").exists());
}

/// [`SIDED`] with `read` after the join, naming the side node's file in its `with`.
fn reading() -> String {
    SIDED.replace(
        "join = { wait = \"all\" }\noutput = { summary = { type = \"text\" } }\nroutes = [{ to = \"done\" }]\n",
        "join = { wait = \"all\" }\noutput = { summary = { type = \"text\" } }\nroutes = [{ to = \"read\" }]\n\n\
         [nodes.read]\nkind = \"agent\"\nwith = { timings = \"{{files.perf.timings}}\" }\n\
         output = { summary = { type = \"text\" } }\nroutes = [{ to = \"done\" }]\n",
    )
}

/// [`reading`] with `read` a program node, which is given the whole files folder.
fn reading_program() -> String {
    reading().replace(
        "[nodes.read]\nkind = \"agent\"\nwith = { timings = \"{{files.perf.timings}}\" }\n",
        "[nodes.read]\nkind = \"program\"\nscript = \"read.py\"\n",
    )
}

/// Runs `text` until `gather` (the join) is running and held, every branch's files landed.
fn up_to_the_join(root: &Path, text: &str) -> Runtime<FakeRunner> {
    sided_trees(root);
    let mut runner = runner();
    runner.auto_finish = false;
    runner.script("read", json!({ "summary": "read it" }));
    let mut runtime = runtime(root, text, runner);
    for _ in 0..6 {
        for node in ["split", "each", "perf"] {
            runtime.runner_mut().release_node(RUN, node);
        }
        runtime.tick();
    }
    assert!(
        runtime
            .runner()
            .started
            .iter()
            .any(|(_, key)| key.node == "gather"),
        "the join started"
    );
    runtime
}

/// Lets the join finish and the reader start (or fail to).
fn past_the_join(runtime: &mut Runtime<FakeRunner>) {
    for _ in 0..4 {
        runtime.runner_mut().release_node(RUN, "gather");
        runtime.runner_mut().release_node(RUN, "read");
        runtime.tick();
    }
}

fn failure_detail(runtime: &Runtime<FakeRunner>, node: &str) -> Option<(FailureReason, String)> {
    runtime
        .events(RUN)
        .unwrap()
        .iter()
        .find_map(|event| match event {
            Event::NodeFinished {
                key,
                failure: Some(failure),
                ..
            } if key.node == node => Some((failure.reason, failure.detail.clone())),
            _ => None,
        })
}

fn reader_started(runtime: &Runtime<FakeRunner>) -> bool {
    runtime
        .runner()
        .started
        .iter()
        .any(|(_, key)| key.node == "read")
}

#[test]
fn a_reader_starts_when_its_files_are_in_place() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    let mut runtime = up_to_the_join(root, &reading());
    // `read` names only the side node's file: another node's changed file is not its concern.
    fs::write(run_dir(root).join("files/each/1/report"), "changed").unwrap();
    past_the_join(&mut runtime);

    assert!(reader_started(&runtime));
    assert_eq!(failure_detail(&runtime, "read"), None);
    assert_eq!(
        runtime.state(RUN).unwrap().lifecycle(),
        Lifecycle::Ended(EndState::Succeeded)
    );
}

#[test]
fn a_removed_file_fails_the_reader_by_name() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    let mut runtime = up_to_the_join(root, &reading());
    fs::remove_file(run_dir(root).join("files/perf/timings")).unwrap();
    past_the_join(&mut runtime);

    assert!(!reader_started(&runtime));
    assert_eq!(
        failure_detail(&runtime, "read"),
        Some((
            FailureReason::OutputFileInvalid,
            "files of 'perf' (round 1) are not in this run's directory: timings".to_string()
        ))
    );
}

#[test]
fn a_changed_file_fails_the_reader_by_name() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    let mut runtime = up_to_the_join(root, &reading());
    // The same size, other bytes: only the digest tells.
    fs::write(run_dir(root).join("files/perf/timings"), "99ms").unwrap();
    past_the_join(&mut runtime);

    assert!(!reader_started(&runtime));
    assert_eq!(
        failure_detail(&runtime, "read"),
        Some((
            FailureReason::OutputFileInvalid,
            "files of 'perf' (round 1) are not in this run's directory: timings".to_string()
        ))
    );
}

#[test]
fn a_program_reader_checks_every_nodes_files() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    let mut runtime = up_to_the_join(root, &reading_program());
    fs::write(
        run_dir(root).join("files/each/1/report"),
        "longer than before",
    )
    .unwrap();
    fs::remove_file(run_dir(root).join("files/each/2/report")).unwrap();
    past_the_join(&mut runtime);

    assert!(!reader_started(&runtime));
    assert_eq!(
        failure_detail(&runtime, "read"),
        Some((
            FailureReason::OutputFileInvalid,
            "files of 'each' (round 1) are not in this run's directory: 1/report, 2/report"
                .to_string()
        ))
    );
}

#[test]
fn a_file_that_cannot_be_read_fails_the_reader() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    let mut runtime = up_to_the_join(root, &reading());
    let timings = run_dir(root).join("files/perf/timings");
    fs::remove_file(&timings).unwrap();
    // A folder where the file was: reading it fails with something other than not found.
    fs::create_dir(&timings).unwrap();
    past_the_join(&mut runtime);

    assert!(!reader_started(&runtime));
    let (reason, detail) = failure_detail(&runtime, "read").expect("the reader failed");
    assert_eq!(reason, FailureReason::OutputFileInvalid);
    assert!(
        detail.starts_with("files of 'perf' (round 1): could not read "),
        "{detail}"
    );
}

#[test]
fn a_prompt_gets_the_absolute_path_of_a_side_nodes_file() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    sided_trees(root);
    branch_file(root, 1, "out/notes.md", "noted");
    let mut runtime = runtime(root, SIDED, runner());
    settle(&mut runtime);
    let state = runtime.state(RUN).unwrap();
    let attempt = run_dir(root);

    let mut scope = bongos_workflow_model::template::Scope::new();
    crate::dispatch_agent::add_results(&mut scope, &state, Some(&attempt));
    let timings = attempt.join("files/perf/timings");
    assert!(timings.is_absolute());
    assert_eq!(
        bongos_workflow_model::template::render("Read {{files.perf.timings}}", &scope).unwrap(),
        format!("Read {}", timings.display())
    );
    // A node that runs per item has no one path to name.
    assert_eq!(scope.get("files.each.report"), None);
    assert_eq!(scope.get("files.each.notes"), None);

    // Without the attempt's folder (a run with no binding) nothing is named.
    let mut bare = bongos_workflow_model::template::Scope::new();
    crate::dispatch_agent::add_results(&mut bare, &state, None);
    assert_eq!(bare.get("files.perf.timings"), None);
}

#[test]
fn the_document_of_a_program_lists_the_landed_files() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    sided_trees(root);
    let mut runtime = runtime(root, SIDED, runner());
    settle(&mut runtime);
    let state = runtime.state(RUN).unwrap();
    let files_dir = run_dir(root).join("files");
    let doc = bongos_workflow_model::state_doc::build(
        &[],
        &state,
        bongos_workflow_model::state_doc::RunIdentity {
            id: RUN.to_string(),
            workflow: "spread".to_string(),
            todo: None,
            task_id: "task".to_string(),
            task_dir: root.join("task"),
            branch: String::new(),
            run_branch: String::new(),
        },
        &toml::Table::new(),
        bongos_workflow_model::state_doc::Paths {
            worktree: root.join("wt/tree"),
            scratch: root.join("scratch"),
            trees: Default::default(),
            files_dir: Some(files_dir.clone()),
        },
    );
    let perf = &doc.files["perf"];
    assert_eq!(perf.len(), 1);
    assert_eq!(perf[0].branch, None);
    assert_eq!(perf[0].round, 1);
    assert_eq!(
        Path::new(&perf[0].path),
        files_dir.join("perf/timings").as_path()
    );
    assert_eq!(read(Path::new(&perf[0].path)), "12ms");
    let each = &doc.files["each"];
    let branches: Vec<(Option<u32>, &str, bool)> = each
        .iter()
        .map(|file| (file.branch, file.name.as_str(), file.missing))
        .collect();
    assert_eq!(
        branches,
        vec![
            (Some(0), "report", false),
            (Some(0), "notes", true),
            (Some(1), "report", false),
            (Some(1), "notes", true),
            (Some(2), "report", false),
            (Some(2), "notes", true),
        ]
    );
}

#[test]
fn only_a_run_whose_definition_declares_files_gives_a_program_the_folder() {
    let temp = TempDir::new().unwrap();
    let root = temp.path();
    let mut binding = crate::dispatch_tests::binding(root, "spread");
    let with_files = parse(&reading_program()).unwrap();
    assert_eq!(
        crate::dispatch_program::program_files_dir(&with_files, &binding),
        Some(run_dir(root).join("files"))
    );
    let without = parse(CHECKLESS).unwrap();
    assert_eq!(
        crate::dispatch_program::program_files_dir(&without, &binding),
        None
    );
    binding.setup.detached = true;
    assert_eq!(
        crate::dispatch_program::program_files_dir(&with_files, &binding),
        None
    );
}

/// A definition with a program node and no files anywhere.
const CHECKLESS: &str = r#"
schema = 1
name = "plain"
start = "check"

[nodes.check]
kind = "program"
script = "check.py"
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;
