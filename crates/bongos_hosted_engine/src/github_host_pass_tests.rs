//! The `github` host verbs over a real project repository in a temporary directory: the dispatch
//! reads (profiles, workflow hashes and watcher files at a commit) and the watchers, health and
//! merged steps of the pass, with `task_facts`.
use crate::pass_seams::{HostWatch, health_step, watchers_step};

use std::sync::Arc;

use bongos_forge::{CallOptions, FakeForge, RepoRef};
use bongos_hosted::dispatch::{
    DISPATCHER_ENGINE, PASS_RECORD, PassRecord, PassStore, PassWrite, Records, SeamInput,
    SeamReport, Stored,
};
use bongos_hosted_model::HostedSettings;
use bongos_lanes_model::{LanesState, TaskId, TaskState};
use bongos_project_repo::SharedState as _;
use bongos_project_repo_model::authority::RecordKey;
use bongos_work_engine::pr_watch::Verdict;
use bongos_work_model::fixtures::{after, done, file_mut, group, id_of, pr_ship, tree};
use bongos_work_model::store::WorkTree;
use bongos_work_model::{Extra, ResultKind, ResultState, TaskResult, UnblockPoint};
use futures::executor::block_on;
use tempfile::TempDir;

use crate::pass_queues::{HostedQueues, graph_with_verdicts, hosted_explain};
use crate::plan::{profiles_at, project_workflow_hashes};
use crate::test_support::hosted::{
    GITHUB_AUTHORITY, NoStore, RecordingTriggers, main_commit, project, silent_lane,
};
use bongos_lanes::github_host::{
    PassWatchRules, task_facts, watcher_files_at, with_record_results,
};
use bongos_lanes::test_support::FakeRemote;
use bongos_pools::hosted_pass::PassHolds;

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
fn merge_waiting_project() -> (bongos_lanes::read_modes::Loaded, WorkTree) {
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
    let live = bongos_lanes::live_facts_on_disk(&tree);
    let graph = bongos_lanes_model::from_work_tree(&tree, "p", &live).unwrap();
    let table =
        bongos_lanes_model::parse("schema = 1\n[[kind]]\nname = \"build\"\ncount = 1\n").unwrap();
    let loaded = bongos_lanes::read_modes::Loaded {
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
    let live = bongos_lanes::live_facts_on_disk(&tree);
    loaded.graph = bongos_lanes_model::from_work_tree(&tree, "p", &live).unwrap();
    assert!(bongos_work_engine::pr_watch::watched(&tree).is_empty());
    let a = id_of(&tree, "a");
    let b = TaskId::new(id_of(&tree, "b"));

    let record = bongos_lanes::remote_claims::TaskClaim {
        result: Some(bongos_lanes::remote_claims::ClaimResult {
            kind: ResultKind::Pr,
            url: Some(PR_A.to_string()),
            state: Some(ResultState::Open),
            landed: None,
        }),
        ..Default::default()
    };
    let body = toml::to_string(&record).unwrap();
    let key = RecordKey::Task(a.clone());
    let results = bongos_lanes::remote_claims::record_results([(&key, body.as_str())]);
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
    let live = bongos_lanes::live_facts_on_disk(&tree);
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
