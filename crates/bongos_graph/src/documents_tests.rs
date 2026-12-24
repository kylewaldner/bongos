//! Tests of the document sink: documents landing through a real project repository, under the
//! local authority and under a fake remote main.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};

use bongos_project_repo::{
    ApprovalHook, ApprovalInput, ApprovalOpinion, AuthoritySystem, AutomaticRule, ChangeFilter,
    ChangeState, CheckInput, EngineEnvironment, FetchedMain, Git, HandoffSide, LandingCheck,
    LandingEvent, LandingRoute, LocalAuthority, MAIN_BRANCH, Missing, ProjectRepo, RefreshReport,
    RemoteLanding, RemoteLock, RemoteLockGuard, RemoteMain, SharedLocks, SharedWrites, StateError,
};
use bongos_project_repo_model::authority::{AuthorityRecord, EngineId, Provenance, RetryPolicy};
use bongos_project_repo_model::checks::{CheckOutcome, CheckPhase, LiveSource};
use bongos_project_repo_model::documents::{DocumentFolder, DocumentPath, TaskFolder};
use bongos_workflow::WorkflowsSettings;
use bongos_workflow::project_writes::{
    DocumentReceipt, DocumentRefusal, DocumentSink as _, DocumentWrite, DocumentWriteState,
    clear_document_sink, document_sink, write_document,
};
use bongos_workflow_model::NodeKey;
use futures::FutureExt as _;
use futures::executor::block_on;
use futures::future::BoxFuture;
use gpui::{BorrowAppContext as _, Task, TestAppContext};
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;

use crate::documents::{DOCUMENT_LANDINGS, Documents, refuse_symlinks, write_key};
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
        content: content.as_bytes().to_vec(),
        base_commit: base.map(str::to_string),
    }
}

/// A write of `rel` by a run on the task folder `task_folder`, into the `documents/` of
/// `path_folder` as `folder` names it.
fn request_in(
    run: &str,
    task_folder: &str,
    folder: DocumentFolder,
    path_folder: &str,
    rel: &str,
) -> DocumentWrite {
    DocumentWrite {
        folder,
        task_folder: TaskFolder::new(task_folder).unwrap(),
        path: DocumentPath::parse(&TaskFolder::new(path_folder).unwrap(), rel).unwrap(),
        ..request(run, 1, rel, "notes\n", None)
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
        Self::assemble(cx, root, repo, approving, false)
    }

    /// A world whose documents are judged by the app's own `graph-edits-scope` hook alone.
    fn judged_by_the_scope_hook(cx: &mut TestAppContext) -> Self {
        let root = TempDir::new().unwrap();
        let repo = project_in(&root, "project", PROJECT_ID, PROJECT_TITLE, &[]);
        Self::assemble(cx, root, repo, false, true)
    }

    fn assemble(
        cx: &mut TestAppContext,
        root: TempDir,
        repo: ProjectRepo,
        approving: bool,
        scope_hook: bool,
    ) -> Self {
        cx.executor().allow_parking();
        project_writes(cx, true);
        let open = Arc::new(AtomicBool::new(approving));
        let runs = FakeRuns::default();
        if scope_hook {
            repo.add_approval_hook(crate::test_support::scope_hook(&runs));
        } else {
            repo.add_approval_hook(Arc::new(ApproveDocuments { open: open.clone() }));
        }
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

    /// A run of the project on its task `run`, live in this process; its id.
    fn add_run(&mut self) -> String {
        self.add_run_on(RUN_TASK)
    }

    /// A run of the project on the task `task`, live in this process; its id.
    fn add_run_on(&mut self, task: &str) -> String {
        self.next_run += 1;
        let id = format!("01900000-0000-7000-8000-{:012}", self.next_run);
        self.runs.add(
            &id,
            profile_run(&definition("own-subtree"), &self.repo, task),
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
async fn an_image_lands_byte_for_byte(cx: &mut TestAppContext) {
    let mut world = World::new(cx, true);
    let run = world.add_run();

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
    let landed = world
        .write(
            DocumentWrite {
                content: png.clone(),
                ..request(&run, 1, "diagram.png", "", None)
            },
            cx,
        )
        .await
        .unwrap();

    #[allow(clippy::disallowed_methods)]
    let shown = std::process::Command::new("git")
        .arg("-C")
        .arg(&world.repo.location().repository)
        .args([
            "show",
            &format!(
                "{}:definitions/tasks/run/documents/diagram.png",
                landed.commit
            ),
        ])
        .output()
        .unwrap();
    assert!(shown.status.success());
    assert_eq!(shown.stdout, png);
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

#[gpui::test]
async fn a_document_lands_on_the_approval_of_the_graph_edits_scope_hook(cx: &mut TestAppContext) {
    // The hook alone judges: the profile planner's graph edits would need a person's
    // confirmation, so only the document write rule can land it.
    let mut world = World::judged_by_the_scope_hook(cx);
    let run = world.add_run();

    let receipt = world
        .write(request(&run, 1, NOTES, "judged notes", None), cx)
        .await
        .unwrap();

    assert_eq!(receipt.commit, world.main());
    assert_eq!(
        file_at_main(&world.repo, NOTES_PATH).as_deref(),
        Some("judged notes")
    );
    let [row] = world.all_changes().try_into().unwrap();
    assert_eq!(
        crate::scope_hook_tests::approval_line(&world.repo, &row.change_id),
        "approved automatically: document write of planner inside definitions/tasks/run/documents/"
    );
}

#[gpui::test]
async fn a_new_document_another_run_landed_first_is_refused_as_a_conflict(cx: &mut TestAppContext) {
    let mut world = World::new(cx, true);
    let first_run = world.add_run();
    let second_run = world.add_run();
    let landed = world
        .write(
            request(&first_run, 1, NOTES, "the first run's notes", None),
            cx,
        )
        .await
        .unwrap();

    // The second run read no document either: it must not replace the one that landed unread.
    let refused = world
        .write(
            request(&second_run, 1, NOTES, "the second run's notes", None),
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
    assert_eq!(world.main(), landed.commit);
    assert_eq!(
        file_at_main(&world.repo, NOTES_PATH).as_deref(),
        Some("the first run's notes")
    );
    assert_eq!(world.open_changes(), 0);
}

#[gpui::test]
async fn two_writes_held_for_approval_at_once_land_one_and_refuse_the_other(
    cx: &mut TestAppContext,
) {
    let mut world = World::new(cx, false);
    let runs = [world.add_run(), world.add_run()];
    let elsewhere = world.add_run();
    let before = world.commits();
    let mut events = world.repo.landing_events();

    // Both read main without the document and wait for approval at the same time.
    let writes: Vec<_> = runs
        .iter()
        .map(|run| {
            let write = request(run, 1, NOTES, &format!("notes of {run}"), None);
            world.write(write, cx)
        })
        .collect();
    let mut waiting = BTreeSet::new();
    while waiting.len() < 2 {
        let (change_id, _) = wait_for_event(&mut events, |_, event| {
            matches!(event, LandingEvent::Waiting { reason, .. }
                if reason.starts_with("waiting for approval"))
        })
        .await;
        waiting.insert(change_id);
    }

    // Approvals open; a write of another document lands and wakes the two held ones.
    world.approving.store(true, Ordering::SeqCst);
    world
        .write(request(&elsewhere, 1, "other.md", "other\n", None), cx)
        .await
        .unwrap();
    let mut results = Vec::new();
    for write in writes {
        results.push(write.await);
    }

    let landed: Vec<_> = results
        .iter()
        .filter_map(|result| result.as_ref().ok())
        .collect();
    let refused: Vec<_> = results
        .iter()
        .filter_map(|result| result.as_ref().err())
        .collect();
    assert_eq!(landed.len(), 1, "{results:?}");
    assert_eq!(
        refused,
        [&DocumentRefusal::Conflict {
            path: NOTES_PATH.to_string()
        }]
    );
    let winner = &runs[results.iter().position(Result::is_ok).unwrap()];
    assert_eq!(
        file_at_main(&world.repo, NOTES_PATH),
        Some(format!("notes of {winner}"))
    );
    assert_eq!(world.commits(), before + 2);
    assert_eq!(world.open_changes(), 0);
}

/// A check that never reaches a verdict, counting its runs.
struct NoVerdict {
    runs: Arc<AtomicUsize>,
}

impl LandingCheck for NoVerdict {
    fn name(&self) -> &str {
        "no-verdict-test"
    }

    fn phase(&self) -> CheckPhase {
        CheckPhase::BeforeQueue
    }

    fn run(&self, _input: CheckInput) -> BoxFuture<'static, CheckOutcome> {
        self.runs.fetch_add(1, Ordering::SeqCst);
        async { CheckOutcome::no_verdict("the test reads nothing") }.boxed()
    }
}

#[gpui::test]
async fn a_landing_with_no_verdict_is_landed_again_then_the_write_is_refused(
    cx: &mut TestAppContext,
) {
    let mut world = World::new(cx, true);
    let checked = Arc::new(AtomicUsize::new(0));
    world.repo.add_landing_check(Arc::new(NoVerdict {
        runs: checked.clone(),
    }));
    let run = world.add_run();
    let main = world.main();

    let refused = world
        .write(request(&run, 1, NOTES, "notes\n", None), cx)
        .await
        .unwrap_err();

    let DocumentRefusal::Other(reason) = &refused else {
        panic!("refused {refused:?}");
    };
    assert!(
        reason.starts_with(&format!(
            "the landing gave no verdict {DOCUMENT_LANDINGS} times"
        )),
        "{reason}"
    );
    assert!(reason.contains("the test reads nothing"), "{reason}");
    assert_eq!(checked.load(Ordering::SeqCst), DOCUMENT_LANDINGS);
    // Nothing landed, and the change was abandoned.
    assert_eq!(world.main(), main);
    assert_eq!(world.open_changes(), 0);
    let states: Vec<_> = world
        .all_changes()
        .into_iter()
        .map(|row| row.state)
        .collect();
    assert_eq!(states, [ChangeState::Abandoned]);
}

#[gpui::test]
async fn a_write_is_confined_to_the_folder_of_the_runs_task(cx: &mut TestAppContext) {
    let mut world = World::new(cx, true);
    let run = world.add_run();
    let leaf = world.add_run_on("a");
    let top_leaf = world.add_run_on("other");
    let main = world.main();

    // The task folder of another task, and a path outside the task's own folder.
    let mut refused = |write| {
        let task = world.write(write, cx);
        async move { task.await.unwrap_err() }
    };
    assert_eq!(
        refused(request_in(
            &run,
            "tasks/other",
            DocumentFolder::Task,
            "tasks/other",
            NOTES
        ))
        .await,
        DocumentRefusal::Other("tasks/other is not the folder of the run's task run".to_string())
    );
    assert_eq!(
        refused(request_in(
            &run,
            "tasks/run",
            DocumentFolder::Task,
            "tasks/run/tasks/a",
            NOTES
        ))
        .await,
        DocumentRefusal::Path(
            "tasks/run/tasks/a/documents/notes.md is outside tasks/run/documents, the only folder \
             this write may change"
                .to_string()
        )
    );
    // A leaf's group folder is its parent's; a top-level leaf is in no group.
    assert_eq!(
        refused(request_in(
            &leaf,
            "tasks/run/tasks/a",
            DocumentFolder::Group,
            "tasks/run/tasks/a",
            NOTES
        ))
        .await,
        DocumentRefusal::Path(
            "tasks/run/tasks/a/documents/notes.md is outside tasks/run/documents, the only \
             folder this write may change"
                .to_string()
        )
    );
    assert_eq!(
        refused(request_in(
            &top_leaf,
            "tasks/other",
            DocumentFolder::Group,
            "tasks/other",
            NOTES
        ))
        .await,
        DocumentRefusal::Other("this run's task is not in a group".to_string())
    );
    assert_eq!(world.main(), main);
    assert!(world.all_changes().is_empty());

    // The leaf writes into its group folder; a task with children is its own group.
    world
        .write(
            request_in(
                &leaf,
                "tasks/run/tasks/a",
                DocumentFolder::Group,
                "tasks/run",
                "plan.md",
            ),
            cx,
        )
        .await
        .unwrap();
    world
        .write(
            request_in(
                &run,
                "tasks/run",
                DocumentFolder::Group,
                "tasks/run",
                "group.md",
            ),
            cx,
        )
        .await
        .unwrap();
    assert_eq!(
        file_at_main(&world.repo, "tasks/run/documents/plan.md").as_deref(),
        Some("notes")
    );
    assert_eq!(
        file_at_main(&world.repo, "tasks/run/documents/group.md").as_deref(),
        Some("notes")
    );
}

// A failed read of what a landing replaced logs no git error on a hosted job, which may name the
// repository's path; the desktop keeps it.
#[test]
fn a_hosted_replaced_warning_leaves_out_the_git_error() {
    let error = "fatal: not a git repository: /work/acme/billing-plans/.git";
    let hosted = crate::documents::replaced_warning("c3", &error, true);
    assert_eq!(hosted, "documents: what c3 replaced could not be read");
    assert!(!hosted.contains("billing-plans"), "{hosted}");
    let desktop = crate::documents::replaced_warning("c3", &error, false);
    assert!(desktop.contains(error), "{desktop}");
}

const HOSTED_TOKEN: &str = "tok-2b8d-hosted-secret";

/// A hosted job's write filter: `<secret>` in place of [`HOSTED_TOKEN`].
struct HostedFilter;

impl bongos_workflow::project_writes::HostedWriteFilter for HostedFilter {
    fn document_content(&self, content: String) -> String {
        content.replace(HOSTED_TOKEN, "<secret>")
    }

    fn text(&self, text: &str) -> String {
        text.replace(HOSTED_TOKEN, "<secret>")
    }
}

/// The main commit the run read, with no documents yet.
struct MainSource(String);

impl bongos_workflow::project_writes::DocumentsSource for MainSource {
    fn main_commit(&self) -> Result<String, String> {
        Ok(self.0.clone())
    }

    fn read_folder(
        &self,
        _: &str,
        _: &TaskFolder,
    ) -> Result<Vec<bongos_workflow::project_writes::FolderFile>, String> {
        Ok(Vec::new())
    }
}

// A hosted job's document lands on the remote main through the document-write path with its
// secret scrubbed, and its receipt names it `<document 1>`, never its path.
#[gpui::test]
async fn a_hosted_document_lands_scrubbed_on_the_remote_main(cx: &mut TestAppContext) {
    use bongos_workflow::builtin_document_write::{ViewWrite, write_in_view};
    use bongos_workflow::documents_view::{materialize, remove_view};
    use bongos_workflow::project_writes::{
        clear_write_filter, set_document_sink, set_write_filter,
    };

    let mut world = World::new(cx, true);
    let run = world.add_run();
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
        local: LocalAuthority::new(EngineId::new("runner").unwrap(), AuthorityRecord::default()),
        remote: remote.clone(),
    }));
    let run_dir = world.root.path().join("run-state");
    std::fs::create_dir_all(&run_dir).unwrap();
    materialize(
        &run_dir,
        &[],
        &MainSource(world.main()),
        &run_folder(),
        false,
    )
    .unwrap();
    let projects = vec![OpenProject {
        repo: world.repo.clone(),
        title: PROJECT_TITLE.to_string(),
    }];
    #[allow(clippy::arc_with_non_send_sync)]
    let sink = Arc::new(
        Documents::new(
            Rc::new(move |_| projects.clone()),
            Arc::new(world.runs.clone()),
        )
        .with_clock(Rc::new(now)),
    );
    cx.update(|cx| {
        set_document_sink(sink, cx);
        set_write_filter(Arc::new(HostedFilter), cx);
    });

    let landing = cx.update(|cx| {
        write_in_view(
            ViewWrite {
                run_dir: run_dir.clone(),
                run: run.clone(),
                key: NodeKey::new("write", 1),
                attempt: 1,
                path: NOTES.to_string(),
                folder: DocumentFolder::Task,
                content: format!("deploy with {HOSTED_TOKEN}").into_bytes(),
            },
            cx,
        )
    });
    let receipt = landing.await.expect("lands");

    assert_eq!(receipt.path, "<document 1>");
    assert_eq!(remote.main().as_deref(), Some(receipt.commit.as_str()));
    assert_eq!(
        file_at_main(&world.repo, NOTES_PATH).as_deref(),
        Some("deploy with <secret>")
    );
    cx.update(|cx| {
        clear_write_filter(cx);
        clear_document_sink(cx);
    });
    remove_view(&run_dir);
}
