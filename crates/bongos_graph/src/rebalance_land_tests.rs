//! The landing of a full rebalancer run from `before_end`, through [`GraphEdits`] into a real
//! project repository: the run's verified proposal lands as its own change by the shipped
//! declaration with the approval line and no person, the run live while the hook judges it and
//! ended only after the landing; a proposal with a pin waits for `project: approve` with the run
//! Waiting on you and holding no run slot; the amending check on the change starts no second agent
//! run; a balanced graph lands nothing; a refused landing is abandoned and fails the run; a
//! group over `max_size` is split and a started task is never touched; and a hand-landed change
//! stops the picker until `graph: rebalance` lands the new stamp.
//!
//! The runs are the shipped `rebalance` workflow in the engine runtime over the scripted runner,
//! which returns what the built-ins and the agent would; the engine's own start and settle are
//! tested in the workflow crate.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use bongos_graph_model::rebalance::{RebalanceSettings, analyze};
use bongos_lanes::{LANES_FOLDER, accept_graph_now, lanes_diagnostics, stamp_at};
use bongos_lanes_model::{StampFile, parse};
use bongos_project_repo::{CheckInput, CheckOutcome, CheckPhase, LandingCheck, MAIN_BRANCH};
use bongos_workflow::graph_edits::RUN_END_LANDING;
use bongos_workflow::landing::{ChangeRun, LandingRunEnd, LandingRuns};
use bongos_workflow::lifecycle::RunStatus;
use bongos_workflow_model::record::EndState;
use futures::FutureExt as _;
use futures::future::BoxFuture;
use gpui::TestAppContext;
use serde_json::json;

use crate::rebalance_agent_tests::shipped;
use crate::rebalance_check::{RebalanceCheck, stamp_path};
use crate::rebalance_check_tests::{
    keyboard, land, landed, main_commit, pick_at_main, row, stale, stamp_at_main,
};
use crate::rebalance_nodes::Job;
use crate::run_end_tests::{approval_wait, commits_since, ended, main_head, open_changes};
use crate::scope_hook_tests::approval_line;
use crate::test_support::*;

/// One kind of two lanes that uses area tags.
const AREAS_TABLE: &str = "schema = 1\n[[kind]]\nname = \"build\"\ncount = 2\nareas = true\n";

/// An area for `a` and nothing else: `b`, `c` and `other` stay untagged, which the amending
/// check would hand to its agent if it ran.
const TAG_A: &str =
    r#"{ "areas": [{ "task": "a", "areas": ["export"], "reason": "a is export work" }] }"#;

/// Counts the runs the amending check starts, none of which start.
struct Starter(Arc<AtomicUsize>);

impl LandingRuns for Starter {
    fn run(&self, _: &str, _: &str) -> BoxFuture<'static, LandingRunEnd> {
        self.0.fetch_add(1, Ordering::SeqCst);
        async { LandingRunEnd::NotStarted("the test starts no run".to_string()) }.boxed()
    }

    fn run_on_change(&self, _: &str, _: ChangeRun) -> BoxFuture<'static, LandingRunEnd> {
        self.run("", "")
    }
}

/// The group `big` with `x` (size 2), `y` (size 2, after `x`) and `z` (size 2, after `y`).
fn big_group() -> Vec<(&'static str, String)> {
    let leaf = |id: &str, after: &str| {
        let edge = if after.is_empty() {
            String::new()
        } else {
            format!("after = [{{ task = \"{after}\", unblock = \"merged\" }}]\n")
        };
        task_toml(id, &format!("Goal {id}"), &format!("size = 2\n{edge}"))
    };
    vec![
        ("tasks/big/task.toml", task_toml("big", "Goal big", "")),
        ("tasks/big/tasks/x/task.toml", leaf("x", "")),
        ("tasks/big/tasks/y/task.toml", leaf("y", "x")),
        ("tasks/big/tasks/z/task.toml", leaf("z", "y")),
    ]
}

fn project_toml(tables: &str) -> String {
    format!("schema = 1\nid = \"{PROJECT_ID}\"\ntitle = \"{PROJECT_TITLE}\"\n{tables}")
}

/// A world over a project with `table` as its lane table, `tables` after its `project.toml` and
/// `extra` on master, whose amending check starts no agent: the count of the runs it did start.
fn world_with(
    cx: &mut TestAppContext,
    approval: Approval,
    table: &str,
    tables: &str,
    extra: &[(&str, String)],
) -> (World, Arc<AtomicUsize>) {
    let project = project_toml(tables);
    let mut files: Vec<(&str, &str)> =
        vec![("project.toml", &project), ("lanes/lanes.toml", table)];
    files.extend(extra.iter().map(|(path, text)| (*path, text.as_str())));
    let mut world = World::with_files(cx, approval, &files);
    world.runtime.hold_success(true);
    world.repo.add_definition_rules(|rules| {
        rules.add_folder_validator(
            LANES_FOLDER,
            bongos_project_repo::FolderValidator::new(
                std::any::type_name_of_val(&lanes_diagnostics),
                |path, text, _| lanes_diagnostics(path, text, &[]),
            ),
        );
    });
    let starts = Arc::new(AtomicUsize::new(0));
    let rows = world.repo.clone();
    world.repo.add_amending_check(Arc::new(
        RebalanceCheck::new(Arc::new(move |id: &str| {
            (id == PROJECT_ID).then(|| rows.clone())
        }))
        .with_runs(Arc::new(Starter(starts.clone()))),
    ));
    (world, starts)
}

/// A world whose rebalancer run returns `proposal` verified.
fn world(cx: &mut TestAppContext, approval: Approval, proposal: &str) -> (World, Arc<AtomicUsize>) {
    let (mut world, starts) = world_with(cx, approval, AREAS_TABLE, "", &[]);
    script(&mut world, proposal);
    (world, starts)
}

/// What the nodes of the shipped rebalancer return for a verified `proposal`.
fn script(world: &mut World, proposal: &str) {
    let runner = world.runtime.runner_mut();
    runner.script("analyze", json!({ "brief": "{}", "problems": "none" }));
    runner.script("propose", json!({ "proposal": proposal }));
    runner.script(
        "verify",
        json!({ "result": "ok", "problems": "", "proposal": proposal }),
    );
}

/// The run reaches its success end and waits there for its landing.
async fn at_its_end(world: &mut World, cx: &mut TestAppContext) -> String {
    let run = world.add_scripted_run(shipped());
    let settling = world.drive_to_end(cx).await;
    assert_eq!(
        settling,
        std::slice::from_ref(&run),
        "{:#?}",
        world.state(&run)
    );
    assert_eq!(ended(world, &run), None);
    run
}

fn subject(world: &World, commit: &str) -> String {
    git(&world.repo, &["log", "-1", "--format=%s", commit])
}

fn lanes_at_main(world: &World) -> String {
    file_at_main(&world.repo, "lanes/lanes.toml").expect("the lane table")
}

async fn structure(world: &World) -> StampFile {
    stamp_at(&world.repo, &main_commit(&world.repo))
        .await
        .unwrap()
}

// PRD 10: the change lands by the shipped declaration with the hook's approval line and no
// person; the run is live while the hook judges it and `Ended` follows the landing. Its report is
// the body, its stamp and `agent = true` row are in the change, so the amending check that ran on
// it started no agent for the tasks it left untagged.
#[gpui::test]
async fn a_rebalancer_run_lands_its_change_by_its_declaration_and_ends_after_it(
    cx: &mut TestAppContext,
) {
    let (mut world, starts) = world(cx, Approval::Hook, TAG_A);
    let before = main_head(&world);
    let run = at_its_end(&mut world, cx).await;

    let landing = world.before_end(&run, cx);
    let landed = landing.await;
    assert_eq!(landed, Ok(()));
    assert_eq!(ended(&world, &run), None, "Ended only after the landing");
    world.record_endings();

    assert_eq!(commits_since(&world, &before), "1");
    assert_eq!(
        subject(&world, MAIN_BRANCH),
        "graph: rebalance (0 edges, 1 tags, 0 splits)"
    );
    let change = world.state(&run).ending.flatten().expect("the change");
    assert_eq!(
        approval_line(&world.repo, &change),
        "approved automatically: graph edits of rebalance inside own-project, profile definition"
    );
    let message = git(&world.repo, &["log", "-1", "--format=%B", MAIN_BRANCH]);
    assert!(message.contains("a gets `export`"), "{message}");
    assert!(message.contains(&format!("Bongos-Run: {run}")), "{message}");
    let task = file_at_main(&world.repo, "tasks/run/tasks/a/task.toml").unwrap();
    assert!(task.contains("areas = [\"export\"]"), "{task}");

    let stamp = stamp_at_main(&world.repo).expect("the stamp landed with the change");
    assert_eq!(stamp, structure(&world).await);
    let recorded = row(&world.repo, &stamp.digest).expect("the report row");
    assert_eq!(recorded["agent"].as_bool(), Some(true));
    assert!(
        recorded["report"]
            .as_str()
            .unwrap()
            .contains("a gets `export`")
    );

    // The amending check ran on the change and found it rebalanced: no second agent run and no
    // amendment commit of its own.
    assert_eq!(starts.load(Ordering::SeqCst), 0);
    let row = world.repo.change(&change).unwrap().unwrap();
    assert!(row.amend_commits.is_empty(), "{:?}", row.amend_commits);

    world.settle_end(&run, landed);
    assert_eq!(ended(&world, &run), Some(EndState::Succeeded));
}

// A proposal with a pin writes `[[pin]]` into the lane table, which is outside every graph edits
// scope: the change waits for `project: approve`, the run Waiting on you with no run slot or
// session, and lands once a person approves it.
#[gpui::test]
async fn a_proposal_with_a_pin_waits_for_a_person_and_holds_no_run_slot(cx: &mut TestAppContext) {
    let pin = r#"{ "lane_rules": { "pins": [{ "task": "c", "lane": "build-1" }],
                    "reason": "c needs the first lane" } }"#;
    let (mut world, _starts) = world(cx, Approval::Hook, pin);
    let mut events = world.repo.landing_events();
    let run = at_its_end(&mut world, cx).await;

    let landing = world.before_end(&run, cx);
    let change = approval_wait(&mut events).await;
    world.record_endings();
    for _ in 0..5 {
        world.runtime.tick();
    }

    let state = world.state(&run);
    assert_eq!(state.ending, Some(Some(change.clone())));
    assert_eq!(RunStatus::of(&state), RunStatus::WaitingOnYou);
    assert_eq!(bongos_workflow::gates::reasons(&state), [RUN_END_LANDING]);
    assert!(!world.runtime.is_queued(&run));
    assert_eq!(world.runtime.sessions_in_flight(), 0);
    assert_eq!(ended(&world, &run), None);
    assert!(!lanes_at_main(&world).contains("[[pin]]"));

    world
        .repo
        .approve(&change, keyboard(), now())
        .await
        .unwrap();
    let landed = landing.await;
    assert_eq!(landed, Ok(()));
    let table = lanes_at_main(&world);
    assert!(table.contains("[[pin]]"), "{table}");
    let parsed = parse(&table).expect("the table still parses");
    assert_eq!(parsed.pins.len(), 1);
    assert_eq!(
        stamp_at_main(&world.repo).unwrap(),
        structure(&world).await,
        "the stamp covers the pin"
    );
    world.settle_end(&run, landed);
    assert_eq!(ended(&world, &run), Some(EndState::Succeeded));
}

// Exemptions are written as `[[exempt]]` tables next to the table's own text.
#[gpui::test]
async fn an_exemption_is_written_into_the_lane_table(cx: &mut TestAppContext) {
    let proposal = r#"{ "lane_rules": { "exempt": [{ "tags": ["export", "docs"] }],
                         "reason": "both only read" } }"#;
    let (mut world, _starts) = world(cx, Approval::Person, proposal);
    let mut events = world.repo.landing_events();
    let run = at_its_end(&mut world, cx).await;
    let landing = world.before_end(&run, cx);
    let change = approval_wait(&mut events).await;
    world
        .repo
        .approve(&change, keyboard(), now())
        .await
        .unwrap();
    assert_eq!(landing.await, Ok(()));
    let table = lanes_at_main(&world);
    assert!(table.starts_with("schema = 1\n[[kind]]"), "{table}");
    assert!(table.contains("[[exempt]]"), "{table}");
    assert_eq!(parse(&table).unwrap().exemptions.len(), 1);
}

// A graph that needs nothing changes nothing: the first run lands the stamp, the second finds the
// graph balanced, lands nothing and leaves no working copy behind.
#[gpui::test]
async fn a_balanced_graph_lands_nothing(cx: &mut TestAppContext) {
    let (mut world, _starts) = world(cx, Approval::Hook, "{}");
    let first = at_its_end(&mut world, cx).await;
    assert_eq!(world.before_end(&first, cx).await, Ok(()));
    world.record_endings();
    world.settle_end(&first, Ok(()));
    let head = main_head(&world);
    assert_eq!(
        subject(&world, &head),
        "graph: rebalance (0 edges, 0 tags, 0 splits)"
    );
    let changed = git(&world.repo, &["show", "--name-only", "--format=", &head]);
    assert_eq!(changed.trim(), format!("definitions/{}", stamp_path()));

    let second = at_its_end(&mut world, cx).await;
    assert_eq!(world.before_end(&second, cx).await, Ok(()));
    world.record_endings();
    assert_eq!(main_head(&world), head, "nothing landed");
    assert!(open_changes(&world, &second).is_empty());
    assert_eq!(
        world.state(&second).ending,
        Some(None),
        "no change was made"
    );
    world.settle_end(&second, Ok(()));
    assert_eq!(ended(&world, &second), Some(EndState::Succeeded));
}

/// A landing check that refuses every change.
struct Refuse;

impl LandingCheck for Refuse {
    fn name(&self) -> &str {
        "no"
    }

    fn phase(&self) -> CheckPhase {
        CheckPhase::BeforeQueue
    }

    fn run(&self, _: CheckInput) -> BoxFuture<'static, CheckOutcome> {
        async { CheckOutcome::fail("not this time") }.boxed()
    }
}

// A refused landing is abandoned and fails the run at its last node with the cause.
#[gpui::test]
async fn a_refused_rebalance_is_abandoned_and_fails_the_run(cx: &mut TestAppContext) {
    let (mut world, _starts) = world(cx, Approval::Hook, TAG_A);
    world.repo.add_landing_check(Arc::new(Refuse));
    let before = main_head(&world);
    let run = at_its_end(&mut world, cx).await;

    let landed = world.before_end(&run, cx).await;
    let cause = landed.clone().unwrap_err();
    assert!(cause.contains("not this time"), "{cause}");
    world.settle_end(&run, landed);
    let (end, failure) = world.state(&run).ended.unwrap();
    assert_eq!(end, EndState::Failed);
    assert!(failure.unwrap().detail.contains("not this time"));
    assert_eq!(main_head(&world), before);
    assert!(
        open_changes(&world, &run).is_empty(),
        "the copy is abandoned"
    );
}

/// The analysis a full rebalance of master reads, with `settings`.
async fn oversized_with(world: &World, settings: &RebalanceSettings) -> Vec<String> {
    let commit = world.repo.shown_commit().await.unwrap();
    let loaded = Job::full_at(world.repo.clone(), commit)
        .load_async()
        .await
        .unwrap();
    analyze(
        &loaded.change,
        &loaded.master,
        &loaded.summary,
        loaded.table.as_ref(),
        settings,
        &loaded.facts,
    )
    .oversized
    .into_iter()
    .map(|task| task.task)
    .collect()
}

const SPLIT_BIG: &str = r#"{ "splits": [{ "task": "big",
    "parts": [{ "children": ["x", "y"] }, { "children": ["z"] }],
    "reason": "big is over the limit" }] }"#;

// An unstarted group over `max_size` is reported only with `max_size` set, and the run splits it:
// its tail moves under a new group that comes after it, and no task is lost.
#[gpui::test]
async fn an_oversized_unstarted_group_is_split_only_with_max_size(cx: &mut TestAppContext) {
    let (mut world, _starts) = world_with(
        cx,
        Approval::Hook,
        AREAS_TABLE,
        "[rebalance]\nmax_size = 3\n",
        &big_group(),
    );
    script(&mut world, SPLIT_BIG);
    let settings = world_settings(&world).await;
    assert_eq!(settings.max_size, Some(3));
    assert_eq!(oversized_with(&world, &settings).await, ["big"]);
    assert!(
        oversized_with(&world, &RebalanceSettings::default())
            .await
            .is_empty(),
        "without max_size nothing is oversized"
    );

    let before = main_head(&world);
    let run = at_its_end(&mut world, cx).await;
    assert_eq!(world.before_end(&run, cx).await, Ok(()));
    world.record_endings();
    assert_eq!(commits_since(&world, &before), "1");
    assert_eq!(
        subject(&world, MAIN_BRANCH),
        "graph: rebalance (0 edges, 0 tags, 1 splits)"
    );
    let files = git(
        &world.repo,
        &[
            "ls-tree",
            "-r",
            "--name-only",
            MAIN_BRANCH,
            "--",
            "definitions/tasks",
        ],
    );
    let home = |id: &str| -> String {
        let hits: Vec<&str> = files
            .lines()
            .filter(|path| path.ends_with(&format!("/tasks/{id}/task.toml")))
            .collect();
        assert_eq!(hits.len(), 1, "{id} lands once: {files}");
        hits[0]
            .trim_end_matches(&format!("/tasks/{id}/task.toml"))
            .to_string()
    };
    assert_eq!(home("x"), home("y"));
    assert_eq!(home("x"), "definitions/tasks/big");
    assert_ne!(
        home("z"),
        "definitions/tasks/big",
        "z moved to the new group"
    );
}

async fn world_settings(world: &World) -> RebalanceSettings {
    let commit = world.repo.shown_commit().await.unwrap();
    Job::full_at(world.repo.clone(), commit)
        .load_async()
        .await
        .unwrap()
        .settings
}

// A task with work started is never touched: a proposal that sets its size no longer applies, and
// nothing lands.
#[gpui::test]
async fn a_started_task_is_never_touched(cx: &mut TestAppContext) {
    let touch = r#"{ "sizes": [{ "task": "x", "size": 1, "reason": "x is small" }] }"#;
    let (mut world, _starts) = world_with(
        cx,
        Approval::Hook,
        AREAS_TABLE,
        "[rebalance]\nmax_size = 3\n",
        &big_group(),
    );
    script(&mut world, touch);
    mark_started(&world.repo, "x");
    let before = main_head(&world);
    let run = at_its_end(&mut world, cx).await;

    let landed = world.before_end(&run, cx).await;
    let cause = landed.clone().unwrap_err();
    assert!(cause.contains("no longer applies"), "{cause}");
    assert!(cause.contains('x'), "{cause}");
    world.settle_end(&run, landed);
    assert_eq!(main_head(&world), before);
    assert!(open_changes(&world, &run).is_empty());
    let task = file_at_main(&world.repo, "tasks/big/tasks/x/task.toml").unwrap();
    assert!(task.contains("size = 2"), "{task}");
}

// PRD 13: with the check off a hand-landed change leaves the stamp behind and the picker refuses
// it; `graph: rebalance` lands the stamp of the new structure and the picker picks again.
#[gpui::test]
async fn a_rebalance_lands_the_stamp_a_hand_landed_change_left_behind(cx: &mut TestAppContext) {
    let table = crate::rebalance_check_tests::TABLE;
    let (mut world, _starts) = world_with(
        cx,
        Approval::Hook,
        table,
        "[rebalance]\non_landing = false\n",
        &[],
    );
    script(&mut world, "{}");
    accept_graph_now(&world.repo, keyboard(), "work/", now())
        .await
        .unwrap();
    assert_eq!(stale(&pick_at_main(&world.repo)), None);

    let added = (
        "tasks/run/tasks/d/task.toml".to_string(),
        task_toml(
            "d",
            "Goal d",
            "size = 1\nafter = [{ task = \"c\", unblock = \"merged\" }]\n",
        ),
    );
    let by_hand = crate::rebalance_check_tests::change(&world.repo, "by-hand", &[added]);
    landed(land(&world.repo, &by_hand));
    let refused = stale(&pick_at_main(&world.repo)).expect("the picker refuses a stale graph");
    assert_eq!(refused, "graph changed since the stamp: added Goal d");

    let run = at_its_end(&mut world, cx).await;
    assert_eq!(world.before_end(&run, cx).await, Ok(()));
    world.record_endings();
    world.settle_end(&run, Ok(()));
    assert_eq!(stale(&pick_at_main(&world.repo)), None);
}
