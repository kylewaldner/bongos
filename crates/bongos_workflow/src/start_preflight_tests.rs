//! Tests of the start preflight: a hand-started run waits for it before its worktree is made,
//! a refusal ends the run failed and cancelled, and a run another source checks is not held. A
//! child of the lifecycle tests, so it shares their world and scripted runner.

use std::sync::Mutex;

use bongos_workflow_model::record::{EndState, Event, StartedBy};
use bongos_workflow_model::{FailureReason, Limits};
use gpui::{App, BorrowAppContext as _, Task, TestAppContext};

use super::task_link_tests::{auto_runner, linked};
use super::*;
use crate::present::runs_panel::RunRow;
use crate::start_preflight::{ProjectId, StartPreflight, StartPreflights};

const REFUSAL: &str = "drive 'fast' is not mounted\nprobe nightly failed\ntool cargo is missing";

/// A check with a verdict the test sets, and a record of what it was asked.
#[derive(Clone, Default)]
struct FakePreflight {
    verdict: Arc<Mutex<Option<String>>>,
    asked: Arc<Mutex<Vec<(String, String)>>>,
}

impl FakePreflight {
    fn refusing(self, problems: &str) -> Self {
        *self.verdict.lock().unwrap() = Some(problems.to_string());
        self
    }

    fn passing(&self) {
        *self.verdict.lock().unwrap() = None;
    }

    fn asked(&self) -> usize {
        self.asked.lock().unwrap().len()
    }
}

impl StartPreflight for FakePreflight {
    fn check(
        &self,
        project: &ProjectId,
        run: &bongos_workflow_model::RunToml,
        _cx: &mut App,
    ) -> Task<Result<(), String>> {
        self.asked
            .lock()
            .unwrap()
            .push((project.clone(), run.id.clone()));
        Task::ready(match self.verdict.lock().unwrap().clone() {
            Some(problems) => Err(problems),
            None => Ok(()),
        })
    }
}

fn register(check: &FakePreflight, cx: &mut TestAppContext) {
    cx.update(|cx| StartPreflights::register(Arc::new(check.clone()), cx));
}

fn runs_made(world: &World) -> usize {
    std::fs::read_dir(world.root.join("runs")).map_or(0, |entries| entries.count())
}

fn logged(world: &World, run: &str) -> Vec<Event> {
    let bytes = std::fs::read(events_of(world, run)).unwrap();
    bongos_workflow_model::record::parse_log(&bytes)
        .unwrap()
        .events
}

#[gpui::test]
fn a_refused_hand_start_is_cancelled_with_no_tree_and_the_next_start_goes_through(
    cx: &mut TestAppContext,
) {
    let world = World::new();
    let linked = linked(&world, auto_runner(), cx);
    let check = FakePreflight::default().refusing(REFUSAL);
    register(&check, cx);

    let run = linked.start(StartRequest::new(LEAF), cx);
    assert_eq!(
        check.asked.lock().unwrap()[0],
        ("app".to_string(), run.clone())
    );
    let status = linked.status(&run);
    assert_eq!(status, RunStatus::Cancelled);
    assert!(!status.is_active());
    let state = linked.engine.lifecycle().state(&run).unwrap();
    let (end, failure) = state.ended.clone().unwrap();
    let failure = failure.unwrap();
    assert_eq!(end, EndState::Failed);
    assert_eq!(failure.reason, FailureReason::ProfileVerifyFailed);
    assert_eq!(failure.detail, REFUSAL);
    assert!(state.cancelled);
    let events = logged(&world, &run);
    assert!(matches!(events[0], Event::Created));
    let [.., ended, cancelled] = events.as_slice() else {
        panic!("{events:?}");
    };
    assert!(
        matches!(
            ended,
            Event::Ended {
                state: EndState::Failed,
                ..
            }
        ),
        "{events:?}"
    );
    assert!(matches!(cancelled, Event::Cancelled), "{events:?}");
    assert!(
        events
            .iter()
            .all(|event| !matches!(event, Event::NodeStarted { .. }))
    );
    // No worktree, branch or process was made.
    assert_eq!(runs_made(&world), 0);
    assert!(linked.runner.lock().unwrap().started.is_empty());

    // The refused run holds nothing: the preflight passes now and the same leaf starts.
    check.passing();
    let second = linked.start(StartRequest::new(LEAF), cx);
    assert_ne!(second, run);
    assert_eq!(linked.status(&second), RunStatus::Running);
    assert_eq!(runs_made(&world), 1);
    assert_eq!(linked.runner.lock().unwrap().started.len(), 1);
    assert!(
        linked
            .engine
            .lifecycle()
            .worktree(&second)
            .unwrap()
            .path
            .exists()
    );
}

/// With a project repository open for the run, the check is asked about the repository's id,
/// not the work tree's slug.
#[gpui::test]
fn the_preflight_knows_a_run_with_an_open_repository_by_its_id(cx: &mut TestAppContext) {
    let world = World::new();
    let linked = linked(&world, auto_runner(), cx);
    let check = FakePreflight::default();
    register(&check, cx);
    let id = bongos_work_model::new_id();
    let repo = super::engine_tests::project_repo(&world.root.join("project"));
    linked.engine.place_run(&id, repo);

    let run = linked.start(
        StartRequest {
            run_id: Some(id.clone()),
            ..StartRequest::new(LEAF)
        },
        cx,
    );
    assert_eq!(run, id);
    assert_eq!(
        check.asked.lock().unwrap()[0],
        ("project-1".to_string(), run.clone())
    );
    assert_eq!(linked.status(&run), RunStatus::Running);
}

#[gpui::test]
fn the_row_and_the_view_of_a_refused_run_say_why(cx: &mut TestAppContext) {
    let world = World::new();
    let linked = linked(&world, auto_runner(), cx);
    register(&FakePreflight::default().refusing(REFUSAL), cx);
    let run = linked.start(StartRequest::new(LEAF), cx);

    let summary =
        "Cancelled: project profile verify failed: drive 'fast' is not mounted (and 2 more)";
    let row = linked.engine.read(|view| RunRow::of(view, &run)).unwrap();
    assert_eq!(row.status_text(), summary);
    assert!(row.text().starts_with(summary));

    let data = crate::present::run_view::RunData::of(
        &linked.engine,
        &run,
        Limits::default().session_limit(),
    )
    .unwrap();
    let text = crate::present::run_view::Snapshot::build(&data, None)
        .text(crate::present::run_view::Mode::List);
    assert!(text.contains(summary), "{text}");
    for problem in REFUSAL.lines() {
        assert!(text.contains(&format!("problem: {problem}")), "{text}");
    }
}

#[gpui::test]
fn runs_another_source_checks_are_not_held_by_the_preflight(cx: &mut TestAppContext) {
    for started_by in [StartedBy::Landing, StartedBy::Lane, StartedBy::Trigger] {
        let world = World::new();
        let linked = linked(&world, auto_runner(), cx);
        let check = FakePreflight::default().refusing(REFUSAL);
        register(&check, cx);
        let request = StartRequest {
            started_by,
            ..StartRequest::new(LEAF)
        };
        let run = linked.start(request, cx);
        assert_eq!(linked.status(&run), RunStatus::Running, "{started_by:?}");
        assert_eq!(check.asked(), 0, "{started_by:?}");
        assert_eq!(runs_made(&world), 1, "{started_by:?}");
    }
}

#[gpui::test]
fn a_started_run_waits_for_its_answer(cx: &mut TestAppContext) {
    let world = World::new();
    let linked = linked(&world, auto_runner(), cx);
    register(&FakePreflight::default().refusing(REFUSAL), cx);
    let tree = world.tree.clone();
    let (run, started) = cx.update(|cx| {
        let run = linked
            .engine
            .start_in(StartRequest::new(LEAF), &tree, cx)
            .unwrap();
        // The answer has not been handled yet: the run is held with nothing made.
        assert!(linked.engine.lifecycle().is_gated(&run));
        (run.clone(), linked.engine.started(&run))
    });
    cx.run_until_parked();
    let refusal = cx.foreground_executor().block_test(started).unwrap_err();
    assert!(
        refusal
            .starts_with("project profile verify failed: drive 'fast' is not mounted (and 2 more)")
    );
    assert!(refusal.contains("tool cargo is missing"));
    assert!(!linked.engine.lifecycle().is_gated(&run));
}

fn enable_workflows(cx: &mut TestAppContext) {
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.workflows.get_or_insert_default().enabled = Some(true);
            });
        });
    });
}

// The host's `Workflow(Start)` handler answers through `execute_awaited`: it replies once the
// preflight answered, with the refusal's problems when it refused and the usual text otherwise.
#[gpui::test]
fn the_start_command_replies_after_the_preflight_with_its_refusal(cx: &mut TestAppContext) {
    let world = World::new();
    let linked = linked(&world, auto_runner(), cx);
    enable_workflows(cx);
    cx.update(|cx| linked.engine.attach(cx));
    let check = FakePreflight::default().refusing(REFUSAL);
    register(&check, cx);
    let payload = || crate::WorkflowPayload {
        task_id: Some(LEAF.to_string()),
        ..Default::default()
    };

    let refused =
        cx.update(|cx| crate::execute_awaited(crate::WorkflowVerb::Start, payload(), true, cx));
    cx.run_until_parked();
    let message = cx.foreground_executor().block_test(refused).unwrap_err();
    assert_eq!(
        message,
        "project profile verify failed: drive 'fast' is not mounted (and 2 more)\n\
         drive 'fast' is not mounted\nprobe nightly failed\ntool cargo is missing"
    );

    check.passing();
    let started =
        cx.update(|cx| crate::execute_awaited(crate::WorkflowVerb::Start, payload(), true, cx));
    cx.run_until_parked();
    let message = cx.foreground_executor().block_test(started).unwrap();
    assert!(message.starts_with("Started the run "), "{message}");
}

// `bongos run --unattended on|off` (the payload's `unattended`) writes the starter's choice into
// the start with source `Start`; with no flag the run records the project's. Either way the
// answer prints the pre-run summary's line before the run id.
#[gpui::test]
fn a_headless_start_takes_the_unattended_flag_and_prints_the_summary_line_first(
    cx: &mut TestAppContext,
) {
    use bongos_workflow_model::{UnattendedChoice, UnattendedSource};

    let world = World::new();
    let linked = linked(&world, auto_runner(), cx);
    enable_workflows(cx);
    cx.update(|cx| linked.engine.attach(cx));
    register(&FakePreflight::default(), cx);
    cx.update(|cx| {
        crate::ProjectUnattended::set(|_, _| true, cx);
        crate::present::summary::SummaryChoices::register(
            crate::remote::UNATTENDED_CHOICE,
            |preview, _| {
                Some(crate::present::summary::StartChoice {
                    label: "unattended".to_string(),
                    value: preview.toggled.unwrap_or(true),
                    source_text: match preview.toggled {
                        Some(_) => "your choice",
                        None => "project setting",
                    }
                    .to_string(),
                })
            },
            |_, _| {},
            cx,
        );
    });
    let start = |flag: Option<crate::remote::OnOff>, cx: &mut TestAppContext| {
        let payload = crate::WorkflowPayload {
            task_id: Some(LEAF.to_string()),
            unattended: flag,
            ..Default::default()
        };
        let started =
            cx.update(|cx| crate::execute_awaited(crate::WorkflowVerb::Start, payload, false, cx));
        cx.run_until_parked();
        cx.foreground_executor().block_test(started).unwrap()
    };
    let recorded = |message: &str, line: &str| {
        let (first, rest) = message.split_once('\n').expect("two lines");
        assert_eq!(first, line);
        let run = rest
            .strip_prefix("Started the run ")
            .unwrap_or_else(|| panic!("{message}"));
        linked
            .engine
            .lifecycle()
            .shown(run)
            .unwrap()
            .record()
            .unattended
    };

    let message = start(Some(crate::remote::OnOff::Off), cx);
    assert_eq!(
        recorded(&message, "unattended: off (your choice)"),
        Some(UnattendedChoice {
            value: false,
            source: UnattendedSource::Start,
        })
    );
    let run = message.rsplit(' ').next().unwrap().to_string();
    cx.update(|cx| linked.engine.cancel(&run, cx)).ok();
    cx.run_until_parked();

    let message = start(None, cx);
    assert_eq!(
        recorded(&message, "unattended: on (project setting)"),
        Some(UnattendedChoice {
            value: true,
            source: UnattendedSource::Project,
        })
    );
}

// The flag reads as the command line writes it.
#[test]
fn the_unattended_flag_reads_on_and_off() {
    let payload: crate::WorkflowPayload = serde_json::from_value(serde_json::json!({
        "task_id": "t", "workflow": null, "queue": false, "unattended": "off"
    }))
    .unwrap();
    assert_eq!(payload.unattended, Some(crate::remote::OnOff::Off));
    let payload: crate::WorkflowPayload =
        serde_json::from_value(serde_json::json!({ "task_id": "t", "unattended": null })).unwrap();
    assert_eq!(payload.unattended, None);
}
