//! The preflight: the checks before a dispatcher, a lane job and a triggered run start. These
//! tests run on the fake machine of the verify tests; no clock is waited on, the executor's is
//! moved.

use std::sync::Arc;
use std::time::Duration;

use bongos_lanes::{LaneProfileSource as _, Problem};
use bongos_pools::{TriggerPreflight, preflight_refusal_text};
use bongos_project_repo::{Location, StateApplyHooks, StateStore, StateWriter};
use chrono::{DateTime, Utc};
use futures::FutureExt as _;
use gpui::{BorrowAppContext as _, TestAppContext};

use super::{Machine, tree};
use crate::exporter::KV_NAMESPACE;
use crate::lane_source_tests::{PROJECT, files, lane};
use crate::preflight::{BUDGET_MISSED, LAST_REFUSAL_KEY, PreflightScope, trigger_check};
use crate::profiles::ProfileEvent;

/// A profile with a drive and a build lane whose target is on it.
const DESK: &str = r#"schema = 1
name = "Desk"

[drives.fast]
mount = "@/fast"
hint = "plug in the fast drive"

[lanes.build]
count = 1
[[lanes.build.lane]]
match = "build-{lane_index}"
drive = "fast"
dirs = { target = { path = "{drive.fast}/lanes/{lane}/target" } }
"#;

/// The machine of `DESK` when everything it asks for is there.
fn healthy(m: &Machine) {
    m.mount("fast", 2);
    m.mkdir("fast/lanes/build-1/target");
}

fn at(seconds: i64) -> DateTime<Utc> {
    DateTime::<Utc>::UNIX_EPOCH + chrono::Duration::seconds(seconds)
}

fn preflight(
    m: &Machine,
    scope: PreflightScope,
    cx: &mut TestAppContext,
) -> Result<(), Vec<Problem>> {
    let task = cx.update(|cx| m.harness.source.preflight(PROJECT, scope, cx));
    cx.run_until_parked();
    futures::executor::block_on(task)
}

fn problem_of<'a>(problems: &'a [Problem], requirement: &str) -> &'a Problem {
    problems
        .iter()
        .find(|problem| problem.requirement == requirement)
        .unwrap_or_else(|| panic!("no problem for {requirement}: {problems:#?}"))
}

/// This process is the writer of the project's state.
fn hold_writer(m: &Machine) -> (Arc<StateWriter>, tempfile::TempDir) {
    let root = tempfile::tempdir().unwrap();
    let folder = root.path().join("project");
    let state = folder.join("state");
    std::fs::create_dir_all(&state).unwrap();
    let location = Location {
        id: PROJECT.to_string(),
        repository: folder.join("repository"),
        working_copies: folder.join("working-copies"),
        files: folder.join("files"),
        state,
        folder,
        remote: None,
        converted_from: None,
    };
    let writer: Arc<StateWriter> =
        Arc::new(StateStore::open_writer_with_hooks(&location, &StateApplyHooks::new()).unwrap());
    *m.harness.repos.writer.lock().unwrap() = Some(writer.clone());
    (writer, root)
}

fn set_budget(cx: &mut TestAppContext, millis: u64) {
    use settings::SettingsStore;
    cx.update(|cx| {
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content
                    .project_profile
                    .get_or_insert_default()
                    .preflight_budget_ms = Some(millis);
            });
        });
    });
}

/// A dispatcher start with an unmounted drive refuses, naming the drive and giving its hint,
/// and nothing is created on the machine.
#[gpui::test]
async fn a_dispatcher_start_with_an_unmounted_drive_refuses_and_creates_nothing(
    cx: &mut TestAppContext,
) {
    let m = Machine::new(cx);
    m.activate(DESK);
    let before = tree(&m.root);

    let task = cx.update(|cx| m.harness.source.verify_dispatcher(PROJECT, cx));
    cx.run_until_parked();
    let problems = futures::executor::block_on(task).unwrap_err();

    let drive = problem_of(&problems, "drive:fast");
    assert_eq!(
        drive.message,
        format!("drive 'fast' is not mounted at {}", m.text("fast"))
    );
    assert_eq!(drive.hint.as_deref(), Some("plug in the fast drive"));
    // What depends on the drive is skipped, not reported again.
    assert_eq!(problems.len(), 1, "{problems:#?}");
    assert_eq!(tree(&m.root), before);
}

/// A lane job is refused before its tree is made. The lane's `Waiting` state is 48's: its
/// tests drive a failing `verify_lane` into `Waiting`; here the problems it gets are checked.
#[gpui::test]
async fn a_lane_job_refuses_before_its_tree_is_created(cx: &mut TestAppContext) {
    let m = Machine::new(cx);
    m.activate(DESK);
    let before = tree(&m.root);
    let build = lane("build", 1);

    let task = cx.update(|cx| m.harness.source.verify_lane(PROJECT, &build, cx));
    cx.run_until_parked();
    let problems = futures::executor::block_on(task).unwrap_err();
    assert_eq!(
        problem_of(&problems, "drive:fast").hint.as_deref(),
        Some("plug in the fast drive")
    );
    assert!(!m.path("fast/lanes/build-1/target").exists());
    assert_eq!(tree(&m.root), before);

    // Once the drive is there the next check passes.
    healthy(&m);
    let task = cx.update(|cx| m.harness.source.verify_lane(PROJECT, &build, cx));
    cx.run_until_parked();
    assert_eq!(futures::executor::block_on(task), Ok(()));
}

/// A lane job runs the lane's part only: another lane's place is not its concern, and the
/// requirements of the whole project (a project-wide location) are not checked.
#[gpui::test]
async fn a_lane_job_checks_only_what_the_lane_uses(cx: &mut TestAppContext) {
    let m = Machine::new(cx);
    m.activate(
        r#"schema = 1
name = "Desk"

[drives.fast]
mount = "@/fast"

[locations]
elsewhere = { path = "@/never-made" }

[tools.nothere]
hint = "install nothere"

[lanes.build]
count = 2
[[lanes.build.lane]]
match = "build-{lane_index}"
drive = "fast"
dirs = { target = { path = "{drive.fast}/lanes/{lane}/target" } }
"#,
    );
    m.mount("fast", 2);
    m.mkdir("fast/lanes/build-1/target");

    // The lane's place is there, but a tool of the profile is not on PATH: presence is
    // checked per job; the project-wide location and the other lane's place are not.
    let problems = preflight(&m, PreflightScope::Lane(lane("build", 1)), cx).unwrap_err();
    let names: Vec<&str> = problems.iter().map(|p| p.requirement.as_str()).collect();
    assert_eq!(names, ["tool:nothere"], "{problems:#?}");
    m.facts.tools.lock().unwrap().insert("nothere".to_string());
    assert_eq!(
        preflight(&m, PreflightScope::Lane(lane("build", 1)), cx),
        Ok(())
    );

    // The whole fast set does look at everything.
    let problems = preflight(&m, PreflightScope::Run, cx).unwrap_err();
    assert!(
        problems.iter().any(|p| p.requirement == "exists:elsewhere"),
        "{problems:#?}"
    );
    assert!(
        problems
            .iter()
            .any(|p| p.requirement == "exists:build-2:target"),
        "{problems:#?}"
    );
}

/// A triggered run is refused through the check registered with 51, and the refusal reads as
/// 51 records a failed firing.
#[gpui::test]
async fn a_triggered_run_is_refused_through_the_registered_check(cx: &mut TestAppContext) {
    let m = Machine::new(cx);
    m.activate(DESK);
    // `source.register` put the check among 51's.
    assert!(cx.update(|cx| cx.has_global::<TriggerPreflight>()));

    let check = trigger_check(m.harness.source.clone());
    let task = cx.update(|cx| check(PROJECT, "nightly", cx));
    cx.run_until_parked();
    let problems = futures::executor::block_on(task).unwrap_err();
    assert_eq!(
        preflight_refusal_text(&problems),
        format!(
            "project profile verify failed: drive 'fast' is not mounted at {}",
            m.text("fast")
        )
    );

    healthy(&m);
    let task = cx.update(|cx| check(PROJECT, "nightly", cx));
    cx.run_until_parked();
    assert_eq!(futures::executor::block_on(task), Ok(()));
}

/// A requirement that fails but is advisory only warns: the start goes on, and nothing is
/// announced as a refusal.
#[gpui::test]
async fn an_advisory_failure_only_warns(cx: &mut TestAppContext) {
    let m = Machine::new(cx);
    m.activate(
        r#"schema = 1
name = "Desk"

[[variable]]
scope = "all"
name = "NICE_TO_HAVE"
secret = "OPTIONAL_TOKEN"

[secrets.OPTIONAL_TOKEN]
from = ["env"]
"#,
    );
    let mut events = m.harness.profiles.events();
    assert_eq!(preflight(&m, PreflightScope::Run, cx), Ok(()));
    assert_eq!(preflight(&m, PreflightScope::Dispatcher, cx), Ok(()));
    assert!(events.try_recv().is_err());

    // It does fail when verified, as an advisory result.
    let report = m.verify(crate::verify::VerifyScope::Fast, cx);
    assert!(report.passed());
    assert!(matches!(
        report.result("secret:OPTIONAL_TOKEN"),
        Some(crate::verify::Status::Failed { .. })
    ));
}

/// A healthy machine passes without the clock moving; a check that does not answer by the
/// budget fails by name, on the executor's clock.
#[gpui::test]
async fn a_healthy_machine_passes_and_a_check_past_the_budget_fails_named(cx: &mut TestAppContext) {
    set_budget(cx, 100);
    let m = Machine::new(cx);
    healthy(&m);
    m.activate(DESK);
    let started = cx.executor().now();
    assert_eq!(preflight(&m, PreflightScope::Run, cx), Ok(()));
    assert_eq!(
        preflight(&m, PreflightScope::Lane(lane("build", 1)), cx),
        Ok(())
    );
    assert_eq!(cx.executor().now(), started, "nothing waited for the clock");

    // A second profile: one drive never answers. The budget (100 ms) is shorter than a
    // check's own deadline (500 ms), so the budget ends the wait.
    m.mount("slow", 3);
    let release = m.facts.hang_at(&m.path("slow"));
    m.harness.repos.commit(
        "c2",
        files(&format!(
            "{}\n[drives.slow]\nmount = \"{}\"\n",
            DESK.replace('@', &m.root.to_string_lossy()),
            m.text("slow")
        )),
    );
    m.harness.repos.land("c2");
    cx.run_until_parked();
    let mut task = cx.update(|cx| m.harness.source.preflight(PROJECT, PreflightScope::Run, cx));
    cx.run_until_parked();
    cx.executor().advance_clock(Duration::from_millis(99));
    cx.run_until_parked();
    assert!((&mut task).now_or_never().is_none());
    cx.executor().advance_clock(Duration::from_millis(1));
    cx.run_until_parked();
    let problems = task
        .now_or_never()
        .expect("answered at the budget")
        .unwrap_err();
    assert_eq!(
        problem_of(&problems, "drive:slow").message,
        format!("drive:slow {BUDGET_MISSED}")
    );
    assert_eq!(problems.len(), 1, "{problems:#?}");
    drop(release);
}

/// A profile location that cannot be written refuses: nothing falls back to 38's own root.
#[gpui::test]
async fn an_unwritable_profile_root_refuses_and_no_fallback_is_used(cx: &mut TestAppContext) {
    let m = Machine::new(cx);
    m.activate(&format!(
        r#"schema = 1
name = "Desk"

[locations]
worktrees = {{ path = "{}" }}
"#,
        super::unwritable()
    ));
    let problems = preflight(&m, PreflightScope::Run, cx).unwrap_err();
    assert_eq!(
        problem_of(&problems, "writable:worktrees").message,
        format!("{} is not writable", super::unwritable())
    );
    // The profile's root is still the worktree root: the project's own is not put in place
    // of it.
    assert_eq!(
        m.harness.source.worktree_root(PROJECT, "app").as_deref(),
        Some(super::unwritable())
    );
}

/// A required secret the writer's cache cannot resolve fails the lane that uses it, also when
/// only the commit the lane's job is pinned to references it.
#[gpui::test]
async fn a_required_unresolved_secret_fails_the_lane_that_uses_it(cx: &mut TestAppContext) {
    let m = Machine::new(cx);
    let (_writer, _state) = hold_writer(&m);
    m.mkdir("lanes/build-1/target");
    let with_secret = r#"schema = 1
name = "Desk"

[lanes.build]
count = 1
[[lanes.build.lane]]
match = "build-{lane_index}"
dirs = { target = { path = "@/lanes/{lane}/target" } }

[[variable]]
scope = "kind:build"
name = "API_TOKEN"
secret = "API_TOKEN"

[secrets.API_TOKEN]
from = ["env"]
required = true
"#;
    m.activate(with_secret);
    let participant = m.harness.source.participant();
    let build = lane("build", 1);

    // Nothing in the environment: the cache is open and holds nothing.
    cx.update(|cx| participant.started(PROJECT, cx));
    cx.run_until_parked();
    let problems = preflight(&m, PreflightScope::Lane(build.clone()), cx).unwrap_err();
    assert_eq!(problems.len(), 1, "{problems:#?}");
    assert_eq!(
        problem_of(&problems, "secret:API_TOKEN").message,
        "secret 'API_TOKEN' does not resolve for build-1"
    );

    // It resolves: the lane passes.
    m.facts
        .env
        .lock()
        .unwrap()
        .insert("API_TOKEN".to_string(), "value".to_string());
    m.harness.repos.land("c1");
    cx.run_until_parked();
    assert_eq!(
        preflight(&m, PreflightScope::Lane(build.clone()), cx),
        Ok(())
    );

    // Master drops the variable; a lane whose job is pinned to the older commit still has it,
    // and the cache does not hold it for that commit.
    m.harness.repos.job(build.clone(), Some("c1"));
    m.harness.repos.commit(
        "c2",
        files(&with_secret.replace("secret = \"API_TOKEN\"", "value = \"1\"")),
    );
    m.harness.repos.land("c2");
    cx.run_until_parked();
    assert!(m.harness.source.cached_secret_names(PROJECT).is_empty());
    let problems = preflight(&m, PreflightScope::Lane(build), cx).unwrap_err();
    problem_of(&problems, "secret:API_TOKEN");
    // A lane with no job reads master, which has no such variable.
    assert_eq!(
        preflight(&m, PreflightScope::Lane(lane("build", 2)), cx),
        Ok(())
    );
}

/// With no active profile every seam passes at once, with nothing read or written.
#[gpui::test]
async fn with_no_active_profile_every_seam_passes_at_once(cx: &mut TestAppContext) {
    let m = Machine::new(cx);
    let mut events = m.harness.profiles.events();
    for scope in [
        PreflightScope::Run,
        PreflightScope::Dispatcher,
        PreflightScope::Lane(lane("build", 1)),
        PreflightScope::Trigger("nightly".to_string()),
    ] {
        let task = cx.update(|cx| m.harness.source.preflight(PROJECT, scope, cx));
        assert_eq!(task.now_or_never(), Some(Ok(())));
    }
    let profiles = m.harness.profiles.clone();
    let task = cx.update(|cx| profiles.preflight(PROJECT, PreflightScope::Run, cx));
    assert_eq!(task.now_or_never(), Some(Ok(())));
    assert!(events.try_recv().is_err());

    // A pointer naming a profile master lacks is no active profile either.
    m.harness.repos.commit("c1", files(DESK));
    m.harness.repos.verify("c1");
    m.harness.point_at("laptop");
    assert_eq!(preflight(&m, PreflightScope::Run, cx), Ok(()));
    assert!(events.try_recv().is_err());
}

/// A refusal is stored by the writer as `last-refusal` (scope, time, messages) and announced;
/// a pass changes nothing.
#[gpui::test]
async fn a_refusal_is_stored_by_the_writer_and_announced(cx: &mut TestAppContext) {
    let m = Machine::new(cx);
    let (writer, _state) = hold_writer(&m);
    m.harness.profiles.set_clock(Arc::new(|| at(3_600)));
    m.activate(DESK);
    let mut events = m.harness.profiles.events();
    let read_back = |writer: &StateWriter| -> Option<toml::Value> {
        writer
            .read(|read| read.kv(KV_NAMESPACE).get(LAST_REFUSAL_KEY))
            .unwrap()
    };
    assert_eq!(read_back(&writer), None);

    let problems = preflight(&m, PreflightScope::Dispatcher, cx).unwrap_err();
    let stored = read_back(&writer).expect("the refusal is stored");
    assert_eq!(stored["scope"].as_str(), Some("dispatcher"));
    assert_eq!(stored["at"].as_str(), Some("1970-01-01T01:00:00+00:00"));
    let messages: Vec<&str> = stored["messages"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|message| message.as_str())
        .collect();
    assert_eq!(messages, [problems[0].message.as_str()]);
    assert_eq!(stored["requirements"][0].as_str(), Some("drive:fast"));
    assert_eq!(
        events.try_recv().unwrap(),
        ProfileEvent::Refused {
            project: PROJECT.to_string(),
            scope: PreflightScope::Dispatcher,
            problems,
        }
    );

    // The next refusal replaces it whole, with its own scope; a pass leaves it.
    m.harness.profiles.set_clock(Arc::new(|| at(7_200)));
    preflight(&m, PreflightScope::Trigger("nightly".to_string()), cx).unwrap_err();
    let stored = read_back(&writer).unwrap();
    assert_eq!(stored["scope"].as_str(), Some("trigger nightly"));
    assert_eq!(stored["at"].as_str(), Some("1970-01-01T02:00:00+00:00"));
    healthy(&m);
    assert_eq!(preflight(&m, PreflightScope::Run, cx), Ok(()));
    assert_eq!(read_back(&writer), Some(stored));
}

/// A run of the project is refused with the problems one per line, and announced as a refusal
/// of the `Run` scope; a healthy machine, a project with no profile and a disabled feature all
/// let it start.
#[gpui::test]
async fn a_run_check_refuses_with_the_problem_lines_and_otherwise_passes(cx: &mut TestAppContext) {
    let m = Machine::new(cx);
    cx.update(|cx| crate::lane_source::set_global_source(m.harness.source.clone(), cx));
    let mut events = m.harness.profiles.events();
    let run = |m: &Machine, project: &str, cx: &mut TestAppContext| {
        let task =
            cx.update(|cx| crate::run_preflight::run_check(&m.harness.profiles, project, cx));
        cx.run_until_parked();
        futures::executor::block_on(task)
    };

    // No profile: nothing to check.
    assert_eq!(run(&m, PROJECT, cx), Ok(()));
    assert!(events.try_recv().is_err());

    m.activate(DESK);
    let refused = run(&m, PROJECT, cx).unwrap_err();
    assert_eq!(
        refused,
        format!("drive 'fast' is not mounted at {}", m.text("fast"))
    );
    let Ok(ProfileEvent::Refused {
        scope: PreflightScope::Run,
        problems,
        ..
    }) = events.try_recv()
    else {
        panic!("a refusal of the run scope");
    };
    assert_eq!(crate::run_preflight::problem_lines(&problems), refused);

    healthy(&m);
    assert_eq!(run(&m, PROJECT, cx), Ok(()));

    m.harness.profiles.set_enabled(false);
    m.mkdir("fast/gone");
    assert_eq!(run(&m, PROJECT, cx), Ok(()));
}

/// The window's notification: a refusal of the run scope shows the problems and a button that
/// runs `project profile: verify`; other scopes show nothing.
#[gpui::test]
async fn the_window_is_told_of_a_refused_run_and_only_of_that(cx: &mut TestAppContext) {
    let problems = vec![
        Problem {
            requirement: "drive:fast".to_string(),
            message: "drive 'fast' is not mounted".to_string(),
            hint: None,
        },
        Problem {
            requirement: "tool:cargo".to_string(),
            message: "tool cargo is missing".to_string(),
            hint: None,
        },
    ];
    let m = Machine::new(cx);
    let profiles = m.harness.profiles.clone();
    let events = profiles.events();
    let shown = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let sink = shown.clone();
    for scope in [PreflightScope::Dispatcher, PreflightScope::Run] {
        profiles.emit(ProfileEvent::Refused {
            project: PROJECT.to_string(),
            scope,
            problems: problems.clone(),
        });
    }
    // The pump stops once a notification is shown (the window is gone in a real one).
    crate::run_preflight::pump_refusals(events, move |text| {
        sink.borrow_mut().push(text);
        false
    })
    .await;
    assert_eq!(
        *shown.borrow(),
        ["A run was not started: project profile verify failed\n\
          drive 'fast' is not mounted\ntool cargo is missing"]
    );
    assert_eq!(crate::run_preflight::VERIFY_BUTTON, "verify");
}

/// A project with a pointer whose master is not read (no verified commit, or one that cannot
/// be read) refuses a run and a firing: with an unmounted drive nothing can be told apart from
/// a passing machine, so the start fails closed.
#[gpui::test]
async fn a_run_or_firing_is_refused_while_master_is_not_read(cx: &mut TestAppContext) {
    let m = Machine::new(cx);
    m.harness.point_at("desk");
    for scope in [
        PreflightScope::Run,
        PreflightScope::Trigger("nightly".to_string()),
    ] {
        let problems = preflight(&m, scope, cx).unwrap_err();
        assert_eq!(problems.len(), 1, "{problems:#?}");
        assert_eq!(problems[0].requirement, "project profile");
    }

    // A verified commit that cannot be read is the same.
    m.harness.repos.verify("gone");
    let problems = preflight(&m, PreflightScope::Run, cx).unwrap_err();
    assert_eq!(problems[0].requirement, "project profile");

    // Once master is read the machine decides.
    m.activate(DESK);
    let problems = preflight(&m, PreflightScope::Run, cx).unwrap_err();
    problem_of(&problems, "drive:fast");
    healthy(&m);
    assert_eq!(preflight(&m, PreflightScope::Run, cx), Ok(()));
}

fn runner_profile(extra: &str) -> bongos_project_profile_model::Profile {
    let text = format!(
        "schema = 1\nname = \"Runner\"\n[[install]]\nid = \"first\"\nmake_directory = [\"{{home}}/a\"]\n\
         [[install]]\nid = \"second\"\nmake_directory = [\"{{home}}/b\"]\n{extra}\n"
    );
    bongos_project_profile_model::parse_profile("profile.toml", &text)
        .unwrap_or_else(|problem| panic!("{problem}"))
}

#[test]
fn a_matching_runner_label_runs_install_then_verify() {
    use crate::preflight::{RunnerPlan, RunnerStep};
    let profile = runner_profile("[runner]\nlabels = [\"linux-x64\", \"mac\"]");
    let plan = RunnerPlan::for_participant(&profile, Some("mac"));
    assert!(plan.runs_verify);
    assert_eq!(
        plan.steps,
        [
            RunnerStep::Install("first".into()),
            RunnerStep::Install("second".into()),
            RunnerStep::Verify
        ]
    );
}

#[test]
fn a_mismatched_or_missing_label_and_no_runner_table_run_no_verify() {
    use crate::preflight::RunnerPlan;
    let profile = runner_profile("[runner]\nlabels = [\"linux-x64\"]");
    assert_eq!(
        RunnerPlan::for_participant(&profile, Some("mac")),
        RunnerPlan::default()
    );
    assert_eq!(
        RunnerPlan::for_participant(&profile, None),
        RunnerPlan::default()
    );
    let plain = runner_profile("");
    assert_eq!(
        RunnerPlan::for_participant(&plain, Some("linux-x64")),
        RunnerPlan::default()
    );
}

#[test]
fn a_bad_runner_label_is_refused_naming_file_and_line() {
    let text = "schema = 1\nname = \"Runner\"\n[runner]\nlabels = [\n  \"bad label\",\n]\n";
    let profile = bongos_project_profile_model::parse_profile("profile.toml", text)
        .unwrap_or_else(|problem| panic!("{problem}"));
    let rules = bongos_project_profile_model::validate::Rules::with_defaults(Vec::new());
    let found = bongos_project_profile_model::validate("profile.toml", &profile, &rules);
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].to_string().starts_with("profile.toml line 5:"));
}

/// `DESK` with two install actions and the runner labels `labels`.
fn desk_with_runner(labels: &str) -> String {
    format!(
        "{DESK}\n[runner]\nlabels = [{labels}]\n\
         [[install]]\nid = \"first\"\nmake_directory = [\"{{home}}/a\"]\n\
         [[install]]\nid = \"second\"\nmake_directory = [\"{{home}}/b\"]\n"
    )
}

#[gpui::test]
async fn a_participant_whose_label_matches_the_profile_plans_install_then_verify(
    cx: &mut TestAppContext,
) {
    use crate::preflight::RunnerStep;
    let m = Machine::new(cx);
    healthy(&m);
    m.activate(&desk_with_runner("\"mac\", \"linux-x64\""));
    m.harness.source.set_runner_label(Some("mac".to_string()));

    // The preflight reads master and plans with the participant's label.
    assert_eq!(preflight(&m, PreflightScope::Run, cx), Ok(()));
    let plan = m.harness.source.runner_plan(PROJECT);
    assert!(plan.runs_verify);
    assert_eq!(
        plan.steps,
        [
            RunnerStep::Install("first".into()),
            RunnerStep::Install("second".into()),
            RunnerStep::Verify
        ]
    );
}

#[gpui::test]
async fn a_participant_whose_label_does_not_match_the_profile_plans_nothing(
    cx: &mut TestAppContext,
) {
    use crate::preflight::RunnerPlan;
    let m = Machine::new(cx);
    healthy(&m);
    m.activate(&desk_with_runner("\"linux-x64\""));

    // No label at all, then a label no runner label equals.
    assert_eq!(preflight(&m, PreflightScope::Run, cx), Ok(()));
    assert_eq!(m.harness.source.runner_plan(PROJECT), RunnerPlan::default());
    m.harness.source.set_runner_label(Some("mac".to_string()));
    assert_eq!(m.harness.source.runner_plan(PROJECT), RunnerPlan::default());
}

/// A runner's installer that records the actions it ran, fails the one named `fails`, and runs
/// `then` after each action that succeeded.
struct FakeInstaller {
    ran: std::sync::Mutex<Vec<String>>,
    fails: Option<String>,
    then: Box<dyn Fn(&str) + Send + Sync>,
}

impl FakeInstaller {
    fn new(fails: Option<&str>, then: impl Fn(&str) + Send + Sync + 'static) -> Arc<Self> {
        Arc::new(Self {
            ran: std::sync::Mutex::new(Vec::new()),
            fails: fails.map(str::to_string),
            then: Box::new(then),
        })
    }

    fn ran(&self) -> Vec<String> {
        self.ran.lock().unwrap().clone()
    }
}

impl crate::preflight::RunnerInstaller for FakeInstaller {
    fn install(
        &self,
        step: crate::preflight::RunnerInstall,
    ) -> futures::future::BoxFuture<'static, Result<(), String>> {
        let id = step.action.id;
        self.ran.lock().unwrap().push(id.clone());
        if self.fails.as_deref() == Some(id.as_str()) {
            return futures::future::ready(Err("exited with 1".to_string())).boxed();
        }
        (self.then)(&id);
        futures::future::ready(Ok(())).boxed()
    }
}

/// An installer whose last action, `second`, makes the machine of `DESK` healthy: verify passes
/// only when it runs after the install actions.
fn mounting_installer(m: &Machine, fails: Option<&str>) -> Arc<FakeInstaller> {
    let facts = m.facts.clone();
    let root = m.root.clone();
    FakeInstaller::new(fails, move |id| {
        if id != "second" {
            return;
        }
        let fast = root.join("fast");
        std::fs::create_dir_all(fast.join("lanes/build-1/target")).unwrap();
        facts.mounts.lock().unwrap().push(fast.clone());
        facts.devices.lock().unwrap().push((fast, 2));
    })
}

#[gpui::test]
async fn a_runner_runs_its_install_actions_in_order_then_verifies(cx: &mut TestAppContext) {
    let m = Machine::new(cx);
    m.activate(&desk_with_runner("\"mac\""));
    m.harness.source.set_runner_label(Some("mac".to_string()));
    let installer = mounting_installer(&m, None);
    m.harness.source.set_installer(installer.clone());

    // The drive is only there once the install actions ran, so verify ran after them.
    assert_eq!(preflight(&m, PreflightScope::Run, cx), Ok(()));
    assert_eq!(installer.ran(), ["first", "second"]);

    // Once every action succeeded they are not run again before the next start.
    assert_eq!(preflight(&m, PreflightScope::Run, cx), Ok(()));
    assert_eq!(installer.ran(), ["first", "second"]);
}

#[gpui::test]
async fn a_failing_install_action_stops_the_install_and_blocks_verify(cx: &mut TestAppContext) {
    let m = Machine::new(cx);
    m.activate(&desk_with_runner("\"mac\""));
    m.harness.source.set_runner_label(Some("mac".to_string()));
    let installer = mounting_installer(&m, Some("first"));
    m.harness.source.set_installer(installer.clone());

    let problems = preflight(&m, PreflightScope::Run, cx).unwrap_err();

    // The later action never ran, and neither did verify (which would name the drive).
    assert_eq!(installer.ran(), ["first"]);
    assert_eq!(problems.len(), 1, "{problems:#?}");
    let failed = problem_of(&problems, &crate::preflight::install_requirement("first"));
    assert_eq!(failed.message, "install action first failed: exited with 1");

    // A failed install is tried again at the next start.
    let _ = preflight(&m, PreflightScope::Run, cx).unwrap_err();
    assert_eq!(installer.ran(), ["first", "first"]);
}

#[gpui::test]
async fn a_participant_whose_label_does_not_match_runs_no_install_action(cx: &mut TestAppContext) {
    let m = Machine::new(cx);
    healthy(&m);
    m.activate(&desk_with_runner("\"linux-x64\""));
    m.harness.source.set_runner_label(Some("mac".to_string()));
    let installer = mounting_installer(&m, None);
    m.harness.source.set_installer(installer.clone());

    assert_eq!(preflight(&m, PreflightScope::Run, cx), Ok(()));
    assert!(installer.ran().is_empty());
}

/// `profile` is master's `desk` at the verified commit, and this machine has no pointer; `@`
/// stands for the machine's folder.
fn commit_without_pointer(m: &Machine, profile: &str) {
    let profile = profile.replace('@', &m.root.to_string_lossy());
    m.harness.repos.commit("c1", files(&profile));
    m.harness.repos.verify("c1");
}

/// This machine is a hosted runner labeled `label`.
fn hosted_runner(m: &Machine, label: &str) {
    m.harness.source.set_runner_label(Some(label.to_string()));
    m.harness.source.set_hosted(true);
}

/// The profile check of the verify job on this machine.
fn runner_verify(m: &Machine, cx: &mut TestAppContext) -> Result<String, String> {
    let task = cx.update(|cx| m.harness.source.runner_verify(PROJECT, cx));
    cx.run_until_parked();
    futures::executor::block_on(task)
}

#[gpui::test]
async fn a_hosted_runner_with_no_pointer_installs_and_verifies_the_profile_of_its_label(
    cx: &mut TestAppContext,
) {
    let m = Machine::new(cx);
    commit_without_pointer(&m, &desk_with_runner("\"ubuntu-24.04\""));
    hosted_runner(&m, "ubuntu-24.04");
    let installer = mounting_installer(&m, None);
    m.harness.source.set_installer(installer.clone());

    let message = runner_verify(&m, cx).unwrap();

    assert_eq!(installer.ran(), ["first", "second"]);
    assert!(
        message.starts_with("profile desk: 2 install steps ran; verify --deep passed ("),
        "{message}"
    );
    assert!(message.ends_with(" requirements)"), "{message}");
    assert!(!message.contains("(0 requirements)"), "{message}");
    assert!(!message.contains("installed"), "{message}");
}

#[gpui::test]
async fn a_hosted_runner_whose_label_no_profile_lists_fails_its_profile_check(
    cx: &mut TestAppContext,
) {
    let m = Machine::new(cx);
    commit_without_pointer(&m, &desk_with_runner("\"mac\""));
    hosted_runner(&m, "ubuntu-24.04");
    let installer = mounting_installer(&m, None);
    m.harness.source.set_installer(installer.clone());

    let error = runner_verify(&m, cx).unwrap_err();

    assert!(
        error.contains("no profile lists runner label ubuntu-24.04 in [runner] labels"),
        "{error}"
    );
    assert!(installer.ran().is_empty());
}

#[gpui::test]
async fn a_hosted_runner_whose_label_several_profiles_list_fails_its_profile_check(
    cx: &mut TestAppContext,
) {
    let m = Machine::new(cx);
    let profile = desk_with_runner("\"ubuntu-24.04\"").replace('@', &m.root.to_string_lossy());
    m.harness.repos.commit(
        "c1",
        crate::definition_files::DefinitionFiles::new([
            (
                "lanes/lanes.toml".to_string(),
                crate::test_support::LANES.to_string(),
            ),
            ("profiles/desk/profile.toml".to_string(), profile.clone()),
            ("profiles/lab/profile.toml".to_string(), profile),
        ]),
    );
    m.harness.repos.verify("c1");
    hosted_runner(&m, "ubuntu-24.04");
    let installer = mounting_installer(&m, None);
    m.harness.source.set_installer(installer.clone());

    let error = runner_verify(&m, cx).unwrap_err();

    assert!(
        error.contains(
            "several profiles list runner label ubuntu-24.04 in [runner] labels: desk, lab"
        ),
        "{error}"
    );
    assert!(installer.ran().is_empty());
}

#[gpui::test]
async fn a_machine_that_is_not_hosted_with_no_pointer_checks_and_installs_nothing(
    cx: &mut TestAppContext,
) {
    let m = Machine::new(cx);
    commit_without_pointer(&m, &desk_with_runner("\"mac\""));
    m.harness.source.set_runner_label(Some("mac".to_string()));
    let installer = mounting_installer(&m, None);
    m.harness.source.set_installer(installer.clone());

    assert_eq!(preflight(&m, PreflightScope::Dispatcher, cx), Ok(()));
    assert_eq!(preflight(&m, PreflightScope::Run, cx), Ok(()));
    let report = m.verify(crate::verify::VerifyScope::Deep, cx);
    assert!(report.results.is_empty(), "{:#?}", report.results);
    assert!(installer.ran().is_empty());
}

#[gpui::test]
async fn a_failing_install_step_of_a_hosted_runner_fails_its_profile_check_naming_the_step(
    cx: &mut TestAppContext,
) {
    let m = Machine::new(cx);
    commit_without_pointer(&m, &desk_with_runner("\"ubuntu-24.04\""));
    hosted_runner(&m, "ubuntu-24.04");
    let installer = mounting_installer(&m, Some("first"));
    m.harness.source.set_installer(installer.clone());

    let error = runner_verify(&m, cx).unwrap_err();

    assert_eq!(installer.ran(), ["first"]);
    assert_eq!(
        error,
        "the profile's install and preflight: install action first failed: exited with 1"
    );
}

#[gpui::test]
async fn the_dispatcher_preflight_of_a_hosted_runner_with_no_pointer_runs_the_install_steps(
    cx: &mut TestAppContext,
) {
    let m = Machine::new(cx);
    commit_without_pointer(&m, &desk_with_runner("\"ubuntu-24.04\""));
    hosted_runner(&m, "ubuntu-24.04");
    let installer = mounting_installer(&m, None);
    m.harness.source.set_installer(installer.clone());

    // The drive is only there once the install steps ran, so the fast set ran after them.
    assert_eq!(preflight(&m, PreflightScope::Dispatcher, cx), Ok(()));
    assert_eq!(installer.ran(), ["first", "second"]);
}

/// The runner preflight of `github preflight` on this machine, made the app's lane source.
fn runner_preflight(m: &Machine, cx: &mut TestAppContext) -> Result<(), String> {
    let gated = cx.update(|cx| {
        crate::lane_source::set_global_source(m.harness.source.clone(), cx);
        crate::lane_source::runner_preflight(PROJECT, cx)
    });
    let task = gated.on().expect("a lane source runs the runner preflight");
    cx.run_until_parked();
    futures::executor::block_on(task)
        .map_err(|problems| crate::lane_source::preflight_text(&problems))
}

#[gpui::test]
async fn with_no_lane_source_there_is_no_runner_preflight(cx: &mut TestAppContext) {
    let gate = cx.update(|cx| crate::lane_source::runner_preflight(PROJECT, cx).gate());
    assert_eq!(gate, Some(bongos_hosted_model::parts::Gate::NoProfiles));
}

#[gpui::test]
async fn a_failing_install_step_fails_the_runner_preflight_with_its_text(cx: &mut TestAppContext) {
    let m = Machine::new(cx);
    commit_without_pointer(&m, &desk_with_runner("\"ubuntu-24.04\""));
    hosted_runner(&m, "ubuntu-24.04");
    let installer = mounting_installer(&m, Some("first"));
    m.harness.source.set_installer(installer.clone());

    let error = runner_preflight(&m, cx).unwrap_err();

    assert_eq!(installer.ran(), ["first"]);
    assert_eq!(error, "install action first failed: exited with 1");
}

#[gpui::test]
async fn a_runner_preflight_whose_install_steps_pass_passes(cx: &mut TestAppContext) {
    let m = Machine::new(cx);
    commit_without_pointer(&m, &desk_with_runner("\"ubuntu-24.04\""));
    hosted_runner(&m, "ubuntu-24.04");
    let installer = mounting_installer(&m, None);
    m.harness.source.set_installer(installer.clone());

    assert_eq!(runner_preflight(&m, cx), Ok(()));
    assert_eq!(installer.ran(), ["first", "second"]);
}

/// A runner's installer whose first action waits until the test opens its gate.
struct GatedInstaller {
    ran: std::sync::Mutex<Vec<String>>,
    gate: std::sync::Mutex<Option<futures::channel::oneshot::Receiver<()>>>,
}

impl crate::preflight::RunnerInstaller for GatedInstaller {
    fn install(
        &self,
        step: crate::preflight::RunnerInstall,
    ) -> futures::future::BoxFuture<'static, Result<(), String>> {
        self.ran.lock().unwrap().push(step.action.id);
        let gate = self.gate.lock().unwrap().take();
        async move {
            if let Some(gate) = gate {
                gate.await.ok();
            }
            Ok(())
        }
        .boxed()
    }
}

#[gpui::test]
async fn a_start_that_arrives_while_the_runner_installs_waits_for_that_install(
    cx: &mut TestAppContext,
) {
    let m = Machine::new(cx);
    healthy(&m);
    m.activate(&desk_with_runner("\"mac\""));
    m.harness.source.set_runner_label(Some("mac".to_string()));
    let (open, gate) = futures::channel::oneshot::channel();
    let installer = Arc::new(GatedInstaller {
        ran: std::sync::Mutex::new(Vec::new()),
        gate: std::sync::Mutex::new(Some(gate)),
    });
    m.harness.source.set_installer(installer.clone());

    let first = cx.update(|cx| m.harness.source.preflight(PROJECT, PreflightScope::Run, cx));
    cx.run_until_parked();
    let second = cx.update(|cx| {
        m.harness
            .source
            .preflight(PROJECT, PreflightScope::Dispatcher, cx)
    });
    cx.run_until_parked();
    // The first start is in its first action; the second does not start another install.
    assert_eq!(*installer.ran.lock().unwrap(), ["first"]);

    open.send(()).unwrap();
    cx.run_until_parked();
    assert_eq!(futures::executor::block_on(first), Ok(()));
    assert_eq!(futures::executor::block_on(second), Ok(()));
    assert_eq!(*installer.ran.lock().unwrap(), ["first", "second"]);
}

#[gpui::test]
async fn a_lane_job_on_a_runner_runs_no_install_action(cx: &mut TestAppContext) {
    let m = Machine::new(cx);
    healthy(&m);
    m.activate(&desk_with_runner("\"mac\""));
    m.harness.source.set_runner_label(Some("mac".to_string()));
    let installer = FakeInstaller::new(None, |_| {});
    m.harness.source.set_installer(installer.clone());

    // The lane's requirements are checked as on any participant, and nothing is installed.
    assert_eq!(
        preflight(&m, PreflightScope::Lane(lane("build", 1)), cx),
        Ok(())
    );
    assert!(installer.ran().is_empty());

    // A run installs, as the lane job left it to.
    assert_eq!(preflight(&m, PreflightScope::Run, cx), Ok(()));
    assert_eq!(installer.ran(), ["first", "second"]);
}

#[gpui::test]
async fn an_edited_install_action_runs_again(cx: &mut TestAppContext) {
    let m = Machine::new(cx);
    healthy(&m);
    let profile = desk_with_runner("\"mac\"");
    m.activate(&profile);
    m.harness.source.set_runner_label(Some("mac".to_string()));
    let installer = FakeInstaller::new(None, |_| {});
    m.harness.source.set_installer(installer.clone());

    assert_eq!(preflight(&m, PreflightScope::Run, cx), Ok(()));
    assert_eq!(preflight(&m, PreflightScope::Run, cx), Ok(()));
    assert_eq!(installer.ran(), ["first", "second"]);

    // Master's profile now makes another folder in its second action.
    let edited = profile
        .replace("{home}/b", "{home}/c")
        .replace('@', &m.root.to_string_lossy());
    assert_ne!(edited, profile.replace('@', &m.root.to_string_lossy()));
    m.harness.repos.commit("c2", files(&edited));
    m.harness.repos.land("c2");
    let read = cx.update(|cx| m.harness.source.read_master(PROJECT, cx));
    cx.run_until_parked();
    futures::executor::block_on(read);

    assert_eq!(preflight(&m, PreflightScope::Run, cx), Ok(()));
    assert_eq!(installer.ran(), ["first", "second", "first", "second"]);
}

#[test]
fn under_a_runner_label_main_is_the_confirmed_copy_and_without_one_nothing_changed() {
    use crate::preflight::{RunnerPlan, RunnerStep};
    let profile = runner_profile("[runner]\nlabels = [\"mac\"]");
    let plan = RunnerPlan::for_participant(&profile, Some("mac"));
    assert!(plan.main_is_confirmed && plan.runs_verify);
    assert_eq!(
        plan.steps,
        [
            RunnerStep::Install("first".into()),
            RunnerStep::Install("second".into()),
            RunnerStep::Verify
        ]
    );
    let none = RunnerPlan::for_participant(&profile, None);
    assert_eq!(none, RunnerPlan::default());
    assert!(!none.main_is_confirmed && none.steps.is_empty());
}

fn desk_with_required_secret(labels: &str) -> String {
    format!(
        "{}\n[secrets.DEPLOY_TOKEN]\nfrom = [\"env\"]\nrequired = true\n",
        desk_with_runner(labels)
    )
}

#[gpui::test]
async fn an_empty_required_secret_fails_a_runner_preflight_as_a_missing_secret(
    cx: &mut TestAppContext,
) {
    let m = Machine::new(cx);
    healthy(&m);
    m.activate(&desk_with_required_secret("\"mac\""));
    m.harness.source.set_runner_label(Some("mac".to_string()));
    let installer = mounting_installer(&m, None);
    m.harness.source.set_installer(installer.clone());

    // Not set, then set to nothing: both are empty.
    for value in [None, Some("")] {
        if let Some(value) = value {
            m.facts
                .env
                .lock()
                .unwrap()
                .insert("DEPLOY_TOKEN".to_string(), value.to_string());
        }
        let problems = preflight(&m, PreflightScope::Run, cx).unwrap_err();
        assert_eq!(problems.len(), 1, "{problems:#?}");
        let problem = problem_of(&problems, "secret:DEPLOY_TOKEN");
        assert!(
            problem.message.starts_with("missing secret:"),
            "{}",
            problem.message
        );
    }
    // Nothing ran: no install action and no verify.
    assert!(installer.ran().is_empty());

    m.facts
        .env
        .lock()
        .unwrap()
        .insert("DEPLOY_TOKEN".to_string(), "value".to_string());
    assert_eq!(preflight(&m, PreflightScope::Run, cx), Ok(()));
}

#[gpui::test]
async fn a_participant_without_a_runner_label_keeps_the_verify_message_for_the_secret(
    cx: &mut TestAppContext,
) {
    let m = Machine::new(cx);
    healthy(&m);
    m.activate(&desk_with_required_secret("\"mac\""));
    let problems = preflight(&m, PreflightScope::Run, cx).unwrap_err();
    assert_eq!(
        problem_of(&problems, "secret:DEPLOY_TOKEN").message,
        "secret 'DEPLOY_TOKEN' does not resolve (looked in: environment)"
    );
}

#[test]
fn an_install_step_resolves_its_own_timeout_else_ten_minutes() {
    use bongos_project_profile_model::format::RunCommand;
    let step = |timeout_minutes| RunCommand {
        script: "scripts/a.sh".to_string(),
        timeout_minutes,
        ..RunCommand::default()
    };
    assert_eq!(step(None).timeout(), Duration::from_secs(10 * 60));
    assert_eq!(step(Some(30)).timeout(), Duration::from_secs(30 * 60));
    // Out of range at runtime: clamped, never unbounded and never zero.
    assert_eq!(step(Some(0)).timeout(), Duration::from_secs(60));
    assert_eq!(step(Some(9999)).timeout(), Duration::from_secs(120 * 60));
}

#[cfg(target_os = "linux")]
mod command_timeout {
    use std::os::unix::fs::PermissionsExt as _;
    use std::path::PathBuf;
    use std::time::Duration;

    use bongos_project_profile_model::format::RunCommand;

    use crate::preflight::run_install_command;

    fn script(dir: &tempfile::TempDir, name: &str, body: &str) -> PathBuf {
        let path = dir.path().join(name);
        std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    fn run(path: PathBuf, dir: &tempfile::TempDir, limit: Duration) -> Result<(), String> {
        let command = RunCommand {
            script: "scripts/hang.sh".to_string(),
            ..RunCommand::default()
        };
        futures::executor::block_on(run_install_command(
            "desk",
            "hang",
            command,
            path,
            None,
            dir.path().to_path_buf(),
            limit,
        ))
    }

    #[test]
    fn a_step_past_its_limit_is_stopped_and_the_failure_names_id_script_and_limit() {
        let dir = tempfile::tempdir().unwrap();
        let hang = script(&dir, "hang.sh", "exec sleep 600");
        let failure = run(hang, &dir, Duration::from_secs(1)).unwrap_err();
        assert_eq!(
            failure,
            "install action hang (scripts/hang.sh) did not finish within 1 s and was stopped"
        );
    }

    #[test]
    fn a_failed_step_reports_the_last_lines_of_its_output_not_only_the_banner() {
        let dir = tempfile::tempdir().unwrap();
        let noisy = script(
            &dir,
            "noisy.sh",
            "echo 'downloading banner'\nfor i in $(seq 1 200); do echo \"progress line $i\"; done\n\
             echo 'error: the real cause' >&2\nexit 1",
        );
        let failure = run(noisy, &dir, Duration::from_secs(120)).unwrap_err();
        assert!(
            failure.starts_with("scripts/hang.sh exited with 1: "),
            "{failure}"
        );
        assert!(failure.contains("progress line 200"), "{failure}");
        assert!(failure.contains("error: the real cause"), "{failure}");
    }

    #[test]
    fn a_timed_out_step_reports_the_output_it_wrote_before_it_was_stopped() {
        let dir = tempfile::tempdir().unwrap();
        let slow = script(
            &dir,
            "slow.sh",
            "echo 'progress before the stall'\nexec sleep 600",
        );
        let failure = run(slow, &dir, Duration::from_secs(1)).unwrap_err();
        assert!(
            failure.starts_with(
                "install action hang (scripts/hang.sh) did not finish within 1 s and was stopped"
            ),
            "{failure}"
        );
        assert!(failure.contains("progress before the stall"), "{failure}");
    }

    #[test]
    fn a_step_that_finishes_within_a_generous_limit_passes() {
        let dir = tempfile::tempdir().unwrap();
        let quick = script(&dir, "quick.sh", "sleep 1");
        assert_eq!(run(quick, &dir, Duration::from_secs(120)), Ok(()));
    }
}
