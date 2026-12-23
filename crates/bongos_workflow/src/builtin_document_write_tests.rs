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
use bongos_workflow_model::{Failure, FailureReason, NodeKey, RunState};
use gpui::{App, Task, TestAppContext};
use serde_json::Value;
use tempfile::TempDir;

use crate::builtin_document_write::{DocumentWriteNode, LandJob, Recovered, change_id, handle};
use crate::builtin_nodes::{BuiltinNode, BuiltinStart};
use crate::documents_view::{MaterializedView, materialize, remove_view};
use crate::project_writes::{
    DocumentReceipt, DocumentRefusal, DocumentSink, DocumentWrite, DocumentWriteState,
    DocumentsSource, FolderFile, clear_document_sink, set_document_sink,
};
use crate::runtime::{RunBinding, RunSetup};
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
}

impl DocumentSink for FakeSink {
    fn write(
        &self,
        request: DocumentWrite,
        _: &mut App,
    ) -> Task<Result<DocumentReceipt, DocumentRefusal>> {
        let id = change_id(&request.run, &request.node, request.attempt);
        self.requests.lock().unwrap().push(request.clone());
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
    sink: Arc<FakeSink>,
    recovered: Recovered,
}

impl World {
    /// A run whose task is `tasks/a/tasks/b` (in the group `tasks/a`), or `tasks/a` with no group.
    fn new(cx: &mut TestAppContext, task_folder: &str) -> Self {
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
            false,
        )
        .expect("a view");
        let (sender, jobs) = std::sync::mpsc::channel::<LandJob>();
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
        "hello definitions/tasks/a/tasks/b/documents"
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
        "from the tree\n"
    );
    // The file in the tree is as it was: nothing was added to it.
    assert_eq!(std::fs::read_dir(&world.tree).unwrap().count(), 1);
}

#[gpui::test]
async fn refuses_a_from_outside_the_run_tree_naming_it(cx: &mut TestAppContext) {
    let world = World::new(cx, "tasks/a/tasks/b");
    std::fs::write(world.outside().join("secret.md"), "secret").unwrap();
    let dotdot = world
        .start(r#"path = "x.md", from = "../outside/secret.md""#)
        .expect_err("refused");
    assert_eq!(dotdot.reason, FailureReason::DocumentRefused);
    assert!(dotdot.detail.contains("../outside/secret.md"), "{dotdot:?}");
    let absolute = world
        .start(&format!(
            r#"path = "x.md", from = "{}""#,
            world.outside().join("secret.md").display()
        ))
        .expect_err("refused");
    assert_eq!(absolute.reason, FailureReason::DocumentRefused);
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(
            world.outside().join("secret.md"),
            world.tree.join("link.md"),
        )
        .unwrap();
        let link = world
            .start(r#"path = "x.md", from = "link.md""#)
            .expect_err("refused");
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

#[gpui::test]
async fn after_a_restart_a_landed_change_finishes_once_and_an_abandoned_one_fails(
    cx: &mut TestAppContext,
) {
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
        .insert(id.clone(), DocumentWriteState::Landed);
    world.node.recover(RUN, std::slice::from_ref(&key));
    let job = world.jobs.recv().expect("a recovery job");
    let LandJob::Recover {
        run, key: asked, ..
    } = job
    else {
        panic!("expected a recovery job");
    };
    assert_eq!((run.as_str(), &asked), (RUN, &key));
    let recovered = world.recovered.clone();
    cx.update(|cx| {
        handle(
            LandJob::Recover {
                run,
                key: asked,
                attempt: Some(1),
            },
            &recovered,
            cx,
        )
        .detach()
    });
    cx.run_until_parked();
    world.start(r#"path = "a.md", text = "one""#).unwrap();
    let result = world.land(cx).expect("finishes");
    assert_eq!(result["document"]["commit"], "c7");
    // Exactly one change landed, and exactly one finish was reported.
    assert_eq!(world.sink.landed.lock().unwrap().len(), 1);
    assert!(world.node.poll().is_empty());

    // An abandoned change fails the node and is not written again.
    let other = World::new(cx, "tasks/a/tasks/b");
    other
        .sink
        .states
        .lock()
        .unwrap()
        .insert(id, DocumentWriteState::Abandoned);
    other.node.recover(RUN, std::slice::from_ref(&key));
    let recovered = other.recovered.clone();
    let LandJob::Recover {
        run, key: asked, ..
    } = other.jobs.recv().unwrap()
    else {
        panic!("expected a recovery job");
    };
    cx.update(|cx| {
        handle(
            LandJob::Recover {
                run,
                key: asked,
                attempt: Some(1),
            },
            &recovered,
            cx,
        )
        .detach()
    });
    cx.run_until_parked();
    other.start(r#"path = "a.md", text = "one""#).unwrap();
    let failure = other.land(cx).expect_err("abandoned");
    assert_eq!(failure.reason, FailureReason::DocumentConflict);
    assert!(other.sink.requests.lock().unwrap().is_empty());
}
