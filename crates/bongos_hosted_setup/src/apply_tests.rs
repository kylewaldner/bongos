//! The headless apply, over local bare repositories: the forge reads the files from them, the
//! real git writes push to them, and pull requests and the other forge calls are in memory.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use bongos_approvals::keys::{ApprovalKeyStore as _, FakeKeyStore, KeyPair};
use bongos_approvals_model::{
    FixedApprovers, FixedKey, ProofMethod, ProtectedChangeStatement, sign_protected_change_with,
};
use bongos_core::time::FakeClock;
use bongos_forge::{
    ActionsPermissions, BranchRule, CallOptions, EnvironmentInfo, FakeForge, FileContent, Forge,
    ForgeError, JobInfo, PrInfo, PrRequest, PrState, RepoInfo, RepoRef, RunInfo, SecretScope,
    SelectedActions, Token, WorkflowInfo,
};
use bongos_hosted::requirements_api::ApiLimits;
use bongos_hosted::scrub::SECRET;
use bongos_hosted::set_up::{BRANCH, Proposal, SetUpInput, Writes};
use bongos_hosted_model::generate::{
    FileTarget, GenerateOptions, GeneratedFile, HASH_MARKER, content_hash, is_edited,
};
use bongos_hosted_model::plan::fixtures::{Fixture, host_is_project, private_with_host};
use bongos_hosted_model::setup::FileChange as Listed;
use bongos_project_repo::ApprovalPolicy;
use chrono::{DateTime, Utc};

use crate::apply::{ApplyOutput, ApplyRequest, NO_LINE, STALE, apply_plan, approval_policy_of};
use crate::git_writes::GitWrites;
use crate::plan::{
    Call, GhListing, PlanOutput, PlanRequest, PlanVerb, compute_plan, fallback_scrub,
    gh_list_workflows_with, parse_args, workflows_of_listing,
};

pub(crate) const PROJECT: &str = "owner/project";
pub(crate) const HOST: &str = "owner/actions-host";
pub(crate) const PROJECT_ID: &str = "project-1";
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const TOKEN: &str = "ghp_Zx9SECRETvalue0123456789";

pub(crate) fn now() -> DateTime<Utc> {
    DateTime::from_timestamp(1_800_000_000, 0).expect("a valid timestamp")
}

pub(crate) fn clock() -> FakeClock {
    FakeClock::new()
}

fn isolated() -> Vec<(&'static str, &'static str)> {
    vec![
        ("GIT_CONFIG_GLOBAL", "/dev/null"),
        ("GIT_CONFIG_NOSYSTEM", "1"),
        ("GIT_AUTHOR_NAME", "t"),
        ("GIT_AUTHOR_EMAIL", "t@example.com"),
        ("GIT_COMMITTER_NAME", "t"),
        ("GIT_COMMITTER_EMAIL", "t@example.com"),
    ]
}

fn git_output(dir: &Path, args: &[&str]) -> std::process::Output {
    bongos_test_support::git::Isolation::new().output_in(dir, args)
}

pub(crate) fn git(dir: &Path, args: &[&str]) -> String {
    let output = git_output(dir, args);
    assert!(
        output.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).into_owned()
}

#[derive(Default)]
struct State {
    prs: Vec<(String, PrInfo)>,
    /// The forge calls, by method name.
    calls: Vec<String>,
    /// Methods that fail with the given error, every time.
    failures: BTreeMap<&'static str, ForgeError>,
}

/// The forge over a folder of bare repositories `<owner>/<name>.git`: files are read from them,
/// a workflow exists when its file is on the default branch, pull requests are in memory, and
/// the calls the requirements make are answered by a [`FakeForge`].
pub(crate) struct Hub {
    _root: tempfile::TempDir,
    base: PathBuf,
    defaults: BTreeMap<String, String>,
    state: Mutex<State>,
    pub(crate) fake: Arc<FakeForge>,
}

impl Hub {
    /// The bare repositories `repos` (`(slug, default branch)`), each with one commit.
    pub(crate) fn new(repos: &[(&str, &str)]) -> Arc<Self> {
        let root = tempfile::tempdir().unwrap();
        let base = root.path().join("remotes");
        let seed = root.path().join("seed");
        let mut defaults = BTreeMap::new();
        for (slug, branch) in repos {
            let bare = base.join(format!("{slug}.git"));
            std::fs::create_dir_all(&bare).unwrap();
            git(&bare, &["init", "--quiet", "--bare", "-b", branch]);
            let work = seed.join(slug);
            std::fs::create_dir_all(&work).unwrap();
            git(&work, &["init", "--quiet", "-b", branch]);
            std::fs::write(work.join("README.md"), "hello\n").unwrap();
            git(&work, &["add", "README.md"]);
            git(&work, &["commit", "--quiet", "-m", "first"]);
            git(&work, &["push", "--quiet", bare.to_str().unwrap(), branch]);
            defaults.insert(slug.to_string(), branch.to_string());
        }
        let fake = FakeForge::new();
        fake.default_secret_names(Ok(Vec::new()));
        Arc::new(Self {
            _root: root,
            base,
            defaults,
            state: Mutex::new(State::default()),
            fake,
        })
    }

    pub(crate) fn bare(&self, repo: &str) -> PathBuf {
        self.base.join(format!("{repo}.git"))
    }

    fn default_of(&self, repo: &str) -> String {
        self.defaults
            .get(repo)
            .cloned()
            .unwrap_or_else(|| "main".into())
    }

    fn enter(&self, method: &'static str) -> Result<(), ForgeError> {
        let mut state = self.state.lock().unwrap();
        state.calls.push(method.to_string());
        match state.failures.get(method) {
            Some(error) => Err(error.clone()),
            None => Ok(()),
        }
    }

    /// A fake merge of the open pull requests of `repo`: its default branch moves to the pushed
    /// branch and the pull requests read as merged.
    pub(crate) fn merge(&self, repo: &str) {
        let branch = self.default_of(repo);
        git(
            &self.bare(repo),
            &[
                "update-ref",
                &format!("refs/heads/{branch}"),
                &format!("refs/heads/{BRANCH}"),
            ],
        );
        let mut state = self.state.lock().unwrap();
        for (_, pr) in state.prs.iter_mut().filter(|(r, _)| r == repo) {
            pr.state = PrState::Merged;
        }
    }

    pub(crate) fn fail(&self, method: &'static str, error: ForgeError) {
        self.state.lock().unwrap().failures.insert(method, error);
    }

    pub(crate) fn count(&self, method: &str) -> usize {
        let state = self.state.lock().unwrap();
        state.calls.iter().filter(|call| *call == method).count()
    }

    /// The text of `path` at `git_ref` of `repo`, `None` when it has none.
    pub(crate) fn show(&self, repo: &str, git_ref: &str, path: &str) -> Option<String> {
        let bare = self.bare(repo);
        if !bare.exists() {
            return None;
        }
        let output = git_output(&bare, &["show", &format!("{git_ref}:{path}")]);
        output
            .status
            .success()
            .then(|| String::from_utf8_lossy(&output.stdout).into_owned())
    }

    /// The bongos workflow files on the default branch of `repo`.
    pub(crate) fn list(&self, repo: &RepoRef) -> Result<Vec<String>, String> {
        let bare = self.bare(repo.as_str());
        let branch = self.default_of(repo.as_str());
        let output = git_output(
            &bare,
            &["ls-tree", "--name-only", &branch, ".github/workflows/"],
        );
        Ok(String::from_utf8_lossy(&output.stdout)
            .lines()
            .map(str::to_string)
            .collect())
    }

    /// Commits `files` (`(path, text)`) onto the default branch of `repo`, as a person would.
    pub(crate) fn commit(&self, repo: &str, files: &[(&str, &str)]) {
        let work = tempfile::tempdir().unwrap();
        let branch = self.default_of(repo);
        let bare = self.bare(repo);
        git(
            work.path(),
            &[
                "clone",
                "--quiet",
                "--branch",
                &branch,
                bare.to_str().unwrap(),
                "w",
            ],
        );
        let dir = work.path().join("w");
        for (path, text) in files {
            let target = dir.join(path);
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            std::fs::write(&target, text).unwrap();
            git(&dir, &["add", path]);
        }
        git(&dir, &["commit", "--quiet", "-m", "by hand"]);
        git(&dir, &["push", "--quiet", "origin", &branch]);
    }

    /// Every ref of every repository with its commit, and the open pull requests.
    pub(crate) fn snapshot(&self) -> (Vec<String>, usize) {
        let mut refs = Vec::new();
        for repo in self.defaults.keys() {
            let listed = git(
                &self.bare(repo),
                &["for-each-ref", "--format=%(refname) %(objectname)"],
            );
            refs.extend(listed.lines().map(|line| format!("{repo} {line}")));
        }
        (refs, self.state.lock().unwrap().prs.len())
    }

    pub(crate) fn writes(&self) -> GitWrites {
        GitWrites {
            remote_base: self.base.to_str().unwrap().to_string(),
            project: RepoRef::parse(PROJECT),
            tokens: Vec::new(),
            headless: PathBuf::from("headless"),
            envs: isolated()
                .into_iter()
                .map(|(key, value)| (key.into(), value.into()))
                .collect(),
        }
    }
}

impl Forge for Hub {
    fn pr_open(
        &self,
        _: &CallOptions,
        repo: &RepoRef,
        request: &PrRequest,
    ) -> Result<PrInfo, ForgeError> {
        self.enter("pr_open")?;
        let mut state = self.state.lock().unwrap();
        let number = state.prs.len() as u64 + 1;
        let pr = PrInfo {
            number,
            url: format!("https://example.com/{repo}/pull/{number}"),
            state: PrState::Open,
            head_branch: request.head.clone(),
            base_branch: request.base.clone(),
            merge_commit: None,
        };
        state.prs.push((repo.to_string(), pr.clone()));
        Ok(pr)
    }

    fn pr_find(
        &self,
        _: &CallOptions,
        repo: &RepoRef,
        head_branch: &str,
    ) -> Result<Option<PrInfo>, ForgeError> {
        self.enter("pr_find")?;
        let state = self.state.lock().unwrap();
        Ok(state
            .prs
            .iter()
            .rev()
            .find(|(r, pr)| r == repo.as_str() && pr.head_branch == head_branch)
            .map(|(_, pr)| pr.clone()))
    }

    fn pr_view(&self, call: &CallOptions, repo: &RepoRef, n: u64) -> Result<PrInfo, ForgeError> {
        self.fake.pr_view(call, repo, n)
    }

    fn workflow_dispatch(
        &self,
        call: &CallOptions,
        repo: &RepoRef,
        workflow: &str,
        git_ref: &str,
        inputs: &[(String, String)],
    ) -> Result<(), ForgeError> {
        self.enter("workflow_dispatch")?;
        self.fake
            .workflow_dispatch(call, repo, workflow, git_ref, inputs)
    }

    fn workflow_enable(&self, _: &CallOptions, _: &RepoRef, _: &str) -> Result<(), ForgeError> {
        self.enter("workflow_enable")
    }

    fn workflow_disable(
        &self,
        _: &CallOptions,
        repo: &RepoRef,
        workflow: &str,
    ) -> Result<(), ForgeError> {
        self.enter("workflow_disable")?;
        let branch = self.default_of(repo.as_str());
        match self.show(
            repo.as_str(),
            &branch,
            &format!(".github/workflows/{workflow}"),
        ) {
            Some(_) => Ok(()),
            None => Err(ForgeError::NotFound),
        }
    }

    fn workflow_view(
        &self,
        call: &CallOptions,
        repo: &RepoRef,
        workflow: &str,
    ) -> Result<WorkflowInfo, ForgeError> {
        self.fake.workflow_view(call, repo, workflow)
    }

    fn runs_list(
        &self,
        call: &CallOptions,
        repo: &RepoRef,
        workflow: &str,
        limit: u32,
    ) -> Result<Vec<RunInfo>, ForgeError> {
        self.fake.runs_list(call, repo, workflow, limit)
    }

    fn run_view(&self, call: &CallOptions, repo: &RepoRef, id: u64) -> Result<RunInfo, ForgeError> {
        self.fake.run_view(call, repo, id)
    }

    fn run_cancel(&self, call: &CallOptions, repo: &RepoRef, id: u64) -> Result<(), ForgeError> {
        self.enter("run_cancel")?;
        self.fake.run_cancel(call, repo, id)
    }

    fn run_jobs(
        &self,
        call: &CallOptions,
        repo: &RepoRef,
        id: u64,
    ) -> Result<Vec<JobInfo>, ForgeError> {
        self.fake.run_jobs(call, repo, id)
    }

    fn secret_names(
        &self,
        call: &CallOptions,
        repo: &RepoRef,
        scope: &SecretScope,
    ) -> Result<Vec<String>, ForgeError> {
        self.enter("secret_names")?;
        self.fake.secret_names(call, repo, scope)
    }

    fn environment_put(
        &self,
        _: &CallOptions,
        _: &RepoRef,
        _: &str,
        _: &str,
        _: &str,
    ) -> Result<(), ForgeError> {
        self.enter("environment_put")
    }

    fn repo_view(&self, _: &CallOptions, repo: &RepoRef) -> Result<RepoInfo, ForgeError> {
        self.enter("repo_view")?;
        if !self.bare(repo.as_str()).exists() {
            return Err(ForgeError::NotFound);
        }
        Ok(RepoInfo {
            default_branch: self.default_of(repo.as_str()),
            visibility: "private".into(),
            private: true,
            allow_merge_commit: false,
            allow_squash_merge: true,
            allow_rebase_merge: true,
        })
    }

    fn owner_is_user(&self, call: &CallOptions, owner: &str) -> Result<bool, ForgeError> {
        self.fake.owner_is_user(call, owner)
    }

    fn file_view(
        &self,
        _: &CallOptions,
        repo: &RepoRef,
        path: &str,
        git_ref: &str,
    ) -> Result<FileContent, ForgeError> {
        self.enter("file_view")?;
        self.show(repo.as_str(), git_ref, path)
            .map(|text| FileContent {
                text,
                sha: "sha".into(),
            })
            .ok_or(ForgeError::NotFound)
    }

    fn environment_view(
        &self,
        call: &CallOptions,
        repo: &RepoRef,
        environment: &str,
    ) -> Result<EnvironmentInfo, ForgeError> {
        self.fake.environment_view(call, repo, environment)
    }

    fn environment_secret_names(
        &self,
        call: &CallOptions,
        repo: &RepoRef,
        environment: &str,
    ) -> Result<Vec<String>, ForgeError> {
        self.fake.environment_secret_names(call, repo, environment)
    }

    fn repo_organization_secret_names(
        &self,
        call: &CallOptions,
        repo: &RepoRef,
    ) -> Result<Vec<String>, ForgeError> {
        self.fake.repo_organization_secret_names(call, repo)
    }

    fn branch_required_checks(
        &self,
        call: &CallOptions,
        repo: &RepoRef,
        branch: &str,
    ) -> Result<Vec<String>, ForgeError> {
        self.fake.branch_required_checks(call, repo, branch)
    }

    fn branch_rules(
        &self,
        call: &CallOptions,
        repo: &RepoRef,
        branch: &str,
    ) -> Result<Vec<BranchRule>, ForgeError> {
        self.fake.branch_rules(call, repo, branch)
    }

    fn actions_permissions(
        &self,
        call: &CallOptions,
        repo: &RepoRef,
    ) -> Result<ActionsPermissions, ForgeError> {
        self.fake.actions_permissions(call, repo)
    }

    fn selected_actions(
        &self,
        call: &CallOptions,
        repo: &RepoRef,
    ) -> Result<SelectedActions, ForgeError> {
        self.fake.selected_actions(call, repo)
    }
}

/// The real git writes, with `land` failing while `fail_land` is set (a crash between the
/// host's push and the project's landing).
pub(crate) struct TestWrites {
    pub(crate) inner: GitWrites,
    pub(crate) fail_land: bool,
}

impl Writes for TestWrites {
    fn push_branch(
        &self,
        repo: &RepoRef,
        base: &str,
        branch: &str,
        files: &[GeneratedFile],
        message: &str,
    ) -> Result<(), String> {
        self.inner.push_branch(repo, base, branch, files, message)
    }

    fn land(&self, files: &[GeneratedFile], message: &str) -> Result<(), String> {
        self.land_removing(files, &[], message)
    }

    fn push_branch_removing(
        &self,
        repo: &RepoRef,
        base: &str,
        branch: &str,
        files: &[GeneratedFile],
        removals: &[String],
        message: &str,
    ) -> Result<(), String> {
        self.inner
            .push_branch_removing(repo, base, branch, files, removals, message)
    }

    fn land_removing(
        &self,
        files: &[GeneratedFile],
        removals: &[String],
        message: &str,
    ) -> Result<(), String> {
        if self.fail_land {
            return Err("git push: the connection was reset".into());
        }
        self.inner.land_removing(files, removals, message)
    }
}

/// The approvers chain: a pinned root, the person's key (made in a [`FakeKeyStore`] and listed in
/// `paired_key_ids`), and a key a job minted into the chain (not listed).
pub(crate) struct Keys {
    pub(crate) root: KeyPair,
    pub(crate) person: KeyPair,
    pub(crate) minted: KeyPair,
    pub(crate) trusted: FixedApprovers,
}

impl Keys {
    fn new() -> Self {
        let store = FakeKeyStore::new();
        let person = smol::block_on(store.create("alice")).unwrap();
        let root = KeyPair::generate().unwrap();
        let minted = KeyPair::generate().unwrap();
        let trusted = FixedApprovers::new(vec![
            FixedKey::trusted("root", root.public_key().to_vec()),
            FixedKey::trusted("alice", person.public_key().to_vec()),
            FixedKey::trusted("mallory", minted.public_key().to_vec()),
        ]);
        Keys {
            root,
            person,
            minted,
            trusted,
        }
    }

    /// The shipped `[approval]` defaults with the person's key paired.
    pub(crate) fn approval(&self) -> ApprovalPolicy {
        ApprovalPolicy {
            paired_key_ids: vec![self.person.key_id().to_string()],
            ..ApprovalPolicy::default()
        }
    }
}

pub(crate) fn sign(key: &KeyPair, statement: &ProtectedChangeStatement) -> String {
    sign_protected_change_with(key.pkcs8(), statement.clone())
        .unwrap()
        .to_line()
}

pub(crate) fn input(fixture: &Fixture) -> SetUpInput {
    SetUpInput {
        local_authority: false,
        plan: fixture.build(),
        options: GenerateOptions {
            definitions_commit: COMMIT.into(),
        },
        call: CallOptions::default(),
        project_repository: RepoRef::parse(PROJECT),
    }
}

/// One project: its repositories, its input and its keys.
pub(crate) struct World {
    pub(crate) hub: Arc<Hub>,
    pub(crate) input: SetUpInput,
    pub(crate) keys: Keys,
    pub(crate) env: Box<dyn Fn(&str) -> Option<String>>,
}

impl World {
    /// The project repository hosts the workflows.
    pub(crate) fn in_project() -> Self {
        Self::with(&host_is_project(), &[(PROJECT, "main")])
    }

    /// Another repository hosts the workflows, through a pull request.
    pub(crate) fn separate() -> Self {
        Self::with(&private_with_host(), &[(PROJECT, "main"), (HOST, "trunk")])
    }

    pub(crate) fn with(fixture: &Fixture, repos: &[(&str, &str)]) -> Self {
        World {
            hub: Hub::new(repos),
            input: input(fixture),
            keys: Keys::new(),
            env: Box::new(|_| None),
        }
    }

    fn plan_with_nonce(&self, verb: PlanVerb, nonce: &str) -> PlanOutput {
        let hub = &self.hub;
        compute_plan(&PlanRequest {
            verb,
            project_id: PROJECT_ID,
            nonce,
            method: ProofMethod::Paired,
            input: &self.input,
            forge: &**hub,
            clock: &clock(),
            limits: ApiLimits::default(),
            list_workflows: &|repo| hub.list(repo),
            env: &*self.env,
        })
        .expect("a plan")
    }

    pub(crate) fn plan(&self, verb: PlanVerb) -> PlanOutput {
        self.plan_with_nonce(verb, "nonce-1")
    }

    /// A line the person signs for the plan of `verb` made now.
    pub(crate) fn line(&self, verb: PlanVerb) -> String {
        sign(&self.keys.person, &self.plan(verb).statement)
    }

    fn apply_with(
        &self,
        verb: PlanVerb,
        line: Option<&str>,
        approval: &ApprovalPolicy,
        fail_land: bool,
    ) -> ApplyOutput {
        let hub = self.hub.clone();
        let writes = move |_: &Proposal| -> Box<dyn Writes> {
            Box::new(TestWrites {
                inner: hub.writes(),
                fail_land,
            })
        };
        let hub = &self.hub;
        let root = self.keys.root.key_id().to_string();
        apply_plan(&ApplyRequest {
            verb,
            project_id: PROJECT_ID,
            line,
            input: &self.input,
            forge: &**hub,
            writes_for: &writes,
            clock: &clock(),
            limits: ApiLimits::default(),
            list_workflows: &|repo| hub.list(repo),
            env: &*self.env,
            trusted: &self.keys.trusted,
            pinned_root: Some(&root),
            approval,
            now: now(),
        })
    }

    fn apply(&self, verb: PlanVerb, line: Option<&str>) -> ApplyOutput {
        self.apply_with(verb, line, &self.keys.approval(), false)
    }

    /// The forge calls that change something.
    fn mutating(&self) -> usize {
        [
            "pr_open",
            "environment_put",
            "workflow_disable",
            "workflow_enable",
        ]
        .iter()
        .map(|method| self.hub.count(method))
        .sum()
    }
}

pub(crate) fn has_line(output: &ApplyOutput, prefix: &str) -> bool {
    output.stdout.iter().any(|line| line.starts_with(prefix))
}

#[test]
fn apply_without_a_line_refuses_and_writes_nothing() {
    let world = World::in_project();
    let before = world.hub.snapshot();
    for line in [None, Some(""), Some("  \n")] {
        let output = world.apply(PlanVerb::SetUp, line);
        assert_eq!(output.stderr, [NO_LINE]);
        assert!(output.stdout.is_empty());
        assert_eq!(output.code, 1);
    }
    // A line that is no proof (an argument a job typed) is refused as well.
    let output = world.apply(PlanVerb::SetUp, Some("bpc1.not-a-proof"));
    assert!(output.is_refused());
    assert!(
        output.stderr[0].contains("not a protected-change proof"),
        "{output:?}"
    );
    assert_eq!(world.hub.snapshot(), before);
    assert_eq!(world.mutating(), 0);
}

#[test]
fn a_stale_statement_refuses() {
    let world = World::in_project();
    let line = world.line(PlanVerb::SetUp);
    // A file the plan looks at changes between the plan and the apply.
    let plan = world.plan(PlanVerb::SetUp);
    let path = plan.proposal.files[0].path.clone();
    world
        .hub
        .commit(PROJECT, &[(&path, "name: something else\n")]);
    let before = world.hub.snapshot();

    let output = world.apply(PlanVerb::SetUp, Some(&line));
    assert_eq!(output.stderr, [STALE]);
    assert_eq!(output.code, 1);
    assert_eq!(world.hub.snapshot(), before);
    assert_eq!(world.mutating(), 0);

    // A line for the other verb, or for another project, is refused too.
    let regenerate = world.line(PlanVerb::Regenerate);
    let output = world.apply(PlanVerb::SetUp, Some(&regenerate));
    assert!(output.stderr[0].contains("is for regenerate"), "{output:?}");
    let mut other = world.plan(PlanVerb::SetUp).statement;
    other.project_id = "project-2".into();
    let output = world.apply(PlanVerb::SetUp, Some(&sign(&world.keys.person, &other)));
    assert!(output.stderr[0].contains("project-2"), "{output:?}");
    assert_eq!(world.hub.snapshot(), before);
}

#[test]
fn an_unpaired_chained_key_refuses_also_when_the_child_is_started_directly() {
    let world = World::in_project();
    let before = world.hub.snapshot();
    // No person's command ran: a job signs the statement with a key it minted into the chain and
    // starts the child itself, claiming either method.
    for method in [ProofMethod::Keyring, ProofMethod::Paired] {
        let mut statement = world.plan(PlanVerb::SetUp).statement;
        statement.method = method;
        let line = sign(&world.keys.minted, &statement);
        let output = world.apply(PlanVerb::SetUp, Some(&line));
        assert_eq!(
            output.stderr,
            [format!(
                "Refused: agents are unconfined and key {} is not in this project's paired keys \
                 ([approval] paired_key_ids).",
                world.keys.minted.key_id()
            )]
        );
        assert_eq!(output.code, 1);
    }
    // Definitions with no paired keys, or that cannot be read: even the person's key is refused.
    for approval in [
        ApprovalPolicy::default(),
        approval_policy_of(None),
        approval_policy_of(Some("not toml [")),
    ] {
        let line = world.line(PlanVerb::SetUp);
        let output = world.apply_with(PlanVerb::SetUp, Some(&line), &approval, false);
        assert!(
            output.stderr[0].contains("is not in this project's paired keys"),
            "{output:?}"
        );
    }
    // The definitions' own list is what counts.
    let listed = approval_policy_of(Some(&format!(
        "title = \"Solo\"\n[approval]\npaired_key_ids = [\"{}\"]\n",
        world.keys.person.key_id()
    )));
    assert_eq!(listed.paired_key_ids, [world.keys.person.key_id()]);
    assert_eq!(world.hub.snapshot(), before);
    assert_eq!(world.mutating(), 0);
}

#[test]
fn a_good_line_writes_and_reports() {
    let world = World::in_project();
    // First use: no workflow file on the host, so every file is new.
    let plan = world.plan(PlanVerb::SetUp);
    assert!(!plan.listing.writes.is_empty());
    assert!(
        plan.listing
            .writes
            .iter()
            .all(|write| write.change == Listed::New),
        "{:?}",
        plan.listing
    );
    let line = sign(&world.keys.person, &plan.statement);
    let output = world.apply(PlanVerb::SetUp, Some(&line));

    assert!(output.stderr.is_empty(), "{output:?}");
    assert_eq!(
        output.stdout[0],
        "proof: weaker (paired from another machine)"
    );
    assert!(has_line(&output, "land workflow files: "), "{output:?}");
    assert!(has_line(&output, "timer environment: "), "{output:?}");
    for file in &plan.proposal.files {
        assert_eq!(
            world.hub.show(PROJECT, "main", &file.path).as_deref(),
            Some(file.content.as_str()),
            "{}",
            file.path
        );
    }
    // The workflows are on the default branch now, so the disables are done, not pending.
    assert!(
        has_line(&output, "disable bongos-dispatch.yml: disabled"),
        "{output:?}"
    );
    // Nothing failed and no requirement is missing; the verify has not answered yet, so the
    // apply waits (5), it is not done (0).
    assert!(!has_line(&output, "requirement missing: "), "{output:?}");
    assert!(
        has_line(&output, "requirement not known: last verify"),
        "{output:?}"
    );
    assert_eq!(output.code, 5);

    // The same line again: the before state changed, so it no longer verifies.
    let again = world.apply(PlanVerb::SetUp, Some(&line));
    assert_eq!(again.stderr, [STALE]);
}

#[test]
fn regenerate_with_nothing_differing_writes_nothing() {
    let world = World::in_project();
    let line = world.line(PlanVerb::SetUp);
    world.apply(PlanVerb::SetUp, Some(&line));
    let before = world.hub.snapshot();
    let opened = world.hub.count("pr_open");

    let plan = world.plan(PlanVerb::Regenerate);
    assert!(plan.listing.nothing_to_change(), "{:?}", plan.listing);
    let output = world.apply(
        PlanVerb::Regenerate,
        Some(&sign(&world.keys.person, &plan.statement)),
    );
    assert!(output.stderr.is_empty(), "{output:?}");
    assert!(
        has_line(&output, "regenerate: unchanged, nothing to write"),
        "{output:?}"
    );
    assert_eq!(world.hub.snapshot(), before);
    assert_eq!(world.hub.count("pr_open"), opened);
    assert_eq!(output.code, 5, "{output:?}");
}

#[test]
fn edited_files_are_kept() {
    let world = World::in_project();
    let line = world.line(PlanVerb::SetUp);
    world.apply(PlanVerb::SetUp, Some(&line));
    let files = world.plan(PlanVerb::SetUp).proposal.files;
    // One file edited by hand, one an unedited older generation, and one the generator no
    // longer writes.
    let edited = files[0].clone();
    let edited_text = format!("{}# my own line\n", edited.content);
    let stale = files[1].clone();
    let old = ".github/workflows/bongos-old.yml";
    let stale_text = older_generation(&stale.content);
    assert!(!is_edited(&stale_text));
    world.hub.commit(
        PROJECT,
        &[
            (&edited.path, &edited_text),
            (&stale.path, &stale_text),
            (old, "name: old\n"),
        ],
    );

    let plan = world.plan(PlanVerb::Regenerate);
    let change_of = |path: &str| {
        plan.listing
            .writes
            .iter()
            .find(|write| write.path == path)
            .map(|write| write.change.clone())
    };
    assert_eq!(change_of(&edited.path), Some(Listed::EditedByHand));
    assert_eq!(change_of(&stale.path), Some(Listed::Changed));
    assert_eq!(change_of(old), Some(Listed::Kept));
    let output = world.apply(
        PlanVerb::Regenerate,
        Some(&sign(&world.keys.person, &plan.statement)),
    );
    assert!(output.stderr.is_empty(), "{output:?}");

    assert_eq!(
        world.hub.show(PROJECT, "main", &edited.path).as_deref(),
        Some(edited_text.as_str())
    );
    assert_eq!(
        world.hub.show(PROJECT, "main", old).as_deref(),
        Some("name: old\n")
    );
    // Only the stale generation is written.
    assert_eq!(
        world.hub.show(PROJECT, "main", &stale.path).as_deref(),
        Some(stale.content.as_str())
    );
    assert!(
        output
            .stdout
            .iter()
            .any(|line| line == &format!("land workflow files: {}", stale.path)),
        "{output:?}"
    );
}

/// `content`'s header over another body, with that body's hash: an unedited older generation.
fn older_generation(content: &str) -> String {
    let mut out = String::new();
    for line in content.split_inclusive('\n') {
        if line.starts_with(HASH_MARKER) {
            break;
        }
        out.push_str(line);
    }
    let body = "name: an older generation\n";
    out.push_str(&format!("{HASH_MARKER}{}\n", content_hash(body)));
    out.push_str(body);
    out
}

#[test]
fn the_output_is_scrubbed() {
    let mut world = World::in_project();
    world.env = Box::new(|name| (name == "APP_TOKEN").then(|| TOKEN.to_string()));
    world.hub.fail(
        "environment_put",
        ForgeError::Other(format!("denied for {TOKEN}")),
    );
    let line = world.line(PlanVerb::SetUp);
    let output = world.apply(PlanVerb::SetUp, Some(&line));
    let text = output.stdout.join("\n");
    assert!(!text.contains(TOKEN), "{text}");
    assert!(text.contains(SECRET), "{text}");
    assert_eq!(output.code, 1);

    // A refusal from a failed read of the plan is scrubbed too.
    world.hub.fail(
        "file_view",
        ForgeError::Other(format!("denied for {TOKEN}")),
    );
    let output = world.apply(PlanVerb::SetUp, Some(&line));
    assert!(output.is_refused());
    let text = output.stderr.join("\n");
    assert!(!text.contains(TOKEN) && text.contains(SECRET), "{text}");

    // An error before any plan (the project cannot be read) loses the usual tokens.
    let env = |name: &str| (name == "GITHUB_TOKEN").then(|| TOKEN.to_string());
    let scrubbed = fallback_scrub(&env).text(&format!("git failed: token {TOKEN}"));
    assert!(
        !scrubbed.contains(TOKEN) && scrubbed.contains(SECRET),
        "{scrubbed}"
    );
}

#[test]
fn a_failed_forge_read_is_a_failed_step_and_apply_goes_on() {
    let world = World::in_project();
    world
        .hub
        .fail("secret_names", ForgeError::Other("HTTP 502".into()));
    let plan = world.plan(PlanVerb::SetUp);
    let output = world.apply(
        PlanVerb::SetUp,
        Some(&sign(&world.keys.person, &plan.statement)),
    );
    assert!(output.stderr.is_empty(), "{output:?}");
    assert!(has_line(&output, "list the secrets of "), "{output:?}");
    assert!(
        output
            .stdout
            .iter()
            .any(|line| line.contains("FAILED, HTTP 502")),
        "{output:?}"
    );
    // The writes after the failed read still happened.
    for file in &plan.proposal.files {
        assert!(world.hub.show(PROJECT, "main", &file.path).is_some());
    }
    assert_eq!(output.code, 1);
}

#[test]
fn a_crash_between_two_writes_resumes_and_finds_the_pull_request_again() {
    let world = World::separate();
    let plan = world.plan(PlanVerb::SetUp);
    let line = sign(&world.keys.person, &plan.statement);
    // The host's branch is pushed and its pull request opened; the project's landing fails.
    let first = world.apply_with(PlanVerb::SetUp, Some(&line), &world.keys.approval(), true);
    assert!(first.stderr.is_empty(), "{first:?}");
    assert!(has_line(&first, &format!("push {BRANCH}: ")), "{first:?}");
    assert!(has_line(&first, "land wake workflow: FAILED"), "{first:?}");
    assert_eq!(first.code, 1);
    assert_eq!(world.hub.count("pr_open"), 1);

    // The rerun, with a new plan and a new line: the pushed files are unchanged, the pull
    // request is found again and not opened twice, and the rest is written.
    let second = world.apply(PlanVerb::SetUp, Some(&world.line(PlanVerb::SetUp)));
    assert!(second.stderr.is_empty(), "{second:?}");
    assert!(
        has_line(&second, &format!("push {BRANCH}: unchanged")),
        "{second:?}"
    );
    assert!(has_line(&second, "pull request: unchanged"), "{second:?}");
    assert!(has_line(&second, "pull request #1: "), "{second:?}");
    assert!(has_line(&second, "land wake workflow: "), "{second:?}");
    assert!(
        !has_line(&second, "land wake workflow: FAILED"),
        "{second:?}"
    );
    assert_eq!(world.hub.count("pr_open"), 1);
    for file in plan
        .proposal
        .files
        .iter()
        .filter(|file| file.target == FileTarget::ProjectRepository)
    {
        assert!(world.hub.show(PROJECT, "main", &file.path).is_some());
    }
    // The disable and the host's workflow files wait for the pull request to merge: pending.
    assert!(
        has_line(&second, "disable bongos-dispatch.yml: PENDING"),
        "{second:?}"
    );
    assert!(
        has_line(&second, "requirement missing: .github/workflows/"),
        "{second:?}"
    );
    assert_eq!(second.code, 5);
}

#[test]
fn of_two_concurrent_applies_the_second_is_refused() {
    let world = World::in_project();
    // Two commands planned the same change before either applied.
    let first = sign(
        &world.keys.person,
        &world.plan_with_nonce(PlanVerb::SetUp, "a").statement,
    );
    let second = sign(
        &world.keys.person,
        &world.plan_with_nonce(PlanVerb::SetUp, "b").statement,
    );
    let output = world.apply(PlanVerb::SetUp, Some(&first));
    assert!(output.stderr.is_empty(), "{output:?}");
    let after = world.hub.snapshot();
    let output = world.apply(PlanVerb::SetUp, Some(&second));
    assert_eq!(output.stderr, [STALE]);
    assert_eq!(world.hub.snapshot(), after);
}

#[test]
fn the_read_mode_takes_plan_and_apply() {
    let args = |words: &[&str]| words.iter().map(|w| w.to_string()).collect::<Vec<_>>();
    assert_eq!(
        parse_args(&args(&["set-up", "apply"])).unwrap(),
        (PlanVerb::SetUp, Call::Apply)
    );
    assert_eq!(
        parse_args(&args(&["regenerate", "plan"])).unwrap(),
        (PlanVerb::Regenerate, Call::Plan)
    );
    for wrong in [
        &["set-up"][..],
        &["switch", "apply"],
        &["set-up", "apply", "line"],
    ] {
        assert_eq!(parse_args(&args(wrong)).unwrap_err().code, 2);
    }
    // The signer's word for the verb is the one the line carries.
    assert_eq!(PlanVerb::SetUp.proof_verb().as_word(), "set-up");
}

#[test]
fn only_a_404_of_a_readable_repository_lists_no_workflows() {
    let repo = RepoRef::parse(PROJECT).unwrap();
    let readable = || Ok(());
    let unreadable = || Err("HTTP 404".to_string());
    let answer = |success, stdout, stderr| GhListing {
        success,
        stdout,
        stderr,
    };
    assert_eq!(
        workflows_of_listing(
            &repo,
            &answer(true, ".github/workflows/a.yml\n\n", ""),
            &readable
        ),
        Ok(vec![".github/workflows/a.yml".to_string()])
    );
    let missing = answer(false, "", "gh: Not Found (HTTP 404)\n");
    assert_eq!(
        workflows_of_listing(&repo, &missing, &readable),
        Ok(Vec::new())
    );
    assert!(workflows_of_listing(&repo, &missing, &unreadable).is_err());
    let other = answer(false, "", "gh: Server Error (HTTP 500), id 404\n");
    assert!(workflows_of_listing(&repo, &other, &readable).is_err());
}

#[cfg(unix)]
#[test]
fn listing_workflows_with_a_token_redacts_it() {
    use std::os::unix::fs::PermissionsExt as _;

    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("gh");
    std::fs::write(
        &program,
        "#!/bin/sh\necho \"bad credentials for $GH_TOKEN (HTTP 401)\" >&2\nexit 1\n",
    )
    .unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let token = "tok-listing-workflows-hidden";
    let repo = RepoRef::parse(PROJECT).unwrap();
    let error = gh_list_workflows_with(
        program.as_os_str(),
        &CallOptions::with_token(Token::new(token)),
        FakeForge::new().as_ref(),
        &repo,
    )
    .unwrap_err();
    assert!(!error.contains(token), "{error}");
    assert!(
        error.contains("bad credentials for <redacted> (HTTP 401)"),
        "{error}"
    );
}
