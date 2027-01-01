use std::sync::Arc;

mod authority;

pub use authority::{FakeAuthority, FakeState};

use bongos_project_repo_model::{TaskStateRecord, TodoStateRecord};
use bongos_work_model::{Status, TodoState};
use tempfile::TempDir;

use crate::{Location, StateApplyHooks, StateApplyHooksExt as _, StateStore, StateWriter};

/// A project location whose parts are all inside `root`, with an empty state directory.
pub fn location(root: &TempDir) -> Location {
    let folder = root.path().join("project");
    let state = folder.join("state");
    std::fs::create_dir_all(&state).unwrap();
    Location {
        id: "project-1".to_string(),
        repository: folder.join("repository"),
        working_copies: folder.join("working-copies"),
        files: folder.join("files"),
        state,
        folder,
        remote: None,
        converted_from: None,
    }
}

/// A writer with its own hook registry, so tests never share the global one.
pub fn writer(location: &Location, hooks: &StateApplyHooks) -> Arc<StateWriter> {
    Arc::new(StateStore::open_writer_with_hooks(location, hooks).unwrap())
}

pub fn todo(id: &str, state: TodoState) -> TodoStateRecord {
    TodoStateRecord {
        id: Some(id.to_string()),
        state,
        started: None,
    }
}

pub fn task_with_todos(todos: &[(&str, TodoState)]) -> TaskStateRecord {
    TaskStateRecord {
        status: Status::Open,
        todos: todos.iter().map(|(id, state)| todo(id, *state)).collect(),
        ..TaskStateRecord::default()
    }
}

pub fn git() -> crate::Git {
    crate::Git::locate().expect("git is installed").isolated()
}

pub const PROJECT_TOML: &str = "schema = 1\nid = \"project-1\"\ntitle = \"Invoicing\"\n";

/// A definition `task.toml`: a leaf of `kind` with the given todos (id, name).
pub fn definition_toml(id: &str, goal: &str, kind: &str, todos: &[(&str, &str)]) -> String {
    let mut text = format!(
        "schema = 1\nid = \"{id}\"\ngoal = \"{goal}\"\nkind = \"{kind}\"\n\
         created = 2026-01-01T10:00:00Z\n"
    );
    for (todo_id, name) in todos {
        text.push_str(&format!(
            "\n[[todos]]\nid = \"{todo_id}\"\nname = \"{name}\"\n"
        ));
    }
    text
}

/// A project built for tests: its definitions written under the repository's `definitions/`, and
/// optionally committed on `main` in a real git repository, with the state store open and its
/// writer on `ProjectRepo`. The default is the fixture project: the top group `g1` with the leaves
/// `backfill` (`l1`, three todos) and `report` (`l2`, one todo), the test approval rules and the
/// test signer.
pub struct FixtureProject<'a> {
    hooks: Option<&'a StateApplyHooks>,
    git: bool,
    rules: bool,
    plain: bool,
}

impl<'a> FixtureProject<'a> {
    pub fn new() -> Self {
        Self {
            hooks: None,
            git: false,
            rules: true,
            plain: false,
        }
    }

    /// The writer of the state store runs `hooks` (by default, a registry of its own).
    pub fn with_hooks(mut self, hooks: &'a StateApplyHooks) -> Self {
        self.hooks = Some(hooks);
        self
    }

    /// Initializes a git repository in the project's repository and commits the definitions on
    /// `main`.
    pub fn with_git(mut self) -> Self {
        self.git = true;
        self
    }

    /// Without the test approval rules: an agent's, workflow's or healer's change waits for a
    /// person as with no feature's hook registered.
    pub fn bare(mut self) -> Self {
        self.rules = false;
        self
    }

    /// The definitions of a project without todos: the top group `g1` and the leaves `backfill`
    /// (`l1`) and `report` (`l2`).
    pub fn plain_definitions(mut self) -> Self {
        self.plain = true;
        self
    }

    /// The files this builder writes under `definitions/`, as (path, text).
    pub fn definitions(&self) -> Vec<(&'static str, String)> {
        let (backfill, report): (&[(&str, &str)], &[(&str, &str)]) = if self.plain {
            (&[], &[])
        } else {
            (
                &[("t1", "implement"), ("t2", "review"), ("t3", "check")],
                &[("r1", "write")],
            )
        };
        vec![
            ("project.toml", PROJECT_TOML.to_string()),
            (
                "task.toml",
                definition_toml("g1", "Invoicing", "other", &[]),
            ),
            ("plan.md", String::new()),
            (
                "tasks/backfill/task.toml",
                definition_toml("l1", "Backfill", "other", backfill),
            ),
            (
                "tasks/report/task.toml",
                definition_toml("l2", "Report", "other", report),
            ),
        ]
    }

    /// Writes [`Self::definitions`] under `definitions`.
    pub fn write_definitions(&self, definitions: &std::path::Path) {
        for (path, text) in self.definitions() {
            let path = definitions.join(path);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(path, text).unwrap();
        }
    }

    /// The project inside `root`, with its state open.
    pub fn build(self, root: &TempDir) -> crate::ProjectRepo {
        let location = location(root);
        self.write_definitions(&location.repository.join("definitions"));
        std::fs::create_dir_all(&location.files).unwrap();
        let git = git();
        if self.git {
            futures::executor::block_on(async {
                git.init_repo(&location.repository, crate::MAIN_BRANCH)
                    .await
                    .unwrap();
                git.commit_all(&location.repository, "create", &crate::Identity::default())
                    .await
                    .unwrap();
            });
        }
        let fresh;
        let hooks = match self.hooks {
            Some(hooks) => hooks,
            None => {
                fresh = StateApplyHooks::new();
                &fresh
            }
        };
        let writer = writer(&location, hooks);
        let repo = with_test_signer(
            crate::ProjectRepo::new(location, git).with_state(crate::StateHandle::Writer(writer)),
        );
        if self.rules {
            with_test_rules(repo)
        } else {
            repo
        }
    }
}

impl Default for FixtureProject<'_> {
    fn default() -> Self {
        Self::new()
    }
}

/// The definitions of the fixture project: the top group `g1` with the leaves `backfill` (`l1`,
/// three todos) and `report` (`l2`, one todo).
pub fn fixture_definitions() -> Vec<(&'static str, String)> {
    FixtureProject::new().definitions()
}

/// A new-format project in a real git repository inside `root`: the fixture definitions
/// committed on `main`, the state store open with its writer. Returns the repository with its
/// state open.
pub fn fixture_project(root: &TempDir) -> crate::ProjectRepo {
    FixtureProject::new().with_git().build(root)
}

/// [`fixture_project`] whose writer runs `hooks`.
pub fn fixture_project_with_hooks(root: &TempDir, hooks: &StateApplyHooks) -> crate::ProjectRepo {
    FixtureProject::new()
        .with_git()
        .with_hooks(hooks)
        .build(root)
}

/// The approval key of the person at the keyboard in tests: one fixed Ed25519 key, made once.
pub fn test_key() -> &'static [u8] {
    static KEY: std::sync::OnceLock<Vec<u8>> = std::sync::OnceLock::new();
    KEY.get_or_init(|| bongos_approvals_model::generate_pkcs8().unwrap())
}

/// An approval signer that signs with [`test_key`] (or with `key`), claiming `method`, or fails
/// with `error`. It never touches a keyring.
pub struct FakeSigner {
    pub key: Vec<u8>,
    pub method: bongos_approvals_model::Method,
    pub error: Option<bongos_approvals_model::SignError>,
}

impl FakeSigner {
    pub fn new() -> Self {
        Self {
            key: test_key().to_vec(),
            method: bongos_approvals_model::Method::Keyring,
            error: None,
        }
    }
}

impl bongos_approvals_model::ApprovalSigner for FakeSigner {
    fn sign(
        &self,
        mut statement: bongos_approvals_model::ApprovalStatement,
    ) -> futures::future::BoxFuture<
        'static,
        Result<bongos_approvals_model::SignedApproval, bongos_approvals_model::SignError>,
    > {
        let result = match &self.error {
            Some(error) => Err(error.clone()),
            None => {
                statement.method = self.method.clone();
                bongos_approvals_model::sign_with(&self.key, statement)
            }
        };
        Box::pin(futures::future::ready(result))
    }

    fn sign_grant(
        &self,
        grant: bongos_approvals_model::ApprovalGrant,
    ) -> futures::future::BoxFuture<
        'static,
        Result<bongos_approvals_model::SignedGrant, bongos_approvals_model::SignError>,
    > {
        let result = match &self.error {
            Some(error) => Err(error.clone()),
            None => bongos_approvals_model::sign_grant_with(&self.key, grant),
        };
        Box::pin(futures::future::ready(result))
    }
}

/// Trusted approvers holding [`test_key`] for the person at the keyboard, as `edit` leaves it
/// (retired, without a chain, or absent).
pub fn fake_approvers(
    edit: impl FnOnce(&mut Vec<bongos_approvals_model::FixedKey>),
) -> Arc<bongos_approvals_model::FixedApprovers> {
    let mut keys = vec![bongos_approvals_model::FixedKey::trusted(
        person().name,
        bongos_approvals_model::public_key(test_key()).unwrap(),
    )];
    edit(&mut keys);
    Arc::new(bongos_approvals_model::FixedApprovers::new(keys))
}

/// `repo` signing person approvals with a [`FakeSigner`] and verifying them against
/// [`fake_approvers`], whatever the process registered.
pub fn with_test_signer(repo: crate::ProjectRepo) -> crate::ProjectRepo {
    repo.set_approval_signer(Some(Arc::new(FakeSigner::new())));
    repo.set_approval_verifiers(fake_approvers(|_| {}));
    repo
}

/// The host end of one window's socket, in this process: each command crosses as JSON, as on
/// the wire, and runs at `host`'s `HostBoundary` for `peer` at `now` on a thread of its own (the
/// caller may be blocking its own executor, as a window's background task does); an error comes
/// back as its text.
pub struct FakeHost {
    host: crate::ProjectRepo,
    peer: crate::PeerIdentity,
    now: chrono::DateTime<chrono::Utc>,
}

impl crate::StateSink for FakeHost {
    fn apply(
        &self,
        ops: Vec<crate::StateOp>,
        origin: bongos_project_repo_model::Author,
    ) -> gpui::Task<anyhow::Result<()>> {
        gpui::Task::ready(
            crate::HostBoundary::new(self.host.clone()).apply(ops, origin, &self.peer),
        )
    }

    fn repo(&self, command: crate::RepoCommand) -> gpui::Task<anyhow::Result<crate::RepoReply>> {
        let boundary = crate::HostBoundary::new(self.host.clone());
        let reply = std::thread::scope(|scope| {
            scope
                .spawn(|| -> anyhow::Result<crate::RepoReply> {
                    let command: crate::RepoCommand =
                        serde_json::from_value(serde_json::to_value(&command)?)?;
                    let reply = futures::executor::block_on(
                        boundary.accept_now(command, &self.peer, self.now),
                    )
                    .map_err(|error| anyhow::anyhow!("{error:#}"))?;
                    Ok(serde_json::from_value(serde_json::to_value(&reply)?)?)
                })
                .join()
                .expect("the host thread")
        });
        gpui::Task::ready(reply)
    }
}

/// A window of another process on `host`'s project: its own repository on a reader of the store,
/// sending its writes to `host` as `peer` at `now`, and signing with a [`FakeSigner`].
pub fn client_of(
    host: &crate::ProjectRepo,
    peer: crate::PeerIdentity,
    now: chrono::DateTime<chrono::Utc>,
) -> crate::ProjectRepo {
    let reader = StateStore::open_reader(host.location()).unwrap();
    let client = crate::ProjectRepo::new(host.location().clone(), host.git().clone())
        .with_state(crate::StateHandle::Reader(Arc::new(reader)));
    client.replace_sink(Arc::new(FakeHost {
        host: host.clone(),
        peer,
        now,
    }));
    with_test_signer(client)
}

/// The fixture project without the test approval rules: an agent's, workflow's or healer's
/// change waits for a person as with no feature's hook registered.
pub fn bare_fixture_project(root: &TempDir) -> crate::ProjectRepo {
    FixtureProject::new().with_git().bare().build(root)
}

/// The project of `repo` opened again, as after a restart of the process: `repo` must be the
/// last handle on its writer.
pub fn reopen(repo: crate::ProjectRepo, hooks: &StateApplyHooks) -> crate::ProjectRepo {
    with_test_rules(reopen_bare(repo, hooks))
}

/// [`reopen`] without the test approval rules.
pub fn reopen_bare(repo: crate::ProjectRepo, hooks: &StateApplyHooks) -> crate::ProjectRepo {
    let location = repo.location().clone();
    let git = repo.git().clone();
    drop(repo);
    let writer = writer(&location, hooks);
    with_test_signer(
        crate::ProjectRepo::new(location, git).with_state(crate::StateHandle::Writer(writer)),
    )
}

/// An approval hook implementing `rule` that approves every change it is asked about: what the
/// features that implement the automatic rules (the task builder, lanes, the healer) answer for
/// the changes of the landing tests, which are not about approval.
pub struct ApproveRule(pub crate::AutomaticRule);

impl crate::ApprovalHook for ApproveRule {
    fn name(&self) -> &str {
        "test rule"
    }

    fn rule(&self) -> Option<crate::AutomaticRule> {
        Some(self.0)
    }

    fn judge(&self, _input: &crate::ApprovalInput) -> crate::ApprovalOpinion {
        crate::ApprovalOpinion::Approve(format!("test {} rule", self.0.word()))
    }
}

/// `repo` with an [`ApproveRule`] for each automatic rule.
pub fn with_test_rules(repo: crate::ProjectRepo) -> crate::ProjectRepo {
    for rule in [
        crate::AutomaticRule::OwnSubtree,
        crate::AutomaticRule::DeclaredScope,
        crate::AutomaticRule::IndependentReview,
    ] {
        repo.add_approval_hook(Arc::new(ApproveRule(rule)));
    }
    repo
}

/// `repo` with the approval hooks added to it removed.
pub fn without_test_rules(repo: crate::ProjectRepo) -> crate::ProjectRepo {
    repo.engine.local.lock().approval_hooks.clear();
    repo
}

/// Runs git with `args` in the repository of `repo`.
pub fn run_git(repo: &crate::ProjectRepo, args: &[&str]) -> String {
    futures::executor::block_on(repo.git().run(&repo.location().repository, args)).unwrap()
}

/// The commits of every branch and the branch names of the repository.
pub fn refs(repo: &crate::ProjectRepo) -> String {
    futures::executor::block_on(repo.git().run(
        &repo.location().repository,
        &["for-each-ref", "--format=%(refname) %(objectname)"],
    ))
    .unwrap()
}

/// The fixed time landing tests act at.
pub fn start() -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::parse_from_rfc3339("2026-03-01T10:00:00Z")
        .unwrap()
        .with_timezone(&chrono::Utc)
}

/// A person at the keyboard, as a UI action makes one.
pub fn person() -> bongos_project_repo_model::Author {
    keyboard().author
}

pub fn new_copy(
    repo: &crate::ProjectRepo,
    name: &str,
    author: &bongos_project_repo_model::Author,
) -> crate::WorkingCopy {
    futures::executor::block_on(repo.create_working_copy(name, "work/", author, start())).unwrap()
}

/// Writes `text` at `relative` under the working copy's `definitions/`.
pub fn write_definition(copy: &crate::WorkingCopy, relative: &str, text: &str) {
    let path = copy.path.join("definitions").join(relative);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// Adds the leaf task `slug` with id `id` under the top group of the working copy.
pub fn add_task(copy: &crate::WorkingCopy, slug: &str, id: &str) {
    write_definition(
        copy,
        &format!("tasks/{slug}/task.toml"),
        &definition_toml(id, slug, "other", &[]),
    );
}

pub fn request(subject: &str, author: &bongos_project_repo_model::Author) -> crate::LandRequest {
    crate::LandRequest {
        meta: bongos_project_repo_model::ChangeMeta::new(subject, author.clone()),
        mode: crate::LandMode::Land,
    }
}

/// A person at the keyboard, with the marker a UI action holds.
pub fn keyboard() -> bongos_work_model::commands::Context {
    bongos_work_model::commands::Context::at_keyboard(
        bongos_project_repo_model::PersonAtKeyboard::for_test(),
    )
}

/// Lands as `project: land` would: a person author lands as the person at the keyboard (which
/// approves the person's own change), any other author through [`crate::ProjectRepo::land_now`].
pub async fn land_as(
    repo: &crate::ProjectRepo,
    change_id: &str,
    request: crate::LandRequest,
    now: chrono::DateTime<chrono::Utc>,
) -> anyhow::Result<crate::LandingResult> {
    if request.meta.author.kind() == bongos_project_repo_model::AuthorKind::Person {
        repo.land_as_person(change_id, request, keyboard(), now)
            .await
    } else {
        repo.land_now(change_id, request, now).await
    }
}

pub fn land(
    repo: &crate::ProjectRepo,
    copy: &crate::WorkingCopy,
    author: &bongos_project_repo_model::Author,
) -> crate::LandingResult {
    futures::executor::block_on(land_as(
        repo,
        &copy.change_id,
        request("land it", author),
        start(),
    ))
    .unwrap()
}

/// The commit a landing result landed, or a panic naming the result.
pub fn landed(result: crate::LandingResult) -> String {
    match result {
        crate::LandingResult::Landed { commit } => commit,
        other => panic!("expected a landing, got {other:?}"),
    }
}

pub fn main_commit(repo: &crate::ProjectRepo) -> String {
    run_git(repo, &["rev-parse", "main"])
}

pub fn verified(repo: &crate::ProjectRepo) -> Option<String> {
    repo.verified_commit().unwrap().map(|commit| commit.0)
}

/// Commits `files` (paths from the repository root) on top of `main` the way a person running
/// git in the repository would, outside bongos, and moves `main` to it. Returns the commit.
pub async fn outside_commit(
    git: crate::Git,
    repository: std::path::PathBuf,
    files: Vec<(String, String)>,
    message: String,
) -> String {
    static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
    let number = NEXT.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
    let scratch = repository
        .parent()
        .unwrap()
        .join(format!("outside-{number}"));
    let scratch_text = scratch.to_str().unwrap().to_string();
    let main = git.rev_parse(&repository, "main").await.unwrap();
    git.run(
        &repository,
        &["worktree", "add", "-q", "--detach", &scratch_text, &main],
    )
    .await
    .unwrap();
    for (path, text) in files {
        let path = scratch.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    git.run(&scratch, &["add", "-A"]).await.unwrap();
    git.run(
        &scratch,
        &[
            "-c",
            "user.name=someone",
            "-c",
            "user.email=someone@example.com",
            "-c",
            "commit.gpgsign=false",
            "commit",
            "-q",
            "-m",
            &message,
        ],
    )
    .await
    .unwrap();
    let commit = git.rev_parse(&scratch, "HEAD").await.unwrap();
    git.run(
        &repository,
        &["update-ref", "refs/heads/main", &commit, &main],
    )
    .await
    .unwrap();
    git.run(
        &repository,
        &["worktree", "remove", "--force", &scratch_text],
    )
    .await
    .unwrap();
    commit
}

/// [`outside_commit`] of one document, blocking.
pub fn outside_document(repo: &crate::ProjectRepo, name: &str, message: &str) -> String {
    futures::executor::block_on(outside_commit(
        repo.git().clone(),
        repo.location().repository.clone(),
        vec![(format!("definitions/documents/{name}"), format!("{name}\n"))],
        message.to_string(),
    ))
}

/// A state apply hook that counts its calls, remembers which tasks' definitions it saw change,
/// writes a `kv` entry in the landing's transaction, and fails when told to.
pub struct CountingHook {
    pub name: &'static str,
    pub fail: bool,
    pub calls: parking_lot::Mutex<Vec<Vec<String>>>,
}

impl CountingHook {
    pub fn new(name: &'static str, fail: bool) -> Arc<Self> {
        Arc::new(Self {
            name,
            fail,
            calls: parking_lot::Mutex::new(Vec::new()),
        })
    }

    pub fn call_count(&self) -> usize {
        self.calls.lock().len()
    }

    /// A registry holding only this hook.
    pub fn registry(hook: &Arc<Self>) -> StateApplyHooks {
        let hooks = StateApplyHooks::new();
        hooks.register(hook.clone());
        hooks
    }
}

impl crate::StateApplyHook for CountingHook {
    fn name(&self) -> &str {
        self.name
    }

    fn wants(&self, change: &crate::StateApplyChange) -> bool {
        change.old_definitions.is_some()
    }

    fn apply(
        &self,
        tx: &mut crate::StateTx,
        change: &crate::StateApplyChange,
    ) -> anyhow::Result<()> {
        let redefined: Vec<String> = change
            .touched
            .iter()
            .filter(|touch| touch.definition_before != touch.definition_after)
            .map(|touch| touch.id.clone())
            .collect();
        self.calls.lock().push(redefined.clone());
        if self.fail {
            anyhow::bail!("refused on purpose");
        }
        tx.kv("test-hook").put(
            "redefined",
            toml::Value::Array(redefined.into_iter().map(toml::Value::String).collect()),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const HEAD: &str = "schema = 1\nid = ";

    fn written(project: &FixtureProject) -> Vec<(String, String)> {
        let root = TempDir::new().unwrap();
        project.write_definitions(root.path());
        let mut files = Vec::new();
        let mut pending = vec![root.path().to_path_buf()];
        while let Some(dir) = pending.pop() {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.is_dir() {
                    pending.push(path);
                } else {
                    files.push((
                        path.strip_prefix(root.path())
                            .unwrap()
                            .to_str()
                            .unwrap()
                            .to_string(),
                        std::fs::read_to_string(&path).unwrap(),
                    ));
                }
            }
        }
        files.sort();
        files
    }

    fn expected(files: &[(&str, &str)]) -> Vec<(String, String)> {
        let mut files: Vec<(String, String)> = files
            .iter()
            .map(|(path, text)| (path.to_string(), text.to_string()))
            .collect();
        files.sort();
        files
    }

    #[test]
    fn plain_definitions_write_the_files_of_the_authority_landing_tests() {
        let text = |id: &str, goal: &str| {
            format!(
                "{HEAD}\"{id}\"\ngoal = \"{goal}\"\nkind = \"other\"\n\
                 created = 2026-01-01T10:00:00Z\n"
            )
        };
        let (g1, l1, l2) = (
            text("g1", "Invoicing"),
            text("l1", "Backfill"),
            text("l2", "Report"),
        );
        assert_eq!(
            g1,
            "schema = 1\nid = \"g1\"\ngoal = \"Invoicing\"\nkind = \"other\"\ncreated = 2026-01-01T10:00:00Z\n"
        );
        assert_eq!(
            written(&FixtureProject::new().plain_definitions()),
            expected(&[
                (
                    "project.toml",
                    "schema = 1\nid = \"project-1\"\ntitle = \"Invoicing\"\n"
                ),
                ("task.toml", &g1),
                ("plan.md", ""),
                ("tasks/backfill/task.toml", &l1),
                ("tasks/report/task.toml", &l2),
            ])
        );
    }

    #[test]
    fn the_default_fixture_writes_the_files_fixture_definitions_wrote() {
        let toml = |id: &str, goal: &str, todos: &str| {
            format!(
                "schema = 1\nid = \"{id}\"\ngoal = \"{goal}\"\nkind = \"other\"\n\
                 created = 2026-01-01T10:00:00Z\n{todos}"
            )
        };
        let backfill = toml(
            "l1",
            "Backfill",
            "\n[[todos]]\nid = \"t1\"\nname = \"implement\"\n\
             \n[[todos]]\nid = \"t2\"\nname = \"review\"\n\
             \n[[todos]]\nid = \"t3\"\nname = \"check\"\n",
        );
        let report = toml(
            "l2",
            "Report",
            "\n[[todos]]\nid = \"r1\"\nname = \"write\"\n",
        );
        let group = toml("g1", "Invoicing", "");
        let files = expected(&[
            (
                "project.toml",
                "schema = 1\nid = \"project-1\"\ntitle = \"Invoicing\"\n",
            ),
            ("task.toml", &group),
            ("plan.md", ""),
            ("tasks/backfill/task.toml", &backfill),
            ("tasks/report/task.toml", &report),
        ]);
        assert_eq!(written(&FixtureProject::new()), files);
        let mut helper: Vec<(String, String)> = fixture_definitions()
            .into_iter()
            .map(|(path, text)| (path.to_string(), text))
            .collect();
        helper.sort();
        assert_eq!(helper, files);
    }
}
