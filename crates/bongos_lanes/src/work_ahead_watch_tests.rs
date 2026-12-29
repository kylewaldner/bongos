//! The work-ahead watcher over a fake parent source (scripted tips, a wake the test fires) and
//! fake runs, on an injected clock. Each test that merges makes its own git repository in a
//! unique temporary directory, whose `main` is the base, `parent` the parent's branch and `child`
//! the child's; git reads no user or system configuration.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeSet, VecDeque};
use std::ops::Not as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use anyhow::anyhow;
use bongos_confine::safe_git::SafeGit;
use bongos_forge::{CallOptions, FakeForge, Forge as _, RepoRef};
use bongos_lanes_model::{LaneId, ParentChange, TaskId, WorkAheadRecord, WorkAheadState};
use bongos_project_repo::StateWriter;
use bongos_workflow::work_ahead_hook::{self, MARKER_FILE, Marker};
use bongos_workflow_model::record::Event;
use futures::channel::oneshot;
use gpui::{App, Subscription, Task, TestAppContext};
use tempfile::TempDir;

use crate::store::{put_work_ahead, read_work_ahead};
use crate::test_support::writer;
use crate::work_ahead_watch::{
    ChildPlaces, LocalRefs, ParentRef, ParentSource, Place, PushedBranch, RunPhase, Sha, TipFetch,
    WorkAheadWatch,
};

/// The injected clock: a pinned instant, in unix seconds.
const NOW: u64 = 1_800_000_000;

type Answer = Result<Option<Sha>, String>;

/// A parent source whose tips the test scripts, one per read, and whose wake the test fires.
#[derive(Default)]
struct FakeSource {
    answers: RefCell<VecDeque<Answer>>,
    /// Reads answered only when the test sends the answer.
    gated: RefCell<VecDeque<oneshot::Receiver<Answer>>>,
    reads: Cell<usize>,
    subscriptions: Cell<usize>,
    wake: RefCell<Option<Rc<dyn Fn(&mut App)>>>,
}

impl FakeSource {
    fn answer(&self, answer: Answer) {
        self.answers.borrow_mut().push_back(answer);
    }

    /// The next read waits for the answer sent on the returned sender.
    fn gate(&self) -> oneshot::Sender<Answer> {
        let (sender, receiver) = oneshot::channel();
        self.gated.borrow_mut().push_back(receiver);
        sender
    }

    /// A ref event: the wake the watcher subscribed with.
    fn fire(&self, cx: &mut App) {
        let wake = self.wake.borrow().clone();
        if let Some(wake) = wake {
            wake(cx);
        }
    }
}

impl ParentSource for Rc<FakeSource> {
    fn tip(&self, _parent: &ParentRef, cx: &mut App) -> Task<anyhow::Result<Option<Sha>>> {
        self.reads.set(self.reads.get() + 1);
        if let Some(receiver) = self.gated.borrow_mut().pop_front() {
            return cx.foreground_executor().spawn(async move {
                receiver
                    .await
                    .map_err(|_| anyhow!("no answer"))?
                    .map_err(|error| anyhow!(error))
            });
        }
        let answer = self
            .answers
            .borrow_mut()
            .pop_front()
            .unwrap_or_else(|| Err("no answer scripted".to_string()));
        Task::ready(answer.map_err(|error| anyhow!(error)))
    }

    fn changed(
        &self,
        _repositories: &BTreeSet<PathBuf>,
        wake: Rc<dyn Fn(&mut App)>,
        _cx: &mut App,
    ) -> Subscription {
        self.subscriptions.set(self.subscriptions.get() + 1);
        *self.wake.borrow_mut() = Some(wake);
        let this = self.clone();
        Subscription::new(move || {
            this.wake.borrow_mut().take();
        })
    }
}

/// The child's place and the run on it, as the test sets them; the halts it was asked for, of
/// which the first `refuse` fail.
struct FakePlaces {
    place: Place,
    phase: RefCell<RunPhase>,
    halts: RefCell<Vec<(String, String)>>,
    refuse: Cell<usize>,
    /// The children and reasons `rerun_after_merge` was called with.
    reruns: RefCell<Vec<(TaskId, String)>>,
    /// Where the child merges its landed parent's branch, once the parent is Done.
    landing: RefCell<Option<Place>>,
    /// The children and bases `land` was called with.
    landed: RefCell<Vec<(TaskId, String)>>,
    /// The forge `land` retargets the child's pull request (number 7) on.
    forge: FakeForge,
    /// How the parent changed, as the graph and run state would say.
    change: Cell<Option<ParentChange>>,
    /// The runs `pause` was called with.
    pauses: RefCell<Vec<String>>,
    /// How many of the next pauses fail.
    refuse_pause: Cell<usize>,
}

impl FakePlaces {
    fn new(place: Place, phase: RunPhase) -> Self {
        Self {
            place,
            phase: RefCell::new(phase),
            halts: RefCell::new(Vec::new()),
            refuse: Cell::new(0),
            reruns: RefCell::default(),
            change: Cell::new(None),
            pauses: RefCell::default(),
            refuse_pause: Cell::new(0),
            landing: RefCell::default(),
            landed: RefCell::default(),
            forge: FakeForge::default(),
        }
    }
}

impl ChildPlaces for Rc<FakePlaces> {
    fn place(&self, _record: &WorkAheadRecord, _cx: &App) -> Option<Place> {
        Some(self.place.clone())
    }

    fn phase(&self, _record: &WorkAheadRecord, _cx: &App) -> RunPhase {
        self.phase.borrow().clone()
    }

    fn halt(&self, run: &str, reason: &str, _cx: &mut App) -> Result<(), String> {
        self.halts
            .borrow_mut()
            .push((run.to_string(), reason.to_string()));
        if self.refuse.get() > 0 {
            self.refuse.set(self.refuse.get() - 1);
            return Err("the run is busy".to_string());
        }
        Ok(())
    }

    fn rerun_after_merge(&self, child: &TaskId, reason: &str, _cx: &mut App) {
        self.reruns
            .borrow_mut()
            .push((child.clone(), reason.to_string()));
    }

    fn landing_place(&self, _record: &WorkAheadRecord, _cx: &App) -> Option<Place> {
        self.landing.borrow().clone()
    }

    fn land(&self, child: &TaskId, base: &str, _cx: &mut App) -> Result<(), String> {
        self.landed
            .borrow_mut()
            .push((child.clone(), base.to_string()));
        let repo = RepoRef::parse("acme/widgets").unwrap();
        self.forge
            .pr_set_base(&CallOptions::default(), &repo, 7, base)
            .map_err(|error| error.to_string())
    }

    fn parent_change(&self, _record: &WorkAheadRecord, _cx: &App) -> Option<ParentChange> {
        self.change.get()
    }

    fn pause(&self, run: &str, _cx: &mut App) -> Result<(), String> {
        self.pauses.borrow_mut().push(run.to_string());
        if self.refuse_pause.get() > 0 {
            self.refuse_pause.set(self.refuse_pause.get() - 1);
            return Err("the run is busy".to_string());
        }
        Ok(())
    }
}

/// A repository whose `main` holds `a.txt`; `parent` and `child` start at `main`'s commit. The
/// main checkout stays on `main`.
struct Fixture {
    temp: TempDir,
    repo: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().expect("temporary directory");
        let root = temp.path().canonicalize().unwrap();
        let repo = root.join("repo");
        std::fs::create_dir_all(&repo).unwrap();
        let fixture = Self { temp, repo };
        fixture.git(&fixture.repo, &["init", "--quiet", "-b", "main"]);
        fixture.commit_file(&fixture.repo, "a.txt", "a\n", "base");
        fixture.git(&fixture.repo, &["branch", "parent"]);
        fixture.git(&fixture.repo, &["branch", "child"]);
        fixture
    }

    fn root(&self) -> PathBuf {
        self.temp.path().canonicalize().unwrap()
    }

    fn envs(&self) -> [(&'static str, PathBuf); 6] {
        let home = self.root();
        [
            ("GIT_CONFIG_GLOBAL", PathBuf::from("/dev/null")),
            ("GIT_CONFIG_NOSYSTEM", PathBuf::from("1")),
            ("HOME", home.clone()),
            ("XDG_CONFIG_HOME", home.join(".config")),
            ("GIT_AUTHOR_DATE", PathBuf::from("2000-01-01T00:00:00Z")),
            ("GIT_COMMITTER_DATE", PathBuf::from("2000-01-01T00:00:00Z")),
        ]
    }

    /// The git the watcher runs: isolated like [`Fixture::git`], with an identity.
    fn safe_git(&self) -> SafeGit {
        let mut git = SafeGit::without_work_tree(self.repo.join(".git"));
        for (key, value) in self.envs() {
            git = git.env(key, value);
        }
        for (key, value) in [
            ("GIT_AUTHOR_NAME", "Test"),
            ("GIT_AUTHOR_EMAIL", "test@example.com"),
            ("GIT_COMMITTER_NAME", "Test"),
            ("GIT_COMMITTER_EMAIL", "test@example.com"),
        ] {
            git = git.env(key, value);
        }
        git
    }

    /// Runs git in `dir`, which must succeed; its trimmed output.
    // Blocking is fine here: the fixtures are made before, or between, the steps of a test.
    #[allow(clippy::disallowed_methods)]
    fn git(&self, dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .current_dir(dir)
            .envs(self.envs())
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
            .args(args)
            .output()
            .expect("git runs");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn commit_file(&self, dir: &Path, name: &str, contents: &str, message: &str) -> String {
        std::fs::write(dir.join(name), contents).unwrap();
        self.git(dir, &["add", name]);
        self.git(dir, &["commit", "--quiet", "-m", message]);
        self.git(dir, &["rev-parse", "HEAD"])
    }

    /// Commits `name` with `contents` on `branch` without checking it out.
    fn commit_on(&self, branch: &str, name: &str, contents: &str) -> String {
        let scratch = self.root().join(format!("scratch-{branch}"));
        let path = scratch.to_str().unwrap();
        self.git(&self.repo, &["worktree", "add", "--quiet", path, branch]);
        let tip = self.commit_file(&scratch, name, contents, &format!("{branch}: {name}"));
        self.git(&self.repo, &["worktree", "remove", "--force", path]);
        tip
    }

    /// Commits nothing but a message on `branch`, which changes no file.
    fn empty_commit_on(&self, branch: &str) -> String {
        let scratch = self.root().join(format!("scratch-{branch}"));
        let path = scratch.to_str().unwrap();
        self.git(&self.repo, &["worktree", "add", "--quiet", path, branch]);
        self.git(
            &scratch,
            &[
                "commit",
                "--quiet",
                "--allow-empty",
                "-m",
                "nothing changed",
            ],
        );
        let tip = self.git(&scratch, &["rev-parse", "HEAD"]);
        self.git(&self.repo, &["worktree", "remove", "--force", path]);
        tip
    }

    /// A run worktree on the new branch `branch`, cut from `child`.
    fn run_tree(&self, branch: &str) -> PathBuf {
        let tree = self.root().join(format!("tree-{branch}"));
        self.git(
            &self.repo,
            &[
                "worktree",
                "add",
                "--quiet",
                "-b",
                branch,
                tree.to_str().unwrap(),
                "child",
            ],
        );
        tree
    }

    fn tip_of(&self, branch: &str) -> String {
        self.git(&self.repo, &["rev-parse", branch])
    }

    /// Whether `branch` holds `commit`.
    #[allow(clippy::disallowed_methods)]
    fn holds(&self, branch: &str, commit: &str) -> bool {
        Command::new("git")
            .current_dir(&self.repo)
            .envs(self.envs())
            .args(["merge-base", "--is-ancestor", commit, branch])
            .status()
            .expect("git runs")
            .success()
    }

    /// The place of the child's last merge once its parent landed on `branch`.
    fn landing_on(&self, branch: &str) -> Place {
        let mut place = self.place();
        place.parent.branch = branch.to_string();
        place
    }

    fn place(&self) -> Place {
        Place {
            repository: self.repo.clone(),
            child_branch: "child".to_string(),
            parent: ParentRef {
                task: TaskId::new("P"),
                repository: self.repo.clone(),
                branch: "parent".to_string(),
            },
        }
    }
}

/// The record of child `C` worked ahead of `P`, held by `run` on lane `build-1` when given.
fn record(run: Option<&str>) -> WorkAheadRecord {
    WorkAheadRecord {
        child: TaskId::new("C"),
        parent: TaskId::new("P"),
        edge: "after".to_string(),
        state: WorkAheadState::Active,
        lane: run.map(|_| LaneId::new("build", 1)),
        run_id: run.map(str::to_string),
        pending_merge: None,
        merged_tip: None,
        changed: Vec::new(),
        engine: None,
        accepted: None,
    }
}

fn put(writer: &StateWriter, record: &WorkAheadRecord) {
    writer.transact(|tx| put_work_ahead(tx, record)).unwrap();
}

fn stored(writer: &StateWriter) -> WorkAheadRecord {
    writer
        .read(read_work_ahead)
        .unwrap()
        .remove(&TaskId::new("C"))
        .expect("the record of C")
}

struct Harness {
    watch: Rc<WorkAheadWatch>,
    source: Rc<FakeSource>,
    places: Rc<FakePlaces>,
}

fn harness(fixture: &Fixture, writer: Arc<StateWriter>, phase: RunPhase) -> Harness {
    let source = Rc::new(FakeSource::default());
    let places = Rc::new(FakePlaces::new(fixture.place(), phase));
    let watch = WorkAheadWatch::new(
        writer,
        Rc::new(source.clone()),
        Rc::new(places.clone()),
        fixture.safe_git(),
        Rc::new(|| NOW),
    );
    Harness {
        watch,
        source,
        places,
    }
}

/// One evaluation, run to its end.
async fn wake(harness: &Harness, cx: &mut TestAppContext) {
    let evaluation = cx.update(|cx| harness.watch.wake(cx));
    evaluation.await;
    cx.run_until_parked();
}

fn boundary(tree: &Path, branch: &str) -> RunPhase {
    RunPhase::Boundary {
        run: "run-1".to_string(),
        worktree: tree.to_path_buf(),
        branch: branch.to_string(),
        attempt_dir: None,
    }
}

#[gpui::test]
async fn review_fix_on_parent_reaches_child_in_one_evaluation(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    put(&writer, &record(None));
    let harness = harness(&fixture, writer.clone(), RunPhase::Idle);

    let fix = fixture.commit_on("parent", "fix.txt", "review fix\n");
    harness.source.answer(Ok(Some(fix.clone())));
    // The fix lands as a ref change: one wake, one evaluation.
    cx.update(|cx| harness.watch.refresh(cx));
    cx.run_until_parked();

    assert_eq!(harness.source.reads.get(), 1);
    assert!(fixture.holds("child", &fix));
    let after = stored(&writer);
    assert_eq!(after.merged_tip.as_deref(), Some(fix.as_str()));
    assert_eq!(after.pending_merge, None);
}

#[gpui::test]
async fn review_fix_reaches_running_node_through_its_hook(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    put(&writer, &record(Some("run-1")));
    let tree = fixture.run_tree("run-1");
    let attempt = fixture.root().join("run").join("attempts").join("1");
    let try_dir = attempt.join("nodes").join("build").join("1-1");
    std::fs::create_dir_all(&try_dir).unwrap();
    std::fs::write(attempt.join("events.jsonl"), "").unwrap();
    let harness = harness(
        &fixture,
        writer.clone(),
        RunPhase::MidNode {
            run: "run-1".to_string(),
            worktree: tree.clone(),
            branch: "run-1".to_string(),
            attempt_dir: Some(attempt.clone()),
            try_dir: try_dir.clone(),
        },
    );

    let fix = fixture.commit_on("parent", "fix.txt", "review fix\n");
    harness.source.answer(Ok(Some(fix.clone())));
    wake(&harness, cx).await;

    // One evaluation hands the fix to the running node: a notice and the marker.
    let marker: Marker =
        serde_json::from_str(&std::fs::read_to_string(try_dir.join(MARKER_FILE)).unwrap()).unwrap();
    assert_eq!(marker.try_id, "1-1");
    assert_eq!(marker.n, 1);
    assert_eq!(marker.parent_tip, fix);
    assert_eq!(marker.since, NOW);
    assert!(marker.worktree.is_absolute());
    assert!(try_dir.join("notices").join("1.json").is_file());
    assert_eq!(
        stored(&writer)
            .pending_merge
            .and_then(|pending| pending.try_dir),
        Some(try_dir.clone())
    );

    // The node stops: its hook merges and tells the agent.
    let (_, told) = work_ahead_hook::answer(
        &try_dir,
        r#"{"hook_event_name":"Stop"}"#,
        NOW + 5,
        30,
        &fixture.safe_git(),
    );
    work_ahead_hook::mark_delivered(&try_dir, &told, NOW + 6);
    assert!(fixture.holds("run-1", &fix));

    *harness.places.phase.borrow_mut() = boundary(&tree, "run-1");
    harness.source.answer(Ok(Some(fix.clone())));
    wake(&harness, cx).await;

    let after = stored(&writer);
    assert_eq!(after.pending_merge, None);
    assert_eq!(after.merged_tip.as_deref(), Some(fix.as_str()));
    // The merge the hook made changed the child's tree: checks and review run again.
    assert_eq!(after.changed, vec!["fix.txt".to_string()]);
    assert_eq!(
        *harness.places.reruns.borrow(),
        vec![(
            TaskId::new("C"),
            "forward merge of P changed fix.txt".to_string()
        )]
    );
    let events: Vec<Event> = std::fs::read_to_string(attempt.join("events.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert!(
        matches!(
            &events[..],
            [
                Event::ForwardMerged { commits: 1, .. },
                Event::WorkAheadNotice { n: 1, .. },
            ]
        ),
        "{events:?}"
    );
}

/// Makes `a.txt` conflict: `child` and `parent` each add a line after the base's.
fn conflicting(fixture: &Fixture) -> String {
    fixture.commit_on("child", "a.txt", "a\nchild work\n");
    fixture.commit_on("parent", "a.txt", "a\nparent fix\n")
}

/// The conflict in `tree` resolved and committed by a fake agent, with `contents` as `a.txt`.
fn resolve(fixture: &Fixture, tree: &Path, contents: &str) {
    std::fs::write(tree.join("a.txt"), contents).unwrap();
    fixture.git(tree, &["add", "a.txt"]);
    fixture.git(tree, &["commit", "--quiet", "--no-edit"]);
}

/// A conflicted merge at a node boundary, then a node that resolves it with `contents` and ends.
async fn conflict_then_node(
    contents: &str,
    refuse: usize,
    cx: &mut TestAppContext,
) -> (Fixture, Harness, Arc<StateWriter>, TempDir, String) {
    let fixture = Fixture::new();
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    put(&writer, &record(Some("run-1")));
    let tip = conflicting(&fixture);
    let tree = fixture.run_tree("run-1");
    let harness = harness(&fixture, writer.clone(), boundary(&tree, "run-1"));
    harness.places.refuse.set(refuse);

    harness.source.answer(Ok(Some(tip.clone())));
    wake(&harness, cx).await;
    let pending = stored(&writer).pending_merge.expect("a pending merge");
    assert!(pending.in_tree);
    assert_eq!(pending.conflicts, vec!["a.txt".to_string()]);
    assert_eq!(pending.parent_sha, tip);

    // The next node runs, resolves the conflict and ends.
    *harness.places.phase.borrow_mut() = RunPhase::MidNode {
        run: "run-1".to_string(),
        worktree: tree.clone(),
        branch: "run-1".to_string(),
        attempt_dir: None,
        try_dir: fixture.root().join("try-2"),
    };
    harness.source.answer(Ok(Some(tip.clone())));
    wake(&harness, cx).await;
    resolve(&fixture, &tree, contents);
    *harness.places.phase.borrow_mut() = boundary(&tree, "run-1");
    harness.source.answer(Ok(Some(tip.clone())));
    wake(&harness, cx).await;
    (fixture, harness, writer, root, tip)
}

#[gpui::test]
async fn conflict_resolved_keeping_parent_lines_lets_the_run_continue(cx: &mut TestAppContext) {
    let (fixture, harness, writer, _root, tip) =
        conflict_then_node("a\nchild work\nparent fix\n", 0, cx).await;

    assert!(harness.places.halts.borrow().is_empty());
    let after = stored(&writer);
    assert_eq!(after.pending_merge, None);
    assert_eq!(after.merged_tip.as_deref(), Some(tip.as_str()));
    assert!(fixture.holds("run-1", &tip));
}

#[gpui::test]
async fn conflict_resolved_dropping_parent_lines_halts_the_run(cx: &mut TestAppContext) {
    let (_fixture, harness, writer, _root, _tip) =
        conflict_then_node("a\nchild work\n", 0, cx).await;

    assert_eq!(
        *harness.places.halts.borrow(),
        vec![(
            "run-1".to_string(),
            "forward merge conflict unresolved: a.txt".to_string()
        )]
    );
    // The conflict stays recorded; a later wake halts nothing more.
    assert!(
        stored(&writer)
            .pending_merge
            .is_some_and(|pending| pending.in_tree)
    );
    harness.source.answer(Ok(None));
    wake(&harness, cx).await;
    assert_eq!(harness.places.halts.borrow().len(), 1);
}

#[gpui::test]
async fn conflict_dropped_again_after_resume_halts_again(cx: &mut TestAppContext) {
    let (fixture, harness, _writer, _root, tip) =
        conflict_then_node("a\nchild work\n", 0, cx).await;
    assert_eq!(harness.places.halts.borrow().len(), 1);
    let tree = fixture.root().join("tree-run-1");

    // A person resumes the run; its next node ends with the parent's lines still dropped.
    *harness.places.phase.borrow_mut() = RunPhase::MidNode {
        run: "run-1".to_string(),
        worktree: tree.clone(),
        branch: "run-1".to_string(),
        attempt_dir: None,
        try_dir: fixture.root().join("try-3"),
    };
    harness.source.answer(Ok(Some(tip.clone())));
    wake(&harness, cx).await;
    assert_eq!(harness.places.halts.borrow().len(), 1);
    *harness.places.phase.borrow_mut() = boundary(&tree, "run-1");
    harness.source.answer(Ok(Some(tip.clone())));
    wake(&harness, cx).await;

    let reason = "forward merge conflict unresolved: a.txt".to_string();
    assert_eq!(
        *harness.places.halts.borrow(),
        vec![
            ("run-1".to_string(), reason.clone()),
            ("run-1".to_string(), reason)
        ]
    );
}

#[gpui::test]
async fn failed_halt_is_tried_again_at_the_next_wake(cx: &mut TestAppContext) {
    let (_fixture, harness, _writer, _root, tip) =
        conflict_then_node("a\nchild work\n", 1, cx).await;
    // The first halt was refused.
    assert_eq!(harness.places.halts.borrow().len(), 1);

    harness.source.answer(Ok(Some(tip.clone())));
    wake(&harness, cx).await;
    assert_eq!(harness.places.halts.borrow().len(), 2);

    // Made: a later wake halts nothing more.
    harness.source.answer(Ok(Some(tip)));
    wake(&harness, cx).await;
    assert_eq!(harness.places.halts.borrow().len(), 2);
}

#[gpui::test]
async fn boundary_conflict_notice_reaches_the_next_node(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    put(&writer, &record(Some("run-1")));
    let tip = conflicting(&fixture);
    let tree = fixture.run_tree("run-1");
    let attempt = fixture.root().join("run").join("attempts").join("1");
    std::fs::create_dir_all(&attempt).unwrap();
    std::fs::write(attempt.join("events.jsonl"), "").unwrap();
    let harness = harness(
        &fixture,
        writer.clone(),
        RunPhase::Boundary {
            run: "run-1".to_string(),
            worktree: tree.clone(),
            branch: "run-1".to_string(),
            attempt_dir: Some(attempt.clone()),
        },
    );

    // Merged between nodes: the conflict stays in the tree, its notice in the attempt.
    harness.source.answer(Ok(Some(tip.clone())));
    wake(&harness, cx).await;
    let boundary_notices = attempt.join("work-ahead").join("notices");
    assert!(boundary_notices.join("1.json").is_file());

    // The next node starts: its try gets the notice, which its hook tells the agent.
    let try_dir = attempt.join("nodes").join("build").join("2-1");
    std::fs::create_dir_all(&try_dir).unwrap();
    *harness.places.phase.borrow_mut() = RunPhase::MidNode {
        run: "run-1".to_string(),
        worktree: tree.clone(),
        branch: "run-1".to_string(),
        attempt_dir: Some(attempt.clone()),
        try_dir: try_dir.clone(),
    };
    harness.source.answer(Ok(Some(tip.clone())));
    wake(&harness, cx).await;
    assert!(try_dir.join("notices").join("1.json").is_file());
    assert!(boundary_notices.join("1.delivered").is_file());
    let (output, told) = work_ahead_hook::answer(
        &try_dir,
        r#"{"hook_event_name":"PreToolUse"}"#,
        NOW + 1,
        30,
        &fixture.safe_git(),
    );
    assert!(
        output.stdout.contains("Conflicted paths: a.txt"),
        "{}",
        output.stdout
    );
    assert_eq!(told, vec![1]);

    // Handed over once.
    harness.source.answer(Ok(Some(tip)));
    wake(&harness, cx).await;
    assert!(!try_dir.join("notices").join("2.json").exists());
    let events: Vec<Event> = std::fs::read_to_string(attempt.join("events.jsonl"))
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str(line).unwrap())
        .collect();
    assert!(
        matches!(
            &events[..],
            [
                Event::ForwardMerged { conflicts, .. },
                Event::WorkAheadNotice { n: 1, .. },
            ] if conflicts == &["a.txt".to_string()]
        ),
        "{events:?}"
    );
}

#[gpui::test]
async fn local_refs_read_a_branch_tip(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    let source = LocalRefs::new(fixture.safe_git(), None, Duration::from_secs(60));
    let parent = |repository: PathBuf, branch: &str| ParentRef {
        task: TaskId::new("P"),
        repository,
        branch: branch.to_string(),
    };
    let expected = fixture.git(&fixture.repo, &["rev-parse", "parent"]);

    let present = cx.update(|cx| source.tip(&parent(fixture.repo.clone(), "parent"), cx));
    assert_eq!(present.await.unwrap(), Some(expected));

    let missing = cx.update(|cx| source.tip(&parent(fixture.repo.clone(), "gone"), cx));
    assert_eq!(missing.await.unwrap(), None);

    let elsewhere = TempDir::new().unwrap();
    let not_a_checkout =
        cx.update(|cx| source.tip(&parent(elsewhere.path().to_path_buf(), "parent"), cx));
    assert!(not_a_checkout.await.is_err());
}

/// A runner's watcher over a fetch the test scripts: what `origin` has of the parent branch is
/// `origin`, and `fetches` counts the fetches made.
fn pushed(
    fixture: &Fixture,
    writer: Arc<StateWriter>,
    origin: &Rc<RefCell<Option<Sha>>>,
    fetches: &Rc<Cell<usize>>,
    poll: Duration,
) -> Rc<WorkAheadWatch> {
    let fetch: TipFetch = {
        let origin = origin.clone();
        let fetches = fetches.clone();
        Rc::new(move |_parent, _cx| {
            fetches.set(fetches.get() + 1);
            Task::ready(Ok(origin.borrow().clone()))
        })
    };
    let places = Rc::new(FakePlaces::new(fixture.place(), RunPhase::Idle));
    WorkAheadWatch::new(
        writer,
        Rc::new(PushedBranch::new(fetch, poll)),
        Rc::new(places),
        fixture.safe_git(),
        Rc::new(|| NOW),
    )
}

// On a runner nothing signals a push: the watcher fetches the parent's branch from origin once
// per poll interval, on the executor's clock, and a poll that sees a new tip merges it into the
// child. A poll that sees the same tip evaluates nothing.
#[gpui::test]
async fn a_parent_push_reaches_the_child_within_one_poll_on_a_runner(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    put(&writer, &record(None));
    let origin = Rc::new(RefCell::new(Some(
        fixture.git(&fixture.repo, &["rev-parse", "parent"]),
    )));
    let fetches = Rc::new(Cell::new(0));
    let poll = Duration::from_secs(60);
    let watch = pushed(&fixture, writer.clone(), &origin, &fetches, poll);

    cx.update(|cx| watch.refresh(cx));
    cx.run_until_parked();
    assert_eq!(fetches.get(), 1, "the first evaluation reads the tip");

    // The parent's job pushes a review fix.
    let fix = fixture.commit_on("parent", "fix.txt", "review fix\n");
    *origin.borrow_mut() = Some(fix.clone());
    cx.executor().advance_clock(poll - Duration::from_secs(1));
    cx.run_until_parked();
    assert!(!fixture.holds("child", &fix), "no poll has come yet");

    cx.executor().advance_clock(Duration::from_secs(1));
    cx.run_until_parked();
    assert!(fixture.holds("child", &fix), "the poll merged the push");
    assert_eq!(stored(&writer).merged_tip.as_deref(), Some(fix.as_str()));
    assert_eq!(fetches.get(), 3, "one poll, one evaluation");

    // A poll that sees the tip it saw wakes nothing.
    cx.executor().advance_clock(poll);
    cx.run_until_parked();
    assert_eq!(
        fetches.get(),
        4,
        "the poll fetched and nothing was evaluated"
    );
    assert_eq!(stored(&writer).merged_tip.as_deref(), Some(fix.as_str()));
}

#[gpui::test]
async fn pending_merge_survives_a_restart_and_the_next_job_applies_it(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let root = TempDir::new().unwrap();
    let tip = fixture.commit_on("parent", "fix.txt", "review fix\n");
    // The child's checkout has uncommitted work: the merge waits.
    let checkout = fixture.root().join("checkout");
    fixture.git(
        &fixture.repo,
        &[
            "worktree",
            "add",
            "--quiet",
            checkout.to_str().unwrap(),
            "child",
        ],
    );
    std::fs::write(checkout.join("wip.txt"), "unsaved\n").unwrap();
    {
        let writer = writer(&root);
        put(&writer, &record(None));
        let harness = harness(&fixture, writer.clone(), RunPhase::Idle);
        harness.source.answer(Ok(Some(tip.clone())));
        wake(&harness, cx).await;
        let pending = stored(&writer).pending_merge.expect("a pending merge");
        assert_eq!(pending.parent_sha, tip);
        assert!(!fixture.holds("child", &tip));
    }

    // A restart: the store is opened again, and a new watcher made.
    let writer = writer(&root);
    let mut held = stored(&writer);
    let pending = held
        .pending_merge
        .clone()
        .expect("the pending merge survived");
    assert_eq!(pending.parent_sha, tip);
    held.lane = Some(LaneId::new("build", 1));
    held.run_id = Some("run-2".to_string());
    put(&writer, &held);
    let tree = fixture.run_tree("run-2");
    let harness = harness(&fixture, writer.clone(), boundary(&tree, "run-2"));
    // Even with the parent's tip unreadable, the next job applies the pending merge.
    harness
        .source
        .answer(Err("the remote is unreachable".to_string()));
    wake(&harness, cx).await;

    assert!(fixture.holds("run-2", &tip));
    let after = stored(&writer);
    assert_eq!(after.pending_merge, None);
    assert_eq!(after.merged_tip.as_deref(), Some(tip.as_str()));
}

#[gpui::test]
async fn failed_tip_read_retries_at_the_next_wake(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    put(&writer, &record(None));
    let harness = harness(&fixture, writer.clone(), RunPhase::Idle);
    let tip = fixture.commit_on("parent", "fix.txt", "review fix\n");

    // The first look reads the tip, and the read fails: nothing changes.
    harness.source.answer(Err("git failed".to_string()));
    cx.update(|cx| harness.watch.refresh(cx));
    cx.run_until_parked();
    assert_eq!(harness.source.reads.get(), 1);
    assert_eq!(stored(&writer), record(None));
    assert!(!fixture.holds("child", &tip));

    // The next wake (a ref event) reads it again and merges.
    harness.source.answer(Ok(Some(tip.clone())));
    cx.update(|cx| harness.source.fire(cx));
    cx.run_until_parked();
    assert_eq!(harness.source.reads.get(), 2);
    assert!(fixture.holds("child", &tip));
    assert_eq!(stored(&writer).merged_tip.as_deref(), Some(tip.as_str()));
}

#[gpui::test]
async fn empty_state_subscribes_to_nothing(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    let harness = harness(&fixture, writer.clone(), RunPhase::Idle);

    cx.update(|cx| harness.watch.refresh(cx));
    wake(&harness, cx).await;
    assert_eq!(harness.source.subscriptions.get(), 0);
    assert!(!harness.watch.is_subscribed());
    assert_eq!(harness.source.reads.get(), 0);
    assert!(writer.read(read_work_ahead).unwrap().is_empty());

    // A record is what subscribes it.
    put(&writer, &record(None));
    harness.source.answer(Ok(None));
    cx.update(|cx| harness.watch.refresh(cx));
    cx.run_until_parked();
    assert_eq!(harness.source.subscriptions.get(), 1);
    assert!(harness.watch.is_subscribed());
}

#[gpui::test]
async fn one_merge_per_child_at_a_time(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    put(&writer, &record(None));
    let harness = harness(&fixture, writer.clone(), RunPhase::Idle);
    let tip = fixture.commit_on("parent", "fix.txt", "review fix\n");

    let gate = harness.source.gate();
    let first = cx.update(|cx| harness.watch.wake(cx));
    cx.run_until_parked();
    assert_eq!(harness.source.reads.get(), 1);
    assert_eq!(
        harness.watch.in_flight(),
        BTreeSet::from([TaskId::new("C")])
    );

    // Woken again while its merge is in flight: no second merge starts.
    let second = cx.update(|cx| harness.watch.wake(cx));
    cx.run_until_parked();
    assert_eq!(harness.source.reads.get(), 1);
    second.await;

    // Once the first is done the child is evaluated again, once, and finds it merged.
    harness.source.answer(Ok(Some(tip.clone())));
    gate.send(Ok(Some(tip.clone()))).unwrap();
    first.await;
    cx.run_until_parked();
    assert_eq!(harness.source.reads.get(), 2);
    assert!(harness.watch.in_flight().is_empty());
    assert!(fixture.holds("child", &tip));
    let merges = fixture.git(&fixture.repo, &["rev-list", "--merges", "--count", "child"]);
    assert_eq!(merges, "1");
    assert_eq!(stored(&writer).merged_tip.as_deref(), Some(tip.as_str()));
}

#[gpui::test]
async fn a_forward_merge_that_changes_files_reruns_checks_and_review(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    put(&writer, &record(None));
    let harness = harness(&fixture, writer.clone(), RunPhase::Idle);

    let fix = fixture.commit_on("parent", "fix.txt", "review fix\n");
    harness.source.answer(Ok(Some(fix)));
    wake(&harness, cx).await;

    assert_eq!(
        *harness.places.reruns.borrow(),
        vec![(
            TaskId::new("C"),
            "forward merge of P changed fix.txt".to_string()
        )]
    );
    assert_eq!(stored(&writer).changed, vec!["fix.txt".to_string()]);
}

#[gpui::test]
async fn a_forward_merge_that_leaves_the_tree_equal_reruns_nothing(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    put(&writer, &record(None));
    let harness = harness(&fixture, writer.clone(), RunPhase::Idle);

    let tip = fixture.empty_commit_on("parent");
    harness.source.answer(Ok(Some(tip.clone())));
    wake(&harness, cx).await;

    assert!(fixture.holds("child", &tip), "the merge was made");
    assert!(harness.places.reruns.borrow().is_empty());
    assert!(stored(&writer).changed.is_empty());
}

// The parent is Done: the child merges the branch it landed on one last time, its pull request is
// retargeted to that branch and its record is gone, so nothing holds its ship back.
#[gpui::test]
async fn a_landed_parent_retargets_the_pull_request_and_ends_the_record(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    put(&writer, &record(None));
    let harness = harness(&fixture, writer.clone(), RunPhase::Idle);
    fixture.commit_on("child", "c.txt", "c\n");
    let landed = fixture.commit_file(&fixture.repo, "p.txt", "p\n", "landed");
    *harness.places.landing.borrow_mut() = Some(fixture.landing_on("main"));
    harness.source.answer(Ok(Some(landed.clone())));

    wake(&harness, cx).await;

    assert!(fixture.holds("child", &landed));
    assert_eq!(
        *harness.places.landed.borrow(),
        vec![(TaskId::new("C"), "main".to_string())]
    );
    assert_eq!(harness.places.forge.pr_base(7).as_deref(), Some("main"));
    assert!(
        writer
            .read(read_work_ahead)
            .unwrap()
            .contains_key(&TaskId::new("C"))
            .not(),
        "the record is deleted"
    );
}

// A leaf of a branch-owning group lands on the group's branch: that branch is merged, not the
// default branch.
#[gpui::test]
async fn a_group_leaf_merges_the_group_branch_when_its_parent_lands(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    put(&writer, &record(None));
    let harness = harness(&fixture, writer.clone(), RunPhase::Idle);
    fixture.git(&fixture.repo, &["branch", "group"]);
    let group = fixture.commit_on("group", "g.txt", "g\n");
    let default_tip = fixture.commit_file(&fixture.repo, "m.txt", "m\n", "default moved");
    *harness.places.landing.borrow_mut() = Some(fixture.landing_on("group"));
    harness.source.answer(Ok(Some(group.clone())));

    wake(&harness, cx).await;

    assert!(fixture.holds("child", &group));
    assert!(!fixture.holds("child", &default_tip));
    assert_eq!(
        *harness.places.landed.borrow(),
        vec![(TaskId::new("C"), "group".to_string())]
    );
    assert_eq!(harness.places.forge.pr_base(7).as_deref(), Some("group"));
    assert!(writer.read(read_work_ahead).unwrap().is_empty());
}

// The last merge conflicts: the conflict is handled as any forward merge's (kept pending on the
// record for the next job), and nothing is retargeted or deleted.
#[gpui::test]
async fn a_conflicting_landing_merge_keeps_the_record_and_the_base(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    put(&writer, &record(None));
    let harness = harness(&fixture, writer.clone(), RunPhase::Idle);
    let child = fixture.commit_on("child", "a.txt", "child\n");
    let landed = fixture.commit_file(&fixture.repo, "a.txt", "main\n", "landed");
    *harness.places.landing.borrow_mut() = Some(fixture.landing_on("main"));
    harness.source.answer(Ok(Some(landed.clone())));

    wake(&harness, cx).await;

    assert_eq!(fixture.git(&fixture.repo, &["rev-parse", "child"]), child);
    let after = stored(&writer);
    assert_eq!(
        after.pending_merge.map(|pending| pending.conflicts),
        Some(vec!["a.txt".to_string()])
    );
    assert!(harness.places.landed.borrow().is_empty());
    assert_eq!(harness.places.forge.pr_base(7), None);
}

// A landed (Done) parent did not change under its child: a squash merge whose commit does not
// descend from the parent tip the child held is no rewrite, and what the graph says of the parent
// is not asked. The child lands, nothing is paused.
#[gpui::test]
async fn a_landed_parent_is_not_a_changed_parent(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    let held = fixture.commit_on("parent", "p.txt", "p\n");
    fixture.git(&fixture.repo, &["branch", "-f", "child", "parent"]);
    let mut worked = record(None);
    worked.merged_tip = Some(held.clone());
    put(&writer, &worked);
    let harness = harness(&fixture, writer.clone(), RunPhase::Idle);
    // The parent's work squashed onto main: the same file, in a commit that is not the parent's.
    let landed = fixture.commit_file(&fixture.repo, "p.txt", "p\n", "squashed");
    assert!(!fixture.holds(&landed, &held));
    harness.places.change.set(Some(ParentChange::Halted));
    *harness.places.landing.borrow_mut() = Some(fixture.landing_on("main"));
    harness.source.answer(Ok(Some(landed.clone())));

    wake(&harness, cx).await;

    assert!(fixture.holds("child", &landed));
    assert!(harness.places.pauses.borrow().is_empty());
    assert_eq!(
        *harness.places.landed.borrow(),
        vec![(TaskId::new("C"), "main".to_string())]
    );
    assert!(writer.read(read_work_ahead).unwrap().is_empty());
}

fn history_of(writer: &StateWriter, id: &str) -> Vec<String> {
    writer
        .read(|read| read.task(id))
        .unwrap()
        .map(|record| {
            record
                .history
                .into_iter()
                .map(|entry| entry.event)
                .collect()
        })
        .unwrap_or_default()
}

fn changed_at_now(why: ParentChange) -> WorkAheadState {
    WorkAheadState::ParentChanged {
        why,
        since: crate::work_ahead_watch::rfc3339(NOW),
    }
}

// A halted, cancelled or split parent stops the forward merges: the record becomes ParentChanged
// with the cause, the parent's new work is not merged and the child's branch is left as it was.
#[gpui::test]
async fn a_halted_cancelled_or_split_parent_stops_the_forward_merges(cx: &mut TestAppContext) {
    for why in [
        ParentChange::Halted,
        ParentChange::Cancelled,
        ParentChange::Split,
    ] {
        let fixture = Fixture::new();
        let root = TempDir::new().unwrap();
        let writer = writer(&root);
        put(&writer, &record(None));
        let harness = harness(&fixture, writer.clone(), RunPhase::Idle);
        harness.places.change.set(Some(why));
        let child = fixture.git(&fixture.repo, &["rev-parse", "child"]);
        let tip = fixture.commit_on("parent", "fix.txt", "review fix\n");
        harness.source.answer(Ok(Some(tip.clone())));

        wake(&harness, cx).await;

        let after = stored(&writer);
        assert_eq!(after.state, changed_at_now(why), "{why:?}");
        assert!(!fixture.holds("child", &tip), "{why:?}: nothing merged");
        assert_eq!(fixture.git(&fixture.repo, &["rev-parse", "child"]), child);
        assert!(harness.places.pauses.borrow().is_empty(), "no run to pause");
        let history = history_of(&writer, "C");
        assert_eq!(
            history,
            [format!(
                "parent changed: P {why}; no forward merge or new job until a person resolves it"
            )]
        );

        // Later wakes leave it alone, whatever the parent does next.
        harness.places.change.set(None);
        let newer = fixture.commit_on("parent", "more.txt", "more\n");
        harness.source.answer(Ok(Some(newer.clone())));
        wake(&harness, cx).await;
        assert_eq!(stored(&writer).state, changed_at_now(why));
        assert!(!fixture.holds("child", &newer));
    }
}

// A parent whose new tip does not hold the tip the child merged was rewritten: no merge.
#[gpui::test]
async fn a_rewritten_parent_stops_the_forward_merges(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    let merged = fixture.commit_on("parent", "p.txt", "p\n");
    fixture.git(&fixture.repo, &["branch", "-f", "child", "parent"]);
    let mut held = record(None);
    held.merged_tip = Some(merged.clone());
    put(&writer, &held);
    let harness = harness(&fixture, writer.clone(), RunPhase::Idle);

    // A moved-on parent is merged as usual.
    let newer = fixture.commit_on("parent", "q.txt", "q\n");
    harness.source.answer(Ok(Some(newer.clone())));
    wake(&harness, cx).await;
    assert!(fixture.holds("child", &newer));
    assert!(stored(&writer).state.is_active());

    // A force-pushed parent that dropped what the child holds is not.
    fixture.git(&fixture.repo, &["branch", "-f", "parent", "main"]);
    let rewritten = fixture.commit_on("parent", "r.txt", "r\n");
    let child = fixture.git(&fixture.repo, &["rev-parse", "child"]);
    harness.source.answer(Ok(Some(rewritten.clone())));
    wake(&harness, cx).await;

    let after = stored(&writer);
    assert_eq!(after.state, changed_at_now(ParentChange::Rewritten));
    assert_eq!(after.merged_tip.as_deref(), Some(newer.as_str()));
    assert_eq!(fixture.git(&fixture.repo, &["rev-parse", "child"]), child);
}

// A live run on the child pauses at its next node boundary; its tree is not touched, and a merge
// handed to its running node is taken back.
#[gpui::test]
async fn a_parent_change_pauses_the_live_run_and_leaves_its_tree(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    let tree = fixture.run_tree("run-1");
    let try_dir = fixture.root().join("runs/r/attempts/1/nodes/build/1-1");
    std::fs::create_dir_all(&try_dir).unwrap();
    std::fs::write(try_dir.join(MARKER_FILE), "{}").unwrap();
    let mut held = record(Some("run-1"));
    held.pending_merge = Some(bongos_lanes_model::PendingMerge {
        parent_sha: "abc".to_string(),
        started_at: "then".to_string(),
        conflicts: Vec::new(),
        in_tree: false,
        try_dir: Some(try_dir.clone()),
    });
    put(&writer, &held);
    let harness = harness(&fixture, writer.clone(), boundary(&tree, "run-1"));
    harness.places.change.set(Some(ParentChange::Halted));
    let head = fixture.git(&tree, &["rev-parse", "HEAD"]);
    let tip = fixture.commit_on("parent", "fix.txt", "review fix\n");
    harness.source.answer(Ok(Some(tip.clone())));

    wake(&harness, cx).await;

    assert_eq!(*harness.places.pauses.borrow(), ["run-1"]);
    assert_eq!(stored(&writer).state, changed_at_now(ParentChange::Halted));
    assert_eq!(fixture.git(&tree, &["rev-parse", "HEAD"]), head);
    assert_eq!(fixture.git(&tree, &["status", "--porcelain"]), "");
    assert!(
        !try_dir.join(MARKER_FILE).exists(),
        "the handed merge is taken back"
    );
    let history = history_of(&writer, "C");
    assert_eq!(
        history.last().map(String::as_str),
        Some("run run-1 pauses at its next node boundary")
    );
}

// The record whose parent changed is persisted state: a restart reads it again, and the new
// watcher neither merges into it nor turns it back to active, until a person chooses.
#[gpui::test]
async fn a_parent_change_survives_a_restart_until_a_person_chooses(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let root = TempDir::new().unwrap();
    {
        let writer = writer(&root);
        put(&writer, &record(None));
        let harness = harness(&fixture, writer.clone(), RunPhase::Idle);
        harness.places.change.set(Some(ParentChange::Halted));
        harness.source.answer(Ok(Some(fixture.tip_of("parent"))));
        wake(&harness, cx).await;
        assert_eq!(stored(&writer).state, changed_at_now(ParentChange::Halted));
    }

    // A restart: the store is opened again, and the parent resumed meanwhile.
    let writer = writer(&root);
    assert_eq!(stored(&writer).state, changed_at_now(ParentChange::Halted));
    let harness = harness(&fixture, writer.clone(), RunPhase::Idle);
    let tip = fixture.commit_on("parent", "fix.txt", "review fix\n");
    harness.source.answer(Ok(Some(tip.clone())));
    cx.update(|cx| harness.watch.refresh(cx));
    cx.run_until_parked();
    wake(&harness, cx).await;
    assert_eq!(
        harness.source.reads.get(),
        0,
        "a changed record is not evaluated"
    );
    assert_eq!(stored(&writer).state, changed_at_now(ParentChange::Halted));
    assert!(!fixture.holds("child", &tip));

    // A person continues: the merges resume at once.
    crate::continue_on(
        &writer,
        &TaskId::new("C"),
        None,
        &[],
        "Ada",
        "2026-01-01T00:00:00Z",
    )
    .unwrap();
    cx.update(|cx| harness.watch.refresh(cx));
    cx.run_until_parked();
    assert!(fixture.holds("child", &tip));
    let after = stored(&writer);
    assert!(after.state.is_active());
    // The parent no longer shows the halt it was continued through: it is forgotten.
    assert_eq!(after.accepted, None);
}

// A halt a person continued through is not raised again while the parent still shows it.
#[gpui::test]
async fn a_continued_halt_is_not_raised_again(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    let mut held = record(None);
    held.accepted = Some(ParentChange::Halted);
    put(&writer, &held);
    let harness = harness(&fixture, writer.clone(), RunPhase::Idle);
    harness.places.change.set(Some(ParentChange::Halted));
    let tip = fixture.commit_on("parent", "fix.txt", "review fix\n");
    harness.source.answer(Ok(Some(tip.clone())));

    wake(&harness, cx).await;

    let after = stored(&writer);
    assert!(after.state.is_active());
    assert_eq!(after.accepted, Some(ParentChange::Halted));
    assert!(fixture.holds("child", &tip));

    // Another change is raised all the same.
    harness.places.change.set(Some(ParentChange::Split));
    let newer = fixture.commit_on("parent", "more.txt", "more\n");
    harness.source.answer(Ok(Some(newer.clone())));
    wake(&harness, cx).await;
    assert_eq!(stored(&writer).state, changed_at_now(ParentChange::Split));
    assert!(!fixture.holds("child", &newer));
}

// The pause goes to the live run of the phase, not the run the record last named; a pause that
// fails is tried again at the next wake while the record is ParentChanged, until it is made.
#[gpui::test]
async fn a_failed_pause_of_the_live_run_is_tried_again(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    let tree = fixture.run_tree("run-1");
    put(&writer, &record(Some("run-old")));
    let harness = harness(&fixture, writer.clone(), boundary(&tree, "run-1"));
    harness.places.change.set(Some(ParentChange::Halted));
    harness.places.refuse_pause.set(1);
    harness.source.answer(Ok(Some(fixture.tip_of("parent"))));

    wake(&harness, cx).await;
    assert_eq!(*harness.places.pauses.borrow(), ["run-1"]);
    assert_eq!(stored(&writer).state, changed_at_now(ParentChange::Halted));
    assert_eq!(
        history_of(&writer, "C").last().map(String::as_str),
        Some("pausing run run-1 failed: the run is busy; tried again at the next wake")
    );

    wake(&harness, cx).await;
    assert_eq!(*harness.places.pauses.borrow(), ["run-1", "run-1"]);
    assert_eq!(
        history_of(&writer, "C").last().map(String::as_str),
        Some("run run-1 pauses at its next node boundary")
    );

    // Made: later wakes pause nothing more.
    wake(&harness, cx).await;
    assert_eq!(harness.places.pauses.borrow().len(), 2);
    assert_eq!(
        harness.source.reads.get(),
        1,
        "a changed record is not evaluated"
    );
}

// A pause still owed is dropped once the run on the child is over.
#[gpui::test]
async fn a_failed_pause_is_dropped_once_the_run_is_over(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    let tree = fixture.run_tree("run-1");
    put(&writer, &record(Some("run-1")));
    let harness = harness(&fixture, writer.clone(), boundary(&tree, "run-1"));
    harness.places.change.set(Some(ParentChange::Cancelled));
    harness.places.refuse_pause.set(1);
    harness.source.answer(Ok(Some(fixture.tip_of("parent"))));
    wake(&harness, cx).await;
    assert_eq!(harness.places.pauses.borrow().len(), 1);

    *harness.places.phase.borrow_mut() = RunPhase::Idle;
    wake(&harness, cx).await;
    *harness.places.phase.borrow_mut() = boundary(&tree, "run-1");
    wake(&harness, cx).await;
    assert_eq!(harness.places.pauses.borrow().len(), 1);
}

// An evaluation that read the record before a person continued through the change does not
// write the change back over it: its write is dropped and the child evaluated again.
#[gpui::test]
async fn a_stale_evaluation_does_not_undo_a_continue(cx: &mut TestAppContext) {
    let fixture = Fixture::new();
    let root = TempDir::new().unwrap();
    let writer = writer(&root);
    put(&writer, &record(None));
    let harness = harness(&fixture, writer.clone(), RunPhase::Idle);
    harness.places.change.set(Some(ParentChange::Halted));
    let tip = fixture.commit_on("parent", "fix.txt", "review fix\n");

    let gate = harness.source.gate();
    let evaluation = cx.update(|cx| harness.watch.wake(cx));
    cx.run_until_parked();
    // While the tip is read, a person continues through the halt.
    let mut continued = record(None);
    continued.accepted = Some(ParentChange::Halted);
    put(&writer, &continued);
    harness.source.answer(Ok(Some(tip.clone())));
    gate.send(Ok(Some(tip.clone()))).unwrap();
    evaluation.await;
    cx.run_until_parked();

    let after = stored(&writer);
    assert!(after.state.is_active(), "{:?}", after.state);
    assert_eq!(after.accepted, Some(ParentChange::Halted));
    assert!(fixture.holds("child", &tip), "evaluated again, it merges");
    assert!(
        !history_of(&writer, "C")
            .iter()
            .any(|line| line.starts_with("parent changed")),
        "no parent change is recorded"
    );
}

// The real detection over a work tree: a cancelled parent, a split one, and a halt of its run or
// of the owner of its top-level task (the task under the project's top group, not that group).
#[test]
fn parent_change_reads_cancel_split_and_halt_from_the_work_tree() {
    use bongos_work_model::{Status, fixtures};

    use crate::work_ahead_watch::parent_change_in;

    let tree = fixtures::tree(vec![fixtures::group(
        "phase",
        vec![
            fixtures::pr_ship("parent"),
            fixtures::leaf("gone", Status::Cancelled),
            fixtures::group("split", vec![fixtures::pr_ship("sub")]),
        ],
    )]);
    let id = |slug: &str| TaskId::new(fixtures::id_of(&tree, slug));
    let never = |_: &str| false;
    let nobody = |_: &TaskId| false;
    let change = |parent: &TaskId, run: &dyn Fn(&str) -> bool, owner: &dyn Fn(&TaskId) -> bool| {
        parent_change_in(&tree, parent, run, owner)
    };

    assert_eq!(
        change(&id("gone"), &never, &nobody),
        Some(ParentChange::Cancelled)
    );
    assert_eq!(
        change(&id("split"), &never, &nobody),
        Some(ParentChange::Split)
    );
    assert_eq!(change(&id("parent"), &never, &nobody), None);
    assert_eq!(change(&TaskId::new("unknown"), &never, &nobody), None);

    let parent = id("parent");
    let run_halted = |task: &str| task == parent.0;
    assert_eq!(
        change(&parent, &run_halted, &nobody),
        Some(ParentChange::Halted)
    );

    let phase = id("phase");
    let phase_halted = |top: &TaskId| *top == phase;
    assert_eq!(
        change(&parent, &never, &phase_halted),
        Some(ParentChange::Halted)
    );
    let project = id("p");
    let project_halted = |top: &TaskId| *top == project;
    assert_eq!(change(&parent, &never, &project_halted), None);
}
