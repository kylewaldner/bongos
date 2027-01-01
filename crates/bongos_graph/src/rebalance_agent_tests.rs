//! The agent path of the `rebalance` amending check, through real landings of a project
//! repository: the check starts the shipped `rebalance` workflow on the change, which runs here
//! in a runtime with the real built-ins `rebalance-analyze` and `rebalance-verify` and a
//! [`FakeRunner`] scripting the agent's proposal. The runtime stands in for the engine's
//! main-thread loop; how the engine starts and reports such a run is tested in the workflow
//! crate.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use bongos_graph_model::lands_at_end;
use bongos_lanes::{LANES_FOLDER, lanes_diagnostics};
use bongos_lanes_model::StampFile;
use bongos_project_repo::{
    CheckInput, CheckOutcome, CheckPhase, CommitId, LandMode, LandRequest, LandingCheck,
    LandingEvent, LandingResult, MAIN_BRANCH, ProjectRepo, TreeRef,
};
use bongos_project_repo_model::{ChangeMeta, PersonAtKeyboard};
use bongos_work_model::commands::Context as WorkContext;
use bongos_work_model::store::Project;
use bongos_workflow::builtin_nodes::BuiltinNodes;
use bongos_workflow::landing::{ChangeRun, LandingRunEnd, LandingRunReport, LandingRuns};
use bongos_workflow::runtime::fake::FakeRunner;
use bongos_workflow::runtime::{ProjectSource, RunBinding, RunFacts, RunSetup, RunSpec, Runtime};
use bongos_workflow::shipped::{FILES, REBALANCE};
use bongos_workflow::worktrees::{RunWorktree, TaskCheckout, short_id};
use bongos_workflow_model::inputs::{Input, OVERRIDE_SOURCE};
use bongos_workflow_model::record::{EndState, RunSubject, RunToml, StartedBy};
use bongos_workflow_model::validate::{REBALANCE_ANALYZE, REBALANCE_VERIFY};
use bongos_workflow_model::{Definition, Limits, parse};
use futures::executor::block_on;
use futures::future::BoxFuture;
use serde_json::json;
use tempfile::TempDir;

use crate::edits::GRAPH_NAMESPACE;
use crate::rebalance_check::{REBALANCE_CHECK, RebalanceCheck, rebalance_key, stamp_path};
use crate::rebalance_nodes::{self, Spawn};
use crate::test_support::{
    PROJECT_ID, PROJECT_TITLE, file_at_main, git, now, project_with, task_toml, wait_for_event,
};

/// One kind of two lanes that uses area tags.
const TABLE: &str = "schema = 1\n[[kind]]\nname = \"build\"\ncount = 2\nareas = true\n";

/// The shipped rebalancer.
pub(crate) fn shipped() -> Definition {
    let file = FILES
        .iter()
        .find(|file| file.path == "rebalance/workflow.toml")
        .expect("the rebalancer is shipped");
    parse(file.contents).unwrap()
}

/// The runs the check starts, run to their end in a runtime of their own.
struct Runs {
    runtime: Runtime<FakeRunner>,
    root: TempDir,
    definition: Definition,
    project: Project,
    files: PathBuf,
    started: Vec<String>,
    /// The person's run of the rebalancer that waits for a slot, when there is one.
    by_hand: Option<String>,
}

impl Runs {
    fn new(repo: &ProjectRepo, limits: Limits) -> Self {
        let mut runtime = Runtime::new(limits, FakeRunner::new());
        runtime.runner_mut().auto_finish = true;
        let lookup_repo = repo.clone();
        let (analyze, verify) = rebalance_nodes::nodes(
            Arc::new(move |id: &str| (id == PROJECT_ID).then(|| lookup_repo.clone())),
            Spawn::Inline,
        );
        let builtins = BuiltinNodes::default();
        builtins.insert(REBALANCE_ANALYZE, analyze);
        builtins.insert(REBALANCE_VERIFY, verify);
        runtime.set_builtins(builtins);
        let main = git(repo, &["rev-parse", MAIN_BRANCH]);
        let tree = block_on(repo.load_work_tree_at(&TreeRef::Commit(CommitId(main)))).unwrap();
        Self {
            runtime,
            root: TempDir::new().unwrap(),
            definition: shipped(),
            project: tree.projects[0].clone(),
            files: repo.location().files.clone(),
            started: Vec::new(),
            by_hand: None,
        }
    }

    fn id(&self) -> String {
        format!(
            "01900000-0000-7000-8000-{:012}",
            self.started.len() + usize::from(self.by_hand.is_some()) + 1
        )
    }

    fn binding(
        &self,
        id: &str,
        snapshot: PathBuf,
        inputs: Vec<Input>,
        by: StartedBy,
    ) -> RunBinding {
        let run_dir = self.root.path().join("runs").join(id);
        RunBinding {
            workflow: REBALANCE.to_string(),
            task_id: String::new(),
            task_dir: self.root.path().to_path_buf(),
            attempt_dir: run_dir.join("1"),
            worktree: RunWorktree {
                run_dir: run_dir.clone(),
                path: snapshot.clone(),
                branch: String::new(),
                git_dir: PathBuf::new(),
            },
            run_dir,
            checkout: TaskCheckout {
                slug: String::new(),
                worktree: None,
                branch: None,
            },
            inputs,
            setup: RunSetup {
                snapshot: true,
                project: Some(ProjectSource {
                    project: self.project.clone(),
                    files_dir: self.files.clone(),
                    definitions: snapshot.join("definitions"),
                }),
                facts: RunFacts {
                    unattended: true,
                    started_by: Some(by),
                    test_mode: false,
                },
                ..RunSetup::default()
            },
        }
    }

    fn add(&mut self, id: &str, binding: RunBinding, by: StartedBy) {
        let spec = RunSpec {
            id: id.to_string(),
            definition: self.definition.clone(),
            attempt_dir: binding.attempt_dir.clone(),
            loop_bound: 20,
        };
        self.runtime.add(spec).unwrap();
        self.runtime.bind(id, binding);
        self.runtime.set_started_by(id, by);
    }

    /// A person's run of the rebalancer, which counts against the cap of hand-started runs.
    fn start_by_hand(&mut self, snapshot: PathBuf) -> String {
        let id = self.id();
        let binding = self.binding(&id, snapshot, Vec::new(), StartedBy::Person);
        self.add(&id, binding, StartedBy::Person);
        self.by_hand = Some(id.clone());
        id
    }

    fn run(&mut self, workflow: &str, change: ChangeRun) -> LandingRunReport {
        assert_eq!(workflow, REBALANCE);
        assert_eq!(change.result_of.as_deref(), Some(REBALANCE_VERIFY));
        let id = self.id();
        let inputs = change
            .inputs
            .iter()
            .map(|(name, value)| Input {
                name: name.clone(),
                value: Some(value.clone()),
                source: OVERRIDE_SOURCE.to_string(),
                missing: false,
            })
            .collect();
        let binding = self.binding(&id, change.snapshot, inputs, StartedBy::Landing);
        self.add(&id, binding, StartedBy::Landing);
        self.started.push(id.clone());
        for _ in 0..200 {
            self.runtime.tick();
            if self
                .runtime
                .state(&id)
                .is_some_and(|state| state.ended.is_some())
            {
                break;
            }
        }
        let state = self.runtime.state(&id).unwrap();
        let failure_end = state.ended.as_ref().is_some_and(|(_, failure)| {
            failure.as_ref().is_some_and(|failure| {
                failure.reason == bongos_workflow_model::FailureReason::FailureEndReached
            })
        });
        let end = match &state.ended {
            Some((EndState::Succeeded, _)) => LandingRunEnd::Succeeded,
            Some((_, failure)) => LandingRunEnd::Failed(
                failure
                    .as_ref()
                    .map(|failure| failure.detail.clone())
                    .unwrap_or_default(),
            ),
            None => panic!("the rebalancer did not end: {state:#?}"),
        };
        let result = state
            .finished
            .iter()
            .rev()
            .find(|finished| finished.key.node == "verify" && finished.result.is_some())
            .and_then(|finished| finished.result.clone());
        LandingRunReport {
            run: Some(id),
            end,
            result,
            failure_end,
        }
    }

    fn proposals(&self) -> usize {
        self.runtime
            .runner()
            .started
            .iter()
            .filter(|(_, key)| key.node == "propose")
            .count()
    }
}

#[derive(Clone)]
struct Starter(Arc<Mutex<Runs>>);

impl LandingRuns for Starter {
    fn run(&self, _: &str, _: &str) -> BoxFuture<'static, LandingRunEnd> {
        panic!("the rebalancer never starts on a task")
    }

    fn run_on_change_report(
        &self,
        workflow: &str,
        change: ChangeRun,
    ) -> BoxFuture<'static, LandingRunReport> {
        let report = self.0.lock().unwrap().run(workflow, change);
        Box::pin(std::future::ready(report))
    }
}

/// Holds every landing with no verdict while it is shut, so the change's author can commit again.
struct Gate(Arc<AtomicBool>);

impl LandingCheck for Gate {
    fn name(&self) -> &str {
        "gate"
    }

    fn phase(&self) -> CheckPhase {
        CheckPhase::BeforeQueue
    }

    fn run(&self, _: CheckInput) -> BoxFuture<'static, CheckOutcome> {
        let outcome = if self.0.load(Ordering::SeqCst) {
            CheckOutcome::Pass
        } else {
            CheckOutcome::no_verdict("the gate is shut")
        };
        Box::pin(std::future::ready(outcome))
    }
}

struct World {
    _root: TempDir,
    repo: ProjectRepo,
    runs: Arc<Mutex<Runs>>,
}

/// `project.toml` with `tables` after it.
fn project_toml(tables: &str) -> String {
    format!("schema = 1\nid = \"{PROJECT_ID}\"\ntitle = \"{PROJECT_TITLE}\"\n{tables}")
}

/// The test project with a lane table that uses area tags, `a` tagged `export` on master, and
/// `extra`; its rebalancer's proposal is `proposal`.
fn world_with(extra: &[(&str, &str)], proposal: &str, limits: Limits) -> World {
    let root = TempDir::new().unwrap();
    let a = task_toml("a", "Goal a", "areas = [\"export\"]\nsize = 1\n");
    let mut files = vec![
        ("lanes/lanes.toml", TABLE),
        ("tasks/run/tasks/a/task.toml", a.as_str()),
    ];
    files.extend_from_slice(extra);
    let repo = project_with(&root, &files);
    repo.add_definition_rules(|rules| {
        rules.add_folder_validator(
            LANES_FOLDER,
            bongos_project_repo::FolderValidator::new(
                std::any::type_name_of_val(&lanes_diagnostics),
                |path, text, _| lanes_diagnostics(path, text, &[]),
            ),
        );
    });
    let runs = Arc::new(Mutex::new(Runs::new(&repo, limits)));
    runs.lock()
        .unwrap()
        .runtime
        .runner_mut()
        .script("propose", json!({ "proposal": proposal }));
    let rows = repo.clone();
    let check = RebalanceCheck::new(Arc::new(move |id: &str| {
        (id == PROJECT_ID).then(|| rows.clone())
    }))
    .with_runs(Arc::new(Starter(runs.clone())));
    repo.add_amending_check(Arc::new(check));
    World {
        _root: root,
        repo,
        runs,
    }
}

fn world(proposal: &str) -> World {
    world_with(&[], proposal, Limits::default())
}

fn keyboard() -> WorkContext {
    WorkContext::at_keyboard(PersonAtKeyboard::for_test())
}

/// A working copy of `repo` named `name` writing `files` (paths under `definitions/`).
fn change(repo: &ProjectRepo, name: &str, files: &[(&str, String)]) -> (String, PathBuf) {
    block_on(async {
        let copy = repo
            .create_working_copy(name, "work/", &keyboard().author, now())
            .await
            .unwrap();
        write(&copy.path, files);
        (copy.change_id, copy.path)
    })
}

fn write(copy: &std::path::Path, files: &[(&str, String)]) {
    for (path, text) in files {
        let path = copy.join("definitions").join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
}

fn land(repo: &ProjectRepo, change_id: &str) -> LandingResult {
    let request = LandRequest {
        meta: ChangeMeta::new("graph: change", keyboard().author),
        mode: LandMode::Land,
    };
    block_on(repo.land_as_person(change_id, request, keyboard(), now())).unwrap()
}

fn landed(result: LandingResult) -> String {
    match result {
        LandingResult::Landed { commit } => commit,
        other => panic!("expected a landing, got {other:?}"),
    }
}

fn no_verdict(result: LandingResult) -> String {
    match result {
        LandingResult::NoVerdict { reason } => reason.to_string(),
        other => panic!("expected no verdict, got {other:?}"),
    }
}

fn main_commit(repo: &ProjectRepo) -> String {
    git(repo, &["rev-parse", MAIN_BRANCH])
}

fn stamp_at_main(repo: &ProjectRepo) -> Option<StampFile> {
    file_at_main(repo, &stamp_path()).map(|text| StampFile::parse(&text).unwrap())
}

fn structure_at_main(repo: &ProjectRepo) -> StampFile {
    block_on(bongos_lanes::stamp_at(repo, &main_commit(repo))).unwrap()
}

fn row(repo: &ProjectRepo, digest: &str) -> Option<toml::Value> {
    let writer = repo.state().and_then(|state| state.writer()).unwrap();
    writer
        .read(|read| read.kv(GRAPH_NAMESPACE).get(&rebalance_key(digest)))
        .unwrap()
}

fn task_at_main(repo: &ProjectRepo, path: &str) -> toml::Table {
    toml::from_str(&file_at_main(repo, path).expect("the task is on master")).unwrap()
}

/// The messages of the change's amend commits, oldest first.
fn amend_messages(repo: &ProjectRepo, change_id: &str) -> Vec<String> {
    let row = repo.change(change_id).unwrap().unwrap();
    row.amend_commits
        .iter()
        .map(|amend| {
            assert_eq!(amend.check, REBALANCE_CHECK);
            git(repo, &["log", "-1", "--format=%B", &amend.commit])
        })
        .collect()
}

fn started(world: &World) -> Vec<String> {
    world.runs.lock().unwrap().started.clone()
}

/// The new task `d` under `run`: no tags of its own, no size and no edge.
fn bare_d() -> (&'static str, String) {
    ("tasks/run/tasks/d/task.toml", task_toml("d", "Goal d", ""))
}

/// A proposal that tags, sizes and orders `d`.
const COMPLETE_D: &str = r#"{
  "areas": [{ "task": "d", "areas": ["export"], "reason": "it writes the export" }],
  "sizes": [{ "task": "d", "size": 2, "reason": "two jobs" }],
  "edges": [{ "from": "d", "to": "c", "kind": "after", "add": true, "reason": "it needs c's plan" }]
}"#;

// PRD 11: a change adding a task with no tags, size or edge runs the rebalancer once; its tags,
// size and edge are amended into the change with the stamp of the amended tree, and the report is
// recorded with `agent = true`.
#[test]
fn a_change_with_an_untagged_task_lands_amended_by_the_rebalancer() {
    let world = world(COMPLETE_D);
    let (change_id, _) = change(&world.repo, "bare", &[bare_d()]);
    landed(land(&world.repo, &change_id));

    assert_eq!(started(&world).len(), 1, "one rebalancer run");
    let d = task_at_main(&world.repo, "tasks/run/tasks/d/task.toml");
    assert_eq!(
        d["areas"].as_array().unwrap(),
        &[toml::Value::from("export")]
    );
    assert_eq!(d["size"].as_integer(), Some(2));
    assert_eq!(d["after"][0]["task"].as_str(), Some("c"));
    let stamp = stamp_at_main(&world.repo).expect("the amendment writes the stamp");
    assert_eq!(stamp, structure_at_main(&world.repo));
    let row = row(&world.repo, &stamp.digest).expect("the report is recorded");
    assert_eq!(row.get("agent").and_then(toml::Value::as_bool), Some(true));
    let amends = amend_messages(&world.repo, &change_id);
    assert_eq!(amends.len(), 1, "{amends:?}");
    assert!(
        amends[0].contains(
            "1 edges, 1 tags, 0 splits; it needs c's plan; it writes the export; two jobs"
        ),
        "{amends:?}"
    );
}

// A proposal that touches a task the change does not add is sent back once, then the run stops at
// `stuck`: the change waits with no verdict naming the problem, and nothing lands.
#[test]
fn a_proposal_touching_an_existing_task_is_revised_then_waits_outside_its_bounds() {
    let world = world(
        r#"{ "sizes": [{ "task": "a", "size": 3, "reason": "a is bigger than it looks" }] }"#,
    );
    let master = main_commit(&world.repo);
    let (change_id, _) = change(&world.repo, "bare", &[bare_d()]);
    let reason = no_verdict(land(&world.repo, &change_id));

    assert!(
        reason.starts_with(&format!(
            "{REBALANCE_CHECK}: rebalancer proposal outside its bounds: size of a: task a is outside the amendment"
        )),
        "{reason}"
    );
    assert_eq!(main_commit(&world.repo), master);
    assert_eq!(
        world.runs.lock().unwrap().proposals(),
        2,
        "a proposal and one revision"
    );
}

// PRD Scenario 1: an added leaf over the project's `max_size` with two todos is split into one child
// per part, each holding its todos.
#[test]
fn a_splittable_added_leaf_over_max_size_is_split_into_children() {
    let project = project_toml("\n[rebalance]\nmax_size = 2\n");
    let world = world_with(
        &[("project.toml", project.as_str())],
        r#"{
          "splits": [{ "task": "d", "parts": [
            { "todos": ["t-one"], "size": 2 },
            { "todos": ["t-two"], "size": 2 }
          ], "reason": "two separate halves" }]
        }"#,
        Limits::default(),
    );
    let d = task_toml(
        "d",
        "Goal d",
        "areas = [\"export\"]\nsize = 4\nafter = [{ task = \"c\", unblock = \"merged\" }]\n\
         [[todos]]\nid = \"t-one\"\nname = \"write the parser\"\n\
         [[todos]]\nid = \"t-two\"\nname = \"write the printer\"\n",
    );
    let (change_id, _) = change(&world.repo, "big", &[("tasks/run/tasks/d/task.toml", d)]);
    landed(land(&world.repo, &change_id));

    let listed = git(
        &world.repo,
        &[
            "ls-tree",
            "-r",
            "--name-only",
            MAIN_BRANCH,
            "definitions/tasks/run/tasks/d",
        ],
    );
    let children: Vec<&str> = listed
        .lines()
        .filter(|path| path.ends_with("/task.toml") && path.contains("/d/tasks/"))
        .collect();
    assert_eq!(children.len(), 2, "{listed}");
    let mut todos: Vec<String> = children
        .iter()
        .map(|path| {
            let text = git(&world.repo, &["show", &format!("{MAIN_BRANCH}:{path}")]);
            let table: toml::Table = toml::from_str(&text).unwrap();
            table["todos"][0]["id"].as_str().unwrap().to_string()
        })
        .collect();
    todos.sort();
    assert_eq!(todos, ["t-one", "t-two"]);
    assert_eq!(
        stamp_at_main(&world.repo),
        Some(structure_at_main(&world.repo))
    );
}

// After the rebalancer leaves a new tag in place, the rerun of the amended change finds the
// stamp it recorded with `agent = true` and is unchanged, so no second run starts and the change
// lands. The landing-mode run itself lands nothing: only the change does.
#[test]
fn a_new_tag_the_rebalancer_left_alone_starts_no_second_run_and_the_change_lands() {
    let world = world("{}");
    let d = task_toml(
        "d",
        "Goal d",
        "areas = [\"brand-new\"]\nsize = 1\nafter = [{ task = \"c\", unblock = \"merged\" }]\n",
    );
    let before = main_commit(&world.repo);
    let (change_id, _) = change(
        &world.repo,
        "new-tag",
        &[("tasks/run/tasks/d/task.toml", d)],
    );
    landed(land(&world.repo, &change_id));

    assert_eq!(started(&world).len(), 1, "no second rebalancer run");
    let d = task_at_main(&world.repo, "tasks/run/tasks/d/task.toml");
    assert_eq!(
        d["areas"].as_array().unwrap(),
        &[toml::Value::from("brand-new")]
    );
    let stamp = stamp_at_main(&world.repo).unwrap();
    assert_eq!(stamp, structure_at_main(&world.repo));
    // One landing: the change with its amendment, and nothing the run landed itself.
    let landings = git(
        &world.repo,
        &[
            "rev-list",
            "--first-parent",
            "--count",
            &format!("{before}..{MAIN_BRANCH}"),
        ],
    );
    assert_eq!(landings, "1");
}

// The rebalancer started by a landing check never lands at its end; one started by a person does.
#[test]
fn a_landing_mode_rebalancer_run_lands_nothing_at_its_end() {
    let definition = shipped();
    let record = |started_by| {
        let text = format!(
            "schema = 1\nid = \"01900000-0000-7000-8000-000000000001\"\nworkflow = \"rebalance\"\n\
             layer = \"shipped\"\ncreated = \"2026-03-01T10:00:00Z\"\nstarted_by = \"{started_by}\"\n\
             subject = {{ kind = \"project\", id = \"{PROJECT_ID}\" }}\n"
        );
        RunToml::parse(&text).unwrap()
    };
    let landing = record("landing");
    assert_eq!(
        landing.subject,
        RunSubject::Project {
            id: PROJECT_ID.to_string()
        }
    );
    assert!(!lands_at_end(&definition, &landing));
    assert!(lands_at_end(&definition, &record("person")));
}

// An author commit after the amendment drops it, so the next landing runs the rebalancer again.
#[test]
fn an_author_commit_after_the_amendment_runs_the_rebalancer_once_more() {
    let world = world(COMPLETE_D);
    let open = Arc::new(AtomicBool::new(false));
    world.repo.add_landing_check(Arc::new(Gate(open.clone())));
    let (change_id, copy) = change(&world.repo, "bare", &[bare_d()]);
    assert_eq!(
        no_verdict(land(&world.repo, &change_id)),
        "gate: the gate is shut"
    );
    assert_eq!(started(&world).len(), 1);

    write(
        &copy,
        &[(
            "tasks/other/task.toml",
            task_toml("other", "Goal other, reworded", ""),
        )],
    );
    open.store(true, Ordering::SeqCst);
    // The person's grant was for the earlier version, so the new one waits for an approval.
    let mut events = world.repo.landing_events();
    let landing = {
        let repo = world.repo.clone();
        let change_id = change_id.clone();
        std::thread::spawn(move || land(&repo, &change_id))
    };
    block_on(wait_for_event(&mut events, |id, event| {
        id == change_id && matches!(event, LandingEvent::Waiting { .. })
    }));
    block_on(world.repo.approve(&change_id, keyboard(), now())).unwrap();
    landed(landing.join().unwrap());
    assert_eq!(started(&world).len(), 2, "the rebalancer ran again");
    let d = task_at_main(&world.repo, "tasks/run/tasks/d/task.toml");
    assert_eq!(d["size"].as_integer(), Some(2));
}

// The rebalancer's run is a landing run: it starts and ends while the cap of hand-started runs
// leaves no slot, and a person's run of it waits Queued.
#[test]
fn the_rebalancer_run_is_not_counted_against_the_hand_start_cap() {
    let limits = Limits {
        max_concurrent_runs: 0,
        max_concurrent_sessions: Some(4),
        ..Limits::default()
    };
    let world = world_with(&[], COMPLETE_D, limits);
    let snapshot = world.repo.location().repository.clone();
    let by_hand = world.runs.lock().unwrap().start_by_hand(snapshot);
    let (change_id, _) = change(&world.repo, "bare", &[bare_d()]);
    landed(land(&world.repo, &change_id));

    assert_eq!(started(&world).len(), 1);
    let runs = world.runs.lock().unwrap();
    let waiting = runs.runtime.state(&by_hand).unwrap();
    assert!(waiting.ended.is_none(), "the person's run waits for a slot");
    assert!(
        !runs
            .runtime
            .runner()
            .started
            .iter()
            .any(|(run, _)| *run == by_hand),
        "the person's run never started a node"
    );
}

// An added group over `max_size` cannot be split by a landing: what can be amended is, the stamp
// is written, and the amendment says the task needs a split.
#[test]
fn an_oversized_added_group_is_reported_and_not_split() {
    let project = project_toml("\n[rebalance]\nmax_size = 2\n");
    let world = world_with(
        &[("project.toml", project.as_str())],
        "{}",
        Limits::default(),
    );
    let group = task_toml(
        "g",
        "Search index",
        "areas = [\"export\"]\nafter = [{ task = \"c\", unblock = \"merged\" }]\n",
    );
    let first = task_toml("g1", "Index the names", "size = 2\n");
    let second = task_toml(
        "g2",
        "Index the bodies",
        "size = 2\nafter = [{ task = \"g1\", unblock = \"merged\" }]\n",
    );
    let (change_id, _) = change(
        &world.repo,
        "group",
        &[
            ("tasks/run/tasks/g/task.toml", group),
            ("tasks/run/tasks/g/tasks/g1/task.toml", first),
            ("tasks/run/tasks/g/tasks/g2/task.toml", second),
        ],
    );
    landed(land(&world.repo, &change_id));

    let amends = amend_messages(&world.repo, &change_id);
    assert_eq!(amends.len(), 1, "{amends:?}");
    assert!(
        amends[0].contains("Search index (size 4 over 2) needs a split: run graph: rebalance"),
        "{amends:?}"
    );
    let listed = git(
        &world.repo,
        &[
            "ls-tree",
            "-r",
            "--name-only",
            MAIN_BRANCH,
            "definitions/tasks/run/tasks/g",
        ],
    );
    assert_eq!(listed.lines().count(), 3, "not split: {listed}");
    assert_eq!(
        stamp_at_main(&world.repo),
        Some(structure_at_main(&world.repo))
    );
}

// A run that fails gives no verdict naming the run, and nothing lands.
#[test]
fn a_failed_rebalancer_run_gives_no_verdict_naming_the_run() {
    let world = world(COMPLETE_D);
    world
        .runs
        .lock()
        .unwrap()
        .runtime
        .runner_mut()
        .fail("propose", 10);
    let master = main_commit(&world.repo);
    let (change_id, _) = change(&world.repo, "bare", &[bare_d()]);
    let reason = no_verdict(land(&world.repo, &change_id));
    let run = started(&world).pop().unwrap();
    assert!(
        reason.starts_with(&format!(
            "{REBALANCE_CHECK}: rebalancer run {} failed: ",
            short_id(&run)
        )),
        "{reason}"
    );
    assert_eq!(main_commit(&world.repo), master);
}

// A workflow named `rebalance` without a `rebalance-verify` node fails validation.
#[test]
fn a_rebalancer_without_a_verify_node_fails_validation() {
    let mut definition = shipped();
    assert!(
        crate::validate_hook::check_rebalancer(
            &definition,
            &bongos_workflow_model::FsSource::new(".")
        )
        .is_empty()
    );
    definition.nodes.retain(|node| {
        node.use_node
            .as_ref()
            .is_none_or(|used| used.value != REBALANCE_VERIFY)
    });
    let problems = crate::validate_hook::check_rebalancer(
        &definition,
        &bongos_workflow_model::FsSource::new("."),
    );
    assert_eq!(
        problems
            .iter()
            .map(|problem| problem.message.as_str())
            .collect::<Vec<_>>(),
        ["rebalancer workflow needs a rebalance-verify node"]
    );
    definition.name = "other".to_string();
    assert!(
        crate::validate_hook::check_rebalancer(
            &definition,
            &bongos_workflow_model::FsSource::new(".")
        )
        .is_empty()
    );
}
