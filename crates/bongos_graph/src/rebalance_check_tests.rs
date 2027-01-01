//! The `rebalance` amending check through real landings of a project repository: a complete
//! change lands with the lane stamp refreshed and its report recorded, and with no agent; a project
//! without a lane table or with `on_landing = false` gets no stamp; a state write never runs the
//! check; a pin edit refreshes the stamp; a change that needs rebalancing waits while the workflow
//! engine is off; of two concurrent changes the second goes back and lands with the stamp of both;
//! and with the check off the picker refuses a hand-landed change until `lanes: accept graph`.

use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use bongos_lanes::{LANES_FOLDER, accept_graph_now, lanes_diagnostics, read_stamp, stamp_at};
use bongos_lanes_model::{
    LaneId, LanesState, LiveFacts, PickOptions, PickOutcome, StampFile, WaitReason, from_work_tree,
    parse, pick,
};
use bongos_project_repo::{
    AmendOutcome, AmendingCheck, CheckInput, CommitId, LandMode, LandRequest, LandingEvent,
    LandingResult, LandingWait, MAIN_BRANCH, ProjectRepo, Stamp, TreeRef,
};
use bongos_project_repo_model::{
    ChangeMeta, ChangeSummary, PersonAtKeyboard, RelPath, TaskStateRecord,
};
use bongos_work_model::Status;
use bongos_work_model::commands::Context as WorkContext;
use futures::FutureExt as _;
use futures::executor::block_on;
use futures::future::BoxFuture;
use tempfile::TempDir;

use crate::edits::GRAPH_NAMESPACE;
use crate::rebalance_check::{
    NO_ENGINE, REBALANCE_CHECK, RebalanceCheck, rebalance_key, stamp_path,
};
use crate::test_support::{
    PROJECT_ID, PROJECT_TITLE, file_at_main, git, now, project_with, task_toml, wait_for_event,
};

/// One kind of two lanes that does not use areas.
pub const TABLE: &str = "schema = 1\n[[kind]]\nname = \"build\"\ncount = 2\nareas = false\n";

/// [`TABLE`] with `other` pinned to `build`.
const PINNED: &str = "schema = 1\n[[kind]]\nname = \"build\"\ncount = 2\nareas = false\n\
                      [[pin]]\ntask = \"other\"\nkind = \"build\"\n";

const OFF: &str = "\n[rebalance]\non_landing = false\n";

/// The rebalance check, counting what it does.
#[derive(Default)]
pub struct Counts {
    pub amends: AtomicUsize,
    pub amended: AtomicUsize,
    spent: Mutex<Duration>,
}

struct Counted {
    inner: RebalanceCheck,
    counts: Arc<Counts>,
}

impl AmendingCheck for Counted {
    fn name(&self) -> &str {
        self.inner.name()
    }

    fn applies(&self, summary: &ChangeSummary) -> bool {
        self.inner.applies(summary)
    }

    fn stamp(&self, input: &CheckInput) -> Stamp {
        self.inner.stamp(input)
    }

    fn stamp_paths(&self) -> Vec<RelPath> {
        self.inner.stamp_paths()
    }

    fn amend(&self, input: CheckInput, writable: &Path) -> BoxFuture<'static, AmendOutcome> {
        let started = Instant::now();
        let future = self.inner.amend(input, writable);
        *self.counts.spent.lock().unwrap() += started.elapsed();
        self.counts.amends.fetch_add(1, Ordering::SeqCst);
        let counts = self.counts.clone();
        async move {
            let outcome = future.await;
            if matches!(outcome, AmendOutcome::Amended { .. }) {
                counts.amended.fetch_add(1, Ordering::SeqCst);
            }
            outcome
        }
        .boxed()
    }
}

fn project_toml(tables: &str) -> String {
    format!("schema = 1\nid = \"{PROJECT_ID}\"\ntitle = \"{PROJECT_TITLE}\"\n{tables}")
}

/// The test project with `extra` on master, the lanes folder known to its landings and the
/// rebalance check, whose rows go to the project itself.
pub fn project(root: &TempDir, extra: &[(&str, &str)]) -> (ProjectRepo, Arc<Counts>) {
    let repo = project_with(root, extra);
    repo.add_definition_rules(|rules| {
        rules.add_folder_validator(
            LANES_FOLDER,
            bongos_project_repo::FolderValidator::new(
                std::any::type_name_of_val(&lanes_diagnostics),
                |path, text, _| lanes_diagnostics(path, text, &[]),
            ),
        );
    });
    let rows = repo.clone();
    let inner = RebalanceCheck::new(Arc::new(move |id: &str| {
        (id == PROJECT_ID).then(|| rows.clone())
    }));
    let counts = Arc::new(Counts::default());
    repo.add_amending_check(Arc::new(Counted {
        inner,
        counts: counts.clone(),
    }));
    (repo, counts)
}

pub fn keyboard() -> WorkContext {
    WorkContext::at_keyboard(PersonAtKeyboard::for_test())
}

/// A task under `run` with a size and an edge to its sibling `after`: nothing left to rebalance.
pub fn complete(id: &str, after: &str) -> (String, String) {
    (
        format!("tasks/run/tasks/{id}/task.toml"),
        task_toml(
            id,
            &format!("Goal {id}"),
            &format!("size = 1\nafter = [{{ task = \"{after}\", unblock = \"merged\" }}]\n"),
        ),
    )
}

/// A working copy of `repo` named `name` writing `files` (paths under `definitions/`).
pub fn change(repo: &ProjectRepo, name: &str, files: &[(String, String)]) -> String {
    block_on(async {
        let copy = repo
            .create_working_copy(name, "work/", &keyboard().author, now())
            .await
            .unwrap();
        for (path, text) in files {
            let path = copy.path.join("definitions").join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
        copy.change_id
    })
}

fn request() -> LandRequest {
    LandRequest {
        meta: ChangeMeta::new("graph: change", keyboard().author),
        mode: LandMode::Land,
    }
}

/// Lands `change_id` as the person at the keyboard.
pub fn land(repo: &ProjectRepo, change_id: &str) -> LandingResult {
    block_on(repo.land_as_person(change_id, request(), keyboard(), now())).unwrap()
}

pub fn landed(result: LandingResult) -> String {
    match result {
        LandingResult::Landed { commit } => commit,
        other => panic!("expected a landing, got {other:?}"),
    }
}

pub fn main_commit(repo: &ProjectRepo) -> String {
    git(repo, &["rev-parse", MAIN_BRANCH])
}

/// The stamp recorded on master, `None` when it has none.
pub fn stamp_at_main(repo: &ProjectRepo) -> Option<StampFile> {
    file_at_main(repo, &stamp_path()).map(|text| StampFile::parse(&text).unwrap())
}

/// The stamp of master's structure, as `lanes: accept graph` computes it.
pub fn structure_at_main(repo: &ProjectRepo) -> StampFile {
    block_on(stamp_at(repo, &main_commit(repo))).unwrap()
}

pub fn row(repo: &ProjectRepo, digest: &str) -> Option<toml::Value> {
    let writer = repo.state().and_then(|state| state.writer()).unwrap();
    writer
        .read(|read| read.kv(GRAPH_NAMESPACE).get(&rebalance_key(digest)))
        .unwrap()
}

fn task_ids(stamp: &StampFile) -> Vec<&str> {
    stamp.tasks.keys().map(|task| task.0.as_str()).collect()
}

/// The paths the commit `commit` changed.
fn changed_by(repo: &ProjectRepo, commit: &str) -> Vec<String> {
    git(
        repo,
        &["diff", "--name-only", &format!("{commit}^"), commit],
    )
    .lines()
    .map(str::to_string)
    .collect()
}

// A project with a lane table and no stamp gets its first stamp with its first task change: the
// stamp of the landed structure, written as an amendment, with the report recorded and no agent.
#[test]
fn a_complete_change_lands_with_the_stamp_refreshed_and_no_agent() {
    let root = TempDir::new().unwrap();
    let (repo, counts) = project(&root, &[("lanes/lanes.toml", TABLE)]);
    assert_eq!(stamp_at_main(&repo), None);

    let change_id = change(&repo, "complete", &[complete("d", "c")]);
    let commit = landed(land(&repo, &change_id));

    let recorded = stamp_at_main(&repo).expect("the landing records a stamp");
    assert_eq!(recorded, structure_at_main(&repo));
    assert!(task_ids(&recorded).contains(&"d"), "{recorded:?}");
    assert!(changed_by(&repo, &commit).contains(&format!("definitions/{}", stamp_path())));
    // Amended once, then unchanged on the amended tree.
    assert_eq!(counts.amended.load(Ordering::SeqCst), 1);
    let row = row(&repo, &recorded.digest).expect("the fast path records its report");
    assert_eq!(row.get("agent").and_then(toml::Value::as_bool), Some(false));
    assert_eq!(
        row.get("digest").and_then(toml::Value::as_str),
        Some(recorded.digest.as_str())
    );
    let report = row.get("report").and_then(toml::Value::as_str).unwrap();
    assert!(report.contains("critical path"), "{report}");
    let message = git(&repo, &["log", "-1", "--format=%B", MAIN_BRANCH]);
    assert!(
        !message.contains("workflow"),
        "no workflow wrote any part: {message}"
    );
}

// Without a lane table, or with `on_landing = false`, the check writes no stamp.
#[test]
fn a_project_without_a_lane_table_or_with_on_landing_off_gets_no_stamp() {
    let root = TempDir::new().unwrap();
    let (repo, counts) = project(&root, &[]);
    let change_id = change(&repo, "no-table", &[complete("d", "c")]);
    let commit = landed(land(&repo, &change_id));
    assert_eq!(stamp_at_main(&repo), None);
    assert_eq!(
        changed_by(&repo, &commit),
        ["definitions/tasks/run/tasks/d/task.toml"]
    );
    assert_eq!(counts.amended.load(Ordering::SeqCst), 0);

    let root = TempDir::new().unwrap();
    let project_file = project_toml(OFF);
    let (repo, counts) = project(
        &root,
        &[("project.toml", &project_file), ("lanes/lanes.toml", TABLE)],
    );
    // Even a change that is not complete lands: the check is off.
    let bare = (
        "tasks/run/tasks/e/task.toml".to_string(),
        task_toml("e", "Goal e", ""),
    );
    let change_id = change(&repo, "off", &[bare]);
    let commit = landed(land(&repo, &change_id));
    assert_eq!(stamp_at_main(&repo), None);
    assert_eq!(
        changed_by(&repo, &commit),
        ["definitions/tasks/run/tasks/e/task.toml"]
    );
    assert_eq!(counts.amended.load(Ordering::SeqCst), 0);
}

// A change that leaves the rebalancer something to do waits with no verdict while the workflow
// engine is off, and master does not move.
#[test]
fn a_change_that_needs_rebalancing_waits_without_the_workflow_engine() {
    let root = TempDir::new().unwrap();
    let (repo, _counts) = project(&root, &[("lanes/lanes.toml", TABLE)]);
    let master = main_commit(&repo);
    let bare = (
        "tasks/run/tasks/e/task.toml".to_string(),
        task_toml("e", "Goal e", ""),
    );
    let change_id = change(&repo, "bare", &[bare]);
    let result = land(&repo, &change_id);
    let LandingResult::NoVerdict { reason } = result else {
        panic!("expected no verdict, got {result:?}");
    };
    assert_eq!(
        reason,
        LandingWait::Check {
            check: REBALANCE_CHECK.to_string(),
            reason: NO_ENGINE.to_string(),
        }
    );
    assert_eq!(main_commit(&repo), master);
}

// A state write lands nothing and never runs the check; the stamp ignores statuses.
#[test]
fn a_state_only_write_never_invokes_the_check() {
    let root = TempDir::new().unwrap();
    let (repo, counts) = project(&root, &[("lanes/lanes.toml", TABLE)]);
    landed(land(&repo, &change(&repo, "first", &[complete("d", "c")])));
    let amends = counts.amends.load(Ordering::SeqCst);
    let master = main_commit(&repo);
    let recorded = stamp_at_main(&repo).unwrap();

    let writer = repo.state().and_then(|state| state.writer()).unwrap();
    writer
        .transact(|tx| {
            tx.set_task(
                "other",
                TaskStateRecord {
                    status: Status::Cancelled,
                    ..TaskStateRecord::default()
                },
            )?;
            tx.set_task(
                "d",
                TaskStateRecord {
                    status: Status::Done,
                    ..TaskStateRecord::default()
                },
            )
        })
        .unwrap();

    assert_eq!(counts.amends.load(Ordering::SeqCst), amends);
    assert_eq!(main_commit(&repo), master);
    assert_eq!(stamp_at_main(&repo), Some(recorded.clone()));
    assert_eq!(structure_at_main(&repo), recorded);
}

// A change that only edits the lane table's pins refreshes the stamp.
#[test]
fn a_change_editing_pins_refreshes_the_stamp() {
    let root = TempDir::new().unwrap();
    let (repo, counts) = project(&root, &[("lanes/lanes.toml", TABLE)]);
    landed(land(&repo, &change(&repo, "first", &[complete("d", "c")])));
    let before = stamp_at_main(&repo).unwrap();

    let pins = ("lanes/lanes.toml".to_string(), PINNED.to_string());
    let commit = landed(land(&repo, &change(&repo, "pins", &[pins])));

    let after = stamp_at_main(&repo).unwrap();
    assert_ne!(after.digest, before.digest);
    // The same tasks: only the table's part of the digest moved.
    assert_eq!(after.tasks, before.tasks);
    assert_eq!(after, structure_at_main(&repo));
    assert_eq!(
        changed_by(&repo, &commit),
        [
            "definitions/lanes/lanes.toml".to_string(),
            format!("definitions/{}", stamp_path())
        ]
    );
    assert_eq!(counts.amended.load(Ordering::SeqCst), 2);
}

// Of two changes checked against the same master, the one that waited is sent back once the other
// lands, and lands with the stamp of the combined structure.
#[test]
fn the_second_of_two_concurrent_changes_lands_with_the_stamp_of_both() {
    let root = TempDir::new().unwrap();
    let (repo, counts) = project(&root, &[("lanes/lanes.toml", TABLE)]);
    let first = change(&repo, "first", &[complete("d", "c")]);
    let second = change(&repo, "second", &[complete("e", "c")]);
    let mut events = repo.landing_events();

    // The second lands with no person's grant: amended, it waits for an approval.
    let waiting = repo.clone();
    let second_id = second.clone();
    let landing = std::thread::spawn(move || {
        block_on(waiting.land_now(&second_id, request(), now())).unwrap()
    });
    block_on(wait_for_event(&mut events, |id, event| {
        id == second && matches!(event, LandingEvent::Waiting { .. })
    }));
    assert_eq!(counts.amended.load(Ordering::SeqCst), 1);

    landed(land(&repo, &first));
    let alone = stamp_at_main(&repo).unwrap();
    assert!(!task_ids(&alone).contains(&"e"));

    block_on(repo.approve(&second, keyboard(), now())).unwrap();
    landed(landing.join().unwrap());

    let both = stamp_at_main(&repo).unwrap();
    assert_eq!(both, structure_at_main(&repo));
    let ids = task_ids(&both);
    assert!(ids.contains(&"d") && ids.contains(&"e"), "{ids:?}");
    assert_ne!(both.digest, alone.digest);
    // The second was amended again on the rebased tree.
    assert_eq!(counts.amended.load(Ordering::SeqCst), 3);
}

/// What the picker says for the lane `build-1` on master, with master's stamp.
pub fn pick_at_main(repo: &ProjectRepo) -> PickOutcome {
    let master = main_commit(repo);
    let tree =
        block_on(repo.load_work_tree_at(&TreeRef::Commit(CommitId(master.clone())))).unwrap();
    let slug = tree.projects.first().unwrap().slug.clone();
    let graph = from_work_tree(&tree, &slug, &LiveFacts::default()).unwrap();
    let table = parse(TABLE).unwrap();
    let opts = PickOptions {
        stamp: block_on(read_stamp(repo, &master)).unwrap(),
        ..PickOptions::default()
    };
    pick(
        &graph,
        &LanesState::default(),
        &table,
        &LaneId::new("build", 1),
        &opts,
    )
}

/// The stale graph text of `outcome`, if the picker refused for it.
pub fn stale(outcome: &PickOutcome) -> Option<String> {
    let PickOutcome::Nothing { reasons, .. } = outcome else {
        return None;
    };
    reasons
        .iter()
        .find(|waiting| matches!(waiting.reason, WaitReason::StaleGraph { .. }))
        .map(|waiting| waiting.reason.to_string())
}

// With the check off, a change landed by hand leaves the stamp behind: the picker refuses until
// `lanes: accept graph` lands the stamp of the new structure.
#[test]
fn the_picker_refuses_a_hand_landed_change_while_the_check_is_off_until_accept_graph() {
    let root = TempDir::new().unwrap();
    let project_file = project_toml(OFF);
    let (repo, _counts) = project(
        &root,
        &[("project.toml", &project_file), ("lanes/lanes.toml", TABLE)],
    );
    block_on(accept_graph_now(&repo, keyboard(), "work/", now())).unwrap();
    assert_eq!(stale(&pick_at_main(&repo)), None);

    landed(land(
        &repo,
        &change(&repo, "by-hand", &[complete("d", "c")]),
    ));
    let refused = stale(&pick_at_main(&repo)).expect("the picker refuses a stale graph");
    assert_eq!(refused, "graph changed since the stamp: added Goal d");

    block_on(accept_graph_now(&repo, keyboard(), "work/", now())).unwrap();
    assert_eq!(stale(&pick_at_main(&repo)), None);
}

mod perf_tests {
    use super::*;

    // On a graph of 200 tasks the fast path's analysis and stamp, every time the landing runs the
    // check, take well under 5 s in all.
    #[test]
    fn the_fast_path_on_200_tasks_takes_under_five_seconds() {
        let mut files: Vec<(String, String)> = (0..200)
            .map(|index| {
                let after = if index == 0 {
                    String::new()
                } else {
                    format!(
                        "after = [{{ task = \"p{}\", unblock = \"merged\" }}]\n",
                        index - 1
                    )
                };
                (
                    format!("tasks/p{index}/task.toml"),
                    task_toml(
                        &format!("p{index}"),
                        &format!("Goal p{index}"),
                        &format!("size = 1\n{after}"),
                    ),
                )
            })
            .collect();
        files.push(("lanes/lanes.toml".to_string(), TABLE.to_string()));
        let extra: Vec<(&str, &str)> = files
            .iter()
            .map(|(path, text)| (path.as_str(), text.as_str()))
            .collect();
        let root = TempDir::new().unwrap();
        let (repo, counts) = project(&root, &extra);

        let next = (
            "tasks/q/task.toml".to_string(),
            task_toml(
                "q",
                "Goal q",
                "size = 1\nafter = [{ task = \"p199\", unblock = \"merged\" }]\n",
            ),
        );
        landed(land(&repo, &change(&repo, "big", &[next])));

        let recorded = stamp_at_main(&repo).unwrap();
        assert_eq!(recorded, structure_at_main(&repo));
        assert!(recorded.tasks.len() > 200);
        assert_eq!(counts.amended.load(Ordering::SeqCst), 1);
        let spent = *counts.spent.lock().unwrap();
        assert!(spent < Duration::from_secs(5), "the check took {spent:?}");
    }
}
