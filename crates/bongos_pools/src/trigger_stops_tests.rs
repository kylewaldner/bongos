//! A failed trigger run filed as a stop: the gates, the automatic ends, the lane's claim, the
//! folding of repeats, and a queue that fails. Nothing sleeps and no clock is read.

use std::cell::Cell;
use std::collections::BTreeSet;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

use bongos_forge::RunInfo;
use bongos_hosted_model::healing::{Filed, StopFacts, StopSink, StopSource};
use bongos_hosted_model::{HostedSettings, SelfHealing};
use bongos_lanes::JobEngine;
use bongos_workflow::{RunStatus, WorkflowsSettings};
use gpui::{BorrowAppContext as _, TestAppContext};
use settings::{Settings as _, SettingsStore};

use crate::queue_links_tests::bench as queue_bench;
use crate::queues_tests::items;
use crate::self_healing::PoolsStopSink;
use crate::self_healing_tests::{FIXES, local_queues};
use crate::trigger_stops::{
    FailedRun, StopGate, StopGateSource, app_stop_gate, file_failed_pass_runs, file_failed_run,
    stop_facts,
};
use crate::triggers_tests::{Bench, file, hours, nightly};

pub(crate) type Seen = Arc<Mutex<Vec<StopFacts>>>;

/// A sink that records what it is asked to file, and fails when `fail` says so.
pub(crate) struct Recording {
    pub(crate) seen: Seen,
    pub(crate) fail: bool,
}

/// Sets `workflows.project_writes` in the settings the gates read.
pub(crate) fn set_project_writes(cx: &mut TestAppContext, on: bool) {
    cx.update(|cx| {
        if !cx.has_global::<SettingsStore>() {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
            WorkflowsSettings::register(cx);
        }
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.workflows.get_or_insert_default().project_writes = Some(on);
            });
        });
    });
}

/// Sets `github_lanes.run_reporting` in the settings the gates read (after
/// [`set_project_writes`] made the store).
pub(crate) fn set_run_reporting(cx: &mut TestAppContext, on: bool) {
    cx.update(|cx| {
        if bongos_project_repo::GithubLanesSettings::try_get(cx).is_none() {
            bongos_project_repo::GithubLanesSettings::register(cx);
        }
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.github_lanes.get_or_insert_default().run_reporting = Some(on);
            });
        });
    });
}

/// Makes the stop sink a recording one that fails while `fail` is set.
pub(crate) fn set_switch_sink(
    seen: &Seen,
    fail: &Arc<std::sync::atomic::AtomicBool>,
    cx: &mut TestAppContext,
) {
    let (seen, fail) = (seen.clone(), fail.clone());
    cx.update(|cx| {
        bongos_lanes::github_host::set_stop_sink(
            Rc::new(move |_, _, _, _| {
                Some(Box::new(SwitchSink {
                    seen: seen.clone(),
                    fail: fail.clone(),
                }) as Box<dyn StopSink + Send>)
            }),
            cx,
        )
    });
}

struct SwitchSink {
    seen: Seen,
    fail: Arc<std::sync::atomic::AtomicBool>,
}

impl StopSink for SwitchSink {
    fn file(&mut self, stop: &StopFacts) -> Result<Filed, String> {
        Recording {
            seen: self.seen.clone(),
            fail: self.fail.load(std::sync::atomic::Ordering::SeqCst),
        }
        .file(stop)
    }
}

/// Makes the stop sink a recording one into `seen`, and counts the sinks asked for, with the
/// project each was asked for.
pub(crate) fn set_recording_sink(seen: &Seen, cx: &mut TestAppContext) -> Arc<Mutex<Vec<String>>> {
    let asked = Arc::new(Mutex::new(Vec::new()));
    let (seen, counted) = (seen.clone(), asked.clone());
    cx.update(|cx| {
        bongos_lanes::github_host::set_stop_sink(
            Rc::new(move |project, settings, _, _| {
                assert!(
                    settings.enabled,
                    "a sink is asked for only with self-healing on"
                );
                counted.lock().unwrap().push(project.to_string());
                Some(Box::new(Recording {
                    seen: seen.clone(),
                    fail: false,
                }) as Box<dyn StopSink + Send>)
            }),
            cx,
        )
    });
    asked
}

impl StopSink for Recording {
    fn file(&mut self, stop: &StopFacts) -> Result<Filed, String> {
        if self.fail {
            return Err("the queue is busy".to_string());
        }
        self.seen.lock().unwrap().push(stop.clone());
        Ok(Filed {
            id: "fixes#1.1".to_string(),
            item: "fixes#1".to_string(),
            new: true,
            person: false,
            stops: 1,
        })
    }
}

fn gate(seen: &Seen, healing: bool, project_writes: bool, fail: bool) -> StopGate {
    StopGate {
        sink: healing.then(|| {
            Box::new(Recording {
                seen: seen.clone(),
                fail,
            }) as Box<dyn StopSink + Send>
        }),
        project_writes,
        time_limits: false,
    }
}

fn failed(run: &str, failure: &str) -> FailedRun {
    FailedRun {
        run: run.to_string(),
        workflow: Some("check".to_string()),
        task: None,
        failure: Some(failure.to_string()),
        trigger: "nightly".to_string(),
        lane_claimed: false,
        hosted_run: None,
        time_limits: false,
        usage_cut: false,
        tests: Vec::new(),
    }
}

/// A bench whose failed trigger run is filed through a gate with the given switches.
fn bench_with_gate(
    healing: bool,
    project_writes: bool,
    seen: &Seen,
    cx: &mut TestAppContext,
) -> (Bench, String) {
    let bench = Bench::new("p", &file(&[nightly("")]), cx);
    let seen = seen.clone();
    let source: StopGateSource = Rc::new(move |_| gate(&seen, healing, project_writes, false));
    bench.triggers.set_stop_gate(source);
    cx.update(|cx| bench.triggers.observe_runs(cx));
    bench.at(hours(3));
    bench.sweep(cx);
    let run = bench.last_run("nightly");
    (bench, run)
}

fn fail_run(bench: &Bench, run: &str, cx: &mut TestAppContext) {
    cx.update(|cx| bench.engine.change(run, RunStatus::Failed, cx));
    cx.run_until_parked();
}

// A failed run of a trigger files one stop naming the trigger, with self-healing and
// `workflows.project_writes` on.
#[gpui::test]
fn a_failed_trigger_run_is_filed(cx: &mut TestAppContext) {
    let seen = Seen::default();
    let (bench, run) = bench_with_gate(true, true, &seen, cx);
    fail_run(&bench, &run, cx);

    let filed = seen.lock().unwrap().clone();
    assert_eq!(filed.len(), 1);
    assert_eq!(filed[0].run.as_deref(), Some(run.as_str()));
    assert_eq!(filed[0].reason, "step failed");
    assert_eq!(
        filed[0].source,
        StopSource::Trigger {
            trigger: "nightly".to_string()
        }
    );
}

#[gpui::test]
fn project_writes_off_files_nothing(cx: &mut TestAppContext) {
    let seen = Seen::default();
    let (bench, run) = bench_with_gate(true, false, &seen, cx);
    fail_run(&bench, &run, cx);
    assert!(seen.lock().unwrap().is_empty());
}

#[gpui::test]
fn self_healing_off_files_nothing(cx: &mut TestAppContext) {
    let seen = Seen::default();
    let (bench, run) = bench_with_gate(false, true, &seen, cx);
    fail_run(&bench, &run, cx);
    assert!(seen.lock().unwrap().is_empty());
}

// A lane job's runs end through the lane's give-back, which files them: not filed here too.
#[gpui::test]
fn a_run_with_a_lane_claim_is_left_to_the_give_back(cx: &mut TestAppContext) {
    let seen = Seen::default();
    let (bench, run) = bench_with_gate(true, true, &seen, cx);
    bench.triggers.set_hosted_role(crate::HostedRole::Lane);
    fail_run(&bench, &run, cx);
    assert!(seen.lock().unwrap().is_empty());
}

// A run that no trigger started is none of the triggers' to file.
#[gpui::test]
fn a_run_no_trigger_started_is_not_filed(cx: &mut TestAppContext) {
    let seen = Seen::default();
    let (bench, _run) = bench_with_gate(true, true, &seen, cx);
    bench
        .engine
        .insert_run("other", "check", RunStatus::Running);
    fail_run(&bench, "other", cx);
    assert!(seen.lock().unwrap().is_empty());
}

#[test]
fn an_automatic_end_is_not_filed() {
    let seen = Seen::default();
    for failure in ["job-time-limit: ran too long", "cancelled", "usage limit"] {
        assert!(stop_facts(&failed("r", failure)).is_none(), "{failure}");
        assert!(file_failed_run(gate(&seen, true, true, false), &failed("r", failure)).is_none());
    }
    assert!(seen.lock().unwrap().is_empty());
    assert!(stop_facts(&failed("r", "step failed: exit 1")).is_some());
}

// A queue that fails is logged: nothing filed, nothing thrown, the run untouched.
#[gpui::test]
fn a_transient_queue_failure_is_logged_and_the_run_unchanged(cx: &mut TestAppContext) {
    let seen = Seen::default();
    let bench = Bench::new("p", &file(&[nightly("")]), cx);
    let calls = Rc::new(Cell::new(0));
    let counted = calls.clone();
    let source: StopGateSource = Rc::new({
        let seen = seen.clone();
        move |_| {
            counted.set(counted.get() + 1);
            gate(&seen, true, true, true)
        }
    });
    bench.triggers.set_stop_gate(source);
    cx.update(|cx| bench.triggers.observe_runs(cx));
    bench.at(hours(3));
    bench.sweep(cx);
    let run = bench.last_run("nightly");
    fail_run(&bench, &run, cx);

    assert_eq!(calls.get(), 1, "the filing was tried");
    assert!(seen.lock().unwrap().is_empty());
    assert_eq!(
        JobEngine::run_status(bench.engine.as_ref(), &run),
        Some(RunStatus::Failed)
    );
}

// The same cause failing again folds into the live item: one item, two stops.
#[gpui::test]
async fn a_repeat_failure_of_the_same_cause_folds(_cx: &mut TestAppContext) {
    let bench = queue_bench();
    let mut sink = PoolsStopSink::new(local_queues(&bench.writer, FIXES), "fixes", 20);
    for run in ["run-1", "run-2"] {
        let facts = stop_facts(&failed(run, "step failed: exit 1")).unwrap();
        sink.file(&facts).expect("filed");
    }
    let stored = items(&bench.writer);
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].healing.as_ref().unwrap().count, 2);
}

// Two different triggers failing for the same reason are two items, each carrying its trigger.
#[gpui::test]
async fn two_triggers_failing_the_same_way_stay_two_items(_cx: &mut TestAppContext) {
    let bench = queue_bench();
    let mut sink = PoolsStopSink::new(local_queues(&bench.writer, FIXES), "fixes", 20);
    let mut facts = Vec::new();
    for (run, trigger) in [("run-1", "nightly"), ("run-2", "weekly")] {
        let mut one = failed(run, "step failed: exit 1");
        one.trigger = trigger.to_string();
        let one = stop_facts(&one).unwrap();
        assert_eq!(one.extra.run_name.as_deref(), Some(trigger));
        sink.file(&one).expect("filed");
        facts.push(one);
    }
    assert_ne!(facts[0].signature(), facts[1].signature());
    assert_eq!(items(&bench.writer).len(), 2);
}

// The failing test names are part of a trigger item's signature: a different red test set is a
// different item, the same set (in any order) is the same item, and no test names keeps the
// signature of a stop without tests.
#[test]
fn the_failing_tests_are_part_of_a_trigger_signature() {
    let with = |tests: &[&str]| {
        let mut one = failed("run-1", "step failed: exit 1");
        one.tests = tests.iter().map(|test| test.to_string()).collect();
        stop_facts(&one).unwrap().signature()
    };
    assert_ne!(with(&["a::one"]), with(&["b::two"]));
    assert_ne!(with(&["a::one"]), with(&[]));
    assert_eq!(with(&["a::one", "b::two"]), with(&["b::two", "a::one"]));
    assert_eq!(with(&["a::one"]), with(&["a::one"]));
    assert_eq!(with(&[]), with(&[]));
}

// Two failures of one cause filed through two sinks over one local store land as one item. The
// local push is sequential, so this does not race; the remote race, where the loser of the swap
// re-reads and folds, is `two_filers_of_one_signature_fold_into_one_item` in `self_healing_tests`.
#[gpui::test]
async fn two_sinks_over_one_store_make_one_item(_cx: &mut TestAppContext) {
    let bench = queue_bench();
    let a = PoolsStopSink::new(local_queues(&bench.writer, FIXES), "fixes", 20);
    let b = PoolsStopSink::new(local_queues(&bench.writer, FIXES), "fixes", 20);
    let one = stop_facts(&failed("run-1", "step failed: exit 1")).unwrap();
    let two = stop_facts(&failed("run-2", "step failed: exit 1")).unwrap();
    let (first, second) = futures::future::join(a.file_stop(&one), b.file_stop(&two)).await;
    first.expect("filed");
    second.expect("filed");
    let stored = items(&bench.writer);
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].healing.as_ref().unwrap().count, 2);
}

fn pass_run(id: u64, conclusion: &str) -> RunInfo {
    RunInfo {
        id,
        status: "completed".to_string(),
        conclusion: Some(conclusion.to_string()),
        attempt: 1,
        workflow: ".github/workflows/lane.yml".to_string(),
        url: String::new(),
        created_at: String::new(),
        name: String::new(),
    }
}

// The hosted pass files its own failed trigger run once, through the same sink and the same gates;
// a run it did not fire, a success and a run seen before are left.
#[test]
fn the_hosted_pass_files_its_own_failed_trigger_run_once() {
    let seen = Seen::default();
    let runs = [
        pass_run(1, "failure"),
        pass_run(2, "failure"),
        pass_run(3, "success"),
    ];
    let own = BTreeSet::from([1, 3]);
    let mut done = BTreeSet::new();

    let filed = file_failed_pass_runs(
        &runs,
        &own,
        &mut done,
        &mut BTreeSet::new(),
        "nightly",
        || gate(&seen, true, true, false),
    );
    assert_eq!(filed.len(), 1);
    let again = file_failed_pass_runs(
        &runs,
        &own,
        &mut done,
        &mut BTreeSet::new(),
        "nightly",
        || gate(&seen, true, true, false),
    );
    assert!(again.is_empty(), "once per run");
    let recorded = seen.lock().unwrap().clone();
    assert_eq!(recorded.len(), 1);
    assert_eq!(recorded[0].run.as_deref(), Some("1"));

    let mut other = BTreeSet::new();
    let off = file_failed_pass_runs(
        &runs,
        &own,
        &mut other,
        &mut BTreeSet::new(),
        "nightly",
        || gate(&seen, true, false, false),
    );
    assert!(off.is_empty(), "project writes off");
}

// The app's gate, as the app sets it on its triggers: a failed trigger run is filed through the
// stop sink under the project's hosted settings with `workflows.project_writes` on; with either
// off nothing is filed and no sink is even asked for.
#[gpui::test]
fn the_app_gate_files_through_the_stop_sink_under_the_hosted_settings(cx: &mut TestAppContext) {
    let seen = Seen::default();
    let asked = set_recording_sink(&seen, cx);
    for (project_writes, healing, filed) in [(true, true, 1), (false, true, 0), (true, false, 0)] {
        seen.lock().unwrap().clear();
        asked.lock().unwrap().clear();
        set_project_writes(cx, project_writes);
        let mut hosted = HostedSettings::default();
        if healing {
            hosted.self_healing = SelfHealing::on_for_tests("fixes");
        }
        let bench = Bench::new("p", &file(&[nightly("")]), cx);
        bench.triggers.set_stop_gate(app_stop_gate(
            "p".to_string(),
            Rc::new(move |project, _| (project == "p").then(|| hosted.clone())),
        ));
        cx.update(|cx| bench.triggers.observe_runs(cx));
        bench.at(hours(3));
        bench.sweep(cx);
        let run = bench.last_run("nightly");
        fail_run(&bench, &run, cx);

        let recorded = seen.lock().unwrap().clone();
        let case = format!("project_writes {project_writes}, self-healing {healing}");
        assert_eq!(recorded.len(), filed, "{case}");
        assert_eq!(asked.lock().unwrap().len(), filed, "{case}");
        if filed == 1 {
            assert_eq!(recorded[0].run.as_deref(), Some(run.as_str()));
            assert_eq!(
                recorded[0].source,
                StopSource::Trigger {
                    trigger: "nightly".to_string()
                }
            );
            assert_eq!(asked.lock().unwrap().as_slice(), ["p"]);
        }
    }
}

// Where no `github` verb read the hosted settings (a window or host on the desktop), the triggers'
// gate reads those of the verified commit's `github/github.toml`: self-healing on there is on, and
// no file or one that does not parse is none.
#[test]
fn the_commit_hosted_settings_are_read_from_the_github_file() {
    let on = crate::participant::hosted_settings_of(Some(
        "schema = 1\n\n[self_healing]\nenabled = true\nqueue = \"fixes\"\n",
    ))
    .expect("the file parses");
    assert!(on.self_healing.enabled);
    assert_eq!(on.self_healing.queue.as_deref(), Some("fixes"));
    assert!(crate::participant::hosted_settings_of(None).is_none());
    assert!(crate::participant::hosted_settings_of(Some("schema = [")).is_none());
}

fn limited(failure: &str) -> FailedRun {
    FailedRun {
        time_limits: true,
        hosted_run: Some("77".to_string()),
        ..failed("r", failure)
    }
}

// With the setting on a time limit is a stop about the hosted run; every other automatic reason
// still is not, and a lane's claim still leaves those to the give-back.
#[test]
fn only_the_time_limit_is_filed_among_the_automatic_reasons() {
    let facts = stop_facts(&limited("job time limit reached")).unwrap();
    assert_eq!(
        facts.reason,
        bongos_hosted_model::healing::TIME_LIMIT_REASON
    );
    assert_eq!(facts.extra.subject.as_deref(), Some("hosted-run:77"));
    let mut plain = limited("job-time-limit");
    plain.hosted_run = None;
    assert_eq!(
        stop_facts(&plain).unwrap().extra.subject.as_deref(),
        Some("run:r")
    );
    let mut claimed = limited("job time limit");
    claimed.lane_claimed = true;
    assert!(stop_facts(&claimed).is_some(), "a lane never files it");
    for failure in ["cancelled", "usage limit", "runner lost", "stalled"] {
        assert!(stop_facts(&limited(failure)).is_none(), "{failure}");
        let mut claimed = limited(failure);
        claimed.lane_claimed = true;
        assert!(stop_facts(&claimed).is_none(), "{failure}");
    }
}

// With the setting off a time limit is not filed.
#[test]
fn a_time_limit_is_not_filed_with_the_setting_off() {
    let mut off = limited("job time limit reached");
    off.time_limits = false;
    assert!(stop_facts(&off).is_none());
}

/// A write filter that reads any word starting `sk-` as a secret.
struct SecretFilter;

impl bongos_workflow::project_writes::HostedWriteFilter for SecretFilter {
    fn document_content(&self, content: String) -> String {
        content
    }

    fn text(&self, text: &str) -> String {
        text.split(' ')
            .map(|word| {
                if word.starts_with("sk-") {
                    "<secret>"
                } else {
                    word
                }
            })
            .collect::<Vec<_>>()
            .join(" ")
    }
}

/// A failed run of the bench reporting `names` as failing tests, with `run_reporting` as given.
fn failed_with_tests(
    names: Vec<String>,
    reporting: bool,
    filter: bool,
    cx: &mut TestAppContext,
) -> Vec<StopFacts> {
    set_project_writes(cx, true);
    set_run_reporting(cx, reporting);
    if filter {
        cx.update(|cx| {
            bongos_workflow::project_writes::set_write_filter(Arc::new(SecretFilter), cx)
        });
    }
    let seen = Seen::default();
    let (bench, run) = bench_with_gate(true, true, &seen, cx);
    bench.engine.set_failing_tests(&run, names);
    fail_run(&bench, &run, cx);
    let filed = seen.lock().unwrap().clone();
    filed
}

fn names(count: usize) -> Vec<String> {
    (0..count)
        .map(|at| format!("check: test (slice {at})"))
        .collect()
}

#[gpui::test]
fn a_failed_checks_run_files_its_failing_tests(cx: &mut TestAppContext) {
    let filed = failed_with_tests(names(2), true, false, cx);
    assert_eq!(filed.len(), 1);
    assert_eq!(
        filed[0].extra.tests,
        ["check: test (slice 0)", "check: test (slice 1)"]
    );
    assert_eq!(filed[0].extra.tests_more, 0);
}

#[gpui::test]
fn a_hosted_job_filters_secrets_out_of_the_test_names(cx: &mut TestAppContext) {
    let filed = failed_with_tests(
        vec![
            "check: sk-live-abc123".to_string(),
            "check: plain".to_string(),
        ],
        true,
        true,
        cx,
    );
    assert_eq!(filed[0].extra.tests, ["check: <secret>", "check: plain"]);
}

#[gpui::test]
fn a_local_run_stores_the_test_names_as_given(cx: &mut TestAppContext) {
    let filed = failed_with_tests(vec!["check: sk-live-abc123".to_string()], true, false, cx);
    assert_eq!(filed[0].extra.tests, ["check: sk-live-abc123"]);
}

#[gpui::test]
fn seventy_test_names_give_fifty_and_twenty_more(cx: &mut TestAppContext) {
    let filed = failed_with_tests(names(70), true, false, cx);
    assert_eq!(filed[0].extra.tests, names(50));
    assert_eq!(filed[0].extra.tests_more, 20);
}

#[gpui::test]
fn run_reporting_off_adds_no_test_field(cx: &mut TestAppContext) {
    let filed = failed_with_tests(names(3), false, false, cx);
    assert_eq!(filed.len(), 1);
    assert!(filed[0].extra.tests.is_empty());
    assert_eq!(filed[0].extra.tests_more, 0);
}

/// A bench whose triggers run under a hosted job (`role`) of the hosted run 77, with the gate's
/// `time_limits` as given.
fn hosted_bench(
    role: crate::HostedRole,
    time_limits: bool,
    seen: &Seen,
    cx: &mut TestAppContext,
) -> (Bench, String) {
    set_project_writes(cx, true);
    set_run_reporting(cx, time_limits);
    let bench = Bench::new("p", &file(&[nightly("")]), cx);
    let source: StopGateSource = Rc::new({
        let seen = seen.clone();
        move |_| gate(&seen, true, true, false)
    });
    bench.triggers.set_stop_gate(source);
    cx.update(|cx| bench.triggers.observe_runs(cx));
    bench.at(hours(3));
    bench.sweep(cx);
    let run = bench.last_run("nightly");
    // The role is set after the sweep: a lane job sweeps no timer.
    bench.triggers.set_hosted_role(role);
    bench.triggers.set_hosted_run(Some("77".to_string()));
    (bench, run)
}

fn cancel_run(
    bench: &Bench,
    run: &str,
    reason: Option<bongos_workflow_model::FailureReason>,
    cx: &mut TestAppContext,
) {
    cx.update(|cx| bench.engine.cancel_naming(run, reason, cx));
    cx.run_until_parked();
}

// A trigger run cancelled with the job time limit is filed as the hosted run's time-limit stop,
// for a lane's job too, whose give-back never files an automatic reason.
#[gpui::test]
fn a_time_limit_cancel_of_a_trigger_run_is_filed_as_the_hosted_run(cx: &mut TestAppContext) {
    use bongos_workflow_model::FailureReason;
    for role in [crate::HostedRole::Lane, crate::HostedRole::Dispatcher] {
        let seen = Seen::default();
        let (bench, run) = hosted_bench(role, true, &seen, cx);
        cancel_run(&bench, &run, Some(FailureReason::JobTimeLimit), cx);

        let filed = seen.lock().unwrap().clone();
        assert_eq!(filed.len(), 1, "{role:?}");
        assert_eq!(filed[0].extra.subject.as_deref(), Some("hosted-run:77"));
        assert_eq!(
            filed[0].reason,
            bongos_hosted_model::healing::TIME_LIMIT_REASON
        );
        assert_eq!(
            filed[0].source,
            StopSource::Trigger {
                trigger: "nightly".to_string()
            }
        );
    }
}

// A trigger run cancelled at a usage limit never produced a verdict on its commit: it is filed as
// one item of the trigger, for a lane's job too (the give-back never files an automatic reason).
#[gpui::test]
fn a_usage_limit_cancel_of_a_trigger_run_is_filed_as_the_trigger(cx: &mut TestAppContext) {
    use bongos_workflow_model::FailureReason;
    for role in [crate::HostedRole::Lane, crate::HostedRole::Dispatcher] {
        let seen = Seen::default();
        let (bench, run) = hosted_bench(role, true, &seen, cx);
        cancel_run(&bench, &run, Some(FailureReason::UsageLimit), cx);

        let filed = seen.lock().unwrap().clone();
        assert_eq!(filed.len(), 1, "{role:?}");
        let subject = filed[0].extra.subject.as_deref().unwrap_or("");
        assert!(subject.starts_with("trigger:nightly:"), "{subject}");
        assert!(subject.ends_with(":hosted-run:77"), "{subject}");
        assert_eq!(filed[0].reason, FailureReason::UsageLimit.to_string());
        assert_eq!(filed[0].class, crate::trigger_stops::TRIGGER_RUN_CLASS);
        assert_eq!(
            filed[0].source,
            StopSource::Trigger {
                trigger: "nightly".to_string()
            }
        );
    }
}

// The same hosted run's `timed_out` seen by the hosted pass later is the same stop: one item.
#[gpui::test]
async fn the_cancel_filing_and_a_later_pass_filing_of_one_run_fold(_cx: &mut TestAppContext) {
    use crate::trigger_stops::file_claimed_pass_runs;
    let seen = Seen::default();
    let cancelled = FailedRun {
        time_limits: true,
        hosted_run: Some("77".to_string()),
        ..failed("trigger-run", "job time limit reached")
    };
    let from_cancel = stop_facts(&cancelled).unwrap();
    let claimed = std::collections::BTreeMap::from([(77, "t1".to_string())]);
    let filed = file_claimed_pass_runs(
        &[pass_run(77, "timed_out")],
        &claimed,
        &mut BTreeSet::new(),
        &mut BTreeSet::new(),
        "nightly",
        || StopGate {
            time_limits: true,
            ..gate(&seen, true, true, false)
        },
    );
    assert_eq!(filed.len(), 1);
    let from_pass = seen.lock().unwrap()[0].clone();
    assert_eq!(from_cancel.signature(), from_pass.signature());

    let bench = queue_bench();
    let mut sink = PoolsStopSink::new(local_queues(&bench.writer, FIXES), "fixes", 20);
    sink.file(&from_cancel).expect("filed");
    sink.file(&from_pass).expect("filed");
    let stored = items(&bench.writer);
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0].healing.as_ref().unwrap().count, 2);
}

// A person's cancel names no reason: nothing is filed. Nor is a time-limit cancel with the
// setting off, nor one of a run no trigger started (the lane's task run).
#[gpui::test]
fn other_cancels_file_nothing(cx: &mut TestAppContext) {
    use bongos_workflow_model::FailureReason;
    let limit = Some(FailureReason::JobTimeLimit);

    let seen = Seen::default();
    let (bench, run) = hosted_bench(crate::HostedRole::Lane, true, &seen, cx);
    cancel_run(&bench, &run, None, cx);
    assert!(seen.lock().unwrap().is_empty(), "a person's cancel");

    let seen = Seen::default();
    let (bench, run) = hosted_bench(crate::HostedRole::Lane, false, &seen, cx);
    cancel_run(&bench, &run, limit, cx);
    assert!(seen.lock().unwrap().is_empty(), "the setting off");

    let seen = Seen::default();
    let (bench, _run) = hosted_bench(crate::HostedRole::Lane, true, &seen, cx);
    bench
        .engine
        .insert_run("task-run", "lane", RunStatus::Running);
    cancel_run(&bench, "task-run", limit, cx);
    assert!(seen.lock().unwrap().is_empty(), "a run no trigger started");
}
