//! The `github` host verbs over a real project repository in a temporary directory: the profiles
//! and the workflow hashes read at a commit, and the preflight and prepare refusals.

use std::collections::BTreeMap;
use std::rc::Rc;
use std::sync::Arc;

use bongos_definitions_check_model::DefinitionFiles;
use bongos_forge::{CallOptions, FakeForge, RepoRef};
use bongos_hosted::dispatch::{
    DISPATCHER_ENGINE, LaneSeen, PASS_RECORD, PassRecord, PassStore, PassWrite, Records, SeamInput,
    SeamReport, Stored,
};
use bongos_hosted::github_words::AUTHORITY_REFUSAL;
use bongos_hosted_model::HostedSettings;
use bongos_lanes_model::{
    LanesState, NodeProgress, Progress, ProgressLifecycle, TaskId, TaskState,
};
use bongos_project_repo::{
    Git, Identity, Location, MAIN_BRANCH, ProjectRepo, SharedState as _, StateApplyHooks,
    StateHandle, StateStore,
};
use bongos_project_repo_model::authority::{EngineId, RecordKey};
use bongos_work_engine::pr_watch::Verdict;
use bongos_work_model::fixtures::{after, done, file_mut, group, id_of, pr_ship, tree};
use bongos_work_model::store::WorkTree;
use bongos_work_model::{Extra, ResultKind, ResultState, TaskResult, UnblockPoint};
use futures::executor::block_on;
use gpui::{Task, TestAppContext};
use tempfile::TempDir;

use crate::github_host::{
    HostWatch, HostedQueues, PassHolds, PassWatchRules, PlanSettings, RunnerPreflight,
    RunnerVerify, VERIFY_SANDBOX_PROBE, free_fix_item, graph_with_verdicts, health_step,
    hosted_explain, hosted_view, load_at, pick_under_budget, plan_from_files, preflight, prepare,
    profiles_at, project_workflow_hashes, publish_hosted_view, queue_fixes, runner_checks,
    set_runner_preflight, set_runner_verify, task_facts, watcher_files_at, watchers_step,
    with_fix_lines, with_record_results,
};
use crate::remote_claims_tests::FakeRemote;

const GITHUB_AUTHORITY: &str = "schema = 1\nid = \"project-1\"\ntitle = \"Invoicing\"\n[authority]\nsystem = \"github\"\nhandoff = 1\n";
const LOCAL_AUTHORITY: &str = "schema = 1\nid = \"project-1\"\ntitle = \"Invoicing\"\n";

/// A project repository inside `root` whose `definitions/` holds `files`, committed on `main`
/// once, with its state store open for writing.
fn project(root: &TempDir, files: &[(&str, &str)]) -> ProjectRepo {
    let folder = root.path().join("project");
    let state = folder.join("state");
    std::fs::create_dir_all(&state).unwrap();
    let location = Location {
        id: "project-1".to_string(),
        repository: folder.join("repository"),
        working_copies: folder.join("working-copies"),
        files: folder.join("files"),
        state,
        folder,
        remote: None,
        converted_from: None,
    };
    let definitions = location.repository.join("definitions");
    for (path, text) in files {
        let path = definitions.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    std::fs::create_dir_all(&location.files).unwrap();
    let git = Git::locate().expect("git is installed").isolated();
    block_on(async {
        git.init_repo(&location.repository, MAIN_BRANCH)
            .await
            .unwrap();
        git.commit_all(&location.repository, "create", &Identity::default())
            .await
            .unwrap();
    });
    let writer =
        Arc::new(StateStore::open_writer_with_hooks(&location, &StateApplyHooks::new()).unwrap());
    ProjectRepo::new(location, git).with_state(StateHandle::Writer(writer))
}

fn main_commit(repo: &ProjectRepo) -> String {
    block_on(
        repo.git()
            .run(&repo.location().repository, &["rev-parse", MAIN_BRANCH]),
    )
    .unwrap()
    .trim()
    .to_string()
}

#[test]
fn the_profiles_at_a_commit_leave_out_one_that_does_not_parse() {
    let root = TempDir::new().unwrap();
    let repo = project(
        &root,
        &[
            ("project.toml", GITHUB_AUTHORITY),
            (
                "profiles/desk/profile.toml",
                "schema = 1\nname = \"Desk\"\n",
            ),
            (
                "profiles/hosted/profile.toml",
                "schema = 1\nname = \"Hosted\"\n",
            ),
            (
                "profiles/broken/profile.toml",
                "schema = 1\nname = \"B\"\nspeed = 3\n",
            ),
            ("profiles/empty/notes.md", "no profile here\n"),
        ],
    );
    let commit = main_commit(&repo);

    let profiles = block_on(profiles_at(&repo, &commit)).unwrap();

    let mut names: Vec<String> = profiles
        .iter()
        .map(|profile| profile.name.clone())
        .collect();
    names.sort();
    assert_eq!(names, ["Desk", "Hosted"]);
}

#[test]
fn a_project_with_no_profiles_has_none() {
    let root = TempDir::new().unwrap();
    let repo = project(&root, &[("project.toml", GITHUB_AUTHORITY)]);
    let commit = main_commit(&repo);
    assert!(block_on(profiles_at(&repo, &commit)).unwrap().is_empty());
}

#[test]
fn each_project_workflow_hashes_as_a_run_copied_from_its_folder_records() {
    let root = TempDir::new().unwrap();
    let repo = project(
        &root,
        &[
            ("project.toml", GITHUB_AUTHORITY),
            ("workflows/build/workflow.toml", "name = \"build-it\"\n"),
            ("workflows/build/prompts/work.md", "Build it.\n"),
            ("workflows/check/workflow.toml", "name = \"check\"\n"),
            ("workflows/nameless/workflow.toml", "schema = 1\n"),
            ("workflows/no-definition/notes.md", "nothing\n"),
            ("workflows/loose.toml", "name = \"loose\"\n"),
        ],
    );
    let commit = main_commit(&repo);
    let folder = |name: &str| {
        repo.location()
            .repository
            .join("definitions/workflows")
            .join(name)
    };

    let hashes = block_on(project_workflow_hashes(&repo, &commit));

    let names: Vec<&str> = hashes.keys().map(String::as_str).collect();
    assert_eq!(names, ["build-it", "check"], "by the name, not the folder");
    assert_eq!(
        hashes["build-it"],
        bongos_workflow::definitions::definition_hash(&folder("build"))
    );
    assert_eq!(
        hashes["check"],
        bongos_workflow::definitions::definition_hash(&folder("check"))
    );
    assert_ne!(hashes["build-it"], hashes["check"]);
}

#[test]
fn a_commit_with_no_workflows_has_no_hashes() {
    let root = TempDir::new().unwrap();
    let repo = project(&root, &[("project.toml", GITHUB_AUTHORITY)]);
    let commit = main_commit(&repo);
    assert!(block_on(project_workflow_hashes(&repo, &commit)).is_empty());
    assert!(block_on(project_workflow_hashes(&repo, "not-a-commit")).is_empty());
}

#[test]
fn the_watcher_files_at_a_commit_are_those_under_watchers() {
    let root = TempDir::new().unwrap();
    let repo = project(
        &root,
        &[
            ("project.toml", GITHUB_AUTHORITY),
            ("watchers/stall.toml", "use = \"stall\"\nenabled = false\n"),
            ("watchers/scripts/look.sh", "echo hi\n"),
            ("triggers/triggers.toml", "schema = 1\n"),
        ],
    );
    let commit = main_commit(&repo);

    let files = block_on(watcher_files_at(&repo, &commit)).unwrap();

    let paths: Vec<&str> = files.keys().map(String::as_str).collect();
    assert_eq!(paths, ["watchers/scripts/look.sh", "watchers/stall.toml"]);
    assert_eq!(
        files["watchers/stall.toml"],
        "use = \"stall\"\nenabled = false\n"
    );
    assert!(block_on(watcher_files_at(&repo, "not-a-commit")).is_err());
}

/// The records of hosted lane `hosted-build-1/build-1` working task `t1` in provider run 6501,
/// silent since its record was first seen an hour before `now`.
fn silent_lane(now: u64) -> Records {
    let runner = 7_000_000_000_000_i64;
    let minute = 60_000;
    let progress = Progress {
        lifecycle: ProgressLifecycle::Running,
        started_at: Some(runner),
        progress_at: Some(runner + minute),
        last_event_at: Some(runner + minute),
        checked: true,
        nodes: vec![NodeProgress {
            key: "build".into(),
            attempt: Some(1),
            try_started_at: Some(runner),
            last_output_at: Some(runner + minute),
            ..NodeProgress::default()
        }],
        ..Progress::default()
    };
    let engine = EngineId::new("hosted-build-1").unwrap();
    let stored = |version: &str, body: String| Stored {
        version: version.into(),
        body,
    };
    let mut records = Records::new();
    let mut lane = toml::Table::new();
    lane.insert("task".into(), "t1".into());
    lane.insert("progress".into(), toml::Value::try_from(&progress).unwrap());
    records.insert(
        RecordKey::Lane {
            engine,
            lane: "build-1".into(),
        },
        stored("lane-v", toml::to_string(&lane).unwrap()),
    );
    let claim = "engine = \"hosted-build-1\"\nlane = \"build-1\"\nstate = \"active\"\n\
         [run]\nrun_id = \"6501\"\nattempt = 1\nurl = \"https://example.invalid/runs/6501\"\n";
    records.insert(
        RecordKey::Task("t1".into()),
        stored("task-v", claim.to_string()),
    );
    let pass = PassRecord {
        at: now - 3600,
        lanes_seen: vec![LaneSeen {
            lane: "hosted-build-1/build-1".into(),
            version: "lane-v".into(),
            at: now - 3600,
            ..LaneSeen::default()
        }],
        ..PassRecord::default()
    };
    records.insert(
        RecordKey::Hosted(PASS_RECORD.into()),
        stored("pass-v", pass.to_toml_string()),
    );
    records
}

// The pass's watchers step judges the hosted lanes with the declarations it was given: a lane
// silent past the bound raises the overrun watcher's line, delivered once as an inbox item on the
// remote, and the first sightings are handed back for the pass record.
#[test]
fn the_watchers_step_judges_hosted_lanes_and_delivers_to_the_remote_inbox() {
    let now = 1_800_000_000;
    let remote = Arc::new(FakeRemote::default());
    let overrun =
        bongos_supervision_model::watchers::parse("watchers/overrun.toml", "use = \"overrun\"\n")
            .unwrap();
    let mut watch = HostWatch {
        state: remote.clone(),
        project: "project-1".into(),
        rules: PassWatchRules {
            declarations: Ok(vec![overrun]),
            thresholds: Default::default(),
        },
        triggers: Box::new(bongos_hosted_model::healing::NoStopTriggers),
    };
    let records = silent_lane(now);
    let mut settings = HostedSettings::default();
    settings.switches.health_actions = true;
    let forge = FakeForge::new();
    let repo = RepoRef::parse("owner/project").unwrap();
    let call = CallOptions::default();
    let input = SeamInput {
        records: &records,
        settings: &settings,
        report_only: false,
        now,
        engine: DISPATCHER_ENGINE,
        forge: &*forge,
        repo: &repo,
        call: &call,
        runs: None,
        kinds: &[],
    };

    let report = watchers_step(Some(&mut watch), &input);

    assert!(
        report
            .notes
            .iter()
            .any(|note| note.contains("overran by silence")),
        "{report:?}"
    );
    let item = RecordKey::Inbox("hosted-watch-overrun-6501-build".into());
    let read = block_on(remote.read_fresh(std::slice::from_ref(&item))).unwrap();
    assert!(
        read.get(&item).is_some(),
        "the line is an item on the remote"
    );
    let seen = report.lanes_seen.expect("the sightings are kept");
    assert_eq!(seen[0].at, now - 3600);

    // No rules (supervision is off): nothing is judged and the sightings are left as they were.
    let none = watchers_step(None, &input);
    assert_eq!(none, SeamReport::default());

    // Declarations that cannot be read are said, and nothing is judged.
    watch.rules.declarations = Err("git failed".into());
    let failed = watchers_step(Some(&mut watch), &input);
    assert!(
        failed
            .notes
            .iter()
            .any(|note| note.contains("could not be read (git failed)")),
        "{failed:?}"
    );
}

/// A store with no records that refuses every write.
struct NoStore;

impl PassStore for NoStore {
    fn read_fresh(&self, _keys: &[RecordKey]) -> Result<Records, String> {
        Ok(Records::new())
    }

    fn list_hosted(&self) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }

    fn swap(&self, _writes: Vec<PassWrite>) -> Result<(), String> {
        Err("no writes here".into())
    }
}

/// A dead-hold step that releases one hold and says one note.
struct OneRelease;

impl PassHolds for OneRelease {
    fn release(&mut self, _store: &dyn PassStore, _input: &SeamInput) -> SeamReport {
        SeamReport {
            holds_released: vec!["pool gpu: ticket 1 of hosted-build-1 (no live run)".into()],
            notes: vec!["health: one note".into()],
            ..SeamReport::default()
        }
    }
}

// The health step's report carries the dead-hold step's releases and notes after the give-backs'.
#[test]
fn the_health_step_adds_the_released_holds() {
    let records = Records::new();
    let settings = HostedSettings::default();
    let forge = FakeForge::new();
    let repo = RepoRef::parse("owner/project").unwrap();
    let call = CallOptions::default();
    let input = SeamInput {
        records: &records,
        settings: &settings,
        report_only: false,
        now: 1_800_000_000,
        engine: DISPATCHER_ENGINE,
        forge: &*forge,
        repo: &repo,
        call: &call,
        runs: None,
        kinds: &[],
    };
    let given = SeamReport {
        gave_back: vec!["task t1".into()],
        notes: vec!["health: given".into()],
        ..SeamReport::default()
    };
    let holds: &mut (dyn PassHolds + 'static) = &mut OneRelease;

    let report = health_step(given.clone(), Some(holds), true, &NoStore, &input);

    assert_eq!(report.gave_back, ["task t1"]);
    assert_eq!(
        report.holds_released,
        ["pool gpu: ticket 1 of hosted-build-1 (no live run)"]
    );
    assert_eq!(report.notes, ["health: given", "health: one note"]);
    assert_eq!(
        health_step(given.clone(), None, true, &NoStore, &input),
        given
    );
}

/// A dead-hold step that counts its calls, over a store that counts its reads and writes.
#[derive(Default)]
struct CountedHolds {
    released: usize,
}

impl PassHolds for CountedHolds {
    fn release(&mut self, store: &dyn PassStore, _input: &SeamInput) -> SeamReport {
        self.released += 1;
        let _ = store.read_fresh(&[]);
        SeamReport::default()
    }
}

/// A store that counts every read and write it is asked for.
#[derive(Default)]
struct CountingStore {
    calls: std::sync::atomic::AtomicUsize,
}

impl PassStore for CountingStore {
    fn read_fresh(&self, _keys: &[RecordKey]) -> Result<Records, String> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(Records::new())
    }

    fn list_hosted(&self) -> Result<Vec<String>, String> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(Vec::new())
    }

    fn swap(&self, _writes: Vec<PassWrite>) -> Result<(), String> {
        self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        Ok(())
    }
}

// With the job budget off the health step never runs the dead-hold step, so it reads and writes
// nothing on the remote; on, it runs it once.
#[test]
fn the_health_step_releases_no_holds_with_the_job_budget_off() {
    let records = Records::new();
    let settings = HostedSettings::default();
    let forge = FakeForge::new();
    let repo = RepoRef::parse("owner/project").unwrap();
    let call = CallOptions::default();
    let input = SeamInput {
        records: &records,
        settings: &settings,
        report_only: false,
        now: 1_800_000_000,
        engine: DISPATCHER_ENGINE,
        forge: &*forge,
        repo: &repo,
        call: &call,
        runs: None,
        kinds: &[],
    };
    let given = SeamReport {
        gave_back: vec!["task t1".into()],
        ..SeamReport::default()
    };

    let mut off = CountedHolds::default();
    let off_store = CountingStore::default();
    let report = health_step(given.clone(), Some(&mut off), false, &off_store, &input);
    assert_eq!(report, given);
    assert_eq!(off.released, 0);
    assert_eq!(off_store.calls.load(std::sync::atomic::Ordering::SeqCst), 0);

    let mut on = CountedHolds::default();
    let on_store = CountingStore::default();
    health_step(given, Some(&mut on), true, &on_store, &input);
    assert_eq!(on.released, 1);
    assert_eq!(on_store.calls.load(std::sync::atomic::Ordering::SeqCst), 1);
}

/// The stops a step fired through its triggers, kept for the test to read.
#[derive(Clone, Default)]
struct RecordingTriggers(Arc<std::sync::Mutex<Vec<bongos_hosted_model::healing::StopFacts>>>);

impl bongos_hosted_model::healing::StopTriggers for RecordingTriggers {
    fn fire(
        &mut self,
        stop: &bongos_hosted_model::healing::StopFacts,
    ) -> Result<Vec<bongos_hosted_model::healing::StopFired>, String> {
        self.0.lock().unwrap().push(stop.clone());
        Ok(vec![bongos_hosted_model::healing::StopFired {
            trigger: "page".into(),
            item: "alerts#1".into(),
            folded: false,
        }])
    }
}

// The watchers step fires the project's triggers through the host's own triggers: a `Watcher`
// stop for the line, with its run and task, once; a pass whose record keeps the key fires nothing.
#[test]
fn the_watchers_step_fires_the_project_triggers_once_per_line() {
    let now = 1_800_000_000;
    let remote = Arc::new(FakeRemote::default());
    let overrun =
        bongos_supervision_model::watchers::parse("watchers/overrun.toml", "use = \"overrun\"\n")
            .unwrap();
    let fired = RecordingTriggers::default();
    let mut watch = HostWatch {
        state: remote,
        project: "project-1".into(),
        rules: PassWatchRules {
            declarations: Ok(vec![overrun]),
            thresholds: Default::default(),
        },
        triggers: Box::new(fired.clone()),
    };
    let mut records = silent_lane(now);
    let settings = HostedSettings::default();
    let forge = FakeForge::new();
    let repo = RepoRef::parse("owner/project").unwrap();
    let call = CallOptions::default();
    let mut run = |records: &Records| -> SeamReport {
        let input = SeamInput {
            records,
            settings: &settings,
            report_only: false,
            now,
            engine: DISPATCHER_ENGINE,
            forge: &*forge,
            repo: &repo,
            call: &call,
            runs: None,
            kinds: &[],
        };
        watchers_step(Some(&mut watch), &input)
    };

    let report = run(&records);
    let stops = fired.0.lock().unwrap().clone();
    assert_eq!(stops.len(), 1, "{report:?}");
    assert_eq!(
        stops[0].source,
        bongos_hosted_model::healing::StopSource::Watcher("overrun".into())
    );
    assert_eq!(stops[0].run.as_deref(), Some("6501"));
    assert_eq!(stops[0].task.as_deref(), Some("t1"));
    assert_eq!(report.stops_fired, vec![report.watch_alerts[0].key.clone()]);

    // The next pass reads the key in its record and fires nothing more.
    let pass = PassRecord {
        stops_fired: report.stops_fired.clone(),
        ..PassRecord::parse(&records[&RecordKey::Hosted(PASS_RECORD.into())].body).unwrap()
    };
    records.insert(
        RecordKey::Hosted(PASS_RECORD.into()),
        Stored {
            version: "pass-v2".into(),
            body: pass.to_toml_string(),
        },
    );
    let again = run(&records);
    assert_eq!(fired.0.lock().unwrap().len(), 1, "{again:?}");
    assert_eq!(again.stops_fired, report.stops_fired);
}

const PR_A: &str = "https://github.com/acme/widgets/pull/1";

/// A project whose task `a` is implemented and reviewed with its pull request open (its ship
/// todo has no workflow, so no lane takes it), and whose task `b` waits for that pull request to
/// merge; with its graph and lane table loaded as the pass loads them.
fn merge_waiting_project() -> (crate::read_modes::Loaded, WorkTree) {
    let mut a = done(pr_ship("a"), &[0, 1]);
    file_mut(&mut a).result = Some(TaskResult {
        kind: ResultKind::Pr,
        url: Some(PR_A.to_string()),
        state: Some(ResultState::Open),
        urls: Vec::new(),
        extra: Extra::new(),
    });
    let mut b = after(pr_ship("b"), "a", UnblockPoint::Merged);
    file_mut(&mut b).todos[0].workflow = Some("implement".to_string());
    let tree = tree(vec![a, b]);
    let live = crate::host::live_facts_on_disk(&tree);
    let graph = bongos_lanes_model::from_work_tree(&tree, "p", &live).unwrap();
    let table =
        bongos_lanes_model::parse("schema = 1\n[[kind]]\nname = \"build\"\ncount = 1\n").unwrap();
    let loaded = crate::read_modes::Loaded {
        graph,
        table,
        options: Default::default(),
    };
    (loaded, tree)
}

// A hosted pass sequence: while a's pull request is open no job of the kind is planned for b;
// once the merged step of a pass found it merged, that same pass's plan starts a job for b,
// though the tree at the commit still says open. A closed pull request frees nothing.
#[test]
fn a_merged_pull_request_unblocks_the_waiting_task_in_the_pass_that_sees_it() {
    let (loaded, tree) = merge_waiting_project();
    let b = TaskId::new(id_of(&tree, "b"));
    let a = id_of(&tree, "a");
    let merged = Arc::new(std::sync::Mutex::new(Vec::new()));
    let explain = hosted_explain(
        loaded,
        tree.clone(),
        merged.clone(),
        LanesState::default(),
        vec!["build".to_string()],
        Default::default(),
        HostedQueues::default(),
        false,
    );
    let records = Records::new();

    assert!(
        explain(&records)["build"].is_empty(),
        "b waits for a's merge"
    );

    *merged.lock().unwrap() = vec![Verdict {
        task: a.clone(),
        url: PR_A.to_string(),
        state: ResultState::Closed,
        merge_commit: None,
    }];
    assert!(
        explain(&records)["build"].is_empty(),
        "a closed PR is no merge"
    );

    *merged.lock().unwrap() = vec![Verdict {
        task: a.clone(),
        url: PR_A.to_string(),
        state: ResultState::Merged,
        merge_commit: None,
    }];
    assert_eq!(explain(&records)["build"].len(), 1, "b is started");
    let graph = graph_with_verdicts(&tree, &merged.lock().unwrap()).unwrap();
    assert_eq!(graph.task(&b).unwrap().state, TaskState::Ready);

    // A verdict about another pull request changes nothing.
    let other = Verdict {
        task: a,
        url: "https://github.com/acme/widgets/pull/9".to_string(),
        state: ResultState::Merged,
        merge_commit: None,
    };
    assert!(graph_with_verdicts(&tree, &[other]).is_none());
}

// A dispatcher on a fresh runner has no work store: the tree at the commit holds no result. The
// pull request a's remote record carries is watched, and once the provider says it merged, the
// pass starts a job for b.
#[test]
fn a_result_on_the_remote_record_is_watched_and_its_merge_unblocks_the_waiting_task() {
    let (mut loaded, mut tree) = merge_waiting_project();
    for project in &mut tree.projects {
        project
            .task
            .walk_mut(&mut |task: &mut bongos_work_model::store::Task| {
                if let Some(file) = task.file.as_mut() {
                    file.result = None;
                }
            });
    }
    let live = crate::host::live_facts_on_disk(&tree);
    loaded.graph = bongos_lanes_model::from_work_tree(&tree, "p", &live).unwrap();
    assert!(bongos_work_engine::pr_watch::watched(&tree).is_empty());
    let a = id_of(&tree, "a");
    let b = TaskId::new(id_of(&tree, "b"));

    let record = crate::remote_claims::TaskClaim {
        result: Some(crate::remote_claims::ClaimResult {
            kind: ResultKind::Pr,
            url: Some(PR_A.to_string()),
            state: Some(ResultState::Open),
            landed: None,
        }),
        ..Default::default()
    };
    let body = toml::to_string(&record).unwrap();
    let key = RecordKey::Task(a.clone());
    let results = crate::remote_claims::record_results([(&key, body.as_str())]);
    assert_eq!(
        with_record_results(&mut loaded, &mut tree, &results),
        1,
        "a gets its result"
    );
    assert_eq!(
        with_record_results(&mut loaded, &mut tree, &results),
        0,
        "laid on once"
    );
    assert_eq!(
        bongos_work_engine::pr_watch::watched(&tree),
        vec![bongos_work_engine::pr_watch::WatchedPr {
            task: a.clone(),
            url: PR_A.to_string(),
        }]
    );

    let merged = Arc::new(std::sync::Mutex::new(Vec::new()));
    let explain = hosted_explain(
        loaded,
        tree.clone(),
        merged.clone(),
        LanesState::default(),
        vec!["build".to_string()],
        Default::default(),
        HostedQueues::default(),
        false,
    );
    let mut records = Records::new();
    records.insert(
        key,
        Stored {
            version: "v".into(),
            body,
        },
    );
    assert!(
        explain(&records)["build"].is_empty(),
        "b waits for a's merge"
    );

    *merged.lock().unwrap() = vec![Verdict {
        task: a,
        url: PR_A.to_string(),
        state: ResultState::Merged,
        merge_commit: None,
    }];
    assert_eq!(explain(&records)["build"].len(), 1, "b is started");
    let graph = graph_with_verdicts(&tree, &merged.lock().unwrap()).unwrap();
    assert_eq!(graph.task(&b).unwrap().state, TaskState::Ready);
}

// The conditions of the hosted triggers read each task of the graph with its ancestors and
// whether it is Done.
#[test]
fn the_task_facts_carry_each_tasks_ancestors_and_doneness() {
    let feature = group(
        "feature",
        vec![done(pr_ship("x"), &[0, 1, 2]), pr_ship("y")],
    );
    let tree = tree(vec![feature, pr_ship("z")]);
    let live = crate::host::live_facts_on_disk(&tree);
    let graph = bongos_lanes_model::from_work_tree(&tree, "p", &live).unwrap();

    let facts = task_facts(&graph);

    let of = |slug: &str| {
        let id = id_of(&tree, slug);
        facts.iter().find(|fact| fact.id == id).unwrap().clone()
    };
    assert_eq!(facts.len(), 4);
    assert_eq!(of("x").ancestors, [id_of(&tree, "feature")]);
    assert!(of("feature").ancestors.is_empty() && of("z").ancestors.is_empty());
    assert!(of("x").state_done && !of("y").state_done && !of("feature").state_done);
    assert!(facts.iter().all(|fact| !fact.checks_owed));
}

const LINKS_TABLE: &str = "schema = 1\n[[kind]]\nname = \"build\"\ncount = 1\n\
     pulls = { queue = \"fixes\", workflow = \"fix\" }\n[[kind]]\nname = \"review\"\ncount = 1\n";

/// A project whose task `a` no lane takes (implemented and reviewed, its pull request open) and,
/// with `open`, a task `b` any kind would take; `build` pulls queue `fixes`, `review` pulls none.
fn links_project(open: bool) -> (crate::read_modes::Loaded, WorkTree) {
    let mut tasks = vec![done(pr_ship("a"), &[0, 1])];
    if open {
        let mut b = pr_ship("b");
        file_mut(&mut b).todos[0].workflow = Some("implement".to_string());
        tasks.push(b);
    }
    let tree = tree(tasks);
    let live = crate::host::live_facts_on_disk(&tree);
    let graph = bongos_lanes_model::from_work_tree(&tree, "p", &live).unwrap();
    let table = bongos_lanes_model::parse(LINKS_TABLE).unwrap();
    let loaded = crate::read_modes::Loaded {
        graph,
        table,
        options: Default::default(),
    };
    (loaded, tree)
}

fn stamp() -> bongos_pools_model::Stamp {
    bongos_pools_model::Stamp {
        by: "kyle".to_string(),
        at: "2026-12-21T00:00:00Z".to_string(),
    }
}

/// Open fix `seq` of queue `fixes`, linked before and after the tasks given (id, name).
fn fix(seq: u64, before: &[(&str, &str)], after: &[(&str, &str)]) -> bongos_pools_model::Item {
    let links = |links: &[(&str, &str)]| {
        links
            .iter()
            .map(|(id, name)| bongos_pools_model::Link {
                kind: bongos_pools_model::LinkKind::Task,
                id: id.to_string(),
                name: name.to_string(),
                started: false,
                stopped: false,
                added: stamp(),
            })
            .collect()
    };
    bongos_pools_model::Item {
        scope: None,
        id: format!("item-{seq}"),
        queue: "fixes".to_string(),
        seq,
        fields: Default::default(),
        state: bongos_pools_model::ItemState::Open,
        attempts: 0,
        claim: None,
        failures: Vec::new(),
        pushed: stamp(),
        ended: None,
        unattended: None,
        refused: None,
        before: links(before),
        after: links(after),
        link_notes: Vec::new(),
        healing: None,
        areas: Vec::new(),
        paths: Vec::new(),
    }
}

/// The records of one pass holding queue `fixes`'s record with `items`, each with its holder.
fn fixes_records(items: &[(Option<&str>, bongos_pools_model::Item)]) -> Records {
    let items: Vec<toml::Value> = items
        .iter()
        .map(|(holder, item)| {
            let mut entry = toml::Table::new();
            if let Some(holder) = holder {
                entry.insert("holder".into(), (*holder).into());
            }
            entry.insert("item".into(), toml::Value::try_from(item).unwrap());
            toml::Value::Table(entry)
        })
        .collect();
    let mut body = toml::Table::new();
    body.insert("sequence".into(), 1.into());
    body.insert("items".into(), toml::Value::Array(items));
    let mut records = Records::new();
    records.insert(
        RecordKey::Queue("fixes".into()),
        Stored {
            version: "q1".into(),
            body: toml::to_string(&body).unwrap(),
        },
    );
    records
}

// The health step's read of the fix queue: only its `Done` and `Closed` items ended, each named
// as a held record's `held_by` names it, with the evidence its stops name.
#[test]
fn the_fix_queues_ended_items_are_its_done_and_closed_items_with_their_evidence() {
    use bongos_pools_model::{Healing, ItemState, StopEntry};
    let with = |seq: u64, state: ItemState, evidence: &[Option<&str>]| {
        let mut item = fix(seq, &[], &[]);
        item.state = state;
        item.healing = (!evidence.is_empty()).then(|| Healing {
            stops: evidence
                .iter()
                .map(|path| StopEntry {
                    run: "r".to_string(),
                    task: "t1".to_string(),
                    at: "2026-12-21T00:00:00Z".to_string(),
                    evidence: path.map(str::to_string),
                })
                .collect(),
            ..Healing::default()
        });
        (None, item)
    };
    let records = fixes_records(&[
        with(1, ItemState::Done, &[Some("hosted/evidence-r1"), None]),
        with(2, ItemState::Open, &[Some("hosted/evidence-r2")]),
        with(3, ItemState::Claimed, &[]),
        with(4, ItemState::Closed, &[]),
        with(5, ItemState::Exhausted, &[]),
    ]);
    let body = &records[&RecordKey::Queue("fixes".into())].body;

    let ended = crate::github_host::ended_items_of(body).unwrap();

    assert_eq!(
        ended,
        vec![
            bongos_hosted::health::EndedItem {
                name: "fixes#1".to_string(),
                evidence: vec!["hosted/evidence-r1".to_string()],
            },
            bongos_hosted::health::EndedItem {
                name: "fixes#4".to_string(),
                evidence: Vec::new(),
            },
        ]
    );
    assert!(crate::github_host::ended_items_of("items = 3").is_err());
}

// Evidence an ended item names is not its to delete while an item of the same queue that has
// not ended also names it.
#[test]
fn an_ended_items_evidence_that_an_open_item_also_names_is_kept() {
    use bongos_pools_model::{Healing, ItemState, StopEntry};
    let with = |seq: u64, state: ItemState, evidence: &[&str]| {
        let mut item = fix(seq, &[], &[]);
        item.state = state;
        item.healing = Some(Healing {
            stops: evidence
                .iter()
                .map(|path| StopEntry {
                    run: "r".to_string(),
                    task: "t1".to_string(),
                    at: "2026-12-21T00:00:00Z".to_string(),
                    evidence: Some(path.to_string()),
                })
                .collect(),
            ..Healing::default()
        });
        (None, item)
    };
    let records = fixes_records(&[
        with(
            1,
            ItemState::Done,
            &["hosted/evidence-shared", "hosted/evidence-r1"],
        ),
        with(2, ItemState::Open, &["hosted/evidence-shared"]),
        with(3, ItemState::Closed, &["hosted/evidence-r3"]),
    ]);
    let body = &records[&RecordKey::Queue("fixes".into())].body;

    let ended = crate::github_host::ended_items_of(body).unwrap();

    assert_eq!(
        ended,
        vec![
            bongos_hosted::health::EndedItem {
                name: "fixes#1".to_string(),
                evidence: vec!["hosted/evidence-r1".to_string()],
            },
            bongos_hosted::health::EndedItem {
                name: "fixes#3".to_string(),
                evidence: vec!["hosted/evidence-r3".to_string()],
            },
        ]
    );
}

/// The `explain` of a pass over `project` with the links of the queues `names` followed, and
/// where it keeps its fix lines.
fn links_explain(
    project: (crate::read_modes::Loaded, WorkTree),
    names: &[&str],
) -> (
    impl Fn(&Records) -> BTreeMap<String, Vec<bongos_hosted_model::dispatch::WorkItem>>,
    Arc<std::sync::Mutex<Vec<String>>>,
) {
    let (loaded, tree) = project;
    let kinds = vec!["build".to_string(), "review".to_string()];
    let names = names.iter().map(|name| name.to_string()).collect();
    let queues = HostedQueues::new(names, &loaded.table, &kinds);
    let lines = queues.lines.clone();
    let explain = hosted_explain(
        loaded,
        tree,
        Arc::new(std::sync::Mutex::new(Vec::new())),
        LanesState::default(),
        kinds,
        Default::default(),
        queues,
        false,
    );
    (explain, lines)
}

/// The number of work items `explain` gives each kind of `project` over `records`, with the
/// links of `names` followed, and the fix lines of that plan.
fn explained(
    project: (crate::read_modes::Loaded, WorkTree),
    names: &[&str],
    records: &Records,
) -> (BTreeMap<String, usize>, Vec<String>) {
    let (explain, lines) = links_explain(project, names);
    let counts = explain(records)
        .into_iter()
        .map(|(kind, items)| (kind, items.len()))
        .collect();
    let lines = lines.lock().unwrap().clone();
    (counts, lines)
}

fn counts(build: usize, review: usize) -> BTreeMap<String, usize> {
    BTreeMap::from([("build".to_string(), build), ("review".to_string(), review)])
}

// With `queues.links` off the pass names no queue, so it reads no queue key: a queue record the
// read happens to carry changes no count, and the plan says no fix line.
#[test]
fn with_links_off_the_hosted_plan_reads_no_queue_and_counts_as_without_links() {
    let records = fixes_records(&[(None, fix(1, &[], &[]))]);
    let (loaded, _) = links_project(true);
    let off = HostedQueues::new(Vec::new(), &loaded.table, &["build".to_string()]);
    assert!(off.names.is_empty(), "no queue key is read");

    let (without, _) = explained(links_project(true), &[], &Records::new());
    let (with_record, lines) = explained(links_project(true), &[], &records);

    assert_eq!(without, counts(1, 1), "b is counted for each kind");
    assert_eq!(with_record, without);
    assert!(lines.is_empty(), "{lines:?}");
}

// A free fix of a queue `build` pulls is one more ready item of `build` only, and the plan starts
// a lane of `build` for it though no task is ready; `review`, which pulls no queue, gets nothing.
#[test]
fn a_free_fix_counts_for_the_kind_that_pulls_its_queue_and_starts_a_lane() {
    use bongos_hosted_model::dispatch::{KindInput, LaneRef, PlanInput, Start, VerifyState, plan};
    let records = fixes_records(&[(None, fix(1, &[], &[]))]);

    let (none, _) = explained(links_project(false), &["fixes"], &Records::new());
    let (counted, lines) = explained(links_project(false), &["fixes"], &records);

    assert_eq!(none, counts(0, 0));
    assert_eq!(counted, counts(1, 0));
    assert_eq!(lines, ["fixes#1 is free for build"]);

    let (explain, _) = links_explain(links_project(false), &["fixes"]);
    let mut items = explain(&records);
    let input = PlanInput {
        kinds: ["build", "review"]
            .iter()
            .map(|kind| KindInput {
                name: kind.to_string(),
                cap: 1,
                explain: items.remove(*kind).unwrap_or_default(),
                lanes: vec![LaneRef {
                    slot: 1,
                    holds_task: false,
                }],
            })
            .collect(),
        runs: Vec::new(),
        recent_starts: Vec::new(),
        firings: Vec::new(),
        total_cap: 4,
        trigger_kind: None,
        switches: bongos_hosted_model::Switches {
            dispatch: true,
            ..Default::default()
        },
        start_grace_minutes: 10,
        queued_grace_minutes: 10,
        max_pause_minutes: 60,
        verify: VerifyState::Passed,
        pause: None,
        report_only: false,
        fans: Vec::new(),
        fan_live: 0,
        fan_cap: 0,
        fair: None,
        max_failed_starts: 3,
        hold_cool_down_minutes: bongos_hosted_model::dispatch::HOLD_COOL_DOWN_MINUTES,
        changed_kinds: Vec::new(),
    };
    assert_eq!(
        plan(&input).starts,
        [Start {
            kind: "build".to_string(),
            slot: 1
        }]
    );
}

// A fix linked before task b holds it: no kind counts b, and the fix itself is free for `build`.
#[test]
fn a_task_held_by_a_fix_is_not_counted() {
    let project = links_project(true);
    let b = id_of(&project.1, "b");
    let records = fixes_records(&[(None, fix(1, &[(b.as_str(), "b")], &[]))]);

    let (held, lines) = explained(project, &["fixes"], &records);

    assert_eq!(held, counts(1, 0), "b is held; the fix is build's");
    assert_eq!(lines, ["fixes#1 is free for build"]);
}

// A fix linked after task b, which is not done, waits: it is not counted, and the report says
// what it waits for.
#[test]
fn a_fix_after_an_open_task_is_not_counted() {
    let project = links_project(true);
    let b = id_of(&project.1, "b");
    let records = fixes_records(&[(None, fix(1, &[], &[(b.as_str(), "b")]))]);

    let (waiting, lines) = explained(project, &["fixes"], &records);

    assert_eq!(waiting, counts(1, 1), "only b is counted");
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(lines[0].starts_with("fixes#1 waits: after "), "{lines:?}");
}

// A taken fix (one with a holder) is not free, even while its item still reads open.
#[test]
fn a_fix_with_a_holder_is_not_counted() {
    let records = fixes_records(&[(Some("hosted-build-1"), fix(1, &[], &[]))]);

    let (taken, lines) = explained(links_project(false), &["fixes"], &records);

    assert_eq!(taken, counts(0, 0));
    assert!(lines.is_empty(), "{lines:?}");
}

// A queue record that does not parse is skipped: it counts nothing, holds nothing, and the
// report names it.
#[test]
fn an_unparsable_queue_record_counts_nothing_and_is_reported() {
    let mut records = Records::new();
    records.insert(
        RecordKey::Queue("fixes".into()),
        Stored {
            version: "q1".into(),
            body: "items = [ not toml".into(),
        },
    );

    let (skipped, lines) = explained(links_project(true), &["fixes"], &records);

    assert_eq!(skipped, counts(1, 1), "as with no record");
    assert_eq!(lines.len(), 1, "{lines:?}");
    assert!(
        lines[0].starts_with("queue fixes: its record could not be read and is skipped"),
        "{lines:?}"
    );
    let text = with_fix_lines("github dispatch: no job to start\n".to_string(), &lines);
    assert!(
        text.contains("github dispatch: fix queue fixes: its record could not be read"),
        "{text}"
    );
}

// A kind whose `pulls` does not name the queue gets no work item for its fix, even with the queue
// read for another kind.
#[test]
fn a_kind_that_does_not_pull_the_queue_gets_no_work_item_for_its_fix() {
    let (loaded, _) = links_project(false);
    let queues = HostedQueues::new(
        vec!["fixes".to_string()],
        &loaded.table,
        &["build".to_string(), "review".to_string()],
    );
    assert_eq!(
        queues.pulls["build"],
        std::collections::BTreeSet::from(["fixes".to_string()])
    );
    assert!(queues.pulls["review"].is_empty());

    let records = fixes_records(&[(None, fix(1, &[], &[])), (None, fix(2, &[], &[]))]);
    let (counted, _) = explained(links_project(false), &["fixes"], &records);
    assert_eq!(counted, counts(2, 0));
}

#[gpui::test]
async fn preflight_and_prepare_refuse_under_local_authority(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let root = TempDir::new().unwrap();
    let repo = project(&root, &[("project.toml", LOCAL_AUTHORITY)]);

    let refused = cx.update(|cx| preflight(repo.clone(), cx)).await;
    assert_eq!(refused.unwrap_err().to_string(), AUTHORITY_REFUSAL);
    let refused = cx.update(|cx| prepare(repo.clone(), cx)).await;
    assert_eq!(refused.unwrap_err().to_string(), AUTHORITY_REFUSAL);
}

#[gpui::test]
async fn preflight_runs_the_runner_preflight_that_was_set(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let root = TempDir::new().unwrap();
    let repo = project(&root, &[("project.toml", GITHUB_AUTHORITY)]);

    // None set: nothing to run.
    let answer = cx.update(|cx| preflight(repo.clone(), cx)).await.unwrap();
    assert_eq!(answer["message"], "no runner preflight");

    // One that passes, for this project.
    let seen = Rc::new(std::cell::RefCell::new(Vec::new()));
    let passes: RunnerPreflight = {
        let seen = seen.clone();
        Rc::new(move |project, _| {
            seen.borrow_mut().push(project.to_string());
            Task::ready(Ok(()))
        })
    };
    cx.update(|cx| set_runner_preflight(passes, cx));
    let answer = cx.update(|cx| preflight(repo.clone(), cx)).await.unwrap();
    assert_eq!(answer["message"], "the runner preflight passed");
    assert_eq!(*seen.borrow(), ["project-1"]);

    // One that fails: its problems are the error.
    let fails: RunnerPreflight =
        Rc::new(|_, _| Task::ready(Err("gh is not installed".to_string())));
    cx.update(|cx| set_runner_preflight(fails, cx));
    let refused = cx.update(|cx| preflight(repo.clone(), cx)).await;
    assert_eq!(refused.unwrap_err().to_string(), "gh is not installed");
}

/// A fake agent CLI: a version and every flag the runner needs, as the hosted smoke's.
const FAKE_CLAUDE: &str = "#!/bin/sh\ncase \"$1\" in\n  --version) echo \"2.1.400 (Claude Code)\" ;;\n  --help)\n    for flag in --print --output-format --verbose --model --permission-mode --allowedTools \\\n      --max-turns --json-schema --append-system-prompt-file --session-id; do\n      echo \"  $flag <value>  a flag\"\n    done ;;\n  *) exit 1 ;;\nesac\n";

/// Writes the fake agent CLI into `bin`, as a profile's install step would.
fn install_fake_claude(bin: &std::path::Path) {
    use std::os::unix::fs::PermissionsExt as _;
    let path = bin.join("claude");
    std::fs::write(&path, FAKE_CLAUDE).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

/// Sets the agent health of this process, with chats on and `bin` (empty for now) its only
/// `PATH`, and waits for its first round, which finds no agent CLI.
async fn health_on_path(cx: &mut TestAppContext, bin: &std::path::Path) {
    use gpui::{AppContext as _, UpdateGlobal as _};
    use settings::Settings as _;
    cx.update(|cx| {
        let store = settings::SettingsStore::test(cx);
        cx.set_global(store);
        bongos_chat_engine::ChatsSettings::register(cx);
        settings::SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |content| {
                let chats = content.chats.get_or_insert_default();
                chats.enabled = Some(true);
                let agents = chats.agents.get_or_insert_default();
                agents.claude = Some(settings::ChatAgentContent {
                    command: Some("claude".to_string()),
                    extra_args: None,
                });
            });
        });
    });
    let env = BTreeMap::from([("PATH".to_string(), bin.to_string_lossy().into_owned())]);
    let health = cx.new(|cx| bongos_chat_engine::ChatHealth::new(env, cx));
    cx.update(|cx| bongos_chat_engine::ChatHealth::set_global(health.clone(), cx));
    cx.update(|cx| bongos_chat_engine::health::wait_for_probe(&health, cx))
        .await;
    let before = cx.update(|cx| bongos_workflow::engine::claude_check_now(cx));
    assert!(
        matches!(before, Some(Err(_))),
        "no agent CLI before the install: {before:?}"
    );
}

/// A fake agent CLI whose first `--version` never answers (a cold first start) and whose later
/// ones do. `marker` is created by the first call.
fn install_slow_first_claude(bin: &std::path::Path, marker: &std::path::Path, always_hang: bool) {
    use std::os::unix::fs::PermissionsExt as _;
    let path = bin.join("claude");
    let hang = if always_hang {
        "exec /bin/sleep 300".to_string()
    } else {
        format!(
            "if [ ! -e '{m}' ]; then : > '{m}'; exec /bin/sleep 300; fi",
            m = marker.display()
        )
    };
    let script = FAKE_CLAUDE.replace(
        "case \"$1\" in\n",
        &format!("case \"$1\" in\n  --version) {hang}; echo \"2.1.400 (Claude Code)\" ;;\n"),
    );
    std::fs::write(&path, script).unwrap();
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
}

#[gpui::test]
async fn the_agent_check_probes_again_when_the_first_version_probe_times_out(
    cx: &mut TestAppContext,
) {
    cx.executor().allow_parking();
    let root = TempDir::new().unwrap();
    let bin = root.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    health_on_path(cx, &bin).await;
    install_slow_first_claude(&bin, &root.path().join("first-call"), false);

    let tries = [
        std::time::Duration::from_millis(300),
        std::time::Duration::from_secs(60),
    ];
    let marker = root.path().join("first-call");
    let task = cx.spawn(async move |mut cx| crate::github_host::agent_check(&tries, &mut cx).await);
    // The first `--version` call is running and hangs; the test clock moves only here.
    for _ in 0..3000 {
        if marker.exists() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
        cx.run_until_parked();
    }
    assert!(marker.exists(), "the first probe started");
    cx.run_until_parked();
    cx.executor()
        .advance_clock(std::time::Duration::from_secs(1));
    let checked = task.await;
    assert!(
        checked.is_ok(),
        "the second try reads the agent: {checked:?}"
    );
}

#[gpui::test]
async fn the_agent_check_failure_names_the_probe_the_limit_and_the_tries(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let root = TempDir::new().unwrap();
    let bin = root.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    health_on_path(cx, &bin).await;
    install_slow_first_claude(&bin, &root.path().join("unused"), true);

    let tries = [
        std::time::Duration::from_millis(200),
        std::time::Duration::from_millis(300),
    ];
    let task = cx.spawn(async move |mut cx| crate::github_host::agent_check(&tries, &mut cx).await);
    // Each try's `--version` call hangs; move the test clock past each limit once its timer is set.
    let mut task = std::pin::pin!(task);
    let checked = loop {
        cx.run_until_parked();
        cx.executor()
            .advance_clock(std::time::Duration::from_secs(1));
        if let Some(done) = futures::FutureExt::now_or_never(&mut task) {
            break done;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    };
    let message = checked.expect_err("a CLI that never answers fails the check");
    assert!(
        message.contains("`--version` probe did not answer within 0.3 s after 2 tries"),
        "{message}"
    );
}

#[gpui::test]
async fn preflight_reads_the_agent_health_again_after_the_install(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let root = TempDir::new().unwrap();
    let repo = project(&root, &[("project.toml", GITHUB_AUTHORITY)]);
    let bin = root.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    health_on_path(cx, &bin).await;

    // The preflight runs the profile's install steps, which install the agent CLI.
    let installs: RunnerPreflight = {
        let bin = bin.clone();
        Rc::new(move |_, _| {
            install_fake_claude(&bin);
            Task::ready(Ok(()))
        })
    };
    cx.update(|cx| set_runner_preflight(installs, cx));
    let answer = cx.update(|cx| preflight(repo.clone(), cx)).await.unwrap();
    assert_eq!(answer["message"], "the runner preflight passed");

    let after = cx.update(|cx| bongos_workflow::engine::claude_check_now(cx));
    assert!(
        matches!(after, Some(Ok(_))),
        "the lane job reads the installed agent CLI: {after:?}"
    );
}

#[gpui::test]
async fn the_verify_job_runs_the_profile_install_before_the_sandbox_and_agent_checks(
    cx: &mut TestAppContext,
) {
    use bongos_hosted::verify_job::RunnerChecks as _;
    use std::sync::atomic::{AtomicBool, Ordering};

    cx.executor().allow_parking();
    let root = TempDir::new().unwrap();
    let bin = root.path().join("bin");
    std::fs::create_dir_all(&bin).unwrap();
    health_on_path(cx, &bin).await;

    // The profile check installs the agent CLI and the sandbox.
    let installed = Arc::new(AtomicBool::new(false));
    let installs: RunnerVerify = {
        let bin = bin.clone();
        let installed = installed.clone();
        Rc::new(move |_, _| {
            install_fake_claude(&bin);
            installed.store(true, Ordering::SeqCst);
            Task::ready(Ok("installed".to_string()))
        })
    };
    cx.update(|cx| set_runner_verify(installs, cx));
    let probe = move || {
        if installed.load(Ordering::SeqCst) {
            None
        } else {
            Some("bwrap was not found on PATH".to_string())
        }
    };
    let mut checks = cx
        .update(|cx| {
            cx.spawn(async move |cx| runner_checks("project-1", Vec::new(), probe, cx).await)
        })
        .await
        .unwrap();
    assert_eq!(checks.profile(), Ok("installed".to_string()));
    assert!(checks.sandbox().is_ok(), "{:?}", checks.sandbox());
    assert!(checks.agent().is_ok(), "{:?}", checks.agent());

    // The job probes the sandbox afresh, not the answer cached at the process's first ask.
    assert!(std::ptr::fn_addr_eq(
        VERIFY_SANDBOX_PROBE,
        bongos_confine::sandbox_unavailable_reason_now as fn() -> _
    ));
}

/// A sandbox that does not start says why in the check's error.
#[gpui::test]
async fn test_verify_sandbox_check_names_the_cause(cx: &mut TestAppContext) {
    use bongos_hosted::verify_job::RunnerChecks as _;

    cx.executor().allow_parking();
    let mut checks = cx
        .update(|cx| {
            cx.spawn(async move |cx| {
                runner_checks(
                    "project-1",
                    Vec::new(),
                    || Some("bwrap was not found on PATH".to_string()),
                    cx,
                )
                .await
            })
        })
        .await
        .unwrap();
    let error = checks.sandbox().unwrap_err();
    assert!(error.contains("bwrap was not found on PATH"), "{error}");
}

/// A store of fixed records for a pass that writes nothing it reads back.
struct Held(Records);

impl bongos_hosted::dispatch::PassStore for Held {
    fn read_fresh(&self, keys: &[RecordKey]) -> Result<Records, String> {
        Ok(keys
            .iter()
            .filter_map(|key| Some((key.clone(), self.0.get(key)?.clone())))
            .collect())
    }

    fn list_hosted(&self) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }

    fn swap(&self, _writes: Vec<bongos_hosted::dispatch::PassWrite>) -> Result<(), String> {
        Ok(())
    }
}

#[gpui::test]
fn a_hosted_pass_sets_the_views_of_the_hosted_lanes(cx: &mut TestAppContext) {
    let stored = |body: &str| Stored {
        version: "v".into(),
        body: body.into(),
    };
    let mut records = Records::new();
    records.insert(
        RecordKey::Task("t1".into()),
        stored(
            "engine = \"hosted-build-1\"\nlane = \"build-1\"\nstate = \"active\"\n\
             [run]\nrun_id = \"77\"\nattempt = 1\nurl = \"https://example.invalid/runs/77\"\n",
        ),
    );
    records.insert(RecordKey::Task("t2".into()), stored("state = \"halted\"\n"));
    let mut settings = HostedSettings::default();
    settings.caps.total = 4;
    settings.caps.kinds.insert("build".into(), 1);
    let kinds = vec!["build".to_string()];
    let forge = FakeForge::new();
    forge.default_runs_list(Ok(vec![bongos_forge::RunInfo {
        id: 77,
        status: "in_progress".into(),
        conclusion: None,
        attempt: 1,
        workflow: "bongos-lane-build.yml".into(),
        url: "https://example.invalid/runs/77".into(),
        created_at: "2027-01-15T08:00:00Z".into(),
        name: "bongos build-1".into(),
    }]));
    let options = bongos_hosted::dispatch::PassOptions {
        engine: DISPATCHER_ENGINE.into(),
        report_only: true,
        now: 1_800_000_000,
        settings: settings.clone(),
        kinds: kinds.clone(),
        task_ids: vec!["t1".into(), "t2".into()],
        repo: RepoRef::parse("owner/project").unwrap(),
        git_ref: "main".into(),
        call: CallOptions::default(),
        queues: Vec::new(),
        budget: false,
    };
    let report = bongos_hosted::dispatch::run_pass(
        &Held(records),
        &*forge,
        &mut bongos_hosted::dispatch::EmptySeams,
        &|_| Default::default(),
        &options,
    )
    .unwrap();

    cx.update(|cx| {
        publish_hosted_view("p", hosted_view(&report, &[], &settings, &kinds, false), cx)
    });

    cx.update(|cx| {
        use crate::dry_run::{HostedWait, HostedWaits};
        use crate::lanes_rows::{CapUsage, HostedCapUsage};
        let usage = |name: &str, live, cap| CapUsage {
            name: name.into(),
            live,
            cap,
        };
        assert_eq!(
            HostedCapUsage::get("p", cx),
            vec![usage("total", 1, 4), usage("build", 1, 1)]
        );
        let waits = HostedWaits::get("p", cx);
        assert!(waits.contains(&HostedWait::CapFull {
            name: "build".into()
        }));
        assert!(waits.contains(&HostedWait::Halted));
        assert!(waits.contains(&HostedWait::RemoteClaim {
            engine: "hosted-build-1".into()
        }));
        let held = crate::remote_claims::HeldTasks::get("p", cx);
        assert_eq!(held.len(), 1);
        assert_eq!(held[0].0, "t1");
        let infos = cx.global::<bongos_workflow::runs_panel::HostedRunInfos>();
        assert_eq!(
            infos.0.get("77"),
            Some(&(
                "github".to_string(),
                Some("https://example.invalid/runs/77".to_string())
            ))
        );
    });
}

#[test]
fn a_hosted_file_that_does_not_parse_is_unreadable_and_no_file_is_none() {
    use crate::github_host::settings_of_file;
    assert_eq!(settings_of_file(None), Some(None));
    assert_eq!(settings_of_file(Some("schema = [[[")), None);
    assert_eq!(settings_of_file(Some("schema = 99\n")), None);
    assert!(matches!(
        settings_of_file(Some("schema = 1\n")),
        Some(Some(_))
    ));
}

#[test]
fn reading_the_hosted_file_sets_and_clears_the_spread_limit() {
    use crate::github_host::settings_of_file_placed;
    let wiring = bongos_workflow::extensions::EngineWiring::new();
    let parsed = HostedSettings::parse("schema = 1\n").unwrap();
    let (max_branches, setting) = parsed.spread_limit();
    assert!(settings_of_file_placed(Some("schema = 1\n"), false, &wiring).is_some());
    let limit = wiring.spread_limit().expect("a file sets the limit");
    assert_eq!(limit.max_branches, max_branches);
    assert_eq!(limit.setting, setting);
    assert_eq!(settings_of_file_placed(None, false, &wiring), Some(None));
    assert_eq!(wiring.spread_limit(), None);
    settings_of_file_placed(Some("schema = 1\n"), false, &wiring);
    assert!(wiring.spread_limit().is_some());
    assert_eq!(
        settings_of_file_placed(Some("schema = [[["), false, &wiring),
        None
    );
    assert_eq!(wiring.spread_limit(), None);
}

#[test]
fn a_spread_branch_is_held_to_the_hosted_fan_job_minutes() {
    use crate::github_host::settings_of_file_placed;
    use bongos_workflow::WorkflowsSettings;
    use bongos_workflow_model::definition::AgentKind;
    use bongos_workflow_model::definition::parse;
    use bongos_workflow_model::validate;
    use std::collections::BTreeSet;

    const FIXTURE: &str = include_str!("../../bongos_workflow_model/test-fixtures/valid.toml");
    const ROUTE: &str =
        "routes = [{ fan_out = { over = \"items\", to = \"implement_item\", width = 8 } }]";
    const FILES: [&str; 6] = [
        "triage.md",
        "plan.md",
        "implement_item.md",
        "run_tests.py",
        "fix.md",
        "review.md",
    ];
    let program = |minutes: u32| {
        format!(
            "\n[nodes.lint]\nkind = \"program\"\nscript = \"run_tests.py\"\nlanguage = \"python\"\nmax_minutes = {minutes}\npermissions = {{ commands = [\"cargo\"], network = [], mcp = [] }}\noutput = {{ status = {{ type = \"choice\", values = [\"pass\", \"fail\"] }} }}\nroutes = [{{ to = \"test\" }}]\n"
        )
    };
    assert_eq!(FIXTURE.matches(ROUTE).count(), 1);
    let wiring = bongos_workflow::extensions::EngineWiring::new();
    // The messages about the branch's max_minutes under the context read from the settings.
    let refusals = |minutes: u32| -> Vec<String> {
        let text = FIXTURE.replacen(ROUTE, "routes = [{ to = [\"lint\"], spread = true }]", 1)
            + &program(minutes);
        let settings = WorkflowsSettings {
            fan_out_checks: true,
            ..WorkflowsSettings::default()
        };
        let mut context = settings.validation_context(&wiring);
        assert!(context.spread_kinds);
        context.files = FILES.iter().map(|file| file.to_string()).collect();
        context.mcp_servers =
            BTreeMap::from([(AgentKind::Claude, BTreeSet::from(["github".to_string()]))]);
        validate(&parse(&text).unwrap(), &context)
            .iter()
            .filter(|diagnostic| diagnostic.message.contains("max_minutes"))
            .map(ToString::to_string)
            .collect()
    };

    let hosted = "schema = 1\n[fan]\njob_minutes = 180\n";
    assert!(matches!(
        settings_of_file_placed(Some(hosted), false, &wiring),
        Some(Some(_))
    ));
    assert_eq!(refusals(150), Vec::<String>::new());
    let over = refusals(200);
    assert_eq!(over.len(), 1, "{over:?}");
    assert!(
        over[0].contains("above the ceiling 180 (fan.job_minutes)"),
        "{over:?}"
    );

    // With no file only the user ceiling applies.
    assert_eq!(settings_of_file_placed(None, false, &wiring), Some(None));
    assert_eq!(refusals(200), Vec::<String>::new());
    let over = refusals(400);
    assert_eq!(over.len(), 1, "{over:?}");
    assert!(
        over[0].contains("above the ceiling 360 (workflows.ceilings.spread_max_minutes)"),
        "{over:?}"
    );
    assert!(!over[0].contains("fan.job_minutes"));
}

#[gpui::test]
fn an_unreadable_hosted_file_keeps_the_last_good_settings(cx: &mut TestAppContext) {
    use crate::github_host::{hosted_settings_read_kept, on_hosted_settings};
    let told: Rc<std::cell::RefCell<Vec<Option<HostedSettings>>>> = Rc::default();
    let seen = told.clone();
    cx.update(|cx| {
        on_hosted_settings(
            Rc::new(move |settings, _cx| seen.borrow_mut().push(settings.cloned())),
            cx,
        );
        let good = HostedSettings::parse("schema = 1\n").unwrap();
        hosted_settings_read_kept("project-kept", Some(Some(good.clone())), cx);
        // A failed read tells the observers nothing, so they keep the good settings.
        hosted_settings_read_kept("project-kept", None, cx);
        assert_eq!(*told.borrow(), [Some(good)]);
        // A project with no file is told so.
        hosted_settings_read_kept("project-kept", Some(None), cx);
        assert_eq!(told.borrow().last(), Some(&None));
    });
}

fn lane_run(id: u64, name: &str, status: &str) -> bongos_forge::RunInfo {
    bongos_forge::RunInfo {
        id,
        status: status.into(),
        conclusion: None,
        attempt: 1,
        workflow: "bongos-lane-build.yml".into(),
        url: format!("https://example.invalid/runs/{id}"),
        created_at: "2027-01-15T08:00:00Z".into(),
        name: name.into(),
    }
}

const HELD_T1: &str = "engine = \"hosted-build-1\"\nlane = \"build-1\"\nstate = \"active\"\n\
     [run]\nrun_id = \"77\"\nattempt = 1\nurl = \"https://example.invalid/runs/77\"\n";

#[gpui::test]
fn a_desktop_read_sets_the_views_and_the_hosted_rows_carry_run_and_age(cx: &mut TestAppContext) {
    use crate::github_host::{desktop_hosted_view, lane_runs_listed};
    use crate::lane_control::{LaneStatus, LanesStatus};
    use bongos_lanes_model::{LaneId, LaneState};
    use bongos_project_repo_model::authority::Provenance;

    let t1 = RecordKey::Task("t1".into());
    let records = [(&t1, HELD_T1)];
    let mut settings = HostedSettings::default();
    settings.caps.total = 4;
    settings.caps.kinds.insert("build".into(), 2);
    let kinds = vec!["build".to_string()];
    let forge = FakeForge::new();
    forge.default_runs_list(Ok(vec![
        lane_run(77, "bongos build-1", "in_progress"),
        lane_run(70, "bongos build-2", "completed"),
    ]));
    let slug = RepoRef::parse("owner/project").unwrap();
    let runs = lane_runs_listed(&*forge, &CallOptions::default(), &slug, &kinds, false);
    // The lane workflow of each kind is the one listed.
    let listed: Vec<Vec<String>> = forge
        .calls()
        .iter()
        .filter(|call| call.method == "runs_list")
        .map(|call| call.args.clone())
        .collect();
    assert_eq!(listed.len(), 1);
    assert!(
        listed[0].iter().any(|arg| arg == "bongos-lane-build.yml"),
        "{listed:?}"
    );
    let read_at = 1_800_000_000;
    let view = desktop_hosted_view(
        records,
        runs,
        &settings,
        &kinds,
        Provenance::Remote { at: read_at },
    );

    cx.update(|cx| publish_hosted_view("p", view, cx));

    cx.update(|cx| {
        use crate::lanes_rows::{CapUsage, HostedCapUsage, HostedReadProvenance};
        let usage = |name: &str, live, cap| CapUsage {
            name: name.into(),
            live,
            cap,
        };
        // The caps line, the worked-on marks and the Runs panel's link, as a pass sets them.
        assert_eq!(
            HostedCapUsage::get("p", cx),
            vec![usage("total", 1, 4), usage("build", 1, 2)]
        );
        let held = crate::remote_claims::HeldTasks::get("p", cx);
        assert_eq!(held.len(), 1);
        assert_eq!(held[0].0, "t1");
        let infos = cx.global::<bongos_workflow::runs_panel::HostedRunInfos>();
        assert_eq!(
            infos.0.get("77"),
            Some(&(
                "github".to_string(),
                Some("https://example.invalid/runs/77".to_string())
            ))
        );
        assert_eq!(infos.0.get("70"), None, "a completed run has no live link");
        let provenance = HostedReadProvenance::get("p", cx);
        assert_eq!(provenance, Provenance::Remote { at: read_at });

        let lane = |index, task: &str| LaneStatus {
            id: LaneId::new("build", index),
            state: LaneState::Running,
            reason: None,
            task: Some(TaskId::new(task)),
            pause_requested: false,
            stop_requested: false,
            asked: None,
            job: None,
            jobs_done: 0,
            runs_on: Some(crate::lanes_rows::HOSTED_PLACE.to_string()),
        };
        let status = LanesStatus {
            phase: None,
            table_commit: None,
            table_wait: None,
            // build-2 holds a task whose record names another lane: no run of build-1's shows.
            lanes: vec![lane(1, "t1"), lane(2, "t1")],
        };
        let now = chrono::DateTime::from_timestamp(read_at as i64 + 4, 0).unwrap();
        let rows = crate::lanes_rows::hosted_rows_of_status(
            &status,
            &held,
            &[],
            &provenance,
            now,
            read_at + 4,
        );
        assert_eq!(
            rows[0].run_url.as_deref(),
            Some("https://example.invalid/runs/77")
        );
        assert!(!rows[0].provenance.is_empty());
        assert_eq!(rows[0].provenance, provenance.label(read_at + 4));
        assert_eq!(rows[1].run_url, None);
    });
}

#[test]
fn a_runs_listing_that_fails_leaves_the_caps_out_and_keeps_the_held_tasks() {
    use crate::github_host::desktop_hosted_view;
    use bongos_project_repo_model::authority::Provenance;
    let t1 = RecordKey::Task("t1".into());
    let mut settings = HostedSettings::default();
    settings.caps.total = 0;
    let view = desktop_hosted_view(
        [(&t1, HELD_T1)],
        Err("offline".into()),
        &settings,
        &["build".to_string()],
        Provenance::Live,
    );
    assert!(view.caps.is_empty());
    assert!(
        !view
            .waits
            .iter()
            .any(|wait| matches!(wait, crate::dry_run::HostedWait::CapFull { .. }))
    );
    assert_eq!(view.held.len(), 1);
}

#[test]
fn live_fan_jobs_count_in_the_total_and_in_a_fan_out_usage() {
    use crate::dry_run::HostedWait;
    use crate::github_host::hosted_view_of;
    use bongos_hosted_model::fan::{FanRequest, IndexState, branch_list, request_record};
    use bongos_hosted_model::note::HostedRun;

    let items: Vec<serde_json::Value> = (0..3)
        .map(|i| serde_json::json!(format!("item {i}")))
        .collect();
    let request = FanRequest {
        run: "run-one".into(),
        attempt: 1,
        workflow: "ship".into(),
        layer: "project".into(),
        definition_commit: "d".repeat(40),
        fan: "tests".into(),
        node: "each".into(),
        head: "a".repeat(40),
        repository: "app".into(),
        label: "ubuntu-24.04".into(),
        created_at: 1,
        class: bongos_hosted_model::dispatch::WorkClass::Step,
        branch_list: branch_list(&items),
        items,
        inputs: Default::default(),
        upstream: Default::default(),
        indexes: vec![
            IndexState::Dispatched(1),
            IndexState::Dispatched(1),
            IndexState::Requested,
        ],
        driver: HostedRun {
            run_id: "77".into(),
            attempt: 1,
            url: "https://example.invalid/run/77".into(),
        },
        rounds: Vec::new(),
        started_by: String::new(),
        nodes: Vec::new(),
        sides: Vec::new(),
        task: None,
        results: BTreeMap::new(),
        branch: String::new(),
        run_branch: String::new(),
        base_branch: String::new(),
        frozen: BTreeMap::new(),
        files: Default::default(),
    };
    let key = request_record(&request.id());
    let body = request.to_toml_string();
    let mut settings = HostedSettings::default();
    settings.caps.total = 3;
    settings.caps.fan_out = 2;
    settings.caps.kinds.insert("build".into(), 2);
    let kinds = vec!["build".to_string()];
    let runs = vec![lane_run(77, "bongos build-1", "in_progress")];
    let view = hosted_view_of([(&key, body.as_str())], &runs, &settings, &kinds);
    let line = crate::lanes_rows::caps_line(&view.caps);
    assert_eq!(
        line.as_deref(),
        Some("hosted jobs: total 3 of 3, fan-out 2 of 2, build 1 of 2")
    );
    assert!(view.waits.contains(&HostedWait::CapFull {
        name: "total".into()
    }));
    assert!(view.waits.contains(&HostedWait::FanCapFull {
        name: "fan-out".into()
    }));

    // With no fan request the usage is left out and the total counts lane runs only.
    let view = hosted_view_of(std::iter::empty(), &runs, &settings, &kinds);
    assert_eq!(
        crate::lanes_rows::caps_line(&view.caps).as_deref(),
        Some("hosted jobs: total 1 of 3, build 1 of 2")
    );
}

fn two_dispatched_fan_request() -> bongos_hosted_model::fan::FanRequest {
    use bongos_hosted_model::fan::{FanRequest, IndexState, branch_list};
    use bongos_hosted_model::note::HostedRun;

    let items: Vec<serde_json::Value> = (0..2)
        .map(|i| serde_json::json!(format!("item {i}")))
        .collect();
    FanRequest {
        run: "run-one".into(),
        attempt: 1,
        workflow: "ship".into(),
        layer: "project".into(),
        definition_commit: "d".repeat(40),
        fan: "tests".into(),
        node: "each".into(),
        head: "a".repeat(40),
        repository: "app".into(),
        label: "ubuntu-24.04".into(),
        created_at: 1,
        class: bongos_hosted_model::dispatch::WorkClass::Step,
        branch_list: branch_list(&items),
        items,
        inputs: Default::default(),
        upstream: Default::default(),
        indexes: vec![IndexState::Dispatched(1), IndexState::Dispatched(1)],
        driver: HostedRun {
            run_id: "77".into(),
            attempt: 1,
            url: "https://example.invalid/run/77".into(),
        },
        rounds: Vec::new(),
        started_by: String::new(),
        nodes: Vec::new(),
        sides: Vec::new(),
        task: None,
        results: BTreeMap::new(),
        branch: String::new(),
        run_branch: String::new(),
        base_branch: String::new(),
        frozen: BTreeMap::new(),
        files: Default::default(),
    }
}

#[test]
fn a_full_fan_out_cap_waits_only_when_an_index_waits() {
    use crate::dry_run::HostedWait;
    use crate::github_host::hosted_view_of;
    use bongos_hosted_model::fan::request_record;

    let request = two_dispatched_fan_request();
    let key = request_record(&request.id());
    let body = request.to_toml_string();
    let mut settings = HostedSettings::default();
    settings.caps.fan_out = 2;
    let view = hosted_view_of([(&key, body.as_str())], &[], &settings, &[]);
    assert!(
        view.caps.iter().any(|cap| cap.name == "fan-out"),
        "the usage is shown"
    );
    assert!(
        !view
            .waits
            .iter()
            .any(|wait| matches!(wait, HostedWait::FanCapFull { .. })),
        "nothing waits, so no fan-out wait"
    );
}

#[test]
fn branch_retries_lists_the_branches_given_another_round() {
    use crate::github_host::branch_retries;
    use bongos_lanes_model::{BranchState, FanProgress, IndexProgress, LaneId};

    let index = |index: u32, state: BranchState, round: Option<u32>| IndexProgress {
        index,
        item: format!("item {index}"),
        state,
        round,
        run_url: None,
        job_url: None,
        started_at: None,
    };
    let progress = Progress {
        fans: vec![FanProgress {
            request: "f1".into(),
            node: "each".into(),
            indexes: vec![
                index(0, BranchState::Retry, Some(1)),
                index(1, BranchState::Dispatched, Some(2)),
                index(2, BranchState::Running, Some(3)),
                index(3, BranchState::Running, Some(1)),
                index(4, BranchState::Dispatched, Some(1)),
            ],
        }],
        ..Progress::default()
    };
    let retries = branch_retries(&[(LaneId::new("build", 1), progress)]);
    assert_eq!(
        retries,
        std::collections::BTreeMap::from([
            (("f1".to_string(), 0), None),
            (("f1".to_string(), 1), Some(2)),
            (("f1".to_string(), 2), Some(3)),
        ])
    );
}

#[test]
fn a_demand_that_does_not_fit_the_fan_out_cap_whole_names_the_cap() {
    use crate::dry_run::HostedWait;
    use crate::github_host::hosted_view_of;
    use bongos_hosted_model::fan::{IndexState, branch_list, request_record};

    let mut request = two_dispatched_fan_request();
    let items: Vec<serde_json::Value> = (0..10)
        .map(|i| serde_json::json!(format!("item {i}")))
        .collect();
    request.branch_list = branch_list(&items);
    request.items = items;
    request.indexes = (0..10)
        .map(|i| {
            if i < 6 {
                IndexState::Dispatched(1)
            } else {
                IndexState::Requested
            }
        })
        .collect();
    let key = request_record(&request.id());
    let body = request.to_toml_string();
    let mut settings = HostedSettings::default();
    settings.caps.fan_out = 8;
    settings.caps.total = 20;
    // Six live under a cap of eight, and four wanted: 6 + 4 passes 8, so it waits whole.
    let view = hosted_view_of([(&key, body.as_str())], &[], &settings, &[]);
    assert!(view.waits.contains(&HostedWait::FanCapFull {
        name: "fan-out".into()
    }));
    // Two wanted fit under the cap, so nothing waits.
    request.indexes[8] = IndexState::Local;
    request.indexes[9] = IndexState::Local;
    let body = request.to_toml_string();
    let view = hosted_view_of([(&key, body.as_str())], &[], &settings, &[]);
    assert!(
        !view
            .waits
            .iter()
            .any(|wait| matches!(wait, HostedWait::FanCapFull { .. }))
    );
}

#[test]
fn a_runs_listing_error_leaves_out_the_fan_out_wait_too() {
    use crate::dry_run::HostedWait;
    use crate::github_host::desktop_hosted_view;
    use bongos_hosted_model::fan::{IndexState, request_record};

    let mut request = two_dispatched_fan_request();
    request.indexes.push(IndexState::Requested);
    request.items.push(serde_json::json!("item 2"));
    request.branch_list = bongos_hosted_model::fan::branch_list(&request.items);
    let key = request_record(&request.id());
    let body = request.to_toml_string();
    let mut settings = HostedSettings::default();
    settings.caps.fan_out = 2;
    let view = desktop_hosted_view(
        [(&key, body.as_str())],
        Err("no listing".to_string()),
        &settings,
        &[],
        bongos_project_repo_model::authority::Provenance::Live,
    );
    assert!(!view.waits.iter().any(|wait| matches!(
        wait,
        HostedWait::FanCapFull { .. } | HostedWait::CapFull { .. }
    )));
}

// A desktop read reads the planned lane slots and the fan records with the tasks' records, so the
// lane's progress and its fan branches' links show without waiting for a pass.
#[gpui::test]
fn a_desktop_read_carries_the_lane_progress_and_the_branch_links(cx: &mut TestAppContext) {
    use crate::github_host::{desktop_hosted_view, remote_records_with_status};
    use bongos_hosted_model::fan::request_record;
    use bongos_lanes_model::{BranchState, FanProgress, IndexProgress, LaneId};
    use bongos_project_repo_model::authority::Provenance;

    let remote = FakeRemote::default();
    let t1 = RecordKey::Task("t1".into());
    remote.put(t1.clone(), HELD_T1.to_string());
    let request = two_dispatched_fan_request();
    let progress = Progress {
        lifecycle: ProgressLifecycle::Running,
        fans: vec![FanProgress {
            request: request.id(),
            node: "each".into(),
            indexes: vec![
                IndexProgress {
                    index: 0,
                    item: "item 0".into(),
                    state: BranchState::Running,
                    round: Some(1),
                    run_url: Some("https://example.invalid/run/90".into()),
                    job_url: Some("https://example.invalid/job/91".into()),
                    started_at: None,
                },
                IndexProgress {
                    index: 1,
                    item: "item 1".into(),
                    state: BranchState::Dispatched,
                    round: Some(1),
                    run_url: Some("https://example.invalid/run/90".into()),
                    job_url: None,
                    started_at: None,
                },
            ],
        }],
        ..Progress::default()
    };
    let mut lane = toml::Table::new();
    lane.insert("task".into(), "t1".into());
    lane.insert("progress".into(), toml::Value::try_from(&progress).unwrap());
    remote.put(
        RecordKey::Lane {
            engine: EngineId::new("hosted-build-1").unwrap(),
            lane: "build-1".into(),
        },
        toml::to_string(&lane).unwrap(),
    );
    remote.put(request_record(&request.id()), request.to_toml_string());
    let mut settings = HostedSettings::default();
    settings.caps.total = 4;
    settings.caps.fan_out = 2;
    settings.caps.kinds.insert("build".into(), 1);
    let kinds = vec!["build".to_string()];

    let records = block_on(remote_records_with_status(
        &remote,
        vec![t1],
        &[("build".to_string(), 1)],
        2,
        false,
    ))
    .unwrap();
    let view = desktop_hosted_view(
        records
            .iter()
            .map(|(key, stored)| (key, stored.body.as_str())),
        Ok(Vec::new()),
        &settings,
        &kinds,
        Provenance::Remote { at: 1_800_000_000 },
    );
    assert!(
        view.caps
            .iter()
            .any(|cap| cap.name == "fan-out" && cap.live == 2),
        "the fan record is read: {:?}",
        view.caps
    );
    cx.update(|cx| publish_hosted_view("p", view, cx));

    cx.update(|cx| {
        let lanes = crate::remote_claims::HostedLaneProgress::get("p", cx);
        assert_eq!(lanes.len(), 1);
        assert_eq!(lanes[0].0, LaneId::new("build", 1));
        assert_eq!(lanes[0].1.fans[0].indexes.len(), 2);
        let links = &cx
            .global::<bongos_workflow::runs_panel::HostedBranchLinks>()
            .0;
        assert_eq!(
            links.get(&(request.id(), 0)).map(String::as_str),
            Some("https://example.invalid/job/91")
        );
        assert_eq!(
            links.get(&(request.id(), 1)).map(String::as_str),
            Some("https://example.invalid/run/90"),
            "a branch whose job is not listed links its round's run"
        );
    });
}

mod stop_facts {
    use bongos_hosted_model::healing::StopSource;
    use bongos_workflow_model::failure::{Failure, FailureReason};
    use bongos_workflow_model::record::{EndState, NodeKey, RunState, StopItem};

    use crate::github_host::{LastRunRead, stop_facts_of};

    const RUN: &str = "0193f2a4-7c1e-7b10-9f00-0123456789ab";

    fn failed(reason: FailureReason) -> LastRunRead {
        let failure = Failure::new(reason, Some(NodeKey::new("plan", 1)), "");
        LastRunRead {
            run: RUN.to_string(),
            workflow: "ship".to_string(),
            state: RunState {
                ended: Some((EndState::Failed, Some(failure))),
                ..RunState::default()
            },
        }
    }

    fn blocked(item: &str, reason: Option<FailureReason>) -> LastRunRead {
        let mut last = reason.map_or_else(
            || LastRunRead {
                run: RUN.to_string(),
                workflow: "ship".to_string(),
                state: RunState::default(),
            },
            failed,
        );
        last.state.blocked.insert(
            NodeKey::new("build", 3),
            StopItem {
                id: item.to_string(),
                ..StopItem::default()
            },
        );
        last
    }

    #[test]
    fn a_definition_failure_gives_its_facts() {
        let facts = stop_facts_of(
            "task-1",
            &failed(FailureReason::NodeOutputInvalid),
            None,
            None,
        )
        .unwrap();
        assert_eq!(facts.run.as_deref(), Some(RUN));
        assert_eq!(facts.workflow.as_deref(), Some("ship"));
        assert_eq!(facts.task.as_deref(), Some("task-1"));
        assert_eq!(facts.reason, "node output invalid");
        assert_eq!(
            facts.class,
            FailureReason::NodeOutputInvalid.class().label()
        );
        assert_eq!(facts.source, StopSource::Halt);
        assert_eq!(
            facts.evidence.as_deref(),
            Some(format!("hosted/evidence-{RUN}").as_str())
        );
        assert_eq!(facts.person_must_act(false), None);
    }

    #[test]
    fn a_third_fix_round_gives_its_facts() {
        let facts = stop_facts_of("task-1", &blocked("fix-rounds", None), None, None).unwrap();
        assert_eq!(
            facts.source,
            StopSource::Deferred {
                stop_item: Some("fix-rounds".to_string())
            }
        );
        assert_eq!(facts.reason, "blocked");
        assert_eq!(facts.person_must_act(false), None);
        assert!(facts.evidence.is_some());
    }

    #[test]
    fn a_missing_secret_is_for_a_person() {
        let facts = stop_facts_of("task-1", &blocked("secret", None), None, None).unwrap();
        assert_eq!(facts.person_must_act(false), Some("a secret or a purchase"));
        let named =
            stop_facts_of("task-1", &failed(FailureReason::MissingSecret), None, None).unwrap();
        assert_eq!(named.person_must_act(false), Some("a secret or a purchase"));
    }

    #[test]
    fn a_question_with_no_default_is_for_a_person() {
        let facts = stop_facts_of(
            "task-1",
            &blocked("question-with-no-default", None),
            None,
            None,
        )
        .unwrap();
        assert_eq!(
            facts.person_must_act(false),
            Some("an approval, a gate or a question with no default")
        );
    }

    #[test]
    fn a_runner_loss_gives_no_facts() {
        for reason in [
            FailureReason::RunnerLost,
            FailureReason::JobTimeLimit,
            FailureReason::UsageLimit,
            FailureReason::Stalled,
            FailureReason::Overrun,
        ] {
            assert_eq!(
                stop_facts_of("task-1", &failed(reason), None, None),
                None,
                "{reason}"
            );
        }
    }

    #[test]
    fn a_run_that_did_not_stop_gives_no_facts() {
        let last = LastRunRead {
            run: RUN.to_string(),
            workflow: "ship".to_string(),
            state: RunState::default(),
        };
        assert_eq!(stop_facts_of("task-1", &last, None, None), None);
    }

    fn failing_checks_last() -> LastRunRead {
        let mut last = failed(FailureReason::NodeOutputInvalid);
        last.state.ended = Some((
            EndState::Failed,
            Some(Failure::new(
                FailureReason::NodeOutputInvalid,
                Some(NodeKey::new("check", 1)),
                "",
            )),
        ));
        last.state
            .finished
            .push(bongos_workflow_model::record::FinishedNode {
                key: NodeKey::new("check", 1),
                try_number: 1,
                result: Some(serde_json::json!({
                    "verdict": "fail",
                    "failing_output": "error: hunter2 broke",
                })),
                failure: None,
                cost_usd: 0.0,
                turns: None,
                elapsed_ms: 0,
                session_id: None,
                tokens: None,
                stop: Default::default(),
                had_start: true,
            });
        last
    }

    fn given(tip: Option<&str>) -> crate::github_host::GivenBranch {
        crate::github_host::GivenBranch {
            branch: "bongos/task-1".to_string(),
            base: Some("main".to_string()),
            given: bongos_work_engine::branch_sync::GivenBack {
                pushed: bongos_work_engine::branch_sync::Pushed::Pushed,
                tip: tip.map(str::to_string),
                snapshot: Some("snap1".to_string()),
            },
        }
    }

    #[test]
    fn stop_facts_of_fills_branch_tip_snapshot_node() {
        let scrub = bongos_hosted::evidence::Scrub::new(["hunter2"], Vec::<String>::new(), None);
        let last = failing_checks_last();
        let facts =
            stop_facts_of("task-1", &last, Some(&scrub), Some(&given(Some("tip1")))).unwrap();
        assert_eq!(
            facts.extra.branch,
            Some(bongos_pools_model::queue::TaskBranch {
                task: "task-1".to_string(),
                branch: "bongos/task-1".to_string(),
                base: Some("main".to_string()),
                tip: "tip1".to_string(),
                snapshot: Some("snap1".to_string()),
                node: Some("check".to_string()),
                run: RUN.to_string(),
                discarded: None,
            })
        );
        let output = facts.extra.failing_output.unwrap();
        assert!(
            output.contains("broke") && !output.contains("hunter2"),
            "{output}"
        );
        // Without a scrub the output is not filed.
        let plain = stop_facts_of("task-1", &last, None, Some(&given(Some("tip1")))).unwrap();
        assert_eq!(plain.extra.failing_output, None);
        assert!(plain.extra.branch.is_some());
    }

    #[test]
    fn stop_without_branch_is_as_today() {
        let last = failing_checks_last();
        let today = stop_facts_of("task-1", &last, None, None).unwrap();
        assert_eq!(today.extra.branch, None);
        assert_eq!(today.extra.failing_output, None);
        // A give-back with no tip names no branch.
        let no_tip = stop_facts_of("task-1", &last, None, Some(&given(None))).unwrap();
        assert_eq!(no_tip, today);
        // Old stored facts, with neither new field, still read.
        let old = r#"{"run":"r","workflow":"w","task":"t","reason":"x","class":"task",
            "source":"halt","evidence":null,"extra":{"subject":"s","tests":["a"],"tests_more":1}}"#;
        let old: bongos_hosted_model::healing::StopFacts = serde_json::from_str(old).unwrap();
        assert_eq!(old.extra.branch, None);
        assert_eq!(old.extra.failing_output, None);
        assert_eq!(old.extra.tests, vec!["a".to_string()]);
    }
}

// The give-back of a halted job over this host's seams, with self-healing on or off: what the
// released record on the remote holds.
mod held_by_fix {
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    use bongos_hosted::finish::{Caller, GiveBackRequest, Held, JobOutcome, Release};
    use bongos_hosted_model::healing::{Ending, Filed, StopFacts, StopSink};
    use bongos_hosted_model::note::{EndClass, HostedNote};
    use bongos_lanes_model::{LaneId, OwnerState, TaskId};
    use bongos_project_repo_model::authority::{EngineId, RetryPolicy};
    use bongos_workflow_model::failure::{Failure, FailureReason};
    use bongos_workflow_model::record::{EndState, NodeKey, RunState};
    use gpui::TestAppContext;

    use bongos_hosted::evidence::Scrub;
    use bongos_workflow_model::record::FinishedNode;

    use crate::github_host::{
        EvidenceSource, LastRunRead, evidence_input, give_back_over, kept_halted, scrub_of,
        tests_scrub_of,
    };
    use crate::remote_claims::{
        ClaimNotes, ExecutorWaiter, KeptState, LaneClaim, RemoteAuthority, TaskClaim, lane_key,
        task_key,
    };
    use crate::remote_claims_tests::{FakeRemote, task_claim};

    const TASK: &str = "heal-t1";

    fn engine() -> EngineId {
        EngineId::new("hosted-heal-1").unwrap()
    }

    fn lane() -> LaneId {
        LaneId::new("build", 1)
    }

    /// A fix queue that files every stop as `fixes#4`, or refuses.
    struct Sink {
        filed: Arc<Mutex<Vec<StopFacts>>>,
        fails: bool,
    }

    impl StopSink for Sink {
        fn file(&mut self, stop: &StopFacts) -> Result<Filed, String> {
            if self.fails {
                return Err("the fix queue cannot be reached".to_string());
            }
            let mut filed = self.filed.lock().unwrap();
            filed.push(stop.clone());
            Ok(Filed {
                id: format!("fixes#4.{}", filed.len()),
                item: "fixes#4".to_string(),
                new: filed.len() == 1,
                person: stop.person_must_act(false).is_some(),
                stops: filed.len() as u32,
            })
        }
    }

    fn last_run(reason: FailureReason) -> BTreeMap<String, LastRunRead> {
        let failure = Failure::new(reason, Some(NodeKey::new("build", 1)), "");
        BTreeMap::from([(
            TASK.to_string(),
            LastRunRead {
                run: "0193f2a4-7c1e-7b10-9f00-0123456789ab".to_string(),
                workflow: "ship".to_string(),
                state: RunState {
                    ended: Some((EndState::Failed, Some(failure))),
                    ..RunState::default()
                },
            },
        )])
    }

    /// A remote where this engine's lane holds `TASK`, its record carrying `note`.
    fn holding(note: Option<HostedNote>) -> Arc<FakeRemote> {
        let remote = Arc::new(FakeRemote::default());
        let task = TaskId::new(TASK.to_string());
        let claim = TaskClaim {
            note,
            ..TaskClaim::owned(&engine(), &lane())
        };
        remote.put(task_key(&task).unwrap(), toml::to_string(&claim).unwrap());
        let lane_claim = LaneClaim {
            task,
            work_ahead: false,
            runs_on: None,
            progress: None,
        };
        remote.put(
            lane_key(&engine(), &lane()),
            toml::to_string(&lane_claim).unwrap(),
        );
        remote
    }

    fn kept() -> BTreeMap<String, KeptState> {
        BTreeMap::from([(
            TASK.to_string(),
            KeptState {
                state: OwnerState::Active,
                prepared_commit: Some("c7".to_string()),
                finished: Default::default(),
                finished_todos: Default::default(),
            },
        )])
    }

    fn give_back(
        remote: &Arc<FakeRemote>,
        reason: FailureReason,
        sink: Option<Sink>,
        cx: &TestAppContext,
    ) -> bongos_hosted::finish::GaveBack {
        give_back_firing(
            remote,
            reason,
            sink,
            Box::new(bongos_hosted_model::healing::NoStopTriggers),
            cx,
        )
    }

    /// Triggers that record every stop they are asked to fire for.
    struct Recording(Arc<Mutex<Vec<StopFacts>>>);

    impl bongos_hosted_model::healing::StopTriggers for Recording {
        fn fire(
            &mut self,
            stop: &StopFacts,
        ) -> Result<Vec<bongos_hosted_model::healing::StopFired>, String> {
            self.0.lock().unwrap().push(stop.clone());
            Ok(vec![bongos_hosted_model::healing::StopFired {
                trigger: "on-stop".to_string(),
                item: "alerts#1".to_string(),
                folded: false,
            }])
        }
    }

    fn give_back_firing(
        remote: &Arc<FakeRemote>,
        reason: FailureReason,
        sink: Option<Sink>,
        triggers: Box<dyn bongos_hosted_model::healing::StopTriggers + Send>,
        cx: &TestAppContext,
    ) -> bongos_hosted::finish::GaveBack {
        give_back_of(remote, last_run(reason), None, sink, triggers, cx)
    }

    /// The give-back of `TASK` whose last runs are `last_runs`, its stop facts' failing tests
    /// scrubbed by `tests_scrub`.
    fn give_back_of(
        remote: &Arc<FakeRemote>,
        last_runs: BTreeMap<String, LastRunRead>,
        tests_scrub: Option<Scrub>,
        sink: Option<Sink>,
        triggers: Box<dyn bongos_hosted_model::healing::StopTriggers + Send>,
        cx: &TestAppContext,
    ) -> bongos_hosted::finish::GaveBack {
        let authority = RemoteAuthority {
            engine: engine(),
            state: remote.clone(),
            retry: RetryPolicy {
                max: 3,
                base_delay: std::time::Duration::from_millis(10),
                max_delay: std::time::Duration::from_millis(40),
            },
        };
        let held = Held {
            task: TASK.to_string(),
            run: None,
            this_run: true,
            succeeded: false,
            usage_ends: 0,
        };
        give_back_over(
            authority,
            lane(),
            Ok(Some(held)),
            kept(),
            last_runs,
            tests_scrub,
            sink.map(|sink| Box::new(sink) as Box<dyn StopSink + Send>),
            triggers,
            None,
            ExecutorWaiter::new(cx.executor()),
            &GiveBackRequest {
                caller: Caller::End,
                outcome: JobOutcome::Halted,
                pause_until: None,
                now: 0,
                no_reset_pause_minutes: 30,
                max_pause_minutes: 360,
            },
        )
        .unwrap()
    }

    fn prev_note() -> HostedNote {
        HostedNote {
            attempts: 2,
            class: EndClass::JobTimeLimit,
            tree: "tree-a".to_string(),
            cancels: 1,
            held_by: None,
            ending: None,
            limit_ends: 0,
            usage_ends: 0,
            give_backs: 0,
        }
    }

    #[gpui::test]
    fn a_halted_jobs_claim_is_kept_held_by_the_filed_item(cx: &mut TestAppContext) {
        let _notes = ClaimNotes::scoped();
        let remote = holding(Some(prev_note()));
        let filed = Arc::new(Mutex::new(Vec::new()));
        let sink = Sink {
            filed: filed.clone(),
            fails: false,
        };
        let done = give_back(&remote, FailureReason::NodeOutputInvalid, Some(sink), cx);
        let item = "fixes#4".to_string();
        assert_eq!(
            done.released,
            Some((TASK.to_string(), Release::HeldByFix { item: item.clone() }))
        );
        assert_eq!(filed.lock().unwrap().len(), 1);
        let record = task_claim(&remote, TASK).unwrap();
        assert_eq!(record.owner(), None);
        assert_eq!(record.kept(), Some(kept_halted(kept().get(TASK))));
        assert_eq!(record.kept().unwrap().state, OwnerState::Halted);
        let note = record.note.unwrap();
        assert_eq!(note.held_by, Some(item.clone()));
        assert_eq!(note.ending, Some(Ending::FixQueued { item }));
        assert_eq!(
            (note.attempts, note.class, note.tree.as_str(), note.cancels),
            (2, EndClass::JobTimeLimit, "tree-a", 1),
            "the record's own note, as it held"
        );
        let task = TaskId::new(TASK.to_string());
        assert_eq!(ClaimNotes::held_by(&engine(), &task), None, "forgotten");
        assert!(done.text().contains("fix queued: fixes#4"));
    }

    #[gpui::test]
    fn a_person_only_stop_holds_the_claim_by_its_marked_item(cx: &mut TestAppContext) {
        let _notes = ClaimNotes::scoped();
        let remote = holding(None);
        let filed = Arc::new(Mutex::new(Vec::new()));
        let sink = Sink {
            filed: filed.clone(),
            fails: false,
        };
        let done = give_back(&remote, FailureReason::MissingSecret, Some(sink), cx);
        assert!(filed.lock().unwrap()[0].person_must_act(false).is_some());
        assert!(matches!(
            done.released,
            Some((_, Release::HeldByFix { .. }))
        ));
        let record = task_claim(&remote, TASK).unwrap();
        assert_eq!(record.owner(), None);
        let note = record.note.unwrap();
        assert_eq!(note.held_by.as_deref(), Some("fixes#4"));
        assert_eq!(note.attempts, 0, "no note before: no tries counted");
    }

    #[gpui::test]
    fn a_sink_error_or_self_healing_off_keeps_todays_halted_claim(cx: &mut TestAppContext) {
        let _notes = ClaimNotes::scoped();
        for sink in [
            Some(Sink {
                filed: Arc::default(),
                fails: true,
            }),
            None,
        ] {
            let off = sink.is_none();
            let remote = holding(Some(prev_note()));
            let done = give_back(&remote, FailureReason::NodeOutputInvalid, sink, cx);
            assert_eq!(done.released, Some((TASK.to_string(), Release::KeepHalted)));
            let record = task_claim(&remote, TASK).unwrap();
            assert_eq!(record.owner(), None);
            assert_eq!(record.kept().unwrap().state, OwnerState::Halted);
            assert_eq!(record.note, None, "as today, the note is cleared");
            assert_eq!(
                done.notes.iter().any(|note| note.contains("not filed")),
                !off,
                "{:?}",
                done.notes
            );
        }
    }

    #[gpui::test]
    fn a_halt_fires_the_stop_triggers_with_self_healing_on_or_off(cx: &mut TestAppContext) {
        let _notes = ClaimNotes::scoped();
        for sink in [
            Some(Sink {
                filed: Arc::default(),
                fails: false,
            }),
            None,
        ] {
            let remote = holding(None);
            let fired = Arc::new(Mutex::new(Vec::new()));
            let done = give_back_firing(
                &remote,
                FailureReason::NodeOutputInvalid,
                sink,
                Box::new(Recording(fired.clone())),
                cx,
            );
            let fired = fired.lock().unwrap();
            assert_eq!(fired.len(), 1, "fired once");
            assert_eq!(fired[0].task.as_deref(), Some(TASK));
            assert!(done.notes.iter().any(|note| note.contains("alerts#1")));
        }
    }

    /// The last run of `TASK`, failed after its checks node `check#1` reported `tests` failing.
    fn last_run_failing(tests: &[&str]) -> BTreeMap<String, LastRunRead> {
        let mut runs = last_run(FailureReason::NodeOutputInvalid);
        runs.get_mut(TASK)
            .unwrap()
            .state
            .finished
            .push(FinishedNode {
                key: NodeKey::new("check", 1),
                try_number: 1,
                result: Some(serde_json::json!({ "verdict": "fail", "failing_tests": tests })),
                failure: None,
                cost_usd: 0.0,
                turns: None,
                elapsed_ms: 0,
                session_id: None,
                tokens: None,
                stop: Default::default(),
                had_start: true,
            });
        runs
    }

    /// The stops the give-back of `last_runs` files, its failing tests scrubbed by `tests_scrub`.
    fn filed_stops(
        last_runs: BTreeMap<String, LastRunRead>,
        tests_scrub: Option<Scrub>,
        cx: &TestAppContext,
    ) -> Vec<StopFacts> {
        let remote = holding(None);
        let filed = Arc::new(Mutex::new(Vec::new()));
        let sink = Sink {
            filed: filed.clone(),
            fails: false,
        };
        give_back_of(
            &remote,
            last_runs,
            tests_scrub,
            Some(sink),
            Box::new(bongos_hosted_model::healing::NoStopTriggers),
            cx,
        );
        filed.lock().unwrap().clone()
    }

    /// The evidence source of `TASK`'s last run in `last_runs`, with no files to read.
    fn evidence_source(
        last_runs: &BTreeMap<String, LastRunRead>,
        run_reporting: bool,
    ) -> EvidenceSource {
        EvidenceSource {
            task: TASK.to_string(),
            last: last_runs[TASK].clone(),
            run_toml: None,
            events: None,
            run_reporting,
        }
    }

    #[gpui::test]
    fn the_give_backs_item_lists_the_failing_test_names(cx: &mut TestAppContext) {
        let _notes = ClaimNotes::scoped();
        let tests_scrub = tests_scrub_of(true, || Ok(Scrub::default()));
        assert!(tests_scrub.is_some());
        let filed = filed_stops(
            last_run_failing(&["check: alpha (slice)", "check: beta (slice)"]),
            tests_scrub,
            cx,
        );
        assert_eq!(filed.len(), 1);
        assert_eq!(
            filed[0].extra.tests,
            ["check: alpha (slice)", "check: beta (slice)"]
        );
        assert_eq!(filed[0].extra.tests_more, 0);
    }

    #[gpui::test]
    fn with_no_scrub_source_no_test_name_is_written(cx: &mut TestAppContext) {
        let _notes = ClaimNotes::scoped();
        // Run reporting on, but `github prepare` has not set the scrub source.
        let tests_scrub = tests_scrub_of(true, || scrub_of(None, |_| None));
        assert!(tests_scrub.is_none());
        let filed = filed_stops(last_run_failing(&["check: alpha (slice)"]), tests_scrub, cx);
        assert_eq!(filed.len(), 1);
        assert!(filed[0].extra.tests.is_empty(), "{:?}", filed[0].extra);
        assert_eq!(filed[0].extra.tests_more, 0);
        // Nor is any evidence record built: the scrub is refused.
        assert!(scrub_of(None, |_| None).is_err());
    }

    #[gpui::test]
    fn with_run_reporting_off_the_item_and_evidence_are_unchanged(cx: &mut TestAppContext) {
        let _notes = ClaimNotes::scoped();
        let tests_scrub = tests_scrub_of(false, || panic!("the scrub is not asked for while off"));
        assert!(tests_scrub.is_none());
        let failing = last_run_failing(&["check: alpha (slice)"]);
        let filed = filed_stops(failing.clone(), tests_scrub, cx);
        let plain = filed_stops(last_run(FailureReason::NodeOutputInvalid), None, cx);
        assert_eq!(filed, plain);
        assert!(filed[0].extra.is_empty(), "{:?}", filed[0].extra);
        let input = evidence_input(&evidence_source(&failing, false));
        assert!(input.failing_tests.is_empty());
        let record = bongos_hosted::evidence::build(&input, &Scrub::default(), 256);
        assert!(!record.contains("failing_tests"), "{record}");
        let plain_input = evidence_input(&evidence_source(
            &last_run(FailureReason::NodeOutputInvalid),
            false,
        ));
        assert_eq!(
            record,
            bongos_hosted::evidence::build(&plain_input, &Scrub::default(), 256)
        );
    }

    #[gpui::test]
    fn a_secret_in_a_test_name_is_scrubbed_in_the_item_and_the_evidence(cx: &mut TestAppContext) {
        let _notes = ClaimNotes::scoped();
        let scrub = || Scrub::new(["hunter2"], Vec::<String>::new(), None);
        let failing = last_run_failing(&["check: logs in with hunter2 (slice)"]);
        let filed = filed_stops(failing.clone(), tests_scrub_of(true, || Ok(scrub())), cx);
        assert_eq!(
            filed[0].extra.tests,
            ["check: logs in with <secret> (slice)"]
        );
        let record = bongos_hosted::evidence::build(
            &evidence_input(&evidence_source(&failing, true)),
            &scrub(),
            256,
        );
        assert!(!record.contains("hunter2"), "{record}");
        let table: toml::Table = record.parse().unwrap();
        assert_eq!(
            table["failing_tests"].as_array().unwrap()[0].as_str(),
            Some("check: logs in with <secret> (slice)")
        );
    }

    #[gpui::test]
    fn an_automatic_end_fires_no_stop_trigger(cx: &mut TestAppContext) {
        let _notes = ClaimNotes::scoped();
        let remote = holding(None);
        let fired = Arc::new(Mutex::new(Vec::new()));
        give_back_firing(
            &remote,
            FailureReason::RunnerLost,
            None,
            Box::new(Recording(fired.clone())),
            cx,
        );
        assert!(fired.lock().unwrap().is_empty());
    }

    #[gpui::test]
    fn an_automatic_end_files_nothing(cx: &mut TestAppContext) {
        let _notes = ClaimNotes::scoped();
        let remote = holding(None);
        let filed = Arc::new(Mutex::new(Vec::new()));
        let sink = Sink {
            filed: filed.clone(),
            fails: false,
        };
        let done = give_back(&remote, FailureReason::RunnerLost, Some(sink), cx);
        assert!(filed.lock().unwrap().is_empty());
        assert_eq!(done.released, Some((TASK.to_string(), Release::KeepHalted)));
    }
}

// The health step's release of a task held by a settled fix, over the remote's own records.
mod host_release {
    use std::sync::Arc;

    use bongos_hosted::health::HealthSeams as _;
    use bongos_lanes_model::OwnerState;
    use bongos_project_repo_model::authority::RetryPolicy;
    use gpui::TestAppContext;

    use crate::github_host::HostHealth;
    use crate::remote_claims::ClaimNotes;
    use crate::remote_claims_tests::{FakeRemote, held_halted, task_claim};

    fn health(remote: &Arc<FakeRemote>, cx: &TestAppContext) -> HostHealth {
        HostHealth {
            state: remote.clone(),
            locks: None,
            targets: Default::default(),
            project: "p".to_string(),
            unattended_approvals: false,
            run_reporting: false,
            sink: None,
            retry: RetryPolicy {
                max: 3,
                base_delay: std::time::Duration::from_millis(10),
                max_delay: std::time::Duration::from_millis(40),
            },
            executor: cx.executor(),
            triggers: Box::new(bongos_hosted_model::healing::NoStopTriggers),
            item_give_back: None,
        }
    }

    #[gpui::test]
    fn release_held_frees_only_a_halted_task_held_by_that_item(cx: &mut TestAppContext) {
        let _notes = ClaimNotes::scoped();
        let remote = Arc::new(FakeRemote::default());
        let before = held_halted(&remote, "t1", Some("fixes#1"));
        let mut health = health(&remote, cx);

        // Another item's release, and a task with no record, leave the record as it is.
        assert_eq!(health.release_held("t1", "fixes#2"), Ok(false));
        assert_eq!(health.release_held("nobody", "fixes#1"), Ok(false));
        let kept = task_claim(&remote, "t1").unwrap();
        assert_eq!(kept.note, before.note);
        assert_eq!(kept.kept().unwrap().state, OwnerState::Halted);

        assert_eq!(health.release_held("t1", "fixes#1"), Ok(true));
        let released = task_claim(&remote, "t1").unwrap();
        assert_eq!(released.state, None, "no kept halted state");
        let note = released.note.clone().unwrap();
        assert_eq!((note.held_by, note.attempts), (None, 0));
        assert_eq!(released.result, before.result, "the result is kept");

        // Released already: nothing is held by the item any more.
        assert_eq!(health.release_held("t1", "fixes#1"), Ok(false));
    }

    // The health step's halt fires through the host's own triggers.
    #[gpui::test]
    fn the_health_seams_fire_the_host_triggers(cx: &mut TestAppContext) {
        let remote = Arc::new(FakeRemote::default());
        let fired = super::RecordingTriggers::default();
        let mut firing = HostHealth {
            triggers: Box::new(fired.clone()),
            ..health(&remote, cx)
        };
        let facts = bongos_hosted::health::health_facts(
            "t1",
            Some("6501"),
            bongos_hosted_model::healing::HealthStop::AttemptsReached,
            "runner lost",
        );
        let pushed = firing.fire_stop_triggers(&facts).unwrap();
        assert_eq!(pushed.len(), 1);
        assert_eq!(*fired.0.lock().unwrap(), vec![facts]);
        // With none set, nothing fires.
        let mut none = health(&remote, cx);
        assert_eq!(
            none.fire_stop_triggers(&bongos_hosted::health::health_facts(
                "t1",
                None,
                bongos_hosted_model::healing::HealthStop::AttemptsReached,
                "runner lost",
            )),
            Ok(Vec::new())
        );
    }
}

// The evidence of a hosted run: written at the tick's interval by the caller's clock, only with
// self-healing on and a run to write of, by one swap of its own key, and once more at the
// give-back before the claim's release.
mod evidence_writes {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use bongos_hosted::evidence::{Scrub, evidence_name};
    use bongos_hosted::finish::{Caller, GiveBackRequest, Held, JobOutcome, Release};
    use bongos_hosted::progress::WriteResult;
    use bongos_hosted_model::plan::{HostedPlan, PlanRepository};
    use bongos_hosted_model::{HostedSettings, JOB_TOKEN, SelfHealing, Tokens};
    use bongos_lanes_model::{LaneId, OwnerState, TaskId};
    use bongos_project_repo::RetryWaiter;
    use bongos_project_repo_model::authority::{EngineId, RecordKey, RetryPolicy};
    use bongos_workflow_model::failure::{Failure, FailureReason};
    use bongos_workflow_model::record::{EndState, NodeKey, RunState};
    use gpui::{Task, TestAppContext};
    use tempfile::TempDir;

    use crate::github_host::{
        EVIDENCE_OFF, EVIDENCE_UNSCRUBBED, EvidenceFlight, EvidenceScrubSource, EvidenceSource,
        FORCED_EVIDENCE_WAITS, GiveBackEvidence, LastRunRead, SharedEvidence, begin_evidence,
        evidence_now, give_back_over, scrub_of,
    };
    use crate::remote_claims::{
        ClaimNotes, ExecutorWaiter, KeptState, LaneClaim, RemoteAuthority, TaskClaim, lane_key,
        task_key,
    };
    use crate::remote_claims_tests::{FakeRemote, task_claim};
    use crate::test_support::InstantWaiter;

    const TASK: &str = "evidence-t1";
    const RUN: &str = "0193f2a4-7c1e-7b10-9f00-0000000000e1";
    /// A Unix time to start the injected clock at; never the wall clock.
    const T0: u64 = 1_000_000;

    fn engine() -> EngineId {
        EngineId::new("hosted-evidence-1").unwrap()
    }

    fn lane() -> LaneId {
        LaneId::new("build", 1)
    }

    fn key() -> RecordKey {
        RecordKey::Hosted(evidence_name(RUN))
    }

    fn retry() -> RetryPolicy {
        RetryPolicy {
            max: 3,
            base_delay: std::time::Duration::from_millis(10),
            max_delay: std::time::Duration::from_millis(40),
        }
    }

    /// Self-healing on, writing at most every ten minutes.
    fn on() -> SelfHealing {
        SelfHealing::on_for_tests("fixes")
    }

    /// A run that failed at `build#1`, its `run.toml` and events in `dir`, a fresh temp dir.
    fn source(dir: &TempDir, events: &[&str]) -> EvidenceSource {
        let run_toml = dir.path().join("run.toml");
        std::fs::write(&run_toml, "workflow = \"ship\"\n").unwrap();
        let events_file = dir.path().join("events.jsonl");
        std::fs::write(&events_file, events.join("\n")).unwrap();
        let failure = Failure::new(
            FailureReason::NodeOutputInvalid,
            Some(NodeKey::new("build", 1)),
            "",
        );
        EvidenceSource {
            task: TASK.to_string(),
            last: LastRunRead {
                run: RUN.to_string(),
                workflow: "ship".to_string(),
                state: RunState {
                    ended: Some((EndState::Failed, Some(failure))),
                    ..RunState::default()
                },
            },
            run_toml: Some(run_toml),
            events: Some(events_file),
            run_reporting: false,
        }
    }

    fn add_event(source: &EvidenceSource, line: &str) {
        let path = source.events.as_ref().unwrap();
        let mut text = std::fs::read_to_string(path).unwrap();
        text.push('\n');
        text.push_str(line);
        std::fs::write(path, text).unwrap();
    }

    fn tick(
        writer: &Arc<SharedEvidence>,
        remote: &FakeRemote,
        now: u64,
        source: Option<&EvidenceSource>,
        scrub: &Scrub,
    ) -> Result<bool, String> {
        evidence_now(
            writer,
            &on(),
            now,
            source,
            scrub,
            false,
            remote,
            retry(),
            &InstantWaiter::default(),
        )
    }

    fn swaps(remote: &FakeRemote) -> usize {
        remote.swaps.lock().len()
    }

    #[test]
    fn evidence_ticks_write_at_the_interval_by_the_injected_clock() {
        let dir = TempDir::new().unwrap();
        let source = source(&dir, &[r#"{"event":"started"}"#]);
        let remote = FakeRemote::default();
        let writer = Arc::<SharedEvidence>::default();
        let scrub = Scrub::default();
        assert_eq!(tick(&writer, &remote, T0, Some(&source), &scrub), Ok(true));
        let first = remote.body(&key()).unwrap();
        assert!(
            first.contains("reason = \"node output invalid\""),
            "{first}"
        );
        assert!(first.contains("failed_node = \"build#1\""), "{first}");
        assert!(first.contains(&format!("task = \"{TASK}\"")), "{first}");
        assert!(first.contains("workflow = \\\"ship\\\""), "{first}");
        add_event(&source, r#"{"event":"node failed"}"#);
        // Changed, but not due before ten minutes by the clock.
        assert_eq!(
            tick(&writer, &remote, T0 + 60, Some(&source), &scrub),
            Ok(false)
        );
        assert_eq!(
            tick(&writer, &remote, T0 + 599, Some(&source), &scrub),
            Ok(false)
        );
        assert_eq!(swaps(&remote), 1);
        assert_eq!(remote.body(&key()).unwrap(), first);
        assert_eq!(
            tick(&writer, &remote, T0 + 600, Some(&source), &scrub),
            Ok(true)
        );
        let second = remote.body(&key()).unwrap();
        assert!(second.contains("node failed"), "{second}");
        // Unchanged: due, but nothing is written.
        assert_eq!(
            tick(&writer, &remote, T0 + 1200, Some(&source), &scrub),
            Ok(false)
        );
        assert_eq!(swaps(&remote), 2);
    }

    #[test]
    fn evidence_first_use_with_no_live_run_writes_nothing() {
        let remote = FakeRemote::default();
        let writer = Arc::<SharedEvidence>::default();
        assert_eq!(
            tick(&writer, &remote, T0, None, &Scrub::default()),
            Ok(false)
        );
        assert_eq!(swaps(&remote), 0);
        assert_eq!(*remote.reads.lock(), 0);
        let skipped = begin_evidence(&writer, &on(), T0, None, &Scrub::default(), true).err();
        assert_eq!(
            skipped.as_deref(),
            Some("no live run: no evidence to write")
        );
    }

    #[test]
    fn evidence_off_reads_and_writes_nothing() {
        let dir = TempDir::new().unwrap();
        let source = source(&dir, &["{}"]);
        let remote = FakeRemote::default();
        let writer = Arc::<SharedEvidence>::default();
        let off = SelfHealing::default();
        for force in [false, true] {
            let skipped =
                begin_evidence(&writer, &off, T0, Some(&source), &Scrub::default(), force);
            assert_eq!(skipped.err().as_deref(), Some(EVIDENCE_OFF));
            let written = evidence_now(
                &writer,
                &off,
                T0,
                Some(&source),
                &Scrub::default(),
                force,
                &remote,
                retry(),
                &InstantWaiter::default(),
            );
            assert_eq!(written, Ok(false));
        }
        assert_eq!(swaps(&remote), 0);
        assert_eq!(*remote.reads.lock(), 0);
        assert!(writer.lock().unwrap().is_none(), "no writer is even made");
    }

    #[test]
    fn evidence_a_failed_write_is_dropped_and_retried_at_the_next_due_tick() {
        let dir = TempDir::new().unwrap();
        let source = source(&dir, &["{}"]);
        let remote = FakeRemote::default();
        let writer = Arc::<SharedEvidence>::default();
        let scrub = Scrub::default();
        *remote.unreachable.lock() = true;
        assert!(tick(&writer, &remote, T0, Some(&source), &scrub).is_err());
        assert_eq!(remote.body(&key()), None);
        *remote.unreachable.lock() = false;
        // The failed attempt counts for the interval: the next due tick offers it again.
        assert_eq!(
            tick(&writer, &remote, T0 + 60, Some(&source), &scrub),
            Ok(false)
        );
        assert_eq!(
            tick(&writer, &remote, T0 + 600, Some(&source), &scrub),
            Ok(true)
        );
        assert!(remote.body(&key()).is_some());
    }

    #[test]
    fn evidence_a_lost_swap_reads_again_and_writes() {
        let dir = TempDir::new().unwrap();
        let source = source(&dir, &["{}"]);
        let remote = FakeRemote::default();
        let writer = Arc::<SharedEvidence>::default();
        *remote.contend.lock() = 1;
        assert_eq!(
            tick(&writer, &remote, T0, Some(&source), &Scrub::default()),
            Ok(true)
        );
        assert_eq!(swaps(&remote), 2, "the lost swap and the one that won");
        assert_eq!(*remote.reads.lock(), 2, "read again after the lost swap");
        assert!(remote.body(&key()).is_some());
    }

    #[test]
    fn evidence_a_crash_between_writes_leaves_the_previous_record_whole() {
        let dir = TempDir::new().unwrap();
        let source = source(&dir, &[r#"{"event":"one"}"#]);
        let remote = FakeRemote::default();
        let writer = Arc::<SharedEvidence>::default();
        let scrub = Scrub::default();
        assert_eq!(tick(&writer, &remote, T0, Some(&source), &scrub), Ok(true));
        let first = remote.body(&key()).unwrap();
        add_event(&source, r#"{"event":"two"}"#);
        // The next write begins and the process dies before its swap: nothing of it lands.
        let flight =
            begin_evidence(&writer, &on(), T0 + 600, Some(&source), &scrub, false).unwrap();
        assert!(flight.record().contains("two"));
        drop(flight);
        assert_eq!(remote.body(&key()).unwrap(), first);
        assert!(!writer.lock().unwrap().as_ref().unwrap().in_flight());
        assert_eq!(
            tick(&writer, &remote, T0 + 1200, Some(&source), &scrub),
            Ok(true)
        );
        assert!(remote.body(&key()).unwrap().contains("two"));
        // Every swap wrote the evidence key alone, whole.
        for swap in remote.swaps.lock().iter() {
            assert_eq!(swap.len(), 1);
            assert_eq!(swap[0].key, key());
            assert!(
                swap[0]
                    .body
                    .as_deref()
                    .is_some_and(|body| body.ends_with('\n'))
            );
        }
    }

    #[test]
    fn evidence_the_record_is_scrubbed_of_the_jobs_secrets_and_repository_names() {
        let dir = TempDir::new().unwrap();
        let source = source(
            &dir,
            &[r#"{"event":"push","token":"tok-123-secret","repository":"app-code"}"#],
        );
        let scrub_source = EvidenceScrubSource {
            secret_names: ["PROJECT_TOKEN".to_string(), "UNSET".to_string()].into(),
            repositories: vec![
                (
                    "app-code".to_string(),
                    "https://example.invalid/o/app-code".to_string(),
                ),
                (
                    "workflows".to_string(),
                    "https://example.invalid/o/workflows".to_string(),
                ),
            ],
            workflow_host: Some("workflows".to_string()),
            ..EvidenceScrubSource::default()
        };
        let scrub = scrub_source
            .scrub(|name| (name == "PROJECT_TOKEN").then(|| "tok-123-secret".to_string()));
        let remote = FakeRemote::default();
        let writer = Arc::<SharedEvidence>::default();
        assert_eq!(tick(&writer, &remote, T0, Some(&source), &scrub), Ok(true));
        let body = remote.body(&key()).unwrap();
        assert!(!body.contains("tok-123-secret"), "{body}");
        assert!(!body.contains("app-code"), "{body}");
        assert!(body.contains("<secret>"), "{body}");
        assert!(body.contains("<repository 1>"), "{body}");
    }

    /// A remote where this engine's lane holds `TASK`.
    fn holding() -> Arc<FakeRemote> {
        let remote = Arc::new(FakeRemote::default());
        let task = TaskId::new(TASK.to_string());
        remote.put(
            task_key(&task).unwrap(),
            toml::to_string(&TaskClaim::owned(&engine(), &lane())).unwrap(),
        );
        let lane_claim = LaneClaim {
            task,
            work_ahead: false,
            runs_on: None,
            progress: None,
        };
        remote.put(
            lane_key(&engine(), &lane()),
            toml::to_string(&lane_claim).unwrap(),
        );
        remote
    }

    fn give_back(
        remote: &Arc<FakeRemote>,
        evidence: Option<GiveBackEvidence>,
        cx: &TestAppContext,
    ) -> bongos_hosted::finish::GaveBack {
        let authority = RemoteAuthority {
            engine: engine(),
            state: remote.clone(),
            retry: retry(),
        };
        let held = Held {
            task: TASK.to_string(),
            run: None,
            this_run: true,
            succeeded: false,
            usage_ends: 0,
        };
        let kept = BTreeMap::from([(
            TASK.to_string(),
            KeptState {
                state: OwnerState::Active,
                prepared_commit: None,
                finished: Default::default(),
                finished_todos: Default::default(),
            },
        )]);
        give_back_over(
            authority,
            lane(),
            Ok(Some(held)),
            kept,
            BTreeMap::new(),
            None,
            None,
            Box::new(bongos_hosted_model::healing::NoStopTriggers),
            evidence,
            ExecutorWaiter::new(cx.executor()),
            &GiveBackRequest {
                caller: Caller::End,
                outcome: JobOutcome::Halted,
                pause_until: None,
                now: 0,
                no_reset_pause_minutes: 30,
                max_pause_minutes: 360,
            },
        )
        .unwrap()
    }

    fn at_give_back(
        writer: &Arc<SharedEvidence>,
        source: EvidenceSource,
        now: u64,
    ) -> GiveBackEvidence {
        GiveBackEvidence {
            writer: writer.clone(),
            healing: on(),
            sources: BTreeMap::from([(TASK.to_string(), source)]),
            scrub: Ok(Scrub::default()),
            now,
            waiter: Arc::new(InstantWaiter::default()),
        }
    }

    #[gpui::test]
    fn evidence_a_give_back_writes_the_final_record_before_the_release(cx: &mut TestAppContext) {
        let _notes = ClaimNotes::scoped();
        let dir = TempDir::new().unwrap();
        let source = source(&dir, &[r#"{"event":"one"}"#]);
        let remote = holding();
        let writer = Arc::<SharedEvidence>::default();
        assert_eq!(
            tick(&writer, &remote, T0, Some(&source), &Scrub::default()),
            Ok(true)
        );
        add_event(&source, r#"{"event":"final"}"#);
        // A second later: the give-back's write is forced past the interval.
        let done = give_back(&remote, Some(at_give_back(&writer, source, T0 + 1)), cx);
        assert!(done.evidence_written, "{}", done.text());
        assert!(remote.body(&key()).unwrap().contains("final"));
        assert_eq!(done.released, Some((TASK.to_string(), Release::KeepHalted)));
        let swaps = remote.swaps.lock();
        let evidence = swaps
            .iter()
            .rposition(|swap| swap.iter().any(|write| write.key == key()))
            .unwrap();
        let release = swaps
            .iter()
            .position(|swap| {
                swap.iter()
                    .any(|write| matches!(write.key, RecordKey::Task(_)))
            })
            .unwrap();
        assert!(evidence < release, "{swaps:?}");
    }

    #[gpui::test]
    fn evidence_a_failed_give_back_write_is_reported_and_the_release_goes_on(
        cx: &mut TestAppContext,
    ) {
        let _notes = ClaimNotes::scoped();
        let dir = TempDir::new().unwrap();
        let source = source(&dir, &["{}"]);
        let remote = holding();
        // Every try of the evidence swap is lost (one more than the retries allow).
        *remote.contend.lock() = retry().max + 1;
        let writer = Arc::<SharedEvidence>::default();
        let done = give_back(&remote, Some(at_give_back(&writer, source, T0)), cx);
        assert!(!done.evidence_written);
        assert!(
            done.notes
                .iter()
                .any(|note| note.starts_with("the evidence was not written")),
            "{:?}",
            done.notes
        );
        assert_eq!(remote.body(&key()), None);
        assert_eq!(done.released, Some((TASK.to_string(), Release::KeepHalted)));
        assert_eq!(task_claim(&remote, TASK).unwrap().owner(), None);
    }

    #[gpui::test]
    fn evidence_off_a_give_back_writes_none(cx: &mut TestAppContext) {
        let _notes = ClaimNotes::scoped();
        let remote = holding();
        let done = give_back(&remote, None, cx);
        assert!(!done.evidence_written);
        assert_eq!(remote.body(&key()), None);
        assert!(remote.swaps.lock().iter().all(|swap| {
            swap.iter()
                .all(|write| !matches!(write.key, RecordKey::Hosted(_)))
        }),);
        assert_eq!(done.released, Some((TASK.to_string(), Release::KeepHalted)));
    }

    #[gpui::test]
    fn evidence_a_give_back_before_the_scrub_is_set_writes_no_record(cx: &mut TestAppContext) {
        let _notes = ClaimNotes::scoped();
        let dir = TempDir::new().unwrap();
        let source = source(&dir, &[r#"{"token":"tok-123-secret"}"#]);
        let remote = holding();
        let writer = Arc::<SharedEvidence>::default();
        let mut evidence = at_give_back(&writer, source, T0);
        evidence.scrub = scrub_of(None, |_| Some("tok-123-secret".to_string()));
        let done = give_back(&remote, Some(evidence), cx);
        assert!(!done.evidence_written);
        assert_eq!(remote.body(&key()), None);
        assert!(
            done.notes
                .iter()
                .any(|note| note.contains(EVIDENCE_UNSCRUBBED)),
            "{:?}",
            done.notes
        );
        assert_eq!(done.released, Some((TASK.to_string(), Release::KeepHalted)));
    }

    /// Whether `text` holds `word` as a whole token (no ASCII letter, digit, `-` or `_` beside
    /// it), ASCII case-insensitively.
    fn holds_token(text: &str, word: &str) -> bool {
        text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
            .any(|token| token.eq_ignore_ascii_case(word))
    }

    /// The give-back of a run whose events name every repository of a private project with a
    /// workflow host, in every form, scrubbed as `github prepare` sets it up.
    fn private_give_back(
        project_repository: Option<&str>,
        environment: &[(&str, &str)],
        cx: &TestAppContext,
    ) -> String {
        let fixture = bongos_hosted_model::plan::fixtures::private_with_host();
        let plan = fixture.build().unwrap();
        let origin = project_repository.map(|slug| bongos_forge::RepoRef::parse(slug).unwrap());
        let scrub_source = EvidenceScrubSource::of(&fixture.hosted, &plan, origin.as_ref());
        let scrub = scrub_source.scrub(|name| {
            environment
                .iter()
                .find(|(variable, _)| *variable == name)
                .map(|(_, value)| value.to_string())
        });
        let dir = TempDir::new().unwrap();
        let line = serde_json::json!({
            "event": "push",
            "keys": ["app", "APP", "(app)"],
            "slugs": ["owner/app", "Owner/Project-Repo"],
            "names": ["project-repo", "PROJECT-REPO"],
            "urls": [
                "https://example.com/owner/app.git",
                "git@example.com:owner/app.git",
                "https://github.com/owner/project-repo.git",
                "git@github.com:owner/project-repo.git",
            ],
            "host": "actions-host at https://example.com/owner/actions-host.git",
            "words": "apply happy my_app",
        })
        .to_string();
        let source = source(&dir, &[&line]);
        let remote = holding();
        let writer = Arc::<SharedEvidence>::default();
        let mut evidence = at_give_back(&writer, source, T0);
        evidence.scrub = Ok(scrub);
        let done = give_back(&remote, Some(evidence), cx);
        assert!(done.evidence_written, "{}", done.text());
        remote.body(&key()).unwrap()
    }

    #[gpui::test]
    fn evidence_a_give_back_holds_no_private_repository_name(cx: &mut TestAppContext) {
        let _notes = ClaimNotes::scoped();
        let body = private_give_back(Some("owner/project-repo"), &[], cx);
        for slug in ["owner/app", "owner/project-repo"] {
            assert!(!body.to_ascii_lowercase().contains(slug), "{slug}: {body}");
        }
        for name in ["app", "project-repo"] {
            assert!(!holds_token(&body, name), "{name}: {body}");
        }
        assert!(body.contains("<repository 1>"), "{body}");
        assert!(body.contains("<repository 2>"), "{body}");
        assert!(!body.contains("<repository 3>"), "{body}");
        // The workflow host is kept whole, and so are words a key is part of.
        assert!(body.contains("owner/actions-host"), "{body}");
        assert!(body.contains("apply happy my_app"), "{body}");
    }

    #[gpui::test]
    fn evidence_without_an_origin_the_project_repository_url_of_the_settings_is_scrubbed(
        cx: &mut TestAppContext,
    ) {
        let _notes = ClaimNotes::scoped();
        let url = "https://github.com/owner/project-repo.git";
        let body = private_give_back(None, &[("PROJECT_REPOSITORY", url)], cx);
        assert!(
            !body.to_ascii_lowercase().contains("project-repo"),
            "{body}"
        );
        assert!(!holds_token(&body, "app"), "{body}");
        // With neither an origin nor the variable, only the code repositories are scrubbed.
        let body = private_give_back(None, &[], cx);
        assert!(!holds_token(&body, "app"), "{body}");
        assert!(holds_token(&body, "project-repo"), "{body}");
    }

    #[test]
    fn evidence_the_scrub_is_refused_without_a_source() {
        assert_eq!(
            scrub_of(None, |_| None).err().as_deref(),
            Some(EVIDENCE_UNSCRUBBED)
        );
        let source = EvidenceScrubSource::default();
        assert!(scrub_of(Some(&source), |_| None).is_ok());
    }

    /// A waiter whose first wait ends the tick's write still in flight, as its background task
    /// would; it counts its waits.
    #[derive(Default)]
    struct FinishingWaiter {
        flight: std::sync::Mutex<Option<EvidenceFlight>>,
        waits: std::sync::Mutex<usize>,
    }

    impl RetryWaiter for FinishingWaiter {
        fn jitter(&self) -> f64 {
            1.0
        }

        fn wait(&self, _delay: std::time::Duration) -> Task<()> {
            *self.waits.lock().unwrap() += 1;
            if let Some(flight) = self.flight.lock().unwrap().take() {
                flight.finish(&WriteResult::Written);
            }
            Task::ready(())
        }
    }

    fn forced(
        writer: &Arc<SharedEvidence>,
        remote: &FakeRemote,
        now: u64,
        source: &EvidenceSource,
        waiter: &dyn RetryWaiter,
    ) -> Result<bool, String> {
        evidence_now(
            writer,
            &on(),
            now,
            Some(source),
            &Scrub::default(),
            true,
            remote,
            retry(),
            waiter,
        )
    }

    #[test]
    fn evidence_a_forced_write_waits_for_the_ticks_write_in_flight_and_then_writes() {
        let dir = TempDir::new().unwrap();
        let source = source(&dir, &[r#"{"event":"one"}"#]);
        let remote = FakeRemote::default();
        let writer = Arc::<SharedEvidence>::default();
        let flight =
            begin_evidence(&writer, &on(), T0, Some(&source), &Scrub::default(), false).unwrap();
        add_event(&source, r#"{"event":"final"}"#);
        let waiter = FinishingWaiter {
            flight: std::sync::Mutex::new(Some(flight)),
            ..FinishingWaiter::default()
        };
        assert_eq!(forced(&writer, &remote, T0 + 1, &source, &waiter), Ok(true));
        assert_eq!(*waiter.waits.lock().unwrap(), 1);
        assert!(remote.body(&key()).unwrap().contains("final"));
    }

    #[test]
    fn evidence_a_forced_write_whose_wait_runs_out_is_reported_not_skipped() {
        let dir = TempDir::new().unwrap();
        let source = source(&dir, &[r#"{"event":"one"}"#]);
        let remote = FakeRemote::default();
        let writer = Arc::<SharedEvidence>::default();
        let _flight =
            begin_evidence(&writer, &on(), T0, Some(&source), &Scrub::default(), false).unwrap();
        add_event(&source, r#"{"event":"final"}"#);
        let waiter = InstantWaiter::default();
        let written = forced(&writer, &remote, T0 + 1, &source, &waiter);
        assert_eq!(
            written.err(),
            Some(bongos_hosted::evidence::Outcome::InFlight.text())
        );
        assert_eq!(
            waiter.delays.lock().unwrap().len(),
            FORCED_EVIDENCE_WAITS as usize
        );
        assert_eq!(swaps(&remote), 0);
    }

    fn repository(name: &str, token: &str, read_token: Option<&str>) -> PlanRepository {
        PlanRepository {
            name: name.to_string(),
            url: format!("https://example.invalid/{name}"),
            default_branch: None,
            merge_method: "squash".to_string(),
            merge_is_ship: false,
            deployments: false,
            token: token.to_string(),
            read_token: read_token.map(str::to_string),
            is_host: false,
            tokens: Vec::new(),
        }
    }

    fn names(names: &[&str]) -> std::collections::BTreeSet<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    #[test]
    fn evidence_the_scrub_source_collects_every_token_name() {
        let mut hosted = HostedSettings::default();
        hosted.workflow_host = Some("workflows".to_string());
        hosted.tokens = Tokens {
            project: Some("PROJECT_TOKEN".to_string()),
            project_repository: Some("PROJECT_REPO_TOKEN".to_string()),
            actions: Some("ACTIONS_SECRET".to_string()),
            wake: Some("WAKE_TOKEN".to_string()),
            agent: Some("AGENT_TOKEN".to_string()),
        };
        let plan = HostedPlan {
            repositories: vec![
                repository("app-code", "APP_TOKEN", Some("APP_READ_TOKEN")),
                repository("workflows", "WF_TOKEN", None),
            ],
            ..HostedPlan::default()
        };
        let source = EvidenceScrubSource::of(&hosted, &plan, None);
        assert_eq!(
            source.secret_names,
            names(&[
                "GITHUB_TOKEN",
                "ACTIONS_API_TOKEN",
                "PROJECT_TOKEN",
                "PROJECT_REPO_TOKEN",
                "ACTIONS_SECRET",
                "WAKE_TOKEN",
                "AGENT_TOKEN",
                "APP_TOKEN",
                "APP_READ_TOKEN",
                "WF_TOKEN",
            ])
        );
        let keys: Vec<&str> = source
            .repositories
            .iter()
            .map(|(key, _)| key.as_str())
            .collect();
        assert_eq!(keys, ["app-code", "workflows"]);
        assert_eq!(source.workflow_host.as_deref(), Some("workflows"));
        assert_eq!(
            source.project_repository_variable.as_deref(),
            Some("PROJECT_REPO_TOKEN")
        );

        // The Actions credential as the job's own token is scrubbed as that token, not as a name.
        hosted.tokens.actions = Some(JOB_TOKEN.to_string());
        hosted.tokens.agent = Some(String::new());
        let source = EvidenceScrubSource::of(&hosted, &plan, None);
        assert!(!source.secret_names.contains(JOB_TOKEN));
        assert!(!source.secret_names.contains(""));
        assert!(source.secret_names.contains("GITHUB_TOKEN"));
        assert!(!source.secret_names.contains("ACTIONS_SECRET"));

        // With no tokens set, the job's token and the Actions variable are still scrubbed.
        let source =
            EvidenceScrubSource::of(&HostedSettings::default(), &HostedPlan::default(), None);
        assert_eq!(
            source.secret_names,
            names(&["GITHUB_TOKEN", "ACTIONS_API_TOKEN"])
        );
    }

    #[test]
    fn evidence_the_scrub_source_of_the_single_token_fixtures_is_as_before() {
        let fixture = bongos_hosted_model::plan::fixtures::private_with_host();
        let plan = fixture.build().unwrap();
        let source = EvidenceScrubSource::of(&fixture.hosted, &plan, None);
        assert_eq!(
            source.secret_names,
            names(&[
                "GITHUB_TOKEN",
                "ACTIONS_API_TOKEN",
                "PROJECT_TOKEN",
                "PROJECT_REPOSITORY",
                "ACTIONS_TOKEN",
                "WAKE_TOKEN",
                "APP_TOKEN",
                "APP_READ_TOKEN",
                "HOST_TOKEN",
            ])
        );
    }

    #[test]
    fn evidence_holding_the_ship_secret_is_scrubbed() {
        const SHIP: &str = "ghp_shipvalue0123456789";
        const WORK: &str = "ghp_workvalue0123456789";
        let fixture = bongos_hosted_model::plan::fixtures::named_tokens();
        let plan = fixture.build().unwrap();
        let source = EvidenceScrubSource::of(&fixture.hosted, &plan, None);
        assert!(source.secret_names.contains("APP_SHIP_TOKEN"));
        assert!(source.secret_names.contains("APP_WORK_TOKEN"));
        let scrub = source.scrub(|name| match name {
            "APP_SHIP_TOKEN" => Some(SHIP.to_string()),
            "APP_WORK_TOKEN" => Some(WORK.to_string()),
            _ => None,
        });
        let text = scrub.text(&format!("merged with {SHIP}; pushed with {WORK}"));
        assert!(!text.contains(SHIP), "{text}");
        assert!(!text.contains(WORK), "{text}");
        let secrets = scrub.secrets(&format!("token={SHIP}"));
        assert!(!secrets.contains(SHIP), "{secrets}");
    }
}

// Reading the evidence of a run from the remote: whatever engine wrote it, fresh, or none.
mod evidence_reads {
    use bongos_hosted::evidence::evidence_name;
    use bongos_project_repo_model::authority::RecordKey;

    use crate::github_host::read_evidence;
    use crate::remote_claims_tests::FakeRemote;

    const RUN: &str = "0193f2a4-7c1e-7b10-9f00-0000000000e2";

    #[test]
    fn evidence_read_returns_the_record_another_engine_wrote() {
        // The remote is shared: the writer's engine and this reader hold nothing else in common.
        let remote = FakeRemote::default();
        remote.put(
            RecordKey::Hosted(evidence_name(RUN)),
            "reason = \"node failed\"\n".to_string(),
        );
        let read = smol::block_on(read_evidence(&remote, RUN));
        assert_eq!(read, Ok(Some("reason = \"node failed\"\n".to_string())));
        // Fresh: a record changed after the first read is seen by the next one.
        remote.put(RecordKey::Hosted(evidence_name(RUN)), "second".to_string());
        assert_eq!(
            smol::block_on(read_evidence(&remote, RUN)),
            Ok(Some("second".to_string()))
        );
        assert_eq!(*remote.reads.lock(), 2);
    }

    #[test]
    fn evidence_read_of_a_run_with_no_record_is_absent() {
        let remote = FakeRemote::default();
        assert_eq!(smol::block_on(read_evidence(&remote, RUN)), Ok(None));
    }

    #[test]
    fn evidence_read_refuses_a_bad_run_id_without_reading() {
        let remote = FakeRemote::default();
        for bad in ["", "a/b", "..", "a..b", "a b", "a\nb"] {
            assert!(
                smol::block_on(read_evidence(&remote, bad)).is_err(),
                "{bad:?}"
            );
        }
        assert_eq!(*remote.reads.lock(), 0);
    }
}

mod endings_in_waits {
    use crate::dry_run::HostedWait;
    use crate::github_host::hosted_view_of;
    use bongos_hosted_model::HostedSettings;
    use bongos_hosted_model::healing::Ending;
    use bongos_project_repo_model::authority::RecordKey;

    fn body(state: &str, note_extra: &str) -> String {
        format!(
            "{state}\n[note]\nattempts = 2\nclass = \"job-time-limit\"\ntree = \"tree-a\"\ncancels = 0\n{note_extra}"
        )
    }

    fn settings(enabled: bool) -> HostedSettings {
        let mut settings = HostedSettings::default();
        settings.self_healing.enabled = enabled;
        settings
    }

    fn waits(body: &str, enabled: bool) -> Vec<HostedWait> {
        let key = RecordKey::Task("t1".to_string());
        hosted_view_of([(&key, body)], &[], &settings(enabled), &[])
            .waits
            .into_iter()
            .filter(|wait| {
                !matches!(
                    wait,
                    HostedWait::CapFull { .. } | HostedWait::SwitchOff { .. }
                )
            })
            .collect()
    }

    fn texts(waits: &[HostedWait]) -> Vec<String> {
        waits.iter().map(HostedWait::text).collect()
    }

    #[test]
    fn a_held_task_shows_its_fix_queued_instead_of_halted() {
        let body = body("state = \"halted\"", "held_by = \"fixes#3\"\n");
        assert_eq!(texts(&waits(&body, true)), ["fix queued: fixes#3"]);
    }

    #[test]
    fn a_halted_task_with_an_ending_shows_the_ending() {
        let body = body("state = \"halted\"", "[note.ending]\nkind = \"healing\"\n");
        assert_eq!(waits(&body, true), [HostedWait::Ended(Ending::Healing)]);
    }

    #[test]
    fn a_lane_held_task_with_an_ending_waits_on_the_claim_then_shows_the_ending() {
        let held = body(
            "engine = \"hosted-build-1\"\nlane = \"build-1\"\nstate = \"active\"",
            "[note.ending]\nkind = \"healing\"\n",
        );
        assert_eq!(
            waits(&held, true),
            [
                HostedWait::RemoteClaim {
                    engine: "hosted-build-1".to_string()
                },
                HostedWait::Ended(Ending::Healing)
            ]
        );
        assert_eq!(
            waits(&held, false),
            [HostedWait::RemoteClaim {
                engine: "hosted-build-1".to_string()
            }]
        );
    }

    fn status_endings(self_healing: bool) -> Vec<(String, Ending)> {
        use crate::github_host::{remote_records_with_status, status_task_keys};
        use crate::remote_claims_tests::FakeRemote;
        use bongos_lanes_model::TaskId;

        let remote = FakeRemote::default();
        remote.put(
            RecordKey::Task("t1".to_string()),
            body("state = \"halted\"", "[note.ending]\nkind = \"healing\"\n"),
        );
        let keys = status_task_keys(self_healing, [TaskId("t1".to_string())]);
        let planned = [("build".to_string(), 1)];
        let records = futures::executor::block_on(remote_records_with_status(
            &remote, keys, &planned, 0, false,
        ))
        .unwrap();
        bongos_hosted::github_words::LiveCounts::from_records(&planned, 0, &records).endings
    }

    #[test]
    fn the_status_read_carries_the_endings_with_self_healing_on() {
        assert_eq!(status_endings(true), [("t1".to_string(), Ending::Healing)]);
    }

    #[test]
    fn with_self_healing_off_the_status_reads_no_task_record() {
        use crate::github_host::status_task_keys;
        use bongos_lanes_model::TaskId;

        assert!(status_task_keys(false, [TaskId("t1".to_string())]).is_empty());
        assert!(status_endings(false).is_empty());
    }

    #[test]
    fn a_retried_task_shows_its_ending() {
        let body = body("", "[note.ending]\nkind = \"retried\"\nattempt = 2\n");
        assert_eq!(texts(&waits(&body, true)), ["retried"]);
    }

    #[test]
    fn a_halted_task_with_no_note_fields_reads_as_it_always_did() {
        let body = body("state = \"halted\"", "");
        assert_eq!(texts(&waits(&body, true)), ["halted, needs you"]);
    }

    #[test]
    fn with_self_healing_off_a_halted_task_shows_todays_text() {
        let held = body("state = \"halted\"", "held_by = \"fixes#3\"\n");
        assert_eq!(texts(&waits(&held, false)), ["halted, needs you"]);
        let retried = body("", "[note.ending]\nkind = \"retried\"\nattempt = 2\n");
        assert!(waits(&retried, false).is_empty());
    }
}

mod setup_api_limits {
    use bongos_hosted::requirements_api::ApiLimits;
    use bongos_project_repo::GithubLanesSettings;
    use gpui::{TestAppContext, UpdateGlobal as _};
    use settings::{Settings as _, SettingsStore};

    use crate::github_host::api_limits;

    #[gpui::test]
    fn the_setup_api_settings_reach_the_limits(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
            GithubLanesSettings::register(cx);
            assert_eq!(api_limits(cx), ApiLimits::default());

            SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |content| {
                    let setup = content
                        .github_lanes
                        .get_or_insert_default()
                        .setup
                        .get_or_insert_default();
                    setup.api_attempts = Some(5);
                    setup.api_timeout_seconds = Some(7);
                });
            });
            assert_eq!(
                api_limits(cx),
                ApiLimits {
                    attempts: 5,
                    timeout_seconds: 7,
                }
            );
        });
    }
}

// A free fix is a `Fix` work item with its item id, aged from when it was pushed; a task a lane
// would take is a `Step` with its task id and no age yet (the pass fills it).
#[test]
fn a_free_fix_is_a_fix_item_with_its_id_and_push_time() {
    use bongos_hosted_model::dispatch::{WorkClass, WorkItem};
    let records = fixes_records(&[(None, fix(1, &[], &[]))]);
    let pushed = chrono::DateTime::parse_from_rfc3339("2026-12-21T00:00:00Z")
        .unwrap()
        .timestamp() as u64;

    let (explain, _) = links_explain(links_project(false), &["fixes"]);
    assert_eq!(
        explain(&records)["build"],
        vec![WorkItem {
            id: "item-1".to_string(),
            class: WorkClass::Fix,
            since: Some(pushed),
            ..WorkItem::default()
        }]
    );

    let (project, tree) = links_project(true);
    let b = id_of(&tree, "b");
    let (explain, _) = links_explain((project, tree), &[]);
    assert_eq!(
        explain(&Records::new())["build"],
        vec![WorkItem {
            id: b,
            class: WorkClass::Step,
            since: None,
            ..WorkItem::default()
        }]
    );
}

// An assignment whose task has every leaf finished is a `Finish` with the task id; one with an
// unfinished leaf is a `Step`.
#[test]
fn an_assignment_whose_leaves_are_all_finished_is_a_finish_item() {
    use bongos_hosted_model::dispatch::WorkClass;
    let assignment = |task: &str| bongos_lanes_model::Assignment {
        work: bongos_lanes_model::AssignedWork::Leaf {
            task: TaskId::new(task.to_string()),
            todo_index: None,
        },
        workflow: "implement".to_string(),
        inputs: Vec::new(),
        rank: bongos_lanes_model::RankKey { levels: Vec::new() },
        reason: String::new(),
        owner_change: Vec::new(),
        refresh_first: false,
        refresh: None,
        run_id: None,
        unattended: None,
        exemptions: Vec::new(),
        work_ahead: None,
    };
    let (open, open_tree) = links_project(true);
    let finished_tree = tree(vec![bongos_work_model::fixtures::leaf(
        "a",
        bongos_work_model::Status::Done,
    )]);
    let live = crate::host::live_facts_on_disk(&finished_tree);
    let finished = bongos_lanes_model::from_work_tree(&finished_tree, "p", &live).unwrap();
    let a = id_of(&finished_tree, "a");
    let b = id_of(&open_tree, "b");

    let item = crate::github_host::assignment_item(&finished, &assignment(&a));
    assert_eq!(
        (item.id.as_str(), item.class),
        (a.as_str(), WorkClass::Finish)
    );
    let item = crate::github_host::assignment_item(&open.graph, &assignment(&b));
    assert_eq!(
        (item.id.as_str(), item.class),
        (b.as_str(), WorkClass::Step)
    );
}

// The pass view's cap waits are the plan's own waits, mapped one to one.
#[test]
fn the_pass_view_shows_the_waits_of_the_plan() {
    use crate::dry_run::HostedWait;
    use crate::github_host::{hosted_view_of, hosted_view_with, plan_waits};
    use bongos_hosted_model::dispatch::{Wait, WaitReason};
    let settings = HostedSettings::parse("schema = 1\n").unwrap();
    let kinds = vec!["build".to_string()];
    let waits = vec![
        Wait {
            id: "x".into(),
            kind: Some("build".into()),
            reason: WaitReason::KindCapFull,
        },
        Wait {
            id: "y".into(),
            kind: Some("build".into()),
            reason: WaitReason::LanesRoomFull,
        },
        Wait {
            id: "f".into(),
            kind: None,
            reason: WaitReason::FanOutFull,
        },
    ];
    let expected = vec![
        HostedWait::CapFull {
            name: "build".into(),
        },
        HostedWait::CapFull {
            name: "total".into(),
        },
        HostedWait::FanCapFull {
            name: "fan-out".into(),
        },
    ];
    assert_eq!(plan_waits(&waits), expected);

    let view = hosted_view_with(std::iter::empty(), &[], &settings, &kinds, Some(&waits));
    assert_eq!(view.waits[2..], expected, "after the two switch waits");
    let own = hosted_view_of(std::iter::empty(), &[], &settings, &kinds);
    assert!(own.waits[2..].is_empty(), "no plan, no cap is full");
}

// With the job budget on, `hosted_jobs = 40` makes the spread limit and the fan cap 16; off, they
// are the settings' own.
#[test]
fn the_job_budget_sets_the_spread_limit_and_the_fan_cap() {
    use crate::github_host::{fan_out_of, settings_of_file_placed, spread_limit_of};
    let wiring = bongos_workflow::extensions::EngineWiring::new();
    let text = "schema = 1\n[caps]\nhosted_jobs = 40\n";
    let settings = HostedSettings::parse(text).unwrap();

    assert_eq!(spread_limit_of(&settings, true).0, 16);
    assert_eq!(fan_out_of(&settings, true), 16);
    let (written, name) = settings.spread_limit();
    assert_eq!(
        spread_limit_of(&settings, false),
        (written, name.to_string())
    );
    assert_eq!(fan_out_of(&settings, false), settings.caps.fan_out);

    settings_of_file_placed(Some(text), true, &wiring);
    assert_eq!(wiring.spread_limit().unwrap().max_branches, 16);
    settings_of_file_placed(Some(text), false, &wiring);
    assert_eq!(wiring.spread_limit().unwrap().max_branches, written);
}

/// A store that holds a pass record (when it has one) and counts its reads.
struct PassHeld {
    record: Option<String>,
    fails: bool,
    reads: std::cell::Cell<u32>,
}

impl PassStore for PassHeld {
    fn read_fresh(&self, keys: &[RecordKey]) -> Result<Records, String> {
        self.reads.set(self.reads.get() + 1);
        if self.fails {
            return Err("the remote cannot be reached".into());
        }
        Ok(keys
            .iter()
            .filter_map(|key| match (key, &self.record) {
                (RecordKey::Hosted(name), Some(body)) if name == PASS_RECORD => Some((
                    key.clone(),
                    Stored {
                        version: "v1".into(),
                        body: body.clone(),
                    },
                )),
                _ => None,
            })
            .collect())
    }

    fn list_hosted(&self) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }

    fn swap(&self, _writes: Vec<PassWrite>) -> Result<(), String> {
        Err("no writes here".into())
    }
}

fn pass_with_pick(kind: &str, slot: u32, pick: &str) -> String {
    PassRecord {
        pending: vec![bongos_hosted::dispatch::StartEntry {
            kind: kind.into(),
            slot,
            at: 1_800_000_000,
            firing: None,
            pick: Some(pick.into()),
        }],
        ..PassRecord::default()
    }
    .to_toml_string()
}

#[test]
fn with_the_job_budget_on_the_job_takes_the_planned_pick_of_its_slot() {
    let store = PassHeld {
        record: Some(pass_with_pick("build", 2, "fixes-12")),
        fails: false,
        reads: std::cell::Cell::new(0),
    };
    assert_eq!(
        pick_under_budget(true, &store, "hosted-build-2").as_deref(),
        Some("fixes-12")
    );
    // A slot the pass planned nothing for takes none.
    assert_eq!(pick_under_budget(true, &store, "hosted-build-1"), None);
}

#[test]
fn with_the_job_budget_off_the_planned_pick_is_ignored_and_the_record_is_not_read() {
    let store = PassHeld {
        record: Some(pass_with_pick("build", 2, "fixes-12")),
        fails: false,
        reads: std::cell::Cell::new(0),
    };
    assert_eq!(pick_under_budget(false, &store, "hosted-build-2"), None);
    assert_eq!(store.reads.get(), 0);
}

#[test]
fn an_unreadable_pass_record_leaves_the_job_no_planned_pick() {
    let failing = PassHeld {
        record: Some(pass_with_pick("build", 1, "fixes-12")),
        fails: true,
        reads: std::cell::Cell::new(0),
    };
    assert_eq!(pick_under_budget(true, &failing, "hosted-build-1"), None);
    let garbled = PassHeld {
        record: Some("pending = [[[".into()),
        fails: false,
        reads: std::cell::Cell::new(0),
    };
    assert_eq!(pick_under_budget(true, &garbled, "hosted-build-1"), None);
    let missing = PassHeld {
        record: None,
        fails: false,
        reads: std::cell::Cell::new(0),
    };
    assert_eq!(pick_under_budget(true, &missing, "hosted-build-1"), None);
}

/// An extension that keeps the pick it was last told.
#[derive(Default)]
struct KeepsPick(std::sync::Mutex<Option<String>>);

impl crate::PickExtension for KeepsPick {
    fn set_planned_pick(&self, pick: Option<&str>) {
        *self.0.lock().unwrap() = pick.map(str::to_string);
    }
}

#[gpui::test]
fn setting_the_planned_pick_tells_every_extension_and_the_picks(cx: &mut TestAppContext) {
    let extension = Arc::new(KeepsPick::default());
    cx.update(|cx| {
        crate::PickExtensions::register(extension.clone(), cx);
        assert_eq!(crate::PlannedPick::current(cx), None);
        crate::PlannedPick::set(Some("fixes-12".into()), cx);
        assert_eq!(crate::PlannedPick::current(cx).as_deref(), Some("fixes-12"));
    });
    assert_eq!(extension.0.lock().unwrap().as_deref(), Some("fixes-12"));
    cx.update(|cx| crate::PlannedPick::set(None, cx));
    assert_eq!(*extension.0.lock().unwrap(), None);
}

// A fix with an area that a started group shares waits for it in the hosted line; the hosted
// pass knows no changed files, so a fix with paths says they were not checked.
// A placed fix a group holds does not hold back an unplaced one: the unplaced one is free and
// its work item carries the mark only while `queues.fix_scope` is on.
#[test]
fn an_unplaced_fix_is_free_beside_a_held_placed_one_and_is_marked_only_under_fix_scope() {
    use bongos_lanes_model::{PickGraph, PickTask, TaskId};
    let mut running = PickTask::leaf("g1");
    running.active_run = Some("run".to_string());
    running.areas = vec!["ui".to_string()];
    let mut group = PickTask::group("g", &["g1"]);
    group.name = "Group G".to_string();
    let graph = PickGraph::new(vec![TaskId::new("g")], vec![group, running]);
    let (loaded, _) = links_project(false);
    let queues = HostedQueues::new(
        vec!["fixes".to_string()],
        &loaded.table,
        &["build".to_string()],
    );
    let mut placed = fix(1, &[], &[]);
    placed.areas = vec!["ui".to_string()];
    let unplaced = fix(2, &[], &[]);
    let records = fixes_records(&[(None, placed), (None, unplaced)]);

    let fixes = queue_fixes(
        &queues,
        &records,
        &graph,
        Default::default(),
        Default::default(),
    );
    let ready = &fixes.ready["build"];
    assert_eq!(ready.len(), 1, "{ready:?}");
    assert!(!ready[0].placed);
    assert!(free_fix_item(&ready[0], true).unplaced);
    assert!(!free_fix_item(&ready[0], false).unplaced);
}

#[test]
fn a_hosted_fix_line_names_the_group_and_says_paths_were_not_checked() {
    use bongos_lanes_model::{PickGraph, PickTask, TaskId};
    let mut running = PickTask::leaf("g1");
    running.active_run = Some("run".to_string());
    running.areas = vec!["ui".to_string()];
    let mut group = PickTask::group("g", &["g1"]);
    group.name = "Group G".to_string();
    let graph = PickGraph::new(vec![TaskId::new("g")], vec![group, running]);
    let (loaded, _) = links_project(false);
    let queues = HostedQueues::new(
        vec!["fixes".to_string()],
        &loaded.table,
        &["build".to_string()],
    );

    let mut with_paths = fix(1, &[], &[]);
    with_paths.areas = vec!["ui".to_string()];
    with_paths.paths = vec!["crates/foo/**".to_string()];
    let mut without_paths = fix(2, &[], &[]);
    without_paths.areas = vec!["ui".to_string()];
    let records = fixes_records(&[(None, with_paths), (None, without_paths)]);

    let lines = queue_fixes(
        &queues,
        &records,
        &graph,
        Default::default(),
        Default::default(),
    )
    .lines;

    assert_eq!(
        lines,
        [
            "fixes#1 waits: waits for task group Group G (area ui); paths not checked here",
            "fixes#2 waits: waits for task group Group G (area ui)",
        ]
    );
    let parked = std::iter::once(TaskId::new("g1")).collect();
    let lines = queue_fixes(&queues, &records, &graph, parked, Default::default()).lines;
    assert_eq!(
        lines,
        [
            "fixes#1 is free for build; paths not checked here",
            "fixes#2 is free for build",
        ]
    );
}

// A leaf a hosted job owns (its claim names a lane on the remote) moves, though the dispatcher's
// own graph sees no run of it: its group is in flight and a fix sharing its area waits for it,
// until the leaf parks.
#[test]
fn a_hosted_fix_waits_for_a_group_whose_leaf_a_lane_elsewhere_owns() {
    use bongos_lanes_model::{PickGraph, PickTask, TaskId};
    let mut claimed = PickTask::leaf("g1");
    claimed.areas = vec!["billing".to_string()];
    let mut group = PickTask::group("g", &["g1"]);
    group.name = "Invoice export".to_string();
    let graph = PickGraph::new(vec![TaskId::new("g")], vec![group, claimed]);
    let (loaded, _) = links_project(false);
    let queues = HostedQueues::new(
        vec!["fixes".to_string()],
        &loaded.table,
        &["build".to_string()],
    );
    let mut item = fix(1, &[], &[]);
    item.areas = vec!["billing".to_string()];
    let records = fixes_records(&[(None, item)]);
    let moving = || std::iter::once(TaskId::new("g1")).collect();

    let unseen = queue_fixes(
        &queues,
        &records,
        &graph,
        Default::default(),
        Default::default(),
    );
    assert_eq!(unseen.lines, ["fixes#1 is free for build"]);
    assert!(unseen.waits.is_empty());
    let owned = queue_fixes(&queues, &records, &graph, Default::default(), moving());
    assert_eq!(
        owned.lines,
        ["fixes#1 waits: waits for task group Invoice export (area billing)"]
    );
    assert_eq!(owned.waits, owned.lines);
    let parked = std::iter::once(TaskId::new("g1")).collect();
    let parked = queue_fixes(&queues, &records, &graph, parked, moving());
    assert_eq!(parked.lines, ["fixes#1 is free for build"]);
}

/// A started group "g" ("Group G") of leaves g1 (running, area "ui") and g2, a finished leaf
/// "d", the queues read with `fix_scope`, and a fix over paths `crates/billing/**`.
fn changed_world(
    fix_scope: bool,
) -> (
    bongos_lanes_model::PickGraph,
    HostedQueues,
    bongos_pools_model::Item,
) {
    use bongos_lanes_model::{PickGraph, PickTask, TaskId, TaskState};
    let mut running = PickTask::leaf("g1");
    running.active_run = Some("run".to_string());
    running.areas = vec!["ui".to_string()];
    let mut group = PickTask::group("g", &["g1", "g2"]);
    group.name = "Group G".to_string();
    let mut finished = PickTask::leaf("d");
    finished.state = TaskState::Done;
    let graph = PickGraph::new(
        vec![TaskId::new("g"), TaskId::new("d")],
        vec![group, running, PickTask::leaf("g2"), finished],
    );
    let (loaded, _) = links_project(false);
    let mut queues = HostedQueues::new(
        vec!["fixes".to_string()],
        &loaded.table,
        &["build".to_string()],
    );
    queues.fix_scope = fix_scope;
    let mut item = fix(1, &[], &[]);
    item.paths = vec!["crates/billing/**".to_string()];
    (graph, queues, item)
}

/// Adds the changed-file record of `task` at `version` naming `files`.
fn put_changed(records: &mut Records, task: &str, version: &str, files: &[&str]) {
    let record = bongos_hosted_model::changed::ChangedRecord::new(
        task,
        "head",
        files.iter().map(|file| file.to_string()),
    );
    records.insert(
        bongos_hosted_model::changed::changed_key(task),
        Stored {
            version: version.to_string(),
            body: record.to_body().unwrap(),
        },
    );
}

#[test]
fn a_hosted_fix_with_paths_and_no_changed_record_says_its_group_was_not_checked() {
    let (graph, queues, item) = changed_world(true);
    let records = fixes_records(&[(None, item)]);
    let fixes = queue_fixes(
        &queues,
        &records,
        &graph,
        Default::default(),
        Default::default(),
    );
    assert_eq!(
        fixes.lines,
        [
            "fixes#1 is free for build; paths not checked against task group Group G: no changed \
          files recorded yet"
        ]
    );
    assert!(fixes.stale_changed.is_empty());
}

// With a leaf's record naming a file under the fix's glob, the hosted line waits naming the
// group; a record that cannot be read leaves every group unknown and the line says so.
#[test]
fn a_hosted_fix_waits_on_a_leaf_record_and_a_failed_read_says_paths_were_not_checked() {
    let (graph, queues, item) = changed_world(true);
    let mut records = fixes_records(&[(None, item)]);
    put_changed(&mut records, "g1", "c1", &["crates/billing/lib.rs"]);
    let fixes = queue_fixes(
        &queues,
        &records,
        &graph,
        Default::default(),
        Default::default(),
    );
    assert_eq!(
        fixes.lines,
        ["fixes#1 waits: waits for task group Group G (path crates/billing/**)"]
    );
    records.insert(
        bongos_hosted_model::changed::changed_key("g2"),
        Stored {
            version: "c2".to_string(),
            body: "not a record".to_string(),
        },
    );
    let lines = queue_fixes(
        &queues,
        &records,
        &graph,
        Default::default(),
        Default::default(),
    )
    .lines;
    assert_eq!(lines.len(), 1);
    assert!(
        lines[0].starts_with(
            "fixes#1 is free for build; paths not checked against task groups: the changed-file \
             record of g2 could not be read"
        ),
        "{lines:?}"
    );
}

// The records of a finished task and of a task gone from the graph are named stale at the
// version read; a live leaf's is kept.
#[test]
fn a_finished_or_vanished_tasks_changed_record_is_named_stale_at_its_version() {
    let (graph, queues, item) = changed_world(true);
    let mut records = fixes_records(&[(None, item)]);
    put_changed(&mut records, "g1", "c1", &["a.rs"]);
    put_changed(&mut records, "d", "c2", &["b.rs"]);
    put_changed(&mut records, "gone", "c3", &["c.rs"]);
    let fixes = queue_fixes(
        &queues,
        &records,
        &graph,
        Default::default(),
        Default::default(),
    );
    assert_eq!(
        fixes.stale_changed,
        [
            ("d".to_string(), "c2".to_string()),
            ("gone".to_string(), "c3".to_string())
        ]
    );
    // Named even while `queues.links` reads no queue.
    let mut unlinked = queues;
    unlinked.names.clear();
    let fixes = queue_fixes(
        &unlinked,
        &records,
        &graph,
        Default::default(),
        Default::default(),
    );
    assert_eq!(fixes.stale_changed.len(), 2);
}

// With `queues.fix_scope` off no record is read: the group's files stay unknown, a path never
// waits, nothing is named stale and the line keeps today's note.
#[test]
fn with_fix_scope_off_changed_records_are_not_read() {
    let (graph, queues, item) = changed_world(false);
    let mut records = fixes_records(&[(None, item)]);
    put_changed(&mut records, "g1", "c1", &["crates/billing/lib.rs"]);
    put_changed(&mut records, "d", "c2", &["b.rs"]);
    let fixes = queue_fixes(
        &queues,
        &records,
        &graph,
        Default::default(),
        Default::default(),
    );
    assert_eq!(
        fixes.lines,
        ["fixes#1 is free for build; paths not checked here"]
    );
    assert!(fixes.stale_changed.is_empty());
    let groups = bongos_pools_model::links::TaskFacts::groups_in_flight(
        &crate::fix_facts::GraphFacts::new(&graph),
    );
    assert_eq!(groups[0].changed, None);
    assert!(!groups[0].truncated);
}

/// The warm step's view of the code repositories in a pass ([`crate::github_host::HostWarm`]):
/// the tip from a local bare remote, the key files from a fake provider.
mod warm_seam {
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::sync::Arc;

    use bongos_forge::{FakeForge, FileContent, ForgeError, RepoRef, RunInfo, TreeBlob};
    use bongos_hosted::checkouts::{self, Repository};
    use bongos_hosted::dispatch::{
        DISPATCHER_ENGINE, PassOptions, PassSeams, Records, Stored, VERIFY_RECORD, VerifyRecord,
        run_pass, verify_paths_for,
    };
    use bongos_hosted::warm_pass::{WARM_WORKFLOW, WarmSeam};
    use bongos_hosted_model::HostedSettings;
    use bongos_hosted_model::cache_key;
    use bongos_hosted_model::generate::{HASH_MARKER, content_hash, header_hash};
    use bongos_hosted_model::plan::{HostedPlan, KeyedCache, PlanCache, PlanRepository, PlanWarm};
    use bongos_hosted_model::warm::run_name;
    use bongos_project_profile_model::format::CacheBudget;
    use bongos_project_repo_model::authority::RecordKey;
    use tempfile::TempDir;

    use super::{Held, lane_run};
    use crate::github_host::{CodeRefs, HostWarm, hosted_view_of, lane_runs_listed};
    use crate::lane_tree_tests::git;

    const TOKEN_VARIABLE: &str = "APP_REPOSITORY_TOKEN";
    const TOKEN: &str = "app-token-value";
    const KEY_FILE: &str = "Cargo.lock";
    const HASH: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    /// A bare remote whose default branch is `trunk`, with one commit, in its own temp dir.
    struct Remote {
        _temp: TempDir,
        base: PathBuf,
        url: String,
        tip: String,
    }

    impl Remote {
        fn new() -> Self {
            let temp = TempDir::new().unwrap();
            let base = temp.path().canonicalize().unwrap();
            git(&base, &["init", "-q", "--bare", "-b", "trunk", "app.git"]);
            let source = base.join("source");
            std::fs::create_dir_all(&source).unwrap();
            git(&source, &["init", "-q", "-b", "trunk"]);
            std::fs::write(source.join(KEY_FILE), "lock\n").unwrap();
            git(&source, &["add", KEY_FILE]);
            git(&source, &["commit", "-q", "-m", "one"]);
            let bare = base.join("app.git");
            git(&source, &["push", "-q", bare.to_str().unwrap(), "trunk"]);
            let tip = git(&source, &["rev-parse", "HEAD"]);
            Self {
                url: format!("file://{}", bare.display()),
                _temp: temp,
                base,
                tip,
            }
        }

        fn repository(&self) -> Repository {
            Repository {
                name: "app".into(),
                url: self.url.clone(),
                token_variable: TOKEN_VARIABLE.into(),
                keep: Vec::new(),
            }
        }

        fn code(&self) -> CodeRefs {
            CodeRefs {
                repositories: vec![self.repository()],
                state_dir: self.base.join("state"),
                headless: self.base.join("bongos-headless"),
            }
        }

        /// Whether any git ran against the remote from the state directory.
        fn reached(&self) -> bool {
            self.base
                .join("state")
                .join(checkouts::REMOTE_REFS_DIR)
                .exists()
        }
    }

    fn warm_profile() -> PlanWarm {
        PlanWarm {
            profile: "rust".into(),
            label: None,
            repository: "app".into(),
            run: "cargo build".into(),
            env: BTreeMap::new(),
            every_hours: Some(24),
            minutes: None,
        }
    }

    fn keyed_cache() -> PlanCache {
        PlanCache {
            profile: "rust".into(),
            name: "deps".into(),
            paths: Vec::new(),
            key_files: Vec::new(),
            key_env: Vec::new(),
            kinds: vec!["build".into()],
            saved_by: Vec::new(),
            keyed: Some(KeyedCache {
                namespace: cache_key::namespace("rust", "deps"),
                key_files: vec![KEY_FILE.into()],
                key_files_in: Vec::new(),
                restore: Vec::new(),
                writer: Some("warm".into()),
                keep: None,
                budget: CacheBudget::First,
                key_toolchain: Vec::new(),
                max_bytes: None,
            }),
        }
    }

    fn host_warm(remote: &Remote, forge: &Arc<FakeForge>, token: Option<&'static str>) -> HostWarm {
        HostWarm {
            profiles: vec![warm_profile()],
            caches: vec![keyed_cache()],
            code: remote.code(),
            slugs: BTreeMap::from([("app".to_string(), RepoRef::parse("owner/app").unwrap())]),
            forge: forge.clone(),
            token: Box::new(move |name: &str| {
                (name == TOKEN_VARIABLE)
                    .then(|| token.map(str::to_string))
                    .flatten()
            }),
        }
    }

    /// The pass's seams with the warm step alone, as the host's seams give it.
    struct WarmOnly(Option<HostWarm>);

    impl PassSeams for WarmOnly {
        fn warm(&mut self) -> Option<&mut dyn WarmSeam> {
            self.0.as_mut().map(|warm| warm as &mut dyn WarmSeam)
        }
    }

    fn served() -> String {
        format!("# generated\n{HASH_MARKER}{HASH}\nname: x\n")
    }

    /// A forge whose listings are empty, whose files carry the verified hash (and the blob sha
    /// `s`) and whose dispatches succeed.
    fn forge() -> Arc<FakeForge> {
        let forge = FakeForge::new();
        forge.default_runs_list(Ok(Vec::new()));
        forge.default_workflow_dispatch(Ok(()));
        forge.default_file_view(Ok(FileContent {
            text: served(),
            sha: "s".into(),
        }));
        forge
    }

    /// The records of a passed verify of every file the pass uses, warm file included.
    fn verified() -> Records {
        let kinds = vec!["build".to_string()];
        let paths = verify_paths_for(&kinds, HostedSettings::default().caps.fan_out, true);
        let record = VerifyRecord {
            nonce: "n".into(),
            passed: true,
            checks: Vec::new(),
            hashes: paths
                .iter()
                .map(|path| (path.clone(), header_hash(&served()).unwrap().to_string()))
                .collect(),
            contents: paths
                .iter()
                .map(|path| (path.clone(), content_hash(&served())))
                .collect(),
        };
        let mut records = Records::new();
        records.insert(
            RecordKey::Hosted(VERIFY_RECORD.into()),
            Stored {
                version: "v".into(),
                body: toml::to_string(&record).unwrap(),
            },
        );
        records
    }

    fn options() -> PassOptions {
        let mut settings = HostedSettings::default();
        settings.switches.dispatch = true;
        settings.caps.total = 4;
        settings.caps.kinds.insert("build".into(), 2);
        PassOptions {
            engine: DISPATCHER_ENGINE.into(),
            report_only: false,
            // The first warm of a profile starts whatever the time is.
            now: 1_800_000_000,
            settings,
            kinds: vec!["build".into()],
            task_ids: Vec::new(),
            repo: RepoRef::parse("owner/project").unwrap(),
            git_ref: "main".into(),
            call: bongos_forge::CallOptions::default(),
            queues: Vec::new(),
            budget: false,
        }
    }

    fn warm_dispatches(forge: &FakeForge) -> usize {
        forge
            .calls()
            .iter()
            .filter(|call| call.method == "workflow_dispatch" && call.args[1] == WARM_WORKFLOW)
            .count()
    }

    fn warm_listings(forge: &FakeForge) -> usize {
        forge
            .calls()
            .iter()
            .filter(|call| call.method == "runs_list" && call.args[1] == WARM_WORKFLOW)
            .count()
    }

    #[test]
    fn a_binary_key_file_or_a_key_folder_takes_its_blob_shas_from_the_tree() {
        let remote = Remote::new();
        let forge = forge();
        // The contents read fails on a file that is not UTF-8 text and on a folder.
        forge.push_file_view(Err(ForgeError::Other(
            "file is not valid UTF-8 text".into(),
        )));
        forge.push_file_view(Err(ForgeError::Other("bad file content".into())));
        forge.push_file_view(Err(ForgeError::Other("bad file content".into())));
        forge.set_tree(vec![
            TreeBlob {
                path: "logo.png".into(),
                sha: "b1".into(),
            },
            TreeBlob {
                path: "assets/a.bin".into(),
                sha: "b2".into(),
            },
            TreeBlob {
                path: "assets/deep/c.bin".into(),
                sha: "b3".into(),
            },
            TreeBlob {
                path: "assetsx".into(),
                sha: "b4".into(),
            },
        ]);
        let mut warm = host_warm(&remote, &forge, Some(TOKEN));
        let paths: Vec<String> = ["logo.png", "assets", "gone", KEY_FILE]
            .into_iter()
            .map(String::from)
            .collect();
        let blobs = warm.blob_shas("app", &remote.tip, &paths).unwrap();
        assert_eq!(
            blobs,
            BTreeMap::from(
                [
                    ("logo.png", "b1"),
                    ("assets/a.bin", "b2"),
                    ("assets/deep/c.bin", "b3"),
                    (KEY_FILE, "s"),
                ]
                .map(|(path, sha)| (path.to_string(), sha.to_string()))
            )
        );
        // One tree read for the pass, with the repository's token.
        let trees: Vec<_> = forge
            .calls()
            .into_iter()
            .filter(|call| call.method == "tree")
            .collect();
        assert_eq!(trees.len(), 1, "{trees:?}");
        assert_eq!(trees[0].args, ["owner/app", remote.tip.as_str()]);
        assert!(trees[0].had_token);
    }

    #[test]
    fn a_keyed_plan_with_no_warm_run_yet_dispatches_one_with_the_repository_token() {
        let remote = Remote::new();
        let forge = forge();
        let mut seams = WarmOnly(Some(host_warm(&remote, &forge, Some(TOKEN))));
        let report = run_pass(
            &Held(verified()),
            &*forge,
            &mut seams,
            &|_| Default::default(),
            &options(),
        )
        .unwrap();
        assert_eq!(warm_dispatches(&forge), 1, "{}", report.text());
        assert!(
            report.text().contains("warm `rust`: started"),
            "{}",
            report.text()
        );
        // The key file is read at the remote's tip, from the code repository, with its token.
        let reads: Vec<_> = forge
            .calls()
            .into_iter()
            .filter(|call| call.method == "file_view" && call.args[1] == KEY_FILE)
            .collect();
        assert_eq!(reads.len(), 1, "{reads:?}");
        assert_eq!(reads[0].args, ["owner/app", KEY_FILE, remote.tip.as_str()]);
        assert!(reads[0].had_token);
    }

    #[test]
    fn a_missing_repository_token_reports_and_starts_no_warm_run() {
        let remote = Remote::new();
        let forge = forge();
        let mut seams = WarmOnly(Some(host_warm(&remote, &forge, None)));
        let report = run_pass(
            &Held(verified()),
            &*forge,
            &mut seams,
            &|_| Default::default(),
            &options(),
        )
        .unwrap();
        assert_eq!(warm_dispatches(&forge), 0);
        assert!(
            report.text().contains(&format!(
                "repository token `{TOKEN_VARIABLE}` of `app` is not set"
            )),
            "{}",
            report.text()
        );
        assert!(
            !forge
                .calls()
                .iter()
                .any(|call| call.method == "file_view" && call.args[1] == KEY_FILE)
        );
    }

    #[test]
    fn a_plan_without_warm_profiles_reaches_no_repository_and_lists_no_warm_runs() {
        let remote = Remote::new();
        let forge = forge();
        let plan = HostedPlan {
            repositories: vec![PlanRepository {
                name: "app".into(),
                url: "https://github.com/owner/app".into(),
                default_branch: None,
                merge_method: "squash".into(),
                merge_is_ship: false,
                deployments: false,
                token: TOKEN_VARIABLE.into(),
                read_token: None,
                is_host: false,
                tokens: Vec::new(),
            }],
            caches: vec![keyed_cache()],
            ..HostedPlan::default()
        };
        let warm = HostWarm::of(&plan, remote.code(), forge.clone());
        assert!(warm.is_none());
        let mut seams = WarmOnly(warm);
        run_pass(
            &Held(verified()),
            &*forge,
            &mut seams,
            &|_| Default::default(),
            &options(),
        )
        .unwrap();
        assert_eq!(warm_listings(&forge), 0);
        assert_eq!(warm_dispatches(&forge), 0);
        assert!(!remote.reached());
    }

    #[test]
    fn every_live_warm_run_counts_in_the_views_total_named_or_not() {
        let mut settings = HostedSettings::default();
        settings.caps.total = 4;
        settings.caps.kinds.insert("build".into(), 2);
        let kinds = vec!["build".to_string()];
        let forge = FakeForge::new();
        let warm_run = |id, status: &str| RunInfo {
            workflow: format!(".github/workflows/{WARM_WORKFLOW}"),
            ..lane_run(id, &run_name("rust", "0123456789ab"), status)
        };
        forge.push_runs_list(Ok(vec![lane_run(77, "bongos build-1", "in_progress")]));
        forge.push_runs_list(Ok(vec![
            warm_run(80, "in_progress"),
            warm_run(79, "completed"),
            // A queued run the provider has not named yet still holds a job.
            RunInfo {
                name: String::new(),
                ..warm_run(81, "queued")
            },
        ]));
        let slug = RepoRef::parse("owner/project").unwrap();
        let runs = lane_runs_listed(
            &*forge,
            &bongos_forge::CallOptions::default(),
            &slug,
            &kinds,
            true,
        )
        .unwrap();
        assert_eq!(warm_listings(&forge), 1);
        let view = hosted_view_of(std::iter::empty(), &runs, &settings, &kinds);
        assert_eq!(
            crate::lanes_rows::caps_line(&view.caps).as_deref(),
            Some("hosted jobs: total 3 of 4, build 1 of 2")
        );
    }
}

// A person clearing the recorded pause, and releasing a task kept halted, from a PC; and the
// pause a usage limit writes.
mod person_writes {
    use bongos_hosted::dispatch::{PAUSE_CLEARED_RECORD, PAUSE_RECORD, PauseCleared, PauseRecord};
    use bongos_hosted_model::acted::{ActedBy, Actor};
    use bongos_project_repo_model::authority::{RecordKey, RetryPolicy};
    use serde_json::json;

    use crate::github_host::{clear_pause_on, payload_acted, release_halted_on, write_pause_on};
    use crate::remote_claims_tests::{FakeRemote, held_halted, task_claim};
    use crate::test_support::InstantWaiter;

    /// The injected time of every clear and pause.
    const NOW: u64 = 1_800_000_000;

    fn pause_key() -> RecordKey {
        RecordKey::Hosted(PAUSE_RECORD.to_string())
    }

    fn cleared_key() -> RecordKey {
        RecordKey::Hosted(PAUSE_CLEARED_RECORD.to_string())
    }

    fn retry() -> RetryPolicy {
        RetryPolicy {
            max: 0,
            base_delay: std::time::Duration::ZERO,
            max_delay: std::time::Duration::ZERO,
        }
    }

    fn pause(until: u64, reason: &str, since: u64) -> PauseRecord {
        PauseRecord {
            until,
            reason: Some(reason.to_string()),
            since: Some(since),
        }
    }

    fn put_pause(remote: &FakeRemote, pause: &PauseRecord) -> String {
        let body = toml::to_string(pause).unwrap();
        remote.put(pause_key(), body.clone());
        body
    }

    fn stored_pause(remote: &FakeRemote) -> Option<PauseRecord> {
        remote
            .body(&pause_key())
            .map(|body| toml::from_str(&body).unwrap())
    }

    fn stored_cleared(remote: &FakeRemote) -> Option<PauseCleared> {
        remote
            .body(&cleared_key())
            .map(|body| toml::from_str(&body).unwrap())
    }

    fn agent(reason: &str) -> ActedBy {
        ActedBy {
            actor: Actor::Agent {
                name: "helper".to_string(),
            },
            at: NOW,
            reason: reason.to_string(),
        }
    }

    fn write(remote: &FakeRemote, pause: PauseRecord) -> Result<bool, String> {
        write_pause_on(remote, pause, retry(), &InstantWaiter::default())
    }

    #[test]
    fn a_first_pause_is_written_with_its_reason_and_since() {
        let remote = FakeRemote::default();
        let first = pause(2_000, "usage limit reached by run 7 of task t1", NOW);
        assert_eq!(write(&remote, first.clone()), Ok(true));
        assert_eq!(stored_pause(&remote), Some(first));
    }

    #[test]
    fn a_later_until_keeps_the_since_of_the_pause_it_extends() {
        let remote = FakeRemote::default();
        put_pause(
            &remote,
            &pause(2_000, "usage limit reached by run 7 of task t1", 100),
        );
        let later = pause(3_000, "usage limit reached by run 8 of task t2", NOW);
        assert_eq!(write(&remote, later), Ok(true));
        assert_eq!(
            stored_pause(&remote),
            Some(pause(3_000, "usage limit reached by run 8 of task t2", 100))
        );
    }

    #[test]
    fn an_earlier_or_equal_until_writes_nothing() {
        let remote = FakeRemote::default();
        let body = put_pause(&remote, &pause(2_000, "first", 100));
        for until in [1_000, 2_000] {
            assert_eq!(write(&remote, pause(until, "second", NOW)), Ok(false));
        }
        assert!(remote.swaps.lock().is_empty());
        assert_eq!(remote.body(&pause_key()), Some(body));
    }

    #[test]
    fn a_pause_whose_swap_fails_writes_nothing_and_says_why() {
        let remote = FakeRemote::default();
        *remote.unreachable.lock() = true;
        assert!(write(&remote, pause(2_000, "first", NOW)).is_err());
        assert_eq!(remote.body(&pause_key()), None);
    }

    #[test]
    fn clear_pause_with_no_pause_says_so_and_writes_nothing() {
        let remote = FakeRemote::default();
        let answer = smol::block_on(clear_pause_on(&remote, agent("done")));
        assert_eq!(answer, Ok("no pause recorded\n".to_string()));
        assert!(remote.swaps.lock().is_empty());
        assert_eq!(remote.body(&cleared_key()), None);
    }

    #[test]
    fn a_first_clear_records_who_cleared_it_and_deletes_the_pause_in_one_swap() {
        let remote = FakeRemote::default();
        put_pause(&remote, &pause(2_000, "usage limit", 100));
        let answer = smol::block_on(clear_pause_on(&remote, agent("limits reset early")));
        assert_eq!(answer, Ok("the recorded pause is cleared\n".to_string()));
        assert_eq!(remote.body(&pause_key()), None);
        assert_eq!(
            stored_cleared(&remote),
            Some(PauseCleared {
                until: 2_000,
                reason: Some("usage limit".to_string()),
                since: Some(100),
                cleared_by: agent("limits reset early"),
            })
        );
        let swaps = remote.swaps.lock().clone();
        assert_eq!(swaps.len(), 1, "{swaps:?}");
        let writes = &swaps[0];
        assert_eq!(writes.len(), 2);
        let cleared = writes
            .iter()
            .find(|write| write.key == cleared_key())
            .unwrap();
        assert_eq!(cleared.expected, None, "must be absent");
        let deleted = writes
            .iter()
            .find(|write| write.key == pause_key())
            .unwrap();
        assert_eq!(deleted.body, None);
        assert!(deleted.expected.is_some(), "at the version read");
    }

    #[test]
    fn a_second_clear_replaces_the_cleared_record_at_its_version() {
        let remote = FakeRemote::default();
        put_pause(&remote, &pause(2_000, "first", 100));
        smol::block_on(clear_pause_on(&remote, agent("one"))).unwrap();
        put_pause(&remote, &pause(5_000, "second", 200));
        let answer = smol::block_on(clear_pause_on(&remote, agent("two")));
        assert_eq!(answer, Ok("the recorded pause is cleared\n".to_string()));
        assert_eq!(remote.body(&pause_key()), None);
        let cleared = stored_cleared(&remote).unwrap();
        assert_eq!(cleared.until, 5_000);
        assert_eq!(cleared.cleared_by, agent("two"));
        let swaps = remote.swaps.lock().clone();
        let write = swaps[1]
            .iter()
            .find(|write| write.key == cleared_key())
            .unwrap();
        assert!(write.expected.is_some(), "at the version read");
    }

    #[test]
    fn a_clear_that_loses_to_another_writer_refuses_and_writes_nothing() {
        let refusal = "the pause changed on the remote before it was cleared; nothing was written"
            .to_string();
        // The pause is extended between the read and the swap.
        let remote = FakeRemote::default();
        put_pause(&remote, &pause(2_000, "first", 100));
        let extended = toml::to_string(&pause(9_000, "extended", 100)).unwrap();
        let landed = extended.clone();
        *remote.before_swap.lock() = Some(Box::new(move |remote: &FakeRemote| {
            remote.put(pause_key(), landed);
        }));
        let answer = smol::block_on(clear_pause_on(&remote, agent("one")));
        assert_eq!(answer, Err(refusal.clone()));
        assert_eq!(remote.body(&pause_key()), Some(extended));
        assert_eq!(remote.body(&cleared_key()), None);
        assert_eq!(remote.swaps.lock().len(), 1, "not retried");

        // Another clear records `pause-cleared` between the read and the swap.
        let remote = FakeRemote::default();
        let body = put_pause(&remote, &pause(2_000, "first", 100));
        let other = toml::to_string(&PauseCleared {
            until: 2_000,
            reason: None,
            since: None,
            cleared_by: agent("other"),
        })
        .unwrap();
        let landed = other.clone();
        *remote.before_swap.lock() = Some(Box::new(move |remote: &FakeRemote| {
            remote.put(cleared_key(), landed);
        }));
        let answer = smol::block_on(clear_pause_on(&remote, agent("one")));
        assert_eq!(answer, Err(refusal));
        assert_eq!(remote.body(&pause_key()), Some(body));
        assert_eq!(remote.body(&cleared_key()), Some(other));
        assert_eq!(remote.swaps.lock().len(), 1, "not retried");
    }

    #[test]
    fn clear_pause_the_remote_does_not_answer_writes_nothing_and_says_why() {
        let remote = FakeRemote::default();
        let body = put_pause(&remote, &pause(5, "first", 1));
        *remote.unreachable.lock() = true;
        let answer = smol::block_on(clear_pause_on(&remote, agent("one")));
        let why = answer.unwrap_err();
        assert!(why.starts_with("the pause was not cleared"), "{why}");
        assert_eq!(remote.body(&pause_key()), Some(body.clone()));
        assert_eq!(remote.body(&cleared_key()), None);
        assert_eq!(remote.swaps.lock().len(), 1, "not retried");

        *remote.unreachable.lock() = false;
        *remote.unreadable.lock() = true;
        let why = smol::block_on(clear_pause_on(&remote, agent("one"))).unwrap_err();
        assert!(why.starts_with("the pause cannot be read"), "{why}");
        assert_eq!(remote.body(&pause_key()), Some(body));
        assert_eq!(remote.swaps.lock().len(), 1, "nothing swapped");
    }

    #[test]
    fn a_clear_pause_payload_names_its_actor_and_an_old_one_the_command_line() {
        let old = payload_acted(&json!({ "verb": "clear-pause" }), NOW);
        assert_eq!(
            old,
            ActedBy {
                actor: Actor::CommandLine,
                at: NOW,
                reason: String::new(),
            }
        );
        let remote = FakeRemote::default();
        put_pause(&remote, &pause(2_000, "first", 100));
        smol::block_on(clear_pause_on(&remote, old)).unwrap();
        assert_eq!(
            stored_cleared(&remote).unwrap().cleared_by.actor,
            Actor::CommandLine
        );
        let new = payload_acted(
            &json!({
                "verb": "clear-pause",
                "actor": { "by": "agent", "name": "helper" },
                "reason": "limits reset early",
            }),
            NOW,
        );
        assert_eq!(new, agent("limits reset early"));
    }

    #[test]
    fn release_answers_its_text_or_the_refusal() {
        let remote = FakeRemote::default();
        held_halted(&remote, "t1", None);
        held_halted(&remote, "t2", Some("fixes#3"));
        assert_eq!(
            smol::block_on(release_halted_on(&remote, "t1", agent("done by hand"))),
            Ok("task t1 is released; a lane takes it as any released task\n".to_string())
        );
        let released = task_claim(&remote, "t1").unwrap();
        assert_eq!(released.note, None);
        assert_eq!(released.released, Some(agent("done by hand")));
        let why = smol::block_on(release_halted_on(&remote, "t2", agent("x"))).unwrap_err();
        assert!(why.contains("bongos queue close fixes#3 --reason"), "{why}");
        assert_eq!(task_claim(&remote, "t2").unwrap().released, None);
        *remote.unreachable.lock() = true;
        held_halted(&remote, "t3", None);
        let why = smol::block_on(release_halted_on(&remote, "t3", agent("x"))).unwrap_err();
        assert!(why.starts_with("task t3 was not released: "), "{why}");
        let kept = task_claim(&remote, "t3").unwrap();
        assert!(kept.note.is_some());
        assert_eq!(kept.released, None, "nothing is written");
    }

    #[test]
    fn an_old_release_payload_records_the_command_line_with_no_reason() {
        let remote = FakeRemote::default();
        held_halted(&remote, "t1", None);
        let acted = payload_acted(&json!({ "verb": "release", "task": "t1" }), NOW);
        smol::block_on(release_halted_on(&remote, "t1", acted)).unwrap();
        assert_eq!(
            task_claim(&remote, "t1").unwrap().released,
            Some(ActedBy {
                actor: Actor::CommandLine,
                at: NOW,
                reason: String::new(),
            })
        );
        let new = payload_acted(
            &json!({
                "verb": "release",
                "task": "t1",
                "actor": { "by": "agent", "name": "helper" },
                "reason": "done by hand",
            }),
            NOW,
        );
        assert_eq!(new, agent("done by hand"));
    }
}

/// The alert sync after a pass, over `FakeForge`'s issue host and an in-memory store. Every time
/// is the injected `NOW`; the environment is a map each test passes in.
mod alerts_after_pass {
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    use bongos_forge::{
        CallOptions, FakeForge, ForgeError, IssueInfo, IssueState, RepoInfo, RepoRef, TokenScope,
    };
    use bongos_hosted::dispatch::{
        HOSTING_RATE_LIMIT, PASS_RECORD, PassRecord, PassReport, PassStore, PassWrite, Records,
        Stored, WatchAlert,
    };
    use bongos_hosted_model::alerts::{ALERTS_RECORD, AlertsRecord, SyncOutcome as Outcome};
    use bongos_hosted_model::dispatch::{Hold, Plan};
    use bongos_hosted_model::plan::fixtures::private_with_host;
    use bongos_hosted_model::{Alerts, HostedSettings};
    use bongos_project_repo_model::authority::RecordKey;

    use crate::github_host::{AfterPass, alerts_after_pass, fix_items_of};

    const NOW: u64 = 2_000_000_000;
    const ALERT_REPO: &str = "owner/alerts";
    const PROJECT_REPO: &str = "owner/project";
    const PROJECT: &str = "proj-7";
    const ALERT_TOKEN: &str = "github_pat_alerts_value";
    const PLANTED: &str = "ghp_planted_secret_42";

    /// A store of records in memory: each write gives a new version, and the next `lose` swaps
    /// are lost as to another writer.
    #[derive(Default)]
    struct Store {
        records: Mutex<Records>,
        next: Mutex<u64>,
        lose: Mutex<u32>,
        reads: Mutex<u32>,
        swaps: Mutex<u32>,
    }

    impl Store {
        fn put(&self, key: RecordKey, body: &str) {
            let mut next = self.next.lock().unwrap();
            *next += 1;
            self.records.lock().unwrap().insert(
                key,
                Stored {
                    version: format!("v{next}"),
                    body: body.to_string(),
                },
            );
        }

        fn get(&self, key: &RecordKey) -> Option<Stored> {
            self.records.lock().unwrap().get(key).cloned()
        }

        fn alerts(&self) -> Option<AlertsRecord> {
            self.get(&alerts_key())
                .map(|stored| AlertsRecord::parse(&stored.body).expect("a record"))
        }
    }

    impl PassStore for Store {
        fn read_fresh(&self, keys: &[RecordKey]) -> Result<Records, String> {
            *self.reads.lock().unwrap() += 1;
            let records = self.records.lock().unwrap();
            Ok(keys
                .iter()
                .filter_map(|key| Some((key.clone(), records.get(key)?.clone())))
                .collect())
        }

        fn list_hosted(&self) -> Result<Vec<String>, String> {
            Ok(Vec::new())
        }

        fn swap(&self, writes: Vec<PassWrite>) -> Result<(), String> {
            *self.swaps.lock().unwrap() += 1;
            {
                let mut lose = self.lose.lock().unwrap();
                if *lose > 0 {
                    *lose -= 1;
                    return Err("state contention: another bongos changed the record".into());
                }
            }
            for write in &writes {
                let found = self.get(&write.key).map(|stored| stored.version);
                if found != write.expected {
                    return Err("state contention: the version moved".into());
                }
            }
            for write in writes {
                self.put(write.key, &write.body);
            }
            Ok(())
        }
    }

    fn alerts_key() -> RecordKey {
        RecordKey::Hosted(ALERTS_RECORD.to_string())
    }

    fn slug(text: &str) -> RepoRef {
        RepoRef::parse(text).expect("a slug")
    }

    fn settings() -> HostedSettings {
        let mut settings = HostedSettings::default();
        settings.alerts = Alerts::on_for_tests(ALERT_REPO);
        settings
    }

    /// An issue host where the alert token manages issues only, everywhere, and every
    /// repository reads as `private`.
    fn host(private: bool) -> std::sync::Arc<FakeForge> {
        let forge = FakeForge::new();
        for name in [ALERT_REPO, PROJECT_REPO, "owner/app", "owner/actions-host"] {
            forge.set_token_scope(
                &slug(name),
                TokenScope {
                    issues: true,
                    ..TokenScope::default()
                },
            );
        }
        forge.default_repo_view(Ok(RepoInfo {
            default_branch: "main".to_string(),
            visibility: if private { "private" } else { "public" }.to_string(),
            private,
            allow_merge_commit: false,
            allow_squash_merge: true,
            allow_rebase_merge: false,
        }));
        forge
    }

    fn env_of(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect()
    }

    fn token_env() -> BTreeMap<String, String> {
        env_of(&[("ALERTS_TOKEN", ALERT_TOKEN)])
    }

    /// A report over the store's records as they are now: a pass whose read saw them.
    fn report_of(store: &Store) -> PassReport {
        PassReport {
            records: store.records.lock().unwrap().clone(),
            record: Some(PassRecord::default()),
            ..PassReport::default()
        }
    }

    fn halt(store: &Store, task: &str) {
        store.put(
            RecordKey::Task(task.to_string()),
            "state = \"halted\"\n\n[note]\nattempts = 3\nclass = \"runner-lost\"\ntree = \"abc\"\ncancels = 0\n",
        );
    }

    fn run(
        forge: &FakeForge,
        store: &Store,
        settings: &HostedSettings,
        report: &PassReport,
        values: &BTreeMap<String, String>,
        pass_call: &CallOptions,
    ) -> Vec<String> {
        let plan = private_with_host().build().expect("a plan");
        let origin = slug(PROJECT_REPO);
        let env = |name: &str| values.get(name).cloned();
        alerts_after_pass(AfterPass {
            forge,
            pass_call,
            store,
            now: NOW,
            env: &env,
            settings,
            plan: &plan,
            project: PROJECT,
            project_repository: Some(&origin),
            report,
            read: &fix_items_of,
            time_limits: false,
        })
    }

    fn open_issues(forge: &FakeForge) -> Vec<IssueInfo> {
        forge
            .issues(&slug(ALERT_REPO))
            .into_iter()
            .filter(|issue| issue.state == IssueState::Open)
            .collect()
    }

    #[test]
    fn alerts_off_make_no_forge_call_and_read_no_token() {
        let forge = host(true);
        let store = Store::default();
        halt(&store, "t1");
        let asked = RefCell::new(Vec::<String>::new());
        let env = |name: &str| {
            asked.borrow_mut().push(name.to_string());
            Some(ALERT_TOKEN.to_string())
        };
        let plan = private_with_host().build().expect("a plan");
        let report = report_of(&store);
        let reads = *store.reads.lock().unwrap();
        let lines = alerts_after_pass(AfterPass {
            forge: &*forge,
            pass_call: &CallOptions::default(),
            store: &store,
            now: NOW,
            env: &env,
            settings: &HostedSettings::default(),
            plan: &plan,
            project: PROJECT,
            project_repository: None,
            report: &report,
            read: &fix_items_of,
            time_limits: false,
        });
        assert!(lines.is_empty(), "{lines:?}");
        assert!(forge.calls().is_empty(), "{:?}", forge.calls());
        assert!(asked.borrow().is_empty());
        assert_eq!(*store.reads.lock().unwrap(), reads);
        assert_eq!(*store.swaps.lock().unwrap(), 0);
        assert_eq!(store.get(&alerts_key()), None);
    }

    #[test]
    fn an_unreachable_alert_repository_returns_lines_and_leaves_the_pass_record() {
        let forge = host(true);
        forge.inject_method_failure("issue_list", ForgeError::Offline);
        let store = Store::default();
        let pass_key = RecordKey::Hosted(PASS_RECORD.to_string());
        store.put(pass_key.clone(), "at = 5\n");
        halt(&store, "t1");
        let pass_before = store.get(&pass_key);
        let lines = run(
            &forge,
            &store,
            &settings(),
            &report_of(&store),
            &token_env(),
            &CallOptions::default(),
        );
        assert!(
            lines
                .iter()
                .any(|line| line == "alerts: the alert repository is unreachable: offline"),
            "{lines:?}"
        );
        assert_eq!(store.get(&pass_key), pass_before);
        let record = store.alerts().expect("the alert record");
        assert_eq!(record.sync.outcome, Outcome::Unreachable);
        assert_eq!(record.sync.reason, "offline");
        assert!(open_issues(&forge).is_empty());
    }

    #[test]
    fn a_rate_limited_pass_closes_no_held_dispatch_or_watcher_issue() {
        let forge = host(true);
        let store = Store::default();
        let mut settings = settings();
        settings.switches.dispatch = true;
        settings.switches.cancel = false;
        let call = CallOptions::default();
        let mut first = report_of(&store);
        first.plan.held = Some(Hold::VerifyNotPassed);
        first.seams.watch_alerts = vec![WatchAlert {
            watcher: "stall".to_string(),
            run: "6501".to_string(),
            task: Some("t2".to_string()),
            key: "stall:6501".to_string(),
            text: "run 6501 has been silent".to_string(),
            hard: true,
        }];
        run(&forge, &store, &settings, &first, &token_env(), &call);
        assert_eq!(
            open_issues(&forge).len(),
            2,
            "{:?}",
            forge.issues(&slug(ALERT_REPO))
        );

        // A rate limit: the default plan and no watcher line, over a partial listing.
        let mut limited = report_of(&store);
        limited.plan = Plan::default();
        limited.failure = Some(HOSTING_RATE_LIMIT.to_string());
        run(&forge, &store, &settings, &limited, &token_env(), &call);
        assert_eq!(open_issues(&forge).len(), 2);

        // Every run listed but the watchers incomplete: only the held dispatch is gone.
        let mut unwatched = report_of(&store);
        unwatched.seams.watch_incomplete = true;
        run(&forge, &store, &settings, &unwatched, &token_env(), &call);
        let open = open_issues(&forge);
        assert_eq!(open.len(), 1, "{open:?}");
        assert!(open[0].title.contains("6501"), "{:?}", open[0].title);
    }

    #[test]
    fn a_pass_that_ended_early_still_syncs() {
        let forge = host(true);
        let store = Store::default();
        halt(&store, "t1");
        let mut report = report_of(&store);
        report.failure = Some(HOSTING_RATE_LIMIT.to_string());
        let lines = run(
            &forge,
            &store,
            &settings(),
            &report,
            &token_env(),
            &CallOptions::default(),
        );
        assert_eq!(open_issues(&forge).len(), 1, "{lines:?}");
        assert_eq!(store.alerts().expect("a record").open.len(), 1);
    }

    fn verify_record(passed: bool) -> bongos_hosted::dispatch::VerifyRecord {
        bongos_hosted::dispatch::VerifyRecord {
            nonce: "n1".to_string(),
            passed,
            checks: vec![bongos_hosted::dispatch::VerifyCheck {
                name: "sandbox".to_string(),
                passed,
                reason: "probe".to_string(),
            }],
            ..Default::default()
        }
    }

    fn verify_alerts(
        forge: &FakeForge,
        store: &Store,
        settings: &HostedSettings,
        values: &BTreeMap<String, String>,
        record: &bongos_hosted::dispatch::VerifyRecord,
    ) -> Vec<String> {
        let plan = private_with_host().build().expect("a plan");
        let origin = slug(PROJECT_REPO);
        let env = |name: &str| values.get(name).cloned();
        crate::github_host::verify_alerts(
            forge,
            store,
            settings,
            &plan,
            Some(&origin),
            PROJECT,
            record,
            &env,
        )
    }

    #[test]
    fn a_failed_verify_with_the_token_opens_one_failed_verify_issue() {
        let forge = host(true);
        let store = Store::default();
        let lines = verify_alerts(
            &forge,
            &store,
            &settings(),
            &token_env(),
            &verify_record(false),
        );
        let open = open_issues(&forge);
        assert_eq!(open.len(), 1, "{lines:?} {open:?}");
        assert_eq!(store.alerts().expect("a record").open.len(), 1);
    }

    #[test]
    fn a_second_failed_verify_opens_no_duplicate() {
        let forge = host(true);
        let store = Store::default();
        let failed = verify_record(false);
        verify_alerts(&forge, &store, &settings(), &token_env(), &failed);
        verify_alerts(&forge, &store, &settings(), &token_env(), &failed);
        assert_eq!(open_issues(&forge).len(), 1);
        assert_eq!(forge.issues(&slug(ALERT_REPO)).len(), 1);
    }

    #[test]
    fn a_passing_verify_closes_only_the_failed_verify_issue() {
        let forge = host(true);
        let store = Store::default();
        halt(&store, "t1");
        run(
            &forge,
            &store,
            &settings(),
            &report_of(&store),
            &token_env(),
            &CallOptions::default(),
        );
        assert_eq!(open_issues(&forge).len(), 1);
        verify_alerts(
            &forge,
            &store,
            &settings(),
            &token_env(),
            &verify_record(false),
        );
        assert_eq!(open_issues(&forge).len(), 2);
        verify_alerts(
            &forge,
            &store,
            &settings(),
            &token_env(),
            &verify_record(true),
        );
        let open = open_issues(&forge);
        assert_eq!(open.len(), 1, "{open:?}");
        assert!(
            !open[0].title.to_lowercase().contains("verify"),
            "{:?}",
            open[0].title
        );
    }

    #[test]
    fn a_failed_verify_with_alerts_off_or_no_token_calls_nothing() {
        let forge = host(true);
        let store = Store::default();
        let failed = verify_record(false);
        let lines = verify_alerts(
            &forge,
            &store,
            &HostedSettings::default(),
            &token_env(),
            &failed,
        );
        assert!(lines.is_empty());
        let lines = verify_alerts(&forge, &store, &settings(), &BTreeMap::new(), &failed);
        assert!(lines.is_empty());
        assert!(forge.calls().is_empty(), "{:?}", forge.calls());
        assert_eq!(*store.reads.lock().unwrap(), 0);
        assert_eq!(*store.swaps.lock().unwrap(), 0);
    }

    #[test]
    fn the_project_visibility_is_read_with_the_pass_call_never_the_alert_token() {
        let forge = host(true);
        let store = Store::default();
        halt(&store, "t1");
        // The pass's own call carries no token here; the alert token is set.
        run(
            &forge,
            &store,
            &settings(),
            &report_of(&store),
            &token_env(),
            &CallOptions::default(),
        );
        let calls = forge.calls();
        let project_views: Vec<_> = calls
            .iter()
            .filter(|call| call.method == "repo_view" && call.args == [PROJECT_REPO])
            .collect();
        assert_eq!(project_views.len(), 1, "{calls:?}");
        assert!(!project_views[0].had_token);
        // Every other call is the alert token's.
        assert!(
            calls
                .iter()
                .filter(|call| !(call.method == "repo_view" && call.args == [PROJECT_REPO]))
                .all(|call| call.had_token),
            "{calls:?}"
        );
        let record = store.alerts().expect("a record");
        assert!(record.visibility.project_private);
        assert_eq!(record.visibility.checked_at, NOW);
    }

    #[test]
    fn a_planted_secret_and_private_slugs_never_reach_an_issue() {
        let forge = host(true);
        let store = Store::default();
        halt(&store, "t1");
        store.put(
            RecordKey::Hosted("evidence-77".to_string()),
            &format!(
                "run = \"77\"\ntask = \"t1\"\nreason = \"push to owner/project failed with {PLANTED}\"\nevents = [\"cloned owner/app\", \"token {PLANTED}\", \"alert token {ALERT_TOKEN}\", \"see owner/alerts\"]\n"
            ),
        );
        let values = env_of(&[("ALERTS_TOKEN", ALERT_TOKEN), ("APP_TOKEN", PLANTED)]);
        run(
            &forge,
            &store,
            &settings(),
            &report_of(&store),
            &values,
            &CallOptions::default(),
        );
        let issues = forge.issues(&slug(ALERT_REPO));
        assert_eq!(issues.len(), 1);
        let mut texts = vec![issues[0].title.clone(), issues[0].body.clone()];
        texts.extend(forge.issue_comments(&slug(ALERT_REPO), issues[0].number));
        for text in &texts {
            for hidden in [PLANTED, ALERT_TOKEN, PROJECT_REPO, "owner/app"] {
                assert!(!text.contains(hidden), "{hidden} in {text}");
            }
        }
        assert!(
            issues[0].body.contains("see owner/alerts"),
            "{}",
            issues[0].body
        );
        assert!(issues[0].body.contains("<secret>"), "{}", issues[0].body);
        let record = store.get(&alerts_key()).expect("a record").body;
        assert!(
            !record.contains(PLANTED) && !record.contains(PROJECT_REPO),
            "{record}"
        );
    }

    #[test]
    fn the_record_is_written_and_the_next_pass_reads_it() {
        let forge = host(true);
        let store = Store::default();
        halt(&store, "t1");
        let call = CallOptions::default();
        run(
            &forge,
            &store,
            &settings(),
            &report_of(&store),
            &token_env(),
            &call,
        );
        let first = store.alerts().expect("a record");
        assert_eq!(first.repository, ALERT_REPO);
        assert_eq!(first.open.len(), 1);
        assert_eq!(first.open[0].seen, 1);
        let mark = forge.calls().len();
        let lines = run(
            &forge,
            &store,
            &settings(),
            &report_of(&store),
            &token_env(),
            &call,
        );
        let next = store.alerts().expect("a record");
        assert_eq!(next.open.len(), 1, "{lines:?}");
        assert_eq!(next.open[0].seen, 2);
        assert_eq!(forge.issues(&slug(ALERT_REPO)).len(), 1);
        // Within the day the record's checks hold: no probe and no visibility read again.
        assert!(
            forge.calls()[mark..]
                .iter()
                .all(|call| call.method != "token_probe" && call.method != "repo_view"),
            "{:?}",
            &forge.calls()[mark..]
        );
    }

    #[test]
    fn a_lost_record_swap_reads_again_once() {
        let forge = host(true);
        let store = Store::default();
        halt(&store, "t1");
        *store.lose.lock().unwrap() = 1;
        let reads = *store.reads.lock().unwrap();
        let call = CallOptions::default();
        let lines = run(
            &forge,
            &store,
            &settings(),
            &report_of(&store),
            &token_env(),
            &call,
        );
        assert_eq!(*store.reads.lock().unwrap(), reads + 1);
        assert_eq!(*store.swaps.lock().unwrap(), 2);
        assert!(
            lines.iter().all(|line| !line.contains("not written")),
            "{lines:?}"
        );
        assert_eq!(store.alerts().expect("a record").open.len(), 1);
        assert_eq!(forge.issues(&slug(ALERT_REPO)).len(), 1);

        // Lost twice: a note, and no third try.
        let store = Store::default();
        halt(&store, "t1");
        *store.lose.lock().unwrap() = 2;
        let lines = run(
            &forge,
            &store,
            &settings(),
            &report_of(&store),
            &token_env(),
            &call,
        );
        assert_eq!(*store.swaps.lock().unwrap(), 2);
        assert!(
            lines
                .iter()
                .any(|line| line.starts_with("alerts: the alert record was not written")),
            "{lines:?}"
        );
        assert_eq!(store.get(&alerts_key()), None);
    }

    /// The fields of the item a stop is filed as, as `PoolsStopSink::fields` writes them (that
    /// writer is private to `bongos_pools`, which this crate does not depend on).
    fn stop_fields(stop: &bongos_hosted_model::healing::StopFacts) -> BTreeMap<String, String> {
        let mut fields = BTreeMap::new();
        for (name, value) in [
            ("run", stop.run.as_deref()),
            ("workflow", stop.workflow.as_deref()),
            ("task", stop.task.as_deref()),
            ("reason", Some(stop.reason.as_str())),
            ("class", Some(stop.class.as_str())),
            ("evidence", stop.evidence.as_deref()),
            ("run_name", stop.extra.run_name.as_deref()),
        ] {
            if let Some(value) = value {
                fields.insert(name.to_string(), value.to_string());
            }
        }
        fields.insert("signature".to_string(), stop.signature());
        fields
    }

    /// The record body of a fix queue holding one item filed for `stop`, with the failure reasons
    /// of its repair attempts (none for an item just filed).
    fn queue_body(
        stop: &bongos_hosted_model::healing::StopFacts,
        failures: &[&str],
        state: bongos_pools_model::ItemState,
    ) -> String {
        queue_body_with(stop, failures, state, None)
    }

    /// [`queue_body`], the item's self-healing record holding `retry`.
    fn queue_body_with(
        stop: &bongos_hosted_model::healing::StopFacts,
        failures: &[&str],
        state: bongos_pools_model::ItemState,
        retry: Option<bongos_pools_model::retry::Retry>,
    ) -> String {
        use bongos_pools_model::{Failure, Healing, Item, Stamp, StopEntry};
        #[derive(serde::Serialize)]
        struct Entry {
            item: Item,
        }
        #[derive(serde::Serialize)]
        struct Body {
            items: Vec<Entry>,
        }
        let stamp = Stamp {
            by: "pass".to_string(),
            at: "2026-12-25T00:00:00Z".to_string(),
        };
        let item = Item {
            id: "0190aaaa-bbbb-7ccc-8ddd-eeeeeeeeeeee".to_string(),
            queue: "fixes".to_string(),
            seq: 7,
            fields: stop_fields(stop),
            state,
            attempts: failures.len() as u32,
            claim: None,
            failures: failures
                .iter()
                .enumerate()
                .map(|(index, reason)| Failure {
                    attempt: index as u32 + 1,
                    run: format!("90{index}"),
                    reason: reason.to_string(),
                    at: "2026-12-25T01:00:00Z".to_string(),
                })
                .collect(),
            pushed: stamp,
            ended: None,
            unattended: None,
            refused: None,
            before: Vec::new(),
            after: Vec::new(),
            link_notes: Vec::new(),
            areas: Vec::new(),
            paths: Vec::new(),
            scope: None,
            healing: Some(Healing {
                stops: vec![StopEntry {
                    run: stop.run.clone().unwrap_or_default(),
                    task: "t1".to_string(),
                    at: "2026-12-25T00:00:00Z".to_string(),
                    evidence: None,
                }],
                count: 1,
                depth: 1,
                retry,
                ..Healing::default()
            }),
        };
        toml::to_string(&Body {
            items: vec![Entry { item }],
        })
        .expect("a body")
    }

    /// The needs the alert sync collects from the fix queue `body` with run reporting on.
    fn time_limit_needs(body: &str) -> Vec<bongos_hosted_model::alerts::Need> {
        use bongos_hosted::alert_needs::{NeedInputs, collect};
        let mut settings = HostedSettings::default();
        settings.self_healing = bongos_hosted_model::SelfHealing::on_for_tests("fixes");
        let records = Records::new();
        collect(&NeedInputs {
            records: &records,
            settings: &settings,
            hold: None,
            verify_failed: None,
            pause_seen: None,
            now: NOW,
            watch: &[],
            fix_items: Some(fix_items_of(body)),
            runs_complete: true,
            watch_complete: true,
            time_limits: true,
            kind_holds: &[],
        })
        .needs
    }

    fn time_limit_stop() -> bongos_hosted_model::healing::StopFacts {
        use bongos_hosted_model::healing::{StopFacts, StopSource};
        StopFacts::time_limit(
            "4242",
            true,
            Some("nightly"),
            Some("t1"),
            StopSource::Watcher("run 4242 hit the job time limit".to_string()),
        )
    }

    #[test]
    fn a_freshly_filed_time_limit_item_gives_one_time_limit_need() {
        use bongos_hosted_model::alerts::NeedKind;
        let body = queue_body(&time_limit_stop(), &[], bongos_pools_model::ItemState::Open);
        let items = fix_items_of(&body).expect("items");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].reason, "");
        assert_eq!(items[0].stop_reason, "job time limit reached");
        let needs = time_limit_needs(&body);
        assert_eq!(needs.len(), 1, "{needs:?}");
        assert_eq!(needs[0].kind, NeedKind::TimeLimit);
    }

    #[test]
    fn fix_items_with_fills_the_retry_words_and_the_parked_flag_from_the_queue_record() {
        use bongos_pools_model::ItemState;
        use bongos_pools_model::retry::{ExhaustReason, Retry, Target};
        let read = |body: &str, rounds: Option<u32>| {
            crate::github_host::fix_items_with(body, rounds)
                .expect("items")
                .remove(0)
        };
        let waiting = Retry {
            reason: ExhaustReason::Environment,
            next_at: Some(1_800_000_000),
            ..Retry::default()
        };
        let body = queue_body_with(&time_limit_stop(), &[], ItemState::Exhausted, Some(waiting));
        let on = read(&body, Some(4));
        let words = on.retry.expect("retry words while retries are on");
        assert!(words.contains("round 1 of 4"), "{words}");
        assert!(words.contains("exhausted (environment)"), "{words}");
        assert!(!on.parked, "an environment end is not parked");

        // Retries off: the same record says nothing, and nothing is parked.
        let off = read(&body, None);
        assert_eq!(off.retry, None);
        assert!(!off.parked);

        // A diagnosis that blamed the engine parks an exhausted item.
        let diagnosed = Retry {
            reason: ExhaustReason::Diagnosis {
                target: Target::Engine,
                filed: None,
            },
            ..Retry::default()
        };
        let body = queue_body_with(
            &time_limit_stop(),
            &[],
            ItemState::Exhausted,
            Some(diagnosed.clone()),
        );
        let parked = read(&body, Some(4));
        assert!(parked.parked);
        assert!(
            parked
                .retry
                .expect("words")
                .contains("waits for a new release or definitions")
        );
        assert!(
            !read(&body, None).parked,
            "parked only while retries are on"
        );

        // Not exhausted: never parked, even with a diagnosis record.
        let body = queue_body_with(&time_limit_stop(), &[], ItemState::Open, Some(diagnosed));
        assert!(!read(&body, Some(4)).parked);

        // Retry rounds None with no retry record at all.
        let body = queue_body(&time_limit_stop(), &[], ItemState::Exhausted);
        let plain = read(&body, None);
        assert_eq!((plain.retry, plain.parked), (None, false));
    }

    #[test]
    fn a_time_limit_item_with_a_later_unrelated_failure_still_gives_its_need() {
        use bongos_hosted_model::alerts::NeedKind;
        let body = queue_body(
            &time_limit_stop(),
            &["the repair run was cancelled"],
            bongos_pools_model::ItemState::Claimed,
        );
        let needs = time_limit_needs(&body);
        assert_eq!(needs.len(), 1, "{needs:?}");
        assert_eq!(needs[0].kind, NeedKind::TimeLimit);
    }

    #[test]
    fn an_item_of_another_stop_whose_repair_failed_at_the_time_limit_gives_no_need() {
        use bongos_hosted_model::healing::{StopFacts, StopSource};
        let mut stop = StopFacts::time_limit(
            "4242",
            true,
            None,
            Some("t1"),
            StopSource::Watcher(String::new()),
        );
        stop.reason = "stalled".to_string();
        stop.class = "stall".to_string();
        let body = queue_body(
            &stop,
            &["job time limit reached"],
            bongos_pools_model::ItemState::Open,
        );
        let items = fix_items_of(&body).expect("items");
        assert_eq!(items[0].reason, "job time limit reached");
        assert_eq!(items[0].stop_reason, "stalled");
        assert!(time_limit_needs(&body).is_empty());
    }
}

mod run_live {
    use bongos_workflow_model::record::{EndState, RunState};
    use gpui::TestAppContext;

    use crate::github_host::{run_is_live, state_is_live};

    // The answer of `github run-live` is read from the run's state: live with a state and no end,
    // not live once it ended, not live when the engine does not know the run.
    #[test]
    fn a_run_is_live_until_it_ends_and_an_unknown_run_is_not() {
        let live = RunState::default();
        let ended = RunState {
            ended: Some((EndState::Failed, None)),
            ..RunState::default()
        };
        assert!(state_is_live(Some(&live)));
        assert!(!state_is_live(Some(&ended)));
        assert!(!state_is_live(None));
    }

    #[gpui::test]
    fn with_no_engine_a_run_is_not_live(cx: &mut TestAppContext) {
        assert!(!cx.update(|cx| run_is_live("run-1", cx)));
    }
}

// The changed-file record a give-back writes for a pushed task: the names its branch changed
// since its merge base with `main`, under `hosted/changed-<task>`, only with the records on.
mod changed_records {
    use std::path::PathBuf;
    use std::sync::Arc;

    use bongos_hosted_model::changed::{ChangedRecord, MAX_CHANGED_FILES, changed_key};
    use bongos_project_repo_model::authority::{EngineId, RetryPolicy};
    use bongos_work_engine::branch_sync::SyncTarget;
    use gpui::TestAppContext;
    use tempfile::TempDir;

    use crate::github_host::{
        changed_records_on, record_changed_over, set_changed_records, write_changed_record,
    };
    use crate::lane_tree_tests::git;
    use crate::remote_claims::{ExecutorWaiter, RemoteAuthority};
    use crate::remote_claims_tests::FakeRemote;
    use crate::test_support::InstantWaiter;

    const TASK: &str = "t1";
    const BRANCH: &str = "work/t1";

    /// A checkout whose `main` has one commit and whose task branch adds `files` on top, each
    /// in its own temp dir.
    struct Checkout {
        _temp: TempDir,
        path: PathBuf,
        head: String,
    }

    impl Checkout {
        fn new(files: &[String]) -> Self {
            let temp = TempDir::new().unwrap();
            let path = temp.path().canonicalize().unwrap();
            git(&path, &["init", "-q", "-b", "main"]);
            std::fs::write(path.join("README"), "one\n").unwrap();
            git(&path, &["add", "README"]);
            git(&path, &["commit", "-q", "-m", "one"]);
            git(&path, &["checkout", "-q", "-b", BRANCH]);
            for file in files {
                let at = path.join(file);
                std::fs::create_dir_all(at.parent().unwrap()).unwrap();
                std::fs::write(at, format!("{file}\n")).unwrap();
            }
            std::fs::write(path.join("README"), "two\n").unwrap();
            git(&path, &["add", "-A"]);
            git(&path, &["commit", "-q", "-m", "two"]);
            let head = git(&path, &["rev-parse", "HEAD"]);
            Self {
                _temp: temp,
                path,
                head,
            }
        }

        fn target(&self) -> SyncTarget {
            SyncTarget::new("app", &self.path)
        }
    }

    fn names(count: usize) -> Vec<String> {
        (0..count)
            .map(|index| format!("src/f{index:05}.rs"))
            .collect()
    }

    fn retry() -> RetryPolicy {
        RetryPolicy {
            max: 5,
            base_delay: std::time::Duration::from_millis(10),
            max_delay: std::time::Duration::from_millis(40),
        }
    }

    fn write(remote: &FakeRemote, target: &SyncTarget) -> Result<bool, String> {
        write_changed_record(
            remote,
            retry(),
            &InstantWaiter::default(),
            TASK,
            target,
            BRANCH,
            None,
        )
    }

    fn record(remote: &FakeRemote) -> Option<ChangedRecord> {
        remote
            .body(&changed_key(TASK))
            .map(|body| ChangedRecord::parse(&body).unwrap())
    }

    fn over(
        remote: &Arc<FakeRemote>,
        target: SyncTarget,
        on: bool,
        cx: &TestAppContext,
    ) -> Result<bool, String> {
        let authority = RemoteAuthority {
            engine: EngineId::new("hosted-changed-1").unwrap(),
            state: remote.clone(),
            retry: retry(),
        };
        record_changed_over(
            authority,
            TASK,
            target,
            BRANCH,
            on,
            ExecutorWaiter::new(cx.executor()),
        )
    }

    fn not_a_repository() -> (TempDir, PathBuf) {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("missing");
        (temp, path)
    }

    fn assert_nothing_written(remote: &FakeRemote) {
        assert_eq!(remote.body(&changed_key(TASK)), None);
        assert!(remote.swaps.lock().is_empty());
    }

    #[gpui::test]
    fn changed_a_give_back_after_a_push_writes_the_record(cx: &mut TestAppContext) {
        let checkout = Checkout::new(&["src/a.rs".to_string(), "docs/b.md".to_string()]);
        let remote = Arc::new(FakeRemote::default());
        assert_eq!(over(&remote, checkout.target(), true, cx), Ok(true));
        let record = record(&remote).unwrap();
        assert_eq!(record.task, TASK);
        assert_eq!(record.head, checkout.head);
        assert_eq!(record.files, ["README", "docs/b.md", "src/a.rs"]);
        assert!(!record.truncated);
        // The first record is made where none was.
        assert_eq!(remote.swaps.lock()[0][0].expected, None);
        // A second give-back at the same head finds the same record and writes nothing.
        assert_eq!(over(&remote, checkout.target(), true, cx), Ok(false));
        assert_eq!(remote.swaps.lock().len(), 1);
    }

    #[gpui::test]
    fn changed_a_newer_push_replaces_the_record_at_the_version_read(cx: &mut TestAppContext) {
        let checkout = Checkout::new(&["src/a.rs".to_string()]);
        let remote = Arc::new(FakeRemote::default());
        remote.put(
            changed_key(TASK),
            ChangedRecord::new(TASK, "old", ["x".to_string()])
                .to_body()
                .unwrap(),
        );
        let swaps_before = remote.swaps.lock().len();
        assert_eq!(over(&remote, checkout.target(), true, cx), Ok(true));
        assert_eq!(record(&remote).unwrap().head, checkout.head);
        let swaps = remote.swaps.lock();
        assert_eq!(swaps.len(), swaps_before + 1);
        assert!(swaps.last().unwrap()[0].expected.is_some());
    }

    #[gpui::test]
    fn changed_records_off_write_nothing(cx: &mut TestAppContext) {
        let checkout = Checkout::new(&["src/a.rs".to_string()]);
        let remote = Arc::new(FakeRemote::default());
        assert_eq!(over(&remote, checkout.target(), false, cx), Ok(false));
        assert_nothing_written(&remote);
        assert_eq!(*remote.reads.lock(), 0);
    }

    #[gpui::test]
    fn changed_the_hook_unset_reads_as_off_and_set_says_what_it_answers(cx: &mut TestAppContext) {
        assert!(!cx.update(|cx| changed_records_on(cx)));
        for on in [true, false] {
            cx.update(|cx| set_changed_records(std::rc::Rc::new(move |_| on), cx));
            assert_eq!(cx.update(|cx| changed_records_on(cx)), on);
        }
    }

    #[test]
    fn changed_past_the_cap_the_record_is_truncated() {
        let checkout = Checkout::new(&names(MAX_CHANGED_FILES + 1));
        let remote = FakeRemote::default();
        assert_eq!(write(&remote, &checkout.target()), Ok(true));
        let record = record(&remote).unwrap();
        // 2,001 new names and the changed README: the first 2,000 in order are kept.
        assert_eq!(record.files.len(), MAX_CHANGED_FILES);
        assert!(record.truncated);
        assert_eq!(record.files[0], "README");
        assert_eq!(record.files.last().unwrap(), "src/f01998.rs");
    }

    #[test]
    fn changed_a_failed_diff_is_an_error_and_writes_nothing() {
        let remote = FakeRemote::default();
        let (_temp, missing) = not_a_repository();
        let error = write(&remote, &SyncTarget::new("app", &missing)).unwrap_err();
        assert!(
            error.starts_with("the changed names could not be listed"),
            "{error}"
        );
        assert_nothing_written(&remote);

        let checkout = Checkout::new(&[]);
        let error = write_changed_record(
            &remote,
            retry(),
            &InstantWaiter::default(),
            TASK,
            &checkout.target(),
            "no-such-branch",
            None,
        )
        .unwrap_err();
        assert!(error.contains("no-such-branch"), "{error}");
        assert_nothing_written(&remote);
    }

    #[test]
    fn changed_a_failed_write_is_an_error() {
        let checkout = Checkout::new(&["src/a.rs".to_string()]);
        let remote = FakeRemote::default();
        *remote.unreachable.lock() = true;
        let error = write(&remote, &checkout.target()).unwrap_err();
        assert!(error.contains("cannot be reached"), "{error}");
        assert_eq!(remote.swaps.lock().len(), 1, "not tried again");
    }

    #[test]
    fn changed_a_lost_swap_rereads_once_and_tries_once_more() {
        let checkout = Checkout::new(&["src/a.rs".to_string()]);
        let remote = FakeRemote::default();
        *remote.contend.lock() = 1;
        assert_eq!(write(&remote, &checkout.target()), Ok(true));
        assert_eq!(remote.swaps.lock().len(), 2);
        assert_eq!(*remote.reads.lock(), 2);
        assert!(record(&remote).is_some());
    }

    #[test]
    fn changed_a_second_lost_swap_is_the_error_with_no_third_try() {
        let checkout = Checkout::new(&["src/a.rs".to_string()]);
        let remote = FakeRemote::default();
        *remote.contend.lock() = 2;
        let error = write(&remote, &checkout.target()).unwrap_err();
        assert!(error.contains("state contention"), "{error}");
        assert_eq!(remote.swaps.lock().len(), 2);
        assert_eq!(*remote.reads.lock(), 2);
        assert_eq!(record(&remote), None);
    }
}

const SOLO_PROJECT: &str = r#"schema = 1
id = "project-1"
title = "Solo"
repositories = ["app"]
[release]
version = "0.4.7"
[code_repository.app]
url = "https://example.com/owner/app.git"
token = "APP_TOKEN"
"#;

const SOLO_HOSTED: &str = r#"schema = 1
release_source = "https://example.com/owner/repo/releases"
trigger_kind = "implement"
[caps]
kind = { implement = 4 }
[tokens]
project = "PROJECT_TOKEN"
project_repository = "PROJECT_REPOSITORY"
actions = "job"
agent = "AGENT_TOKEN"
"#;

const SOLO_LANES: &str = r#"schema = 1
[[kind]]
name = "implement"
runner = "ubuntu-24.04"
"#;

const SOLO_PROFILE: &str = r#"schema = 1
name = "ci"
[runner]
labels = ["ubuntu-24.04"]
[secrets.APP_TOKEN]
from = ["env"]
required = true
"#;

#[test]
fn the_plan_from_the_files_is_the_plan_load_at_reads() {
    let lanes = format!(
        "{}/{}",
        crate::definitions::LANES_FOLDER,
        crate::definitions::LANES_FILE
    );
    let texts = [
        ("project.toml", SOLO_PROJECT),
        ("github/github.toml", SOLO_HOSTED),
        (lanes.as_str(), SOLO_LANES),
        ("profiles/ci/profile.toml", SOLO_PROFILE),
        (
            "profiles/broken/profile.toml",
            "schema = 1\nname = \"B\"\nspeed = 3\n",
        ),
    ];
    let root = TempDir::new().unwrap();
    let repo = project(&root, &texts);
    let mut files = DefinitionFiles::new();
    for (path, text) in texts {
        files.insert(format!("definitions/{path}"), text);
    }
    for (budget, warm) in [(false, false), (true, true)] {
        let loaded = block_on(load_at(
            &repo,
            true,
            PlanSettings {
                budget,
                warm_setup: warm,
                cache_limits: false,
                scoped_tokens: false,
            },
            0,
            None,
        ))
        .unwrap();
        assert!(!loaded.plan.is_empty());
        assert_eq!(
            plan_from_files(
                &files,
                PlanSettings {
                    budget,
                    warm_setup: warm,
                    cache_limits: false,
                    scoped_tokens: false,
                },
            )
            .unwrap(),
            loaded.plan
        );
    }
}

/// The four settings that gate later work: all off by default, read when set, and carried to the
/// hosted plan and the validation context.
mod gate_flag_tests {
    use bongos_checks::TaskChecksSettings;
    use bongos_project_repo::GithubLanesSettings;
    use bongos_workflow::WorkflowsSettings;
    use bongos_workflow_model::ValidationContext;
    use futures::executor::block_on;
    use settings::{RootUserSettings as _, Settings as _, SettingsContent};
    use tempfile::TempDir;

    use super::{GITHUB_AUTHORITY, project};
    use crate::github_host::{PlanSettings, load_at};

    fn settings_with_cache_limits(cache_limits: bool) -> PlanSettings {
        PlanSettings {
            budget: false,
            warm_setup: false,
            cache_limits,
            scoped_tokens: false,
        }
    }

    fn shipped() -> SettingsContent {
        SettingsContent::parse_json_with_comments(&settings::default_settings()).unwrap()
    }

    fn flags(content: &SettingsContent) -> [bool; 4] {
        [
            WorkflowsSettings::from_settings(content).fan_beside,
            TaskChecksSettings::from_settings(content).flaky_slices,
            TaskChecksSettings::from_settings(content).flaky_project_close,
            GithubLanesSettings::from_settings(content).cache_limits,
        ]
    }

    /// The shipped settings with the four gates turned off.
    fn turned_off() -> SettingsContent {
        let mut content = shipped();
        content.workflows.as_mut().unwrap().fan_beside = Some(false);
        content.task_checks.as_mut().unwrap().flaky_slices = Some(false);
        content.task_checks.as_mut().unwrap().flaky_project_close = Some(false);
        content.github_lanes.as_mut().unwrap().cache_limits = Some(false);
        content
    }

    #[test]
    fn the_four_gate_settings_default_on() {
        assert_eq!(flags(&shipped()), [true; 4]);
        assert!(WorkflowsSettings::default().fan_beside);
        assert!(ValidationContext::default().fan_beside);
    }

    #[test]
    fn the_four_gate_settings_overrides_are_read() {
        let mut content = turned_off();
        assert_eq!(flags(&content), [false; 4]);
        content.workflows.as_mut().unwrap().fan_beside = Some(true);
        content.task_checks.as_mut().unwrap().flaky_slices = Some(true);
        assert_eq!(flags(&content), [true, true, false, false]);
        content.task_checks.as_mut().unwrap().flaky_project_close = Some(true);
        content.github_lanes.as_mut().unwrap().cache_limits = Some(true);
        assert_eq!(flags(&content), [true; 4]);
    }

    #[test]
    fn the_hosted_plan_cache_limits_flag_follows_the_setting() {
        let root = TempDir::new().unwrap();
        let repo = project(&root, &[("project.toml", GITHUB_AUTHORITY)]);
        let mut content = turned_off();
        let off = GithubLanesSettings::from_settings(&content).cache_limits;
        let plan = block_on(load_at(
            &repo,
            true,
            settings_with_cache_limits(off),
            0,
            None,
        ))
        .unwrap()
        .plan;
        assert!(!plan.cache_limits);
        content.github_lanes.as_mut().unwrap().cache_limits = Some(true);
        let on = GithubLanesSettings::from_settings(&content).cache_limits;
        let plan = block_on(load_at(
            &repo,
            true,
            settings_with_cache_limits(on),
            0,
            None,
        ))
        .unwrap()
        .plan;
        assert!(plan.cache_limits);
    }

    #[test]
    fn the_validation_context_fan_beside_flag_follows_the_setting() {
        let mut content = turned_off();
        let off = WorkflowsSettings::from_settings(&content);
        assert!(!off.validation_context_with(None).fan_beside);
        content.workflows.as_mut().unwrap().fan_beside = Some(true);
        let on = WorkflowsSettings::from_settings(&content);
        assert!(on.validation_context_with(None).fan_beside);
    }
}

/// The production plan from `load` against the `github_lanes.warm_setup` setting.
mod warm_setup_reaches_the_plan {
    use bongos_hosted_model::generate::{GenerateOptions, WARM_INSTALL_STEP, generate_checked};
    use bongos_project_repo::GithubLanesSettings;
    use futures::executor::block_on;
    use gpui::{TestAppContext, UpdateGlobal as _};
    use settings::{Settings as _, SettingsStore};
    use tempfile::TempDir;

    use super::project;
    use crate::github_host::{PlanSettings, load, plan_settings};

    const PROJECT: &str = "schema = 1\nid = \"project-1\"\ntitle = \"Invoicing\"\nrepositories = [\"app\"]\n[authority]\nsystem = \"github\"\nhandoff = 1\n[release]\nversion = \"0.4.7\"\n[code_repository.app]\nurl = \"https://github.com/owner/app.git\"\ntoken = \"APP_TOKEN\"\n";
    const HOSTED: &str = "schema = 1\nrelease_source = \"https://example.com/owner/repo/releases\"\ntrigger_kind = \"implement\"\n[switches]\ndispatch = true\n[caps]\nkind = { implement = 4 }\n[tokens]\nproject = \"PROJECT_TOKEN\"\nproject_repository = \"PROJECT_REPOSITORY\"\nactions = \"job\"\nagent = \"AGENT_TOKEN\"\n[cache]\nkeyed = true\n";
    const LANES: &str = "schema = 1\n[[kind]]\nname = \"implement\"\nrunner = \"ubuntu-24.04\"\n[[kind]]\nname = \"review\"\ncount = 1\n";
    const PROFILE: &str = "schema = 1\nname = \"ci\"\n[runner]\nlabels = [\"ubuntu-24.04\"]\n[secrets.APP_TOKEN]\nfrom = [\"env\"]\nrequired = true\n[[variable]]\nscope = \"kind:implement\"\nname = \"GH_TOKEN\"\nsecret = \"APP_TOKEN\"\n[[cache]]\nname = \"cargo\"\npaths = [\"/home/runner/.cargo/registry\"]\nkey_files_in = [\"crates\"]\nwriter = \"warm\"\n[warm]\nrun = \"cargo build\"\nrepository = \"app\"\nevery_hours = 6\n";

    /// The plan settings as a caller reads them from the settings store.
    fn warm_setup_setting(cx: &mut TestAppContext, off: bool) -> PlanSettings {
        cx.update(|cx| {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
            GithubLanesSettings::register(cx);
            if off {
                SettingsStore::update_global(cx, |store, cx| {
                    store.update_user_settings(cx, |content| {
                        content.github_lanes.get_or_insert_default().warm_setup = Some(false);
                    });
                });
            }
            plan_settings(cx)
        })
    }

    /// The loaded plan's `warm_setup` and the text of its generated warm workflow.
    fn loaded_plan(settings: PlanSettings) -> (bool, String) {
        let root = TempDir::new().unwrap();
        let repo = project(
            &root,
            &[
                ("project.toml", PROJECT),
                ("github/github.toml", HOSTED),
                ("lanes/lanes.toml", LANES),
                ("profiles/ci/profile.toml", PROFILE),
            ],
        );
        let loaded = block_on(load(&repo, true, settings)).unwrap();
        let options = GenerateOptions {
            definitions_commit: super::main_commit(&repo),
        };
        let files = generate_checked(&loaded.plan, &options)
            .unwrap_or_else(|error| panic!("the plan is refused: {error}"));
        let warm = files
            .iter()
            .find(|file| file.content.contains("Warm build"))
            .expect("a warm workflow is generated");
        (loaded.plan.warm_setup, warm.content.clone())
    }

    #[gpui::test]
    fn the_default_setting_puts_the_warm_install_step_before_the_build(cx: &mut TestAppContext) {
        let settings = warm_setup_setting(cx, false);
        assert!(settings.warm_setup);
        let (plan_warm_setup, warm) = loaded_plan(settings);
        assert!(plan_warm_setup, "the loaded plan ignores warm_setup");
        let install = warm.find(WARM_INSTALL_STEP).expect("Warm install step");
        let build = warm.find("Warm build").unwrap();
        assert!(install < build, "{warm}");
    }

    #[gpui::test]
    fn the_setting_off_leaves_the_warm_install_step_out(cx: &mut TestAppContext) {
        let settings = warm_setup_setting(cx, true);
        assert!(!settings.warm_setup);
        let (plan_warm_setup, warm) = loaded_plan(settings);
        assert!(!plan_warm_setup);
        assert!(!warm.contains(WARM_INSTALL_STEP), "{warm}");
        assert!(!warm.contains("Warm install"), "{warm}");
    }
}

/// The project of a leaf `c` that waits on its sibling `a`, which is in review with a branch, and
/// a table that turns pipelining on; with its graph and lane table loaded as the pass loads them.
fn work_ahead_project() -> crate::read_modes::Loaded {
    use bongos_lanes_model::{EdgeKind, PickEdge, PickGraph, PickTask};
    let mut parent = PickTask::leaf("a");
    parent.state = TaskState::Review;
    parent.branch = true;
    let mut child = crate::dispatcher_tests::leaf("c");
    child.edges.push(PickEdge {
        kind: EdgeKind::After,
        target: TaskId::new("a"),
        unblock: "merged".to_string(),
        reached: false,
        progress: "in-progress; needs merged".to_string(),
    });
    let graph = PickGraph::new(
        vec![TaskId::new("T")],
        vec![PickTask::group("T", &["a", "c"]), parent, child],
    );
    let table = bongos_lanes_model::parse(
        "schema = 1\n[[kind]]\nname = \"build\"\ncount = 1\n[pipeline]\nenabled = true\n",
    )
    .unwrap();
    crate::read_modes::Loaded {
        graph,
        table,
        options: Default::default(),
    }
}

fn work_ahead_explain(
    pipelining: bool,
) -> impl Fn(&Records) -> BTreeMap<String, Vec<bongos_hosted_model::dispatch::WorkItem>> {
    hosted_explain(
        work_ahead_project(),
        tree(Vec::new()),
        Arc::new(std::sync::Mutex::new(Vec::new())),
        LanesState::default(),
        vec!["build".to_string()],
        Default::default(),
        HostedQueues::default(),
        pipelining,
    )
}

// A leaf that waits on a sibling in review is ready for its kind once pipelining is on, as a job
// of the kind would take it; a record another engine holds for it takes it out of the plan.
#[test]
fn the_pass_counts_a_work_ahead_child_as_ready_for_its_kind() {
    let records = Records::new();
    assert!(
        work_ahead_explain(false)(&records)["build"].is_empty(),
        "with pipelining off the child waits"
    );

    let items = work_ahead_explain(true)(&records);
    assert_eq!(items["build"].len(), 1, "the child is ready: {items:?}");

    let held = crate::remote_claims::WorkAheadClaim {
        parent: TaskId::new("a"),
        edge: "after".to_string(),
        engine: Some(EngineId::new("hosted-build-2").unwrap()),
        lane: Some(bongos_lanes_model::LaneId::new("build", 1)),
        runs_on: None,
        run: None,
    };
    let mut records = Records::new();
    records.insert(
        RecordKey::WorkAhead("c".to_string()),
        Stored {
            version: "v1".into(),
            body: toml::to_string(&held).unwrap(),
        },
    );
    assert!(
        work_ahead_explain(true)(&records)["build"].is_empty(),
        "another engine's lane works the child ahead"
    );

    let free = held.released();
    records.insert(
        RecordKey::WorkAhead("c".to_string()),
        Stored {
            version: "v2".into(),
            body: toml::to_string(&free).unwrap(),
        },
    );
    assert_eq!(
        work_ahead_explain(true)(&records)["build"].len(),
        1,
        "a released record leaves the child ready"
    );
}

fn view_of(
    task: &str,
    run: &str,
    cap: u32,
    lane: &str,
    at: Option<u64>,
) -> crate::github_host::HostedView {
    crate::github_host::HostedView {
        caps: vec![crate::lanes_rows::CapUsage {
            name: "total".into(),
            live: 1,
            cap,
        }],
        held: vec![(task.into(), crate::remote_claims::TaskClaim::default())],
        runs: [(
            run.to_string(),
            (
                "github".to_string(),
                Some(format!("https://example.invalid/runs/{run}")),
            ),
        )]
        .into(),
        progress: vec![(
            bongos_lanes_model::LaneId::new(lane, 1),
            bongos_lanes_model::Progress::default(),
        )],
        provenance: at.map(|at| bongos_project_repo_model::authority::Provenance::Remote { at }),
        ..crate::github_host::HostedView::default()
    }
}

#[gpui::test]
fn two_projects_published_in_turn_each_read_their_own_view(cx: &mut TestAppContext) {
    use crate::lanes_rows::{HostedCapUsage, HostedReadProvenance};
    use crate::remote_claims::{HeldTasks, HostedLaneProgress};
    cx.update(|cx| {
        crate::github_host::publish_hosted_view(
            "a",
            view_of("a-task", "1", 4, "build", Some(5)),
            cx,
        );
        crate::github_host::publish_hosted_view("b", view_of("b-task", "2", 8, "fix", None), cx);

        assert_eq!(HostedCapUsage::get("a", cx)[0].cap, 4);
        assert_eq!(HostedCapUsage::get("b", cx)[0].cap, 8);
        assert_eq!(
            HostedReadProvenance::get("a", cx),
            bongos_project_repo_model::authority::Provenance::Remote { at: 5 }
        );
        assert_eq!(
            HostedReadProvenance::get("b", cx),
            bongos_project_repo_model::authority::Provenance::Live
        );
        assert_eq!(HeldTasks::get("a", cx)[0].0, "a-task");
        assert_eq!(HeldTasks::get("b", cx)[0].0, "b-task");
        assert_eq!(
            HostedLaneProgress::get("a", cx)[0].0,
            bongos_lanes_model::LaneId::new("build", 1)
        );
        assert_eq!(
            HostedLaneProgress::get("b", cx)[0].0,
            bongos_lanes_model::LaneId::new("fix", 1)
        );
        let all: Vec<String> = HeldTasks::held_all(cx)
            .into_iter()
            .map(|(t, _)| t)
            .collect();
        assert_eq!(all, ["a-task", "b-task"]);

        // The Runs panel lists both projects' runs.
        let infos = cx.global::<bongos_workflow::runs_panel::HostedRunInfos>();
        assert!(infos.0.contains_key("1") && infos.0.contains_key("2"));

        // One publish replaces one project's entry only.
        crate::github_host::publish_hosted_view("a", crate::github_host::HostedView::default(), cx);
        assert!(HostedCapUsage::get("a", cx).is_empty());
        assert_eq!(HostedCapUsage::get("b", cx)[0].cap, 8);
        let infos = cx.global::<bongos_workflow::runs_panel::HostedRunInfos>();
        assert!(!infos.0.contains_key("1") && infos.0.contains_key("2"));
    });
}

#[gpui::test]
fn a_project_never_published_reads_empty_and_live(cx: &mut TestAppContext) {
    use crate::lanes_rows::{HostedCapUsage, HostedReadProvenance};
    cx.update(|cx| {
        assert!(HostedCapUsage::get("none", cx).is_empty());
        assert_eq!(
            HostedReadProvenance::get("none", cx),
            bongos_project_repo_model::authority::Provenance::Live
        );
        crate::github_host::publish_hosted_view("a", view_of("t", "1", 4, "build", Some(5)), cx);
        assert!(HostedCapUsage::get("none", cx).is_empty());
        assert_eq!(
            HostedReadProvenance::get("none", cx),
            bongos_project_repo_model::authority::Provenance::Live
        );
        assert!(crate::remote_claims::HeldTasks::get("none", cx).is_empty());
        assert!(crate::dry_run::HostedWaits::get("none", cx).is_empty());
    });
}
