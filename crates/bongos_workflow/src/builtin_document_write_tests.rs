//! Tests of the `document-write` built-in: a fake document sink that lands each change once by its
//! change id, a documents view built in a unique temporary directory from an in-memory source, and
//! the app's side of the built-in driven by hand (no sleeps: every wait is on a channel or on the
//! try ending).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender};
use std::sync::{Arc, Mutex};

use bongos_project_repo_model::documents::{DocumentFolder, TaskFolder};
use bongos_workflow_model::definition::parse;
use bongos_workflow_model::{Failure, FailureReason, Limits, NodeKey, RunState};
use gpui::{App, Task, TestAppContext};
use serde_json::Value;
use tempfile::TempDir;

use crate::builtin_document_write::DOCUMENT_WRITE_USE;
use crate::builtin_document_write::{DocumentWriteNode, LandJob, Recovered, fill_attempt, handle};
use crate::builtin_nodes::{BuiltinNode, BuiltinNodes, BuiltinStart};
use crate::present::documents_view::{MaterializedView, materialize, remove_view};
use crate::project_writes::{
    DocumentReceipt, DocumentRefusal, DocumentSink, DocumentWrite, DocumentWriteState,
    DocumentsSource, FolderFile, change_id, clear_document_sink, set_document_sink,
};
use crate::runtime::fake::FakeRunner;
use crate::runtime::{RunBinding, RunSetup, RunSpec, Runtime};
use crate::worktrees::{RunWorktree, TaskCheckout};

const RUN: &str = "01890a5d-ac96-774b-bcce-b30200000099";

struct EmptySource;

impl DocumentsSource for EmptySource {
    fn main_commit(&self) -> Result<String, String> {
        Ok("c1".to_string())
    }

    fn read_folder(&self, _: &str, _: &TaskFolder) -> Result<Vec<FolderFile>, String> {
        Ok(Vec::new())
    }
}

/// Lands each change id once; a second write of the same change returns its receipt.
#[derive(Default)]
struct FakeSink {
    requests: Mutex<Vec<DocumentWrite>>,
    landed: Mutex<BTreeMap<String, DocumentReceipt>>,
    states: Mutex<BTreeMap<String, DocumentWriteState>>,
    paths: Mutex<Vec<String>>,
    conflict: Mutex<bool>,
    refusal: Mutex<Option<DocumentRefusal>>,
}

impl DocumentSink for FakeSink {
    fn write(
        &self,
        request: DocumentWrite,
        _: &mut App,
    ) -> Task<Result<DocumentReceipt, DocumentRefusal>> {
        let id = request.change_id();
        self.requests.lock().unwrap().push(request.clone());
        if let Some(refusal) = self.refusal.lock().unwrap().clone() {
            return Task::ready(Err(refusal));
        }
        if *self.conflict.lock().unwrap() {
            return Task::ready(Err(DocumentRefusal::Conflict {
                path: request.path.repo_path(),
            }));
        }
        let mut landed = self.landed.lock().unwrap();
        if let Some(receipt) = landed.get(&id) {
            return Task::ready(Ok(receipt.clone()));
        }
        let mut paths = self.paths.lock().unwrap();
        let repo_path = request.path.repo_path();
        let receipt = DocumentReceipt {
            path: repo_path.clone(),
            commit: format!("c{}", landed.len() + 2),
            replaced: paths.contains(&repo_path),
        };
        paths.push(repo_path);
        landed.insert(id, receipt.clone());
        Task::ready(Ok(receipt))
    }

    fn state(&self, change_id: &str, _: &mut App) -> Task<DocumentWriteState> {
        let state = self.states.lock().unwrap().get(change_id).copied();
        Task::ready(state.unwrap_or(DocumentWriteState::Unknown))
    }
}

struct Unlock(PathBuf);

impl Drop for Unlock {
    fn drop(&mut self) {
        remove_view(&self.0);
    }
}

struct World {
    _temp: TempDir,
    _unlock: Unlock,
    run_dir: PathBuf,
    tree: PathBuf,
    node: DocumentWriteNode,
    jobs: Receiver<LandJob>,
    job_sender: Sender<LandJob>,
    sink: Arc<FakeSink>,
    recovered: Recovered,
}

impl World {
    /// A run whose task is `tasks/a/tasks/b` (in the group `tasks/a`), or `tasks/a` with no group.
    fn new(cx: &mut TestAppContext, task_folder: &str) -> Self {
        Self::with_children(cx, task_folder, false)
    }

    fn with_children(cx: &mut TestAppContext, task_folder: &str, has_children: bool) -> Self {
        let temp = TempDir::new().unwrap();
        let base = std::fs::canonicalize(temp.path()).unwrap();
        let run_dir = base.join("run");
        let tree = run_dir.join("tree");
        std::fs::create_dir_all(&tree).unwrap();
        std::fs::create_dir_all(base.join("outside")).unwrap();
        materialize(
            &run_dir,
            std::slice::from_ref(&tree),
            &EmptySource,
            &TaskFolder::new(task_folder).unwrap(),
            has_children,
        )
        .expect("a view");
        let (sender, jobs) = std::sync::mpsc::channel::<LandJob>();
        let job_sender = sender.clone();
        let sender: Mutex<Sender<LandJob>> = Mutex::new(sender);
        let node = DocumentWriteNode::new(Arc::new(move |job| {
            sender.lock().unwrap().send(job).ok();
        }));
        let sink = Arc::new(FakeSink::default());
        let set = sink.clone();
        cx.update(|cx| set_document_sink(set as Arc<dyn DocumentSink>, cx));
        Self {
            _unlock: Unlock(run_dir.clone()),
            _temp: temp,
            run_dir,
            tree,
            node,
            jobs,
            job_sender,
            sink,
            recovered: Recovered::default(),
        }
    }

    fn outside(&self) -> PathBuf {
        self.run_dir.parent().unwrap().join("outside")
    }

    fn binding(&self) -> RunBinding {
        RunBinding {
            workflow: "w".to_string(),
            task_id: "b".to_string(),
            task_dir: self.run_dir.join("task"),
            run_dir: self.run_dir.clone(),
            attempt_dir: self.run_dir.join("attempts").join("1"),
            worktree: RunWorktree {
                run_dir: self.run_dir.clone(),
                path: self.tree.clone(),
                branch: "run-1".to_string(),
                git_dir: self.tree.join(".git"),
            },
            checkout: TaskCheckout {
                slug: "b".to_string(),
                worktree: None,
                branch: None,
            },
            inputs: Vec::new(),
            setup: RunSetup::default(),
        }
    }

    /// Starts a try whose `with` is `with` (TOML inline-table body).
    fn start(&self, with: &str) -> Result<(), Failure> {
        let text = format!(
            r#"
schema = 1
name = "t"
start = "doc"

[nodes.doc]
kind = "program"
use = "document-write"
with = {{ {with} }}
output = {{ document = {{ type = "text" }} }}
routes = [{{ to = "done" }}]

[ends.done]
kind = "success"
"#
        );
        let definition = parse(&text).unwrap();
        let state = RunState::default();
        let key = NodeKey::new("doc", 1);
        let binding = self.binding();
        self.node.start(BuiltinStart {
            run: RUN,
            definition: &definition,
            state: &state,
            key: &key,
            try_number: 1,
            binding: Some(&binding),
            facts: crate::runtime::RunFacts::default(),
            permit: Default::default(),
            mode: Default::default(),
            unattended_approvals: false,
        })
    }

    /// Runs the app's side of the next job, then returns the try's end.
    fn land(&self, cx: &mut TestAppContext) -> Result<Value, Failure> {
        let job = self.jobs.recv().expect("the try submitted a job");
        let recovered = self.recovered.clone();
        cx.update(|cx| handle(job, &recovered, cx).detach());
        cx.run_until_parked();
        self.node.wait_finished(1).remove(0).outcome
    }

    fn view(&self) -> MaterializedView {
        MaterializedView::load(&self.run_dir).expect("a view")
    }
}

fn text_of(file: &Path) -> String {
    std::fs::read_to_string(file).unwrap()
}

#[gpui::test]
async fn writes_the_text_through_the_sink_and_leaves_the_run_tree_clean(cx: &mut TestAppContext) {
    let world = World::new(cx, "tasks/a/tasks/b");
    world
        .start(r#"path = "notes/plan.md", text = "hello {{documents.task_path}}""#)
        .unwrap();
    let result = world.land(cx).expect("lands");
    assert_eq!(
        result["document"]["path"],
        "definitions/tasks/a/tasks/b/documents/notes/plan.md"
    );
    let requests = world.sink.requests.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].content,
        b"hello definitions/tasks/a/tasks/b/documents"
    );
    assert_eq!(requests[0].base_commit.as_deref(), Some("c1"));
    assert_eq!(requests[0].attempt, 1);
    assert_eq!(requests[0].folder, DocumentFolder::Task);
    // The view followed the write; the run's tree was never written.
    let view = world.view();
    assert_eq!(view.view().commit, "c2");
    assert_eq!(
        text_of(&view.task_dir().join("notes/plan.md")),
        "hello definitions/tasks/a/tasks/b/documents"
    );
    assert_eq!(std::fs::read_dir(&world.tree).unwrap().count(), 0);
}

#[gpui::test]
async fn writes_a_file_of_the_run_tree(cx: &mut TestAppContext) {
    let world = World::new(cx, "tasks/a/tasks/b");
    std::fs::create_dir_all(world.tree.join("out")).unwrap();
    std::fs::write(world.tree.join("out/report.md"), "from the tree\n").unwrap();
    world
        .start(r#"path = "report.md", from = "out/report.md""#)
        .unwrap();
    world.land(cx).expect("lands");
    assert_eq!(
        world.sink.requests.lock().unwrap()[0].content,
        b"from the tree\n"
    );
    // The file in the tree is as it was: nothing was added to it.
    assert_eq!(std::fs::read_dir(&world.tree).unwrap().count(), 1);
}

#[gpui::test]
async fn writes_an_image_of_the_run_tree_byte_for_byte(cx: &mut TestAppContext) {
    let world = World::new(cx, "tasks/a/tasks/b");
    // The PNG signature and the start of an IHDR chunk: not UTF-8, with NUL bytes.
    let png: Vec<u8> = [
        &[0x89, b'P', b'N', b'G', 0x0d, 0x0a, 0x1a, 0x0a][..],
        &[
            0, 0, 0, 0x0d, b'I', b'H', b'D', b'R', 0, 0, 0, 1, 0, 0, 0, 1, 8, 6, 0, 0, 0,
        ][..],
        &[0x1f, 0x15, 0xc4, 0x89, 0xff, 0xfe][..],
    ]
    .concat();
    assert!(std::str::from_utf8(&png).is_err());
    std::fs::create_dir_all(world.tree.join("out")).unwrap();
    std::fs::write(world.tree.join("out/diagram.png"), &png).unwrap();
    world
        .start(r#"path = "diagram.png", from = "out/diagram.png""#)
        .unwrap();
    world.land(cx).expect("lands");
    assert_eq!(world.sink.requests.lock().unwrap()[0].content, png);
    // The run's view holds the same bytes.
    let view = world.view();
    assert_eq!(
        std::fs::read(view.task_dir().join("diagram.png")).unwrap(),
        png
    );
}

#[gpui::test]
async fn refuses_a_from_outside_the_run_tree_naming_it(cx: &mut TestAppContext) {
    let world = World::new(cx, "tasks/a/tasks/b");
    std::fs::write(world.outside().join("secret.md"), "secret").unwrap();
    world
        .start(r#"path = "x.md", from = "../outside/secret.md""#)
        .unwrap();
    let dotdot = world.land(cx).expect_err("refused");
    assert_eq!(dotdot.reason, FailureReason::DocumentRefused);
    assert!(dotdot.detail.contains("../outside/secret.md"), "{dotdot:?}");
    world
        .start(&format!(
            r#"path = "x.md", from = "{}""#,
            world.outside().join("secret.md").display()
        ))
        .unwrap();
    let absolute = world.land(cx).expect_err("refused");
    assert_eq!(absolute.reason, FailureReason::DocumentRefused);
    assert!(
        absolute
            .detail
            .contains(&world.outside().display().to_string()),
        "{absolute:?}"
    );
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(
            world.outside().join("secret.md"),
            world.tree.join("link.md"),
        )
        .unwrap();
        world.start(r#"path = "x.md", from = "link.md""#).unwrap();
        let link = world.land(cx).expect_err("refused");
        assert_eq!(link.reason, FailureReason::DocumentRefused);
        assert!(link.detail.contains("link.md"), "{link:?}");
    }
    assert!(world.sink.requests.lock().unwrap().is_empty());
    assert!(world.jobs.try_recv().is_err());
}

#[gpui::test]
async fn the_group_folder_is_the_parent_task_and_a_top_task_has_none(cx: &mut TestAppContext) {
    let world = World::new(cx, "tasks/a/tasks/b");
    world
        .start(r#"path = "shared.md", text = "shared", folder = "group""#)
        .unwrap();
    let result = world.land(cx).expect("lands");
    assert_eq!(
        result["document"]["path"],
        "definitions/tasks/a/documents/shared.md"
    );
    {
        let requests = world.sink.requests.lock().unwrap();
        assert_eq!(requests[0].folder, DocumentFolder::Group);
        assert_eq!(requests[0].path.folder().as_str(), "tasks/a");
        assert_eq!(requests[0].task_folder.as_str(), "tasks/a/tasks/b");
    }
    assert_eq!(
        text_of(&world.view().group_dir().unwrap().join("shared.md")),
        "shared"
    );

    let top = World::new(cx, "tasks/a");
    top.start(r#"path = "shared.md", text = "x", folder = "group""#)
        .unwrap();
    let failure = top.land(cx).expect_err("refused");
    assert_eq!(failure.reason, FailureReason::DocumentRefused);
    assert!(failure.detail.contains("this run's task is not in a group"));
    assert!(top.sink.requests.lock().unwrap().is_empty());
}

#[gpui::test]
async fn the_result_carries_path_commit_and_replaced_and_the_view_is_the_next_base(
    cx: &mut TestAppContext,
) {
    let world = World::new(cx, "tasks/a/tasks/b");
    world.start(r#"path = "a.md", text = "one""#).unwrap();
    let first = world.land(cx).expect("lands");
    assert_eq!(first["document"]["commit"], "c2");
    assert_eq!(first["document"]["replaced"], false);
    // The fake lands a change once by its id; forget it so the second write is a new change.
    world
        .sink
        .paths
        .lock()
        .unwrap()
        .push("definitions/tasks/a/tasks/b/documents/b.md".to_string());
    world.sink.landed.lock().unwrap().clear();
    world.start(r#"path = "b.md", text = "two""#).unwrap();
    let second = world.land(cx).expect("lands");
    assert_eq!(second["document"]["replaced"], true);
    let requests = world.sink.requests.lock().unwrap();
    assert_eq!(requests[0].base_commit.as_deref(), Some("c1"));
    assert_eq!(requests[1].base_commit.as_deref(), Some("c2"));
    assert_eq!(world.view().view().commit, second["document"]["commit"]);
}

#[gpui::test]
async fn a_conflict_fails_the_node_as_a_document_conflict(cx: &mut TestAppContext) {
    let world = World::new(cx, "tasks/a/tasks/b");
    *world.sink.conflict.lock().unwrap() = true;
    world.start(r#"path = "a.md", text = "one""#).unwrap();
    let failure = world.land(cx).expect_err("conflict");
    assert_eq!(failure.reason, FailureReason::DocumentConflict);
    assert!(failure.detail.contains("a.md"), "{failure:?}");
    // The view did not move.
    assert_eq!(world.view().view().commit, "c1");
}

#[gpui::test]
async fn with_no_sink_the_node_fails_project_writes_are_off(cx: &mut TestAppContext) {
    let world = World::new(cx, "tasks/a/tasks/b");
    cx.update(|cx| clear_document_sink(cx));
    world.start(r#"path = "a.md", text = "one""#).unwrap();
    let failure = world.land(cx).expect_err("refused");
    assert_eq!(failure.reason, FailureReason::DocumentRefused);
    assert_eq!(failure.detail, "project writes are off");
}

const DOC_NODE: &str = r#"
schema = 1
name = "t"
start = "doc"

[nodes.doc]
kind = "program"
use = "document-write"
with = { path = "a.md", text = "one" }
output = { document = { type = "text" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;

/// A crash: a run whose `doc` try was running when the process died, loaded by a new runtime
/// that has the real built-in. Returns the recovery job the reload submitted.
fn reload_after_crash(world: &World) -> LandJob {
    let temp = TempDir::new().unwrap();
    let spec = || RunSpec {
        id: RUN.to_string(),
        definition: parse(DOC_NODE).unwrap(),
        attempt_dir: temp.path().join(format!("runs/{RUN}/attempts/1")),
        loop_bound: 5,
    };
    let before = BuiltinNodes::default();
    before.insert(
        DOCUMENT_WRITE_USE,
        Arc::new(crate::start_gate_tests::FakePost::default()),
    );
    let mut first = Runtime::new(Limits::default(), FakeRunner::new());
    first.set_builtins(before);
    first.add(spec()).unwrap();
    first.tick();
    assert!(!first.state(RUN).unwrap().running.is_empty());
    drop(first);

    let after = BuiltinNodes::default();
    let submit = world.submit_into_jobs();
    after.insert(DOCUMENT_WRITE_USE, Arc::new(DocumentWriteNode::new(submit)));
    let mut relaunched = Runtime::new(Limits::default(), FakeRunner::new());
    relaunched.set_builtins(after);
    relaunched.load(spec()).unwrap();
    let state = relaunched.state(RUN).unwrap();
    assert!(state.interrupted.contains_key(&NodeKey::new("doc", 1)));
    world
        .jobs
        .try_recv()
        .expect("the reload submitted a recovery job")
}

impl World {
    /// A submit function feeding the same job channel as the world's own node.
    fn submit_into_jobs(&self) -> crate::builtin_document_write::Submit {
        let sender = Mutex::new(self.job_sender.clone());
        Arc::new(move |job| {
            sender.lock().unwrap().send(job).ok();
        })
    }

    /// Runs the recovery job the way the app's loop does: the attempt comes from the run's
    /// records, then the job is handled.
    fn recover(&self, mut job: LandJob, attempt: Option<u32>, cx: &mut TestAppContext) {
        assert!(matches!(job, LandJob::Recover { .. }));
        fill_attempt(&mut job, |run| {
            assert_eq!(run, RUN);
            attempt
        });
        let recovered = self.recovered.clone();
        cx.update(|cx| handle(job, &recovered, cx).detach());
        cx.run_until_parked();
    }
}

#[gpui::test]
async fn after_a_restart_a_landed_change_finishes_once(cx: &mut TestAppContext) {
    let world = World::new(cx, "tasks/a/tasks/b");
    let key = NodeKey::new("doc", 1);
    let id = change_id(RUN, &key, 1);
    // The earlier process landed the change and crashed before the node finished.
    let receipt = DocumentReceipt {
        path: "definitions/tasks/a/tasks/b/documents/a.md".to_string(),
        commit: "c7".to_string(),
        replaced: false,
    };
    world
        .sink
        .landed
        .lock()
        .unwrap()
        .insert(id.clone(), receipt);
    world
        .sink
        .states
        .lock()
        .unwrap()
        .insert(id, DocumentWriteState::Landed);
    let job = reload_after_crash(&world);
    assert!(
        matches!(&job, LandJob::Recover { run, key: asked, .. } if run == RUN && asked == &key)
    );
    world.recover(job, Some(1), cx);
    world.start(r#"path = "a.md", text = "one""#).unwrap();
    let result = world.land(cx).expect("finishes");
    assert_eq!(result["document"]["commit"], "c7");
    // Exactly one change landed, and exactly one finish was reported.
    assert_eq!(world.sink.landed.lock().unwrap().len(), 1);
    assert!(world.node.poll().is_empty());
}

#[gpui::test]
async fn after_a_restart_an_open_change_is_written_once_by_its_id(cx: &mut TestAppContext) {
    let world = World::new(cx, "tasks/a/tasks/b");
    let key = NodeKey::new("doc", 1);
    world
        .sink
        .states
        .lock()
        .unwrap()
        .insert(change_id(RUN, &key, 1), DocumentWriteState::Open);
    let job = reload_after_crash(&world);
    world.recover(job, Some(1), cx);
    world.start(r#"path = "a.md", text = "one""#).unwrap();
    world.land(cx).expect("finishes");
    assert_eq!(world.sink.landed.lock().unwrap().len(), 1);
    assert_eq!(world.sink.requests.lock().unwrap().len(), 1);
    assert_eq!(
        world.sink.requests.lock().unwrap()[0].change_id(),
        change_id(RUN, &key, 1)
    );
}

#[gpui::test]
async fn after_a_restart_an_abandoned_change_fails_and_is_not_written_again(
    cx: &mut TestAppContext,
) {
    let world = World::new(cx, "tasks/a/tasks/b");
    let key = NodeKey::new("doc", 1);
    world
        .sink
        .states
        .lock()
        .unwrap()
        .insert(change_id(RUN, &key, 1), DocumentWriteState::Abandoned);
    let job = reload_after_crash(&world);
    world.recover(job, Some(1), cx);
    world.start(r#"path = "a.md", text = "one""#).unwrap();
    let failure = world.land(cx).expect_err("abandoned");
    assert_eq!(failure.reason, FailureReason::DocumentConflict);
    assert!(world.sink.requests.lock().unwrap().is_empty());
}

#[gpui::test]
async fn a_later_try_of_an_abandoned_change_is_refused_too(cx: &mut TestAppContext) {
    let world = World::new(cx, "tasks/a/tasks/b");
    let key = NodeKey::new("doc", 1);
    world
        .sink
        .states
        .lock()
        .unwrap()
        .insert(change_id(RUN, &key, 1), DocumentWriteState::Abandoned);
    let job = reload_after_crash(&world);
    world.recover(job, Some(1), cx);
    for _ in 0..2 {
        world.start(r#"path = "a.md", text = "one""#).unwrap();
        let failure = world.land(cx).expect_err("abandoned");
        assert_eq!(failure.reason, FailureReason::DocumentConflict);
    }
    assert!(world.sink.requests.lock().unwrap().is_empty());
}

#[gpui::test]
async fn recovery_fails_closed_when_the_attempt_or_the_sink_is_unknown(cx: &mut TestAppContext) {
    // No attempt in the run's records: the node is refused, nothing is written.
    let world = World::new(cx, "tasks/a/tasks/b");
    let job = reload_after_crash(&world);
    world.recover(job, None, cx);
    world.start(r#"path = "a.md", text = "one""#).unwrap();
    let failure = world.land(cx).expect_err("refused");
    assert_eq!(failure.reason, FailureReason::DocumentRefused);
    assert!(failure.detail.contains("cannot be told"), "{failure:?}");
    assert!(world.sink.requests.lock().unwrap().is_empty());

    // No sink during the recovery: the same refusal, even if one is set by the next try.
    let other = World::new(cx, "tasks/a/tasks/b");
    let job = reload_after_crash(&other);
    cx.update(|cx| clear_document_sink(cx));
    other.recover(job, Some(1), cx);
    let set = other.sink.clone();
    cx.update(|cx| set_document_sink(set as Arc<dyn DocumentSink>, cx));
    other.start(r#"path = "a.md", text = "one""#).unwrap();
    let failure = other.land(cx).expect_err("refused");
    assert_eq!(failure.reason, FailureReason::DocumentRefused);
    assert!(other.sink.requests.lock().unwrap().is_empty());
}

#[gpui::test]
async fn the_group_folder_of_a_task_with_children_is_its_own_folder(cx: &mut TestAppContext) {
    let world = World::with_children(cx, "tasks/a", true);
    world
        .start(r#"path = "shared.md", text = "shared", folder = "group""#)
        .unwrap();
    let result = world.land(cx).expect("lands");
    assert_eq!(
        result["document"]["path"],
        "definitions/tasks/a/documents/shared.md"
    );
    assert_eq!(
        world.sink.requests.lock().unwrap()[0].folder,
        DocumentFolder::Group
    );
}

/// The project repository's rule for a change id (`check_change_id`): letters, digits, `-` and
/// `_`, 1 to 64 bytes.
fn is_valid_change_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
}

#[test]
fn the_change_id_is_valid_and_stable_per_run_node_and_attempt() {
    let key = NodeKey::new("doc", 1);
    let id = change_id(RUN, &key, 1);
    assert!(is_valid_change_id(&id), "{id}");
    assert_eq!(id, change_id(RUN, &key, 1));
    assert_ne!(id, change_id(RUN, &key, 2));
    assert_ne!(id, change_id(RUN, &NodeKey::new("doc", 2), 1));
    assert_ne!(id, change_id(RUN, &NodeKey::new("other", 1), 1));
    assert_ne!(
        id,
        change_id("01890a5d-ac96-774b-bcce-b30200000098", &key, 1)
    );
    // A long or odd run id and node name still give a valid id.
    let odd = change_id(&"x/../ ".repeat(40), &NodeKey::new("a b/c", 9), u32::MAX);
    assert!(is_valid_change_id(&odd), "{odd}");
}

const TOKEN: &str = "tok-7f3e-document-secret";
const PRIVATE: &str = "acme/private-plans";

/// A hosted job's filter: `<secret>` for `TOKEN` in content and text, `<repository 1>` for a
/// private repository in text only.
struct HostedFilter;

impl crate::project_writes::HostedWriteFilter for HostedFilter {
    fn document_content(&self, content: String) -> String {
        content.replace(TOKEN, "<secret>")
    }

    fn text(&self, text: &str) -> String {
        text.replace(TOKEN, "<secret>")
            .replace(PRIVATE, "<repository 1>")
    }
}

fn set_hosted(cx: &mut TestAppContext) {
    cx.update(|cx| crate::project_writes::set_write_filter(Arc::new(HostedFilter), cx));
}

#[gpui::test]
async fn a_hosted_document_lands_with_its_secrets_scrubbed(cx: &mut TestAppContext) {
    let world = World::new(cx, "tasks/plans/tasks/billing");
    set_hosted(cx);
    world
        .start(&format!(
            r#"path = "notes.md", text = "deploy with {TOKEN} to {PRIVATE}""#
        ))
        .unwrap();
    world.land(cx).expect("lands");
    let landed = world.sink.requests.lock().unwrap()[0].content.clone();
    let landed = String::from_utf8(landed).unwrap();
    assert_eq!(landed, format!("deploy with <secret> to {PRIVATE}"));
    // The run's view holds what landed, never the secret.
    let view = world.view();
    assert_eq!(text_of(&view.task_dir().join("notes.md")), landed);
}

#[gpui::test]
async fn a_hosted_result_names_each_document_by_its_number(cx: &mut TestAppContext) {
    let world = World::new(cx, "tasks/plans/tasks/billing");
    set_hosted(cx);
    let mut paths = Vec::new();
    for path in ["notes/plan.md", "summary.md", "notes/plan.md"] {
        world
            .start(&format!(r#"path = "{path}", text = "{path}""#))
            .unwrap();
        let result = world.land(cx).expect("lands");
        let shown = result.to_string();
        for private in ["plan.md", "summary.md", "billing", "tasks/plans"] {
            assert!(!shown.contains(private), "{private}: {shown}");
        }
        paths.push(result["document"]["path"].as_str().unwrap().to_string());
    }
    assert_eq!(paths, ["<document 1>", "<document 2>", "<document 1>"]);
    // The view records the real paths, for the snapshot guard.
    assert_eq!(
        world.view().written(),
        [
            "definitions/tasks/plans/tasks/billing/documents/notes/plan.md",
            "definitions/tasks/plans/tasks/billing/documents/summary.md",
        ]
    );
}

#[gpui::test]
async fn a_hosted_landing_that_fails_is_a_scrubbed_refusal(cx: &mut TestAppContext) {
    let world = World::new(cx, "tasks/plans/tasks/billing");
    set_hosted(cx);
    *world.sink.refusal.lock().unwrap() = Some(DocumentRefusal::Other(format!(
        "landing definitions/tasks/plans/tasks/billing/documents/notes.md for the task billing \
         had no verdict 3 times: git push to https://x:{TOKEN}@github.com/{PRIVATE} timed out"
    )));
    world.start(r#"path = "notes.md", text = "x""#).unwrap();
    let failure = world.land(cx).expect_err("refused");
    assert_eq!(failure.reason, FailureReason::DocumentRefused);
    for private in ["notes.md", "billing", "tasks/plans", TOKEN, PRIVATE] {
        assert!(!failure.detail.contains(private), "{private}: {failure:?}");
    }
    assert!(failure.detail.contains("<document 1>"), "{failure:?}");
    assert!(failure.detail.contains("had no verdict"), "{failure:?}");

    // A conflict and an invalid path read the same way.
    *world.sink.refusal.lock().unwrap() = None;
    *world.sink.conflict.lock().unwrap() = true;
    world.start(r#"path = "notes.md", text = "x""#).unwrap();
    let conflict = world.land(cx).expect_err("conflict");
    assert_eq!(conflict.reason, FailureReason::DocumentConflict);
    assert!(!conflict.detail.contains("notes.md"), "{conflict:?}");
    assert!(conflict.detail.contains("<document 1>"), "{conflict:?}");
    world
        .start(r#"path = "../billing-secrets.md", text = "x""#)
        .unwrap();
    let invalid = world.land(cx).expect_err("invalid");
    assert!(!invalid.detail.contains("billing"), "{invalid:?}");
}

// On a hosted job a `with` the try cannot plan names no path: not `from` (here an absolute path
// into the run's view), not the folder asked for, not the run's directories.
#[gpui::test]
async fn a_hosted_refused_with_names_no_path(cx: &mut TestAppContext) {
    let world = World::new(cx, "tasks/plans/tasks/billing");
    set_hosted(cx);
    let task_dir = world.view().task_dir();
    let base = world.run_dir.parent().unwrap().display().to_string();
    let private = [
        base.as_str(),
        "plan.md",
        "billing",
        "tasks/plans",
        "documents/task",
    ];
    world
        .start(r#"path = "x.md", from = "{{documents.task}}/plan.md""#)
        .unwrap();
    let from = world.land(cx).expect_err("refused");
    assert_eq!(from.reason, FailureReason::DocumentRefused);
    assert!(
        from.detail
            .contains("<from>: `from` must be a path inside the run's tree"),
        "{from:?}"
    );
    for private in private {
        assert!(!from.detail.contains(private), "{private}: {from:?}");
    }
    assert!(task_dir.starts_with(&base));

    world
        .start(r#"path = "x.md", folder = "{{documents.task_path}}", text = "x""#)
        .unwrap();
    let folder = world.land(cx).expect_err("an unknown folder");
    assert!(folder.detail.contains("not \"<folder>\""), "{folder:?}");
    for private in private {
        assert!(!folder.detail.contains(private), "{private}: {folder:?}");
    }
    assert!(world.sink.requests.lock().unwrap().is_empty());

    // On the desktop the same refusal names `from` as written.
    cx.update(|cx| crate::project_writes::clear_write_filter(cx));
    world
        .start(r#"path = "x.md", from = "{{documents.task}}/plan.md""#)
        .unwrap();
    let desktop = world.land(cx).expect_err("refused");
    assert!(
        desktop
            .detail
            .contains(&task_dir.join("plan.md").display().to_string()),
        "{desktop:?}"
    );
}

#[gpui::test]
async fn with_no_filter_a_document_lands_and_reads_as_written(cx: &mut TestAppContext) {
    let world = World::new(cx, "tasks/plans/tasks/billing");
    world
        .start(&format!(
            r#"path = "notes.md", text = "deploy with {TOKEN}""#
        ))
        .unwrap();
    let result = world.land(cx).expect("lands");
    assert_eq!(
        world.sink.requests.lock().unwrap()[0].content,
        format!("deploy with {TOKEN}").into_bytes()
    );
    assert_eq!(
        result["document"]["path"],
        "definitions/tasks/plans/tasks/billing/documents/notes.md"
    );
}
