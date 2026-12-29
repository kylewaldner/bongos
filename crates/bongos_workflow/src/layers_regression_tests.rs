//! Golden test of the engine's observable output, so a refactor of its layers can be shown not to
//! change it: one definition driven through three runs over the scripted runner and a fixed wall
//! clock. The first run asks a question (answered), stops at a gate (approved), runs an agent node
//! and a program node, and is cancelled while its run-end landing waits. The second is paused and
//! resumed, then merged. The third has a try stopped by a halt. Each run's normalized event log,
//! `run.toml` and directory listing are compared with the golden files of
//! `test-fixtures/layers-regression/`; set `BONGOS_UPDATE_GOLDEN=1` to write them instead.
//! No process, no sleep: the test waits on the engine's own events.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use bongos_workflow_model::{NodeKey, UnattendedChoice, UnattendedSource};
use futures::channel::oneshot;
use gpui::{App, BorrowAppContext as _, Task as GpuiTask, TestAppContext};
use serde_json::json;
use settings::SettingsStore;

use crate::graph_edits::{
    GraphEditReceipt, GraphEditRequest, GraphEditSink, GraphEditSinks, RunEndRequest,
};
use crate::lifecycle::{RunStatus, StartRequest};
use crate::test_world::{
    LEAF, Linked, World, auto_runner, linked, with_workflow, write_definition,
};

const REGRESSION: &str = r#"
schema = 1
name = "regression"
start = "work"

[graph_edits]
scope = "own-subtree"
land_at = "run-end"

[nodes.work]
kind = "agent"
prompt = "work.md"
output = { edits = { type = "graph_edits" }, summary = { type = "text" } }
routes = [{ to = "review" }]

[nodes.review]
kind = "agent"
prompt = "work.md"
gate = { when = "after", question = "Good?" }
output = { summary = { type = "text" } }
routes = [{ to = "check" }]

[nodes.check]
kind = "program"
script = "check.py"
output = { summary = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

const SESSION: &str = "sess-work-0001";

/// 2026-01-02T03:04:05Z, the wall clock of every run.
const FIXED_NOW: i64 = 1_767_323_045;

struct Asked {
    answer: oneshot::Sender<Result<(), String>>,
}

/// A sink that stages every batch and answers each `before_end` when the test does.
#[derive(Default)]
struct WaitingSink {
    asked: RefCell<Vec<Asked>>,
    stopped: RefCell<Vec<String>>,
}

impl GraphEditSink for WaitingSink {
    fn submit(&self, _request: GraphEditRequest, _cx: &mut App) -> GpuiTask<GraphEditReceipt> {
        GpuiTask::ready(GraphEditReceipt::Staged {
            project: "p".to_string(),
            created: BTreeMap::new(),
        })
    }

    fn before_end(&self, _request: RunEndRequest, cx: &mut App) -> GpuiTask<Result<(), String>> {
        let (answer, answered) = oneshot::channel();
        self.asked.borrow_mut().push(Asked { answer });
        cx.spawn(async move |_| {
            answered
                .await
                .unwrap_or_else(|_| Err("the test dropped the answer".to_string()))
        })
    }

    fn run_stopped(&self, run_id: &str, _cx: &mut App) {
        self.stopped.borrow_mut().push(run_id.to_string());
    }
}

fn work() -> NodeKey {
    NodeKey::new("work", 1)
}

fn answer_landing(sink: &WaitingSink, result: Result<(), String>) {
    let asked = sink.asked.borrow_mut().pop().expect("before_end was asked");
    asked.answer.send(result).unwrap();
}

fn start_run(linked: &Linked, cx: &mut TestAppContext) -> String {
    let mut request: StartRequest = with_workflow("regression");
    request.unattended = Some(UnattendedChoice {
        value: false,
        source: UnattendedSource::Start,
    });
    let run = linked.start(request, cx);
    linked.drive(cx);
    run
}

fn approve_open_gate(linked: &Linked, run: &str, cx: &mut TestAppContext) {
    let gates = linked.engine.open_gates(&run.to_string());
    assert_eq!(gates.len(), 1, "one gate is open: {gates:?}");
    cx.update(|cx| linked.engine.approve(&run.to_string(), &gates[0], None, cx))
        .unwrap();
    linked.drive(cx);
}

/// Every file and directory under `dir`, sorted, as paths relative to it.
fn listing(dir: &Path) -> Vec<String> {
    fn walk(base: &Path, dir: &Path, out: &mut Vec<String>) {
        let mut entries: Vec<PathBuf> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        entries.sort();
        for path in entries {
            let relative = path
                .strip_prefix(base)
                .unwrap()
                .to_string_lossy()
                .into_owned();
            if path.is_dir() {
                out.push(format!("{relative}/"));
                walk(base, &path, out);
            } else {
                out.push(relative);
            }
        }
    }
    let mut out = Vec::new();
    walk(dir, dir, &mut out);
    out
}

/// Replaces what changes from one execution to the next: the temporary root, the run ids, the
/// timestamps and the crate version. Order and content of everything else are kept.
struct Normalizer {
    root: String,
    runs: Vec<String>,
}

impl Normalizer {
    fn text(&self, text: &str) -> String {
        let mut text = text.replace(&self.root, "<ROOT>");
        for (index, run) in self.runs.iter().enumerate() {
            text = text.replace(run.as_str(), &format!("<RUN-{}>", index + 1));
        }
        let text = timestamps(&text);
        text.lines()
            .map(|line| {
                if line.starts_with("bongos_version = ") {
                    "bongos_version = \"<VERSION>\"".to_string()
                } else {
                    line.to_string()
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
            + if text.ends_with('\n') { "\n" } else { "" }
    }
}

/// Replaces every RFC 3339 timestamp (`2026-01-02T03:04:05.678+00:00`) with `<TIME>`.
fn timestamps(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let digits = |from: usize, count: usize| {
        chars
            .get(from..from + count)
            .is_some_and(|slice| slice.iter().all(char::is_ascii_digit))
    };
    let is = |at: usize, wanted: char| chars.get(at) == Some(&wanted);
    let mut out = String::new();
    let mut at = 0;
    while at < chars.len() {
        let stamp = digits(at, 4)
            && is(at + 4, '-')
            && digits(at + 5, 2)
            && is(at + 7, '-')
            && digits(at + 8, 2)
            && is(at + 10, 'T')
            && digits(at + 11, 2)
            && is(at + 13, ':')
            && digits(at + 14, 2)
            && is(at + 16, ':')
            && digits(at + 17, 2);
        if !stamp {
            out.push(chars[at]);
            at += 1;
            continue;
        }
        at += 19;
        if is(at, '.') {
            at += 1;
            while digits(at, 1) {
                at += 1;
            }
        }
        if is(at, 'Z') {
            at += 1;
        } else if (is(at, '+') || is(at, '-')) && digits(at + 1, 2) && is(at + 3, ':') {
            at += 6;
        }
        out.push_str("<TIME>");
    }
    out
}

/// The golden files of one run, as `(file name, contents)`.
fn snapshot(
    linked: &Linked,
    run: &str,
    name: &str,
    normalizer: &Normalizer,
) -> Vec<(String, String)> {
    let lifecycle = linked.engine.lifecycle();
    let run_dir = lifecycle
        .run_dir(run)
        .expect("the run has a directory")
        .to_path_buf();
    let mut files = Vec::new();
    let mut events = String::new();
    let log = fs::read_to_string(
        crate::lifecycle::attempt_dir(&run_dir, 1).join(crate::runtime::EVENTS_FILE),
    )
    .unwrap();
    for line in log.lines() {
        events.push_str(&normalizer.text(line));
        events.push('\n');
    }
    files.push((format!("{name}.events.jsonl"), events));
    let run_toml = fs::read_to_string(run_dir.join("run.toml")).unwrap();
    files.push((format!("{name}.run.toml"), normalizer.text(&run_toml)));
    let mut names = String::new();
    for entry in listing(&run_dir) {
        names.push_str(&normalizer.text(&entry));
        names.push('\n');
    }
    files.push((format!("{name}.listing.txt"), names));
    files
}

fn golden_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("test-fixtures")
        .join("layers-regression")
}

/// Compares `files` with the golden files, or writes them with `BONGOS_UPDATE_GOLDEN` set.
fn check_goldens(files: &[(String, String)]) {
    let dir = golden_dir();
    let update = std::env::var_os("BONGOS_UPDATE_GOLDEN").is_some_and(|value| !value.is_empty());
    let mut failures = Vec::new();
    for (name, actual) in files {
        let path = dir.join(name);
        if update {
            fs::create_dir_all(&dir).unwrap();
            fs::write(&path, actual).unwrap();
            continue;
        }
        let Ok(expected) = fs::read_to_string(&path) else {
            failures.push(format!(
                "{name}: the golden file is missing; write it with BONGOS_UPDATE_GOLDEN=1"
            ));
            continue;
        };
        if &expected == actual {
            continue;
        }
        let line = expected
            .lines()
            .zip(actual.lines())
            .position(|(expected, actual)| expected != actual)
            .unwrap_or_else(|| expected.lines().count().min(actual.lines().count()));
        failures.push(format!(
            "{name}: differs from the golden file at line {}\n  golden: {}\n  actual: {}\nIf the change is intended, regenerate with BONGOS_UPDATE_GOLDEN=1.",
            line + 1,
            expected.lines().nth(line).unwrap_or("<end of file>"),
            actual.lines().nth(line).unwrap_or("<end of file>"),
        ));
    }
    assert!(failures.is_empty(), "{}", failures.join("\n"));
}

#[gpui::test]
fn the_layers_regression_goldens_hold(cx: &mut TestAppContext) {
    let world = World::new();
    write_definition(world.profile(), "regression", REGRESSION);
    std::fs::write(
        world.profile().join("regression").join("check.py"),
        "print('ok')\n",
    )
    .unwrap();
    let sink = Rc::new(WaitingSink::default());
    cx.update(|cx| GraphEditSinks::set(sink.clone(), cx));

    let mut runner = auto_runner();
    runner.resumable = true;
    runner.session("work", SESSION);
    runner
        .script_next(
            "work",
            json!({
                "summary": "asked",
                "bongos_question": {
                    "question": "Which parser?",
                    "options": ["nom", "pest"],
                    "recommended": "pest",
                    "why": "both fit",
                },
            }),
        )
        .script(
            "work",
            json!({
                "edits": { "ops": [{ "op": "create", "parent": LEAF, "goal": "More" }] },
                "summary": "done",
            }),
        );
    let linked = linked(&world, runner, cx);
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.unattended_runs.get_or_insert_default().enabled = Some(true);
            });
        });
    });
    let mut settings = world.settings();
    settings.env_waits = true;
    {
        let mut lifecycle = linked.engine.lifecycle();
        lifecycle.set_settings(settings);
        lifecycle.set_wall_clock(Arc::new(|| {
            chrono::DateTime::from_timestamp(FIXED_NOW, 0).unwrap()
        }));
        lifecycle.runtime_mut().set_graph_edits(true);
    }

    // Run 1: a question, answered; a gate, approved; an agent and a program node; a cancel while
    // the run-end landing waits.
    let first = start_run(&linked, cx);
    assert_eq!(linked.engine.held_questions(&first), [work()]);
    cx.update(|cx| linked.engine.answer(&first, &work(), "pest", "ana", cx))
        .unwrap();
    linked.drive(cx);
    approve_open_gate(&linked, &first, cx);
    assert_eq!(
        sink.asked.borrow().len(),
        1,
        "the landing waits: {:?} {:?} {:?}",
        linked.status(&first),
        linked.open_gates(&first),
        linked.finished(&first)
    );
    assert_eq!(linked.status(&first), RunStatus::WaitingOnYou);
    cx.update(|cx| linked.engine.cancel(&first, cx)).unwrap();
    linked.drive(cx);
    answer_landing(&sink, Err("the change was abandoned".to_string()));
    linked.drive(cx);
    assert_eq!(linked.status(&first), RunStatus::Cancelled);
    assert_eq!(*sink.stopped.borrow(), std::slice::from_ref(&first));
    let finished = linked.finished(&first);
    assert!(finished.contains(&"work".to_string()), "{finished:?}");
    assert!(finished.contains(&"check".to_string()), "{finished:?}");

    // Run 2: paused with its try in flight, resumed, approved and merged. It has no question and
    // no edits.
    {
        let mut runner = linked.runner.lock().unwrap();
        runner.auto_finish = false;
        runner.script("work", json!({ "edits": { "ops": [] }, "summary": "done" }));
    }
    let second = start_run(&linked, cx);
    assert_eq!(linked.status(&second), RunStatus::Running);
    cx.update(|cx| linked.engine.pause(&second, cx)).unwrap();
    linked.release(cx);
    assert_eq!(linked.status(&second), RunStatus::Paused);
    linked.runner.lock().unwrap().auto_finish = true;
    cx.update(|cx| linked.engine.resume(&second, cx)).unwrap();
    linked.drive(cx);
    // The review gate, the run-end landing and the merge gate, in the order the engine offers them.
    for _ in 0..6 {
        if linked.status(&second) == RunStatus::Succeeded {
            break;
        }
        if sink.asked.borrow().is_empty() {
            approve_open_gate(&linked, &second, cx);
        } else {
            answer_landing(&sink, Ok(()));
            linked.drive(cx);
        }
    }
    assert_eq!(linked.status(&second), RunStatus::Succeeded);
    assert_eq!(linked.merges.lock().unwrap().len(), 1);

    // Run 3: a try in flight is stopped by a halt, and the run is cancelled.
    linked
        .writes
        .edit_leaf(|file| file.todos[1].state = bongos_work_model::TodoState::Open);
    linked.runner.lock().unwrap().auto_finish = false;
    let third = start_run(&linked, cx);
    assert_eq!(linked.status(&third), RunStatus::Running);
    cx.update(|cx| linked.engine.halt(&third, cx)).unwrap();
    linked.drive(cx);
    assert_eq!(linked.status(&third), RunStatus::Halted);
    assert_eq!(
        linked.runner.lock().unwrap().stopped.last().cloned(),
        Some((third.clone(), work()))
    );
    cx.update(|cx| linked.engine.cancel(&third, cx)).unwrap();
    linked.drive(cx);
    assert_eq!(linked.status(&third), RunStatus::Cancelled);

    let normalizer = Normalizer {
        root: world.root.to_string_lossy().into_owned(),
        runs: vec![first.clone(), second.clone(), third.clone()],
    };
    let mut files = Vec::new();
    for (run, name) in [
        (&first, "run1-question-gate-cancel-landing"),
        (&second, "run2-pause-resume"),
        (&third, "run3-stopped-try"),
    ] {
        files.extend(snapshot(&linked, run, name, &normalizer));
    }
    check_goldens(&files);
}
