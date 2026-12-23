//! Tests of the document sink: documents landing through a real project repository, under the
//! local authority and under a fake remote main.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use bongos_project_repo::{
    ApprovalHook, ApprovalInput, ApprovalOpinion, AuthoritySystem, AutomaticRule, ChangeFilter,
    ChangeState, EngineEnvironment, FetchedMain, Git, HandoffSide, LandingEvent, LandingRoute,
    LocalAuthority, MAIN_BRANCH, Missing, ProjectRepo, RefreshReport, RemoteLanding, RemoteLock,
    RemoteLockGuard, RemoteMain, SharedLocks, SharedWrites, StateError,
};
use bongos_project_repo_model::authority::{AuthorityRecord, EngineId, Provenance, RetryPolicy};
use bongos_project_repo_model::checks::LiveSource;
use bongos_project_repo_model::documents::{DocumentFolder, DocumentPath, TaskFolder};
use bongos_workflow::WorkflowsSettings;
use bongos_workflow::project_writes::{
    DocumentReceipt, DocumentRefusal, DocumentSink as _, DocumentWrite, DocumentWriteState,
    clear_document_sink, document_sink, write_document,
};
use bongos_workflow_model::NodeKey;
use futures::executor::block_on;
use gpui::{BorrowAppContext as _, Task, TestAppContext};
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;

use crate::documents::{Documents, refuse_symlinks, write_key};
use crate::edits::OpenProject;
use crate::test_support::{
    FakeRuns, PROJECT_ID, PROJECT_TITLE, RUN_TASK, definition, file_at_main, git, now, profile_run,
    project_in, project_with_links, wait_for_event,
};

/// The document the tests write, relative to the task's `documents/` folder.
const NOTES: &str = "notes.md";
/// The same document relative to `definitions/`.
const NOTES_PATH: &str = "tasks/run/documents/notes.md";

fn run_folder() -> TaskFolder {
    TaskFolder::new("tasks/run").unwrap()
}

/// A write of `content` to `rel` by the node `write` of `run`, attempt `attempt`.
fn request(run: &str, attempt: u32, rel: &str, content: &str, base: Option<&str>) -> DocumentWrite {
    let folder = run_folder();
    DocumentWrite {
        run: run.to_string(),
        node: NodeKey::new("write", 1),
        attempt,
        path: DocumentPath::parse(&folder, rel).unwrap(),
        folder: DocumentFolder::Task,
        task_folder: folder,
        content: content.to_string(),
        base_commit: base.map(str::to_string),
    }
}

/// Turns `workflows.project_writes` on or off in the settings the sink reads.
fn project_writes(cx: &mut TestAppContext, on: bool) {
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

/// The `declared-scope` rule of the tests: it approves a workflow's change once opened, and holds
/// it for a person until then.
struct ApproveDocuments {
    open: Arc<AtomicBool>,
}

impl ApprovalHook for ApproveDocuments {
    fn name(&self) -> &str {
        "documents-test"
    }

    fn rule(&self) -> Option<AutomaticRule> {
        Some(AutomaticRule::DeclaredScope)
    }

    fn judge(&self, _input: &ApprovalInput) -> ApprovalOpinion {
        if self.open.load(Ordering::SeqCst) {
            ApprovalOpinion::Approve("the test approves documents".to_string())
        } else {
            ApprovalOpinion::NeedsPerson("the test holds the document".to_string())
        }
    }
}

/// A project repository, the runs live in it, and the sink over them.
struct World {
    root: TempDir,
    repo: ProjectRepo,
    runs: FakeRuns,
    sink: Rc<Documents>,
    approving: Arc<AtomicBool>,
    next_run: u32,
}

fn sink_over(repo: &ProjectRepo, runs: &FakeRuns) -> Rc<Documents> {
    let projects = vec![OpenProject {
        repo: repo.clone(),
        title: PROJECT_TITLE.to_string(),
    }];
    Rc::new(
        Documents::new(Rc::new(move |_| projects.clone()), Arc::new(runs.clone()))
            .with_clock(Rc::new(now)),
    )
}

impl World {
    /// A world whose documents land at once (`approving`), or wait for a person.
    fn new(cx: &mut TestAppContext, approving: bool) -> Self {
        let root = TempDir::new().unwrap();
        let repo = project_in(
            &root,
            "project",
            PROJECT_ID,
            PROJECT_TITLE,
            &[("tasks/run/documents/kept.md", "kept\n")],
        );
        Self::over(cx, root, repo, approving)
    }

    fn over(cx: &mut TestAppContext, root: TempDir, repo: ProjectRepo, approving: bool) -> Self {
        cx.executor().allow_parking();
        project_writes(cx, true);
        let open = Arc::new(AtomicBool::new(approving));
        repo.add_approval_hook(Arc::new(ApproveDocuments { open: open.clone() }));
        let runs = FakeRuns::default();
        let sink = sink_over(&repo, &runs);
        Self {
            root,
            repo,
            runs,
            sink,
            approving: open,
            next_run: 0,
        }
    }

    /// A run of the project, live in this process; its id.
    fn add_run(&mut self) -> String {
        self.next_run += 1;
        let id = format!("01900000-0000-7000-8000-{:012}", self.next_run);
        self.runs.add(
            &id,
            profile_run(&definition("own-subtree"), &self.repo, RUN_TASK),
        );
        id
    }

    /// A new sink over the same project, as a new process has.
    fn new_sink(&mut self) {
        self.sink = sink_over(&self.repo, &self.runs);
    }

    fn write(
        &self,
        request: DocumentWrite,
        cx: &mut TestAppContext,
    ) -> Task<Result<DocumentReceipt, DocumentRefusal>> {
        let sink = self.sink.clone();
        cx.update(|cx| sink.write(request, cx))
    }

    async fn state(&self, request: &DocumentWrite, cx: &mut TestAppContext) -> DocumentWriteState {
        let sink = self.sink.clone();
        let key = write_key(request);
        cx.update(|cx| sink.state(&key, cx)).await
    }

    fn main(&self) -> String {
        git(&self.repo, &["rev-parse", MAIN_BRANCH])
            .trim()
            .to_string()
    }

    /// How many commits main has.
    fn commits(&self) -> usize {
        git(&self.repo, &["rev-list", "--count", MAIN_BRANCH])
            .trim()
            .parse()
            .unwrap()
    }

    /// Every change of the project, whatever its state.
    fn all_changes(&self) -> Vec<bongos_project_repo::ChangeRow> {
        [
            ChangeState::Open,
            ChangeState::Requested,
            ChangeState::Landed,
            ChangeState::Abandoned,
        ]
        .into_iter()
        .flat_map(|state| {
            let filter = ChangeFilter {
                state: Some(state),
                ..ChangeFilter::default()
            };
            self.repo.changes(&filter).unwrap()
        })
        .collect()
    }

    /// The changes of the project that are open or landing: working copies that remain.
    fn open_changes(&self) -> usize {
        self.repo
            .changes(&ChangeFilter::default())
            .unwrap()
            .into_iter()
            .filter(|row| matches!(row.state, ChangeState::Open | ChangeState::Requested))
            .count()
    }
}

fn message_of(repo: &ProjectRepo, commit: &str) -> String {
    git(repo, &["log", "-1", "--format=%B", commit])
}

#[gpui::test]
async fn a_new_document_lands_at_main_with_its_trailers(cx: &mut TestAppContext) {
    let mut world = World::new(cx, true);
    let run = world.add_run();
    let base = world.main();
    let write = request(&run, 1, NOTES, "first notes", None);

    let receipt = world.write(write.clone(), cx).await.unwrap();

    assert_eq!(receipt.path, NOTES_PATH);
    assert!(!receipt.replaced);
    assert_eq!(receipt.commit, world.main());
    assert_eq!(
        file_at_main(&world.repo, NOTES_PATH).as_deref(),
        Some("first notes")
    );
    // The landing added the trailers the engine recorded; the text of the change had none.
    let message = message_of(&world.repo, &receipt.commit);
    assert_eq!(
        message
            .matches("Bongos-Document-Write: tasks/run\n")
            .count(),
        1,
        "{message}"
    );
    assert_eq!(
        message
            .matches(&format!("Bongos-Document-Base: {base}"))
            .count(),
        1,
        "{message}"
    );
    assert_eq!(world.state(&write, cx).await, DocumentWriteState::Landed);
    assert_eq!(world.open_changes(), 0);
}

#[gpui::test]
async fn a_second_write_to_the_path_replaces_the_document(cx: &mut TestAppContext) {
    let mut world = World::new(cx, true);
    let run = world.add_run();
    let first = world
        .write(request(&run, 1, NOTES, "first notes", None), cx)
        .await
        .unwrap();
    assert!(!first.replaced);

    let second = world
        .write(
            request(&run, 2, NOTES, "second notes", Some(&first.commit)),
            cx,
        )
        .await
        .unwrap();

    assert!(second.replaced);
    assert_ne!(second.commit, first.commit);
    assert_eq!(second.commit, world.main());
    assert_eq!(
        file_at_main(&world.repo, NOTES_PATH).as_deref(),
        Some("second notes")
    );
}

#[gpui::test]
async fn the_history_of_main_keeps_both_versions_of_a_document(cx: &mut TestAppContext) {
    let mut world = World::new(cx, true);
    let run = world.add_run();
    let before = world.commits();
    let first = world
        .write(request(&run, 1, NOTES, "first notes", None), cx)
        .await
        .unwrap();
    let second = world
        .write(
            request(&run, 2, NOTES, "second notes", Some(&first.commit)),
            cx,
        )
        .await
        .unwrap();

    assert_eq!(world.commits(), before + 2);
    let log = git(
        &world.repo,
        &[
            "log",
            "--format=%H",
            MAIN_BRANCH,
            "--",
            &format!("definitions/{NOTES_PATH}"),
        ],
    );
    assert_eq!(
        log.lines().collect::<Vec<_>>(),
        [second.commit.as_str(), first.commit.as_str()]
    );
    // Each commit holds the document as that write left it.
    for (commit, text) in [
        (&first.commit, "first notes"),
        (&second.commit, "second notes"),
    ] {
        assert_eq!(
            git(
                &world.repo,
                &["show", &format!("{commit}:definitions/{NOTES_PATH}")]
            ),
            text
        );
    }
}

#[gpui::test]
async fn a_document_over_its_size_limit_is_refused_before_anything_is_made(
    cx: &mut TestAppContext,
) {
    let mut world = World::new(cx, true);
    let run = world.add_run();
    let main = world.main();

    let text = "a".repeat(1024 * 1024 + 512 * 1024);
    let refused = world
        .write(request(&run, 1, NOTES, &text, None), cx)
        .await
        .unwrap_err();
    assert_eq!(
        refused,
        DocumentRefusal::Other(format!(
            "{NOTES_PATH} is 1.5 MiB; text documents are limited to 1 MiB"
        ))
    );

    let image = "a".repeat(6 * 1024 * 1024);
    let refused = world
        .write(request(&run, 1, "diagram.png", &image, None), cx)
        .await
        .unwrap_err();
    assert_eq!(
        refused,
        DocumentRefusal::Other(
            "tasks/run/documents/diagram.png is 6 MiB; images are limited to 5 MiB".to_string()
        )
    );

    // Nothing was made for either.
    assert_eq!(world.main(), main);
    assert!(world.all_changes().is_empty());

    // A document of exactly the limit is written.
    let exactly = "a".repeat(1024 * 1024);
    world
        .write(request(&run, 1, "limit.md", &exactly, None), cx)
        .await
        .unwrap();
    assert_ne!(world.main(), main);
}

#[gpui::test]
async fn a_symlink_in_the_path_of_the_document_is_refused(cx: &mut TestAppContext) {
    let root = TempDir::new().unwrap();
    let repo = project_with_links(
        &root,
        "project",
        PROJECT_ID,
        PROJECT_TITLE,
        &[
            ("tasks/run/documents/kept.md", "kept\n"),
            ("tasks/run/documents/real/inside.md", "inside\n"),
        ],
        &[
            // The document itself is a link, and so is a folder above a new one.
            ("tasks/run/documents/link.md", "kept.md"),
            ("tasks/run/documents/linked", "real"),
        ],
    );
    let mut world = World::over(cx, root, repo, true);
    let run = world.add_run();
    let main = world.main();

    for rel in ["link.md", "linked/new.md"] {
        let refused = world
            .write(request(&run, 1, rel, "through the link\n", None), cx)
            .await
            .unwrap_err();
        assert_eq!(refused, DocumentRefusal::Symlink, "{rel}");
    }

    // Nothing was written through the links, and no working copy remains.
    assert_eq!(world.main(), main);
    assert_eq!(world.open_changes(), 0);
    assert_eq!(
        file_at_main(&world.repo, "tasks/run/documents/kept.md").as_deref(),
        Some("kept")
    );
    assert_eq!(
        file_at_main(&world.repo, "tasks/run/documents/real/new.md"),
        None
    );
}

#[test]
fn a_link_in_a_working_copy_is_found_at_the_target_and_at_every_prefix() {
    let root = TempDir::new().unwrap();
    let folder = root.path().join("definitions/tasks/run/documents");
    std::fs::create_dir_all(folder.join("real")).unwrap();
    std::os::unix::fs::symlink("real", folder.join("linked")).unwrap();
    std::os::unix::fs::symlink("real/missing.md", folder.join("dangling.md")).unwrap();
    std::os::unix::fs::symlink("documents", root.path().join("definitions/tasks/run/alias"))
        .unwrap();
    let check = |path: &str| refuse_symlinks(root.path(), &format!("definitions/{path}"));

    assert_eq!(
        check("tasks/run/documents/linked/new.md"),
        Err(DocumentRefusal::Symlink)
    );
    assert_eq!(
        check("tasks/run/documents/dangling.md"),
        Err(DocumentRefusal::Symlink)
    );
    assert_eq!(
        check("tasks/run/alias/new.md"),
        Err(DocumentRefusal::Symlink)
    );
    assert_eq!(check("tasks/run/documents/real/new.md"), Ok(()));
    assert_eq!(check("tasks/other/documents/deep/new.md"), Ok(()));
}

#[gpui::test]
async fn nothing_is_written_while_project_writes_are_off(cx: &mut TestAppContext) {
    let mut world = World::new(cx, true);
    let run = world.add_run();
    let main = world.main();
    project_writes(cx, false);

    let refused = world
        .write(request(&run, 1, NOTES, "notes\n", None), cx)
        .await
        .unwrap_err();

    assert_eq!(refused, DocumentRefusal::Off);
    assert_eq!(world.main(), main);
    assert!(world.all_changes().is_empty());
}

#[gpui::test]
async fn the_sink_is_set_while_the_setting_is_on_and_cleared_when_it_goes_off(
    cx: &mut TestAppContext,
) {
    let mut world = World::new(cx, true);
    let run = world.add_run();
    cx.update(clear_document_sink);

    project_writes(cx, true);
    cx.update(crate::follow_project_writes);
    assert!(cx.update(|cx| document_sink(cx).is_some()));

    project_writes(cx, false);
    cx.update(crate::follow_project_writes);
    assert!(cx.update(|cx| document_sink(cx).is_none()));
    let refused = cx
        .update(|cx| write_document(request(&run, 1, NOTES, "notes\n", None), cx))
        .await
        .unwrap_err();
    assert_eq!(refused, DocumentRefusal::Off);
    assert_eq!(world.open_changes(), 0);
}

#[gpui::test]
async fn the_second_write_from_one_base_to_a_path_is_refused_as_a_conflict(
    cx: &mut TestAppContext,
) {
    let mut world = World::new(cx, true);
    let first_run = world.add_run();
    let second_run = world.add_run();
    let base = world.main();

    let landed = world
        .write(
            request(&first_run, 1, NOTES, "the first run's notes", Some(&base)),
            cx,
        )
        .await
        .unwrap();
    let refused = world
        .write(
            request(&second_run, 1, NOTES, "the second run's notes", Some(&base)),
            cx,
        )
        .await
        .unwrap_err();

    assert_eq!(
        refused,
        DocumentRefusal::Conflict {
            path: NOTES_PATH.to_string()
        }
    );
    // One landed, and the loser left no working copy.
    assert_eq!(world.main(), landed.commit);
    assert_eq!(
        file_at_main(&world.repo, NOTES_PATH).as_deref(),
        Some("the first run's notes")
    );
    assert_eq!(world.open_changes(), 0);
}

#[gpui::test]
async fn a_write_that_stopped_after_its_row_lands_once_when_it_comes_again(
    cx: &mut TestAppContext,
) {
    let mut world = World::new(cx, false);
    let run = world.add_run();
    let before = world.commits();
    let write = request(&run, 1, NOTES, "notes\n", None);
    let mut events = world.repo.landing_events();

    // The landing waits for a person; the process stops with the write open.
    let stopped = world.write(write.clone(), cx);
    wait_for_event(&mut events, |_, event| {
        matches!(event, LandingEvent::Waiting { reason, .. }
            if reason.starts_with("waiting for approval"))
    })
    .await;
    drop(stopped);
    assert_eq!(world.state(&write, cx).await, DocumentWriteState::Open);
    assert_eq!(world.commits(), before);

    // A new process finds the change open; the write that comes again lets go of it and lands
    // once.
    world.approving.store(true, Ordering::SeqCst);
    world.new_sink();
    assert_eq!(world.state(&write, cx).await, DocumentWriteState::Open);
    let receipt = world.write(write.clone(), cx).await.unwrap();

    assert_eq!(world.commits(), before + 1);
    assert_eq!(receipt.commit, world.main());
    assert_eq!(world.state(&write, cx).await, DocumentWriteState::Landed);
    assert_eq!(world.open_changes(), 0);
    let states: Vec<_> = world
        .all_changes()
        .into_iter()
        .map(|row| row.state)
        .collect();
    assert_eq!(states, [ChangeState::Landed, ChangeState::Abandoned]);

    // Once more, and the receipt is given back without a second commit.
    let again = world.write(write.clone(), cx).await.unwrap();
    assert_eq!(again, receipt);
    assert_eq!(world.commits(), before + 1);
}

#[gpui::test]
async fn a_key_nothing_wrote_is_unknown(cx: &mut TestAppContext) {
    let mut world = World::new(cx, true);
    let run = world.add_run();
    let write = request(&run, 1, NOTES, "notes\n", None);

    assert_eq!(world.state(&write, cx).await, DocumentWriteState::Unknown);
    // The attempt and the path are part of the key.
    let other_attempt = request(&run, 2, NOTES, "notes\n", None);
    let other_path = request(&run, 1, "other.md", "notes\n", None);
    assert_ne!(write_key(&write), write_key(&other_attempt));
    assert_ne!(write_key(&write), write_key(&other_path));
    assert_eq!(write_key(&write), write_key(&write.clone()));
}

/// A remote main kept in a bare repository: the landing takes the lock at once, fetches the
/// remote main into the project's repository, and pushes under a lease on what it fetched.
struct BareRemote {
    git: Git,
    repository: PathBuf,
    bare: PathBuf,
}

impl BareRemote {
    fn run(&self, directory: &Path, args: &[&str]) -> Result<String, StateError> {
        block_on(self.git.run(directory, args))
            .map_err(|error| StateError::RemoteUnreachable(error.to_string()))
    }

    fn main(&self) -> Option<String> {
        self.run(
            &self.bare,
            &["rev-parse", "--verify", "-q", "refs/heads/main"],
        )
        .ok()
        .map(|text| text.trim().to_string())
    }
}

/// What the remote's task refs say is started: nothing.
struct NothingStarted;

impl LiveSource for NothingStarted {
    fn name(&self) -> &str {
        "none"
    }

    fn started(&self, _task_id: &str) -> bool {
        false
    }
}

impl RemoteLanding for BareRemote {
    fn lock(
        &self,
        _main: &RemoteMain,
        _limit: std::time::Duration,
    ) -> Task<Result<RemoteLock, StateError>> {
        Task::ready(Ok(RemoteLock::Taken(RemoteLockGuard::new(|| {
            Task::ready(())
        }))))
    }

    fn fetch(&self, _main: &RemoteMain) -> Task<Result<FetchedMain, StateError>> {
        let bare = self.bare.to_string_lossy().to_string();
        let fetched = self
            .run(
                &self.repository,
                &[
                    "fetch",
                    "-q",
                    &bare,
                    "+refs/heads/main:refs/bongos-test/remote-main",
                ],
            )
            .and_then(|_| {
                self.run(
                    &self.repository,
                    &["rev-parse", "refs/bongos-test/remote-main"],
                )
            });
        Task::ready(fetched.map(|main| FetchedMain {
            main: Some(main.trim().to_string()),
            live: Arc::new(NothingStarted),
        }))
    }

    fn push(
        &self,
        _main: &RemoteMain,
        commit: &str,
        expected: Option<&str>,
    ) -> Task<Result<(), StateError>> {
        let bare = self.bare.to_string_lossy().to_string();
        let lease = format!(
            "--force-with-lease=refs/heads/main:{}",
            expected.unwrap_or_default()
        );
        let pushed = self
            .run(
                &self.repository,
                &[
                    "push",
                    "-q",
                    &lease,
                    &bare,
                    &format!("{commit}:refs/heads/main"),
                ],
            )
            .map(|_| ());
        Task::ready(pushed)
    }

    fn retry(&self) -> RetryPolicy {
        RetryPolicy::default()
    }

    fn pause(&self, _retries: u32) -> Task<()> {
        Task::ready(())
    }
}

/// An authority whose main lives on a [`BareRemote`], the rest the local authority's.
struct RemoteMainAuthority {
    local: LocalAuthority,
    remote: Arc<BareRemote>,
}

impl AuthoritySystem for RemoteMainAuthority {
    fn engine_id(&self) -> &EngineId {
        self.local.engine_id()
    }

    fn record(&self) -> &AuthorityRecord {
        self.local.record()
    }

    fn sentence(&self) -> String {
        "main kept on a remote".to_string()
    }

    fn shared(&self) -> SharedWrites {
        self.local.shared()
    }

    fn landing(&self) -> LandingRoute {
        LandingRoute::Remote(self.remote.clone())
    }

    fn locks(&self) -> Option<Arc<dyn SharedLocks>> {
        None
    }

    fn provenance(&self, namespace: &str) -> Provenance {
        self.local.provenance(namespace)
    }

    fn approvals_here(&self) -> bool {
        self.local.approvals_here()
    }

    fn readiness(&self, env: &EngineEnvironment) -> Task<Vec<Missing>> {
        self.local.readiness(env)
    }

    fn refresh(&self) -> Task<anyhow::Result<RefreshReport>> {
        self.local.refresh()
    }

    fn handoff(&self) -> Arc<dyn HandoffSide> {
        self.local.handoff()
    }
}

#[gpui::test]
async fn a_document_lands_on_the_remote_main_and_a_late_writer_is_refused(cx: &mut TestAppContext) {
    let mut world = World::new(cx, true);
    let first_run = world.add_run();
    let second_run = world.add_run();
    let bare = world.root.path().join("remote.git");
    std::fs::create_dir(&bare).unwrap();
    let remote = Arc::new(BareRemote {
        git: world.repo.git().clone(),
        repository: world.repo.location().repository.clone(),
        bare,
    });
    remote
        .run(&remote.bare, &["init", "--bare", "-q", "."])
        .unwrap();
    let url = remote.bare.to_string_lossy().to_string();
    remote
        .run(
            &remote.repository,
            &["push", "-q", &url, "main:refs/heads/main"],
        )
        .unwrap();
    world.repo.use_authority(Arc::new(RemoteMainAuthority {
        local: LocalAuthority::new(EngineId::new("laptop").unwrap(), AuthorityRecord::default()),
        remote: remote.clone(),
    }));
    let base = world.main();

    let receipt = world
        .write(
            request(&first_run, 1, NOTES, "on the remote", Some(&base)),
            cx,
        )
        .await
        .unwrap();

    // The remote main holds the landing, and so does this machine's.
    assert!(!receipt.replaced);
    assert_eq!(remote.main().as_deref(), Some(receipt.commit.as_str()));
    assert_eq!(world.main(), receipt.commit);
    assert_eq!(
        file_at_main(&world.repo, NOTES_PATH).as_deref(),
        Some("on the remote")
    );
    assert!(message_of(&world.repo, &receipt.commit).contains("Bongos-Document-Write: tasks/run"));

    // A write read at the older main is refused with the path, and moves nothing.
    let refused = world
        .write(request(&second_run, 1, NOTES, "late\n", Some(&base)), cx)
        .await
        .unwrap_err();
    assert_eq!(
        refused,
        DocumentRefusal::Conflict {
            path: NOTES_PATH.to_string()
        }
    );
    assert_eq!(remote.main().as_deref(), Some(receipt.commit.as_str()));
    assert_eq!(world.open_changes(), 0);
}
