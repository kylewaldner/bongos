use std::collections::{BTreeMap, VecDeque};
use std::sync::{Arc, Mutex};

use bongos_forge::{
    CallOptions, EnvironmentInfo, FileContent, Forge, ForgeError, JobInfo, PrInfo, PrRequest,
    PrState, RepoInfo, RepoRef, RunInfo, SecretScope, WorkflowInfo,
};
use bongos_hosted_model::generate::{
    DISPATCH_FILE, FileTarget, GenerateOptions, GeneratedFile, HASH_MARKER, TIMER_FILE, WAKE_FILE,
};
use bongos_hosted_model::plan::fixtures::{Fixture, host_is_project, private_with_host};

use crate::github_words::AUTHORITY_REFUSAL;
use crate::set_up::{
    BRANCH, Choices, FileChange, Outcome, Proposal, Refusal, Report, SetUpInput, Via, Writes,
    apply, apply_regenerate, plan_regenerate, propose, run,
};

const PROJECT: &str = "owner/project";
const HOST: &str = "owner/actions-host";

/// The mutating calls: the ones a refusal or a "no" must never make.
const MUTATING: &[&str] = &[
    "push_branch",
    "land",
    "pr_open",
    "environment_put",
    "workflow_disable",
];

#[derive(Default)]
struct State {
    /// (repository, ref, path) to text.
    files: BTreeMap<(String, String, String), String>,
    defaults: BTreeMap<String, String>,
    prs: Vec<(String, PrInfo)>,
    secrets: Vec<String>,
    /// The calls, by method name.
    calls: Vec<String>,
    /// Failures to return on the next calls of a method.
    failures: BTreeMap<String, VecDeque<Option<ForgeError>>>,
    /// `pr_find` answers "none" this many times although a pull request exists.
    blind_finds: u32,
    next_pr: u64,
    /// What `environment_view` answers; `None` keeps it unsupported.
    environment: Option<EnvironmentInfo>,
}

/// An in-memory forge and git host in one: files by (repository, ref, path), pull requests,
/// scripted failures and a log of every call.
#[derive(Default)]
struct World {
    state: Mutex<State>,
}

impl World {
    fn new() -> Arc<Self> {
        let world = Arc::new(Self::default());
        {
            let mut state = world.state();
            state.defaults.insert(HOST.into(), "trunk".into());
            state.secrets = vec![];
        }
        world
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    fn fail(&self, method: &str, error: ForgeError) {
        self.fail_nth(method, 0, error);
    }

    /// Makes call number `nth` (from 0, counting from now) of `method` fail.
    fn fail_nth(&self, method: &str, nth: usize, error: ForgeError) {
        let mut state = self.state();
        let queue = state.failures.entry(method.to_string()).or_default();
        queue.extend(std::iter::repeat_n(None, nth));
        queue.push_back(Some(error));
    }

    fn enter(&self, method: &str) -> Result<(), ForgeError> {
        let mut state = self.state();
        state.calls.push(method.to_string());
        match state
            .failures
            .get_mut(method)
            .and_then(VecDeque::pop_front)
            .flatten()
        {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    fn count(&self, method: &str) -> usize {
        self.state().calls.iter().filter(|c| *c == method).count()
    }

    fn mutating(&self) -> Vec<String> {
        self.state()
            .calls
            .iter()
            .filter(|call| MUTATING.contains(&call.as_str()))
            .cloned()
            .collect()
    }

    fn clear_calls(&self) {
        self.state().calls.clear();
    }

    fn default_branch_of(state: &State, repo: &str) -> String {
        state
            .defaults
            .get(repo)
            .cloned()
            .unwrap_or_else(|| "main".into())
    }

    fn put(&self, repo: &str, git_ref: &str, path: &str, text: &str) {
        self.state()
            .files
            .insert((repo.into(), git_ref.into(), path.into()), text.to_string());
    }

    fn remove(&self, repo: &str, git_ref: &str, path: &str) {
        self.state()
            .files
            .remove(&(repo.into(), git_ref.into(), path.into()));
    }

    fn get(&self, repo: &str, git_ref: &str, path: &str) -> Option<String> {
        self.state()
            .files
            .get(&(repo.into(), git_ref.into(), path.into()))
            .cloned()
    }

    fn open_prs(&self) -> Vec<PrInfo> {
        self.state().prs.iter().map(|(_, pr)| pr.clone()).collect()
    }

    fn pr(&self, repo: &str, number: u64) {
        let mut state = self.state();
        state.next_pr = state.next_pr.max(number);
        state.prs.push((
            repo.into(),
            PrInfo {
                number,
                url: format!("https://example.com/{repo}/pull/{number}"),
                state: PrState::Open,
                head_branch: BRANCH.into(),
                base_branch: String::new(),
                merge_commit: None,
            },
        ));
    }
}

fn unscripted<T>(method: &str) -> Result<T, ForgeError> {
    Err(ForgeError::Other(format!("unscripted {method}")))
}

impl Forge for World {
    fn pr_open(
        &self,
        _: &CallOptions,
        repo: &RepoRef,
        request: &PrRequest,
    ) -> Result<PrInfo, ForgeError> {
        self.enter("pr_open")?;
        let mut state = self.state();
        if state
            .prs
            .iter()
            .any(|(r, pr)| r == repo.as_str() && pr.head_branch == request.head)
        {
            return Err(ForgeError::Other("a pull request already exists".into()));
        }
        state.next_pr += 1;
        let pr = PrInfo {
            number: state.next_pr,
            url: format!("https://example.com/{repo}/pull/{}", state.next_pr),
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
        let mut state = self.state();
        if state.blind_finds > 0 {
            state.blind_finds -= 1;
            return Ok(None);
        }
        Ok(state
            .prs
            .iter()
            .rev()
            .find(|(r, pr)| r == repo.as_str() && pr.head_branch == head_branch)
            .map(|(_, pr)| pr.clone()))
    }

    fn pr_view(&self, _: &CallOptions, _: &RepoRef, _: u64) -> Result<PrInfo, ForgeError> {
        unscripted("pr_view")
    }

    fn workflow_dispatch(
        &self,
        _: &CallOptions,
        _: &RepoRef,
        _: &str,
        _: &str,
        _: &[(String, String)],
    ) -> Result<(), ForgeError> {
        unscripted("workflow_dispatch")
    }

    fn workflow_enable(&self, _: &CallOptions, _: &RepoRef, _: &str) -> Result<(), ForgeError> {
        unscripted("workflow_enable")
    }

    fn workflow_disable(
        &self,
        _: &CallOptions,
        repo: &RepoRef,
        workflow: &str,
    ) -> Result<(), ForgeError> {
        self.enter("workflow_disable")?;
        // A workflow exists for the forge only when its file is on the default branch.
        let base = Self::default_branch_of(&self.state(), repo.as_str());
        if self
            .get(
                repo.as_str(),
                &base,
                &format!(".github/workflows/{workflow}"),
            )
            .is_none()
        {
            return Err(ForgeError::NotFound);
        }
        self.state()
            .calls
            .push(format!("disabled {repo} {workflow}"));
        Ok(())
    }

    fn workflow_view(
        &self,
        _: &CallOptions,
        _: &RepoRef,
        _: &str,
    ) -> Result<WorkflowInfo, ForgeError> {
        unscripted("workflow_view")
    }

    fn runs_list(
        &self,
        _: &CallOptions,
        _: &RepoRef,
        _: &str,
        _: u32,
    ) -> Result<Vec<RunInfo>, ForgeError> {
        unscripted("runs_list")
    }

    fn run_view(&self, _: &CallOptions, _: &RepoRef, _: u64) -> Result<RunInfo, ForgeError> {
        unscripted("run_view")
    }

    fn run_cancel(&self, _: &CallOptions, _: &RepoRef, _: u64) -> Result<(), ForgeError> {
        unscripted("run_cancel")
    }

    fn run_jobs(&self, _: &CallOptions, _: &RepoRef, _: u64) -> Result<Vec<JobInfo>, ForgeError> {
        Ok(Vec::new())
    }

    fn secret_names(
        &self,
        _: &CallOptions,
        _: &RepoRef,
        _: &SecretScope,
    ) -> Result<Vec<String>, ForgeError> {
        self.enter("secret_names")?;
        Ok(self.state().secrets.clone())
    }

    fn environment_put(
        &self,
        _: &CallOptions,
        repo: &RepoRef,
        environment: &str,
        _: &str,
        _: &str,
    ) -> Result<(), ForgeError> {
        self.enter("environment_put")?;
        self.state()
            .calls
            .push(format!("environment {repo} {environment}"));
        Ok(())
    }

    fn environment_view(
        &self,
        _: &CallOptions,
        _: &RepoRef,
        _: &str,
    ) -> Result<EnvironmentInfo, ForgeError> {
        self.enter("environment_view")?;
        self.state()
            .environment
            .clone()
            .ok_or(ForgeError::Unsupported)
    }

    fn repo_view(&self, _: &CallOptions, repo: &RepoRef) -> Result<RepoInfo, ForgeError> {
        self.enter("repo_view")?;
        let default_branch = Self::default_branch_of(&self.state(), repo.as_str());
        Ok(RepoInfo {
            default_branch,
            visibility: "private".into(),
            private: true,
            allow_merge_commit: true,
            allow_squash_merge: true,
            allow_rebase_merge: true,
        })
    }

    fn owner_is_user(&self, _: &CallOptions, _: &str) -> Result<bool, ForgeError> {
        unscripted("owner_is_user")
    }

    fn file_view(
        &self,
        _: &CallOptions,
        repo: &RepoRef,
        path: &str,
        git_ref: &str,
    ) -> Result<FileContent, ForgeError> {
        self.enter("file_view")?;
        self.get(repo.as_str(), git_ref, path)
            .map(|text| FileContent {
                text,
                sha: "sha".into(),
            })
            .ok_or(ForgeError::NotFound)
    }
}

/// Git writes on the same world: a pushed branch holds the files; a landing puts them on the
/// default branch of the project repository.
struct GitWrites(Arc<World>);

impl Writes for GitWrites {
    fn push_branch(
        &self,
        repo: &RepoRef,
        _base: &str,
        branch: &str,
        files: &[GeneratedFile],
        _message: &str,
    ) -> Result<(), String> {
        self.0.enter("push_branch").map_err(|e| e.to_string())?;
        for file in files {
            self.0.put(repo.as_str(), branch, &file.path, &file.content);
        }
        Ok(())
    }

    fn land(&self, files: &[GeneratedFile], _message: &str) -> Result<(), String> {
        self.0.enter("land").map_err(|e| e.to_string())?;
        let base = World::default_branch_of(&self.0.state(), PROJECT);
        for file in files {
            self.0.put(PROJECT, &base, &file.path, &file.content);
        }
        Ok(())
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
        self.push_branch(repo, base, branch, files, message)?;
        for path in removals {
            self.0.remove(repo.as_str(), branch, path);
        }
        Ok(())
    }

    fn land_removing(
        &self,
        files: &[GeneratedFile],
        removals: &[String],
        message: &str,
    ) -> Result<(), String> {
        self.land(files, message)?;
        let base = World::default_branch_of(&self.0.state(), PROJECT);
        for path in removals {
            self.0.remove(PROJECT, &base, path);
        }
        Ok(())
    }
}

fn input(fixture: &Fixture) -> SetUpInput {
    SetUpInput {
        local_authority: false,
        plan: fixture.build(),
        options: GenerateOptions {
            definitions_commit: "0123456789abcdef0123456789abcdef01234567".into(),
        },
        call: CallOptions::default(),
        project_repository: RepoRef::parse(PROJECT),
    }
}

fn separate() -> SetUpInput {
    input(&private_with_host())
}

fn in_project() -> SetUpInput {
    input(&host_is_project())
}

fn proposal_of(input: &SetUpInput) -> Proposal {
    propose(input).expect("a proposal")
}

fn all_secrets(world: &World) {
    world.state().secrets = [
        "PROJECT_TOKEN",
        "PROJECT_REPOSITORY",
        "ACTIONS_TOKEN",
        "WAKE_TOKEN",
        "HOST_TOKEN",
        "APP_TOKEN",
        "APP_READ_TOKEN",
        "DEPLOY_TOKEN",
        "AGENT_TOKEN",
    ]
    .map(String::from)
    .to_vec();
}

fn apply_to(world: &Arc<World>, proposal: &Proposal) -> Report {
    apply(
        proposal,
        &CallOptions::default(),
        world.as_ref(),
        &GitWrites(world.clone()),
    )
}

fn failed_steps(report: &Report) -> Vec<String> {
    report
        .steps
        .iter()
        .filter(|step| matches!(step.outcome, Outcome::Failed(_)))
        .map(|step| step.name.clone())
        .collect()
}

fn disabled(world: &World) -> Vec<String> {
    world
        .state()
        .calls
        .iter()
        .filter_map(|call| call.strip_prefix("disabled ").map(str::to_string))
        .collect()
}

/// Merges the pull request: the files of the branch are on the base.
fn merge(world: &World, repo: &str, base: &str) {
    let files: Vec<_> = world
        .state()
        .files
        .iter()
        .filter(|((r, git_ref, _), _)| r == repo && git_ref == BRANCH)
        .map(|((_, _, path), text)| (path.clone(), text.clone()))
        .collect();
    for (path, text) in files {
        world.put(repo, base, &path, &text);
    }
}

#[test]
fn the_separate_host_gets_a_pull_request_and_the_project_a_landing() {
    let input = separate();
    let proposal = proposal_of(&input);
    assert_eq!(proposal.via, Via::PullRequest);
    assert_eq!(proposal.host.as_str(), HOST);
    let paths: Vec<_> = proposal
        .files
        .iter()
        .map(|f| (f.path.as_str(), f.target))
        .collect();
    assert!(paths.contains(&(DISPATCH_FILE, FileTarget::WorkflowHost)));
    assert!(paths.contains(&(TIMER_FILE, FileTarget::WorkflowHost)));
    assert!(paths.contains(&(WAKE_FILE, FileTarget::ProjectRepository)));
    // The default `caps.fan_out` is above 0: the fan file is proposed with the others.
    assert!(paths.contains(&(".github/workflows/bongos-fan.yml", FileTarget::WorkflowHost)));
    assert_eq!(proposal.files.len(), 7, "{paths:?}");
    let lines = proposal.lines();
    assert!(
        lines.contains(&format!(
            "{HOST}: {DISPATCH_FILE} (pull request, branch {BRANCH})"
        )),
        "{lines:?}"
    );
    assert!(
        lines.contains(&format!(
            "{PROJECT}: {WAKE_FILE} (pushed to the default branch of {PROJECT})"
        )),
        "{lines:?}"
    );

    let world = World::new();
    all_secrets(&world);
    let report = apply_to(&world, &proposal);
    assert!(!report.has_failures(), "{:?}", report.lines());
    // The branch is made from the declared default branch and holds every host file.
    for file in proposal
        .files
        .iter()
        .filter(|f| f.target == FileTarget::WorkflowHost)
    {
        assert_eq!(
            world.get(HOST, BRANCH, &file.path).as_deref(),
            Some(file.content.as_str())
        );
        assert_eq!(world.get(HOST, "trunk", &file.path), None);
    }
    // The wake workflow was landed in the project repository.
    assert!(world.get(PROJECT, "main", WAKE_FILE).is_some());
    assert_eq!(world.open_prs().len(), 1);
    assert_eq!(report.pull_request, world.open_prs().first().cloned());
}

#[test]
fn the_project_repository_as_host_gets_a_landing_and_no_pull_request() {
    let input = in_project();
    let proposal = proposal_of(&input);
    assert_eq!(proposal.via, Via::Landing);
    assert_eq!(proposal.host.as_str(), PROJECT);
    assert!(
        proposal
            .files
            .iter()
            .all(|f| f.target == FileTarget::WorkflowHost),
        "no wake file when the host is the project"
    );
    assert!(
        proposal
            .lines()
            .iter()
            .all(|line| line.ends_with(&format!("(pushed to the default branch of {PROJECT})"))),
        "{:?}",
        proposal.lines()
    );
    let world = World::new();
    all_secrets(&world);
    let report = apply_to(&world, &proposal);
    assert!(!report.has_failures(), "{:?}", report.lines());
    assert_eq!(world.count("land"), 1);
    assert_eq!(world.count("push_branch"), 0);
    assert_eq!(world.count("pr_open"), 0);
    for file in &proposal.files {
        assert_eq!(
            world.get(PROJECT, "main", &file.path).as_deref(),
            Some(file.content.as_str())
        );
    }
}

#[test]
fn nothing_is_written_before_the_confirmation() {
    for input in [separate(), in_project()] {
        let world = World::new();
        let writes = GitWrites(world.clone());
        let asked = Mutex::new(Vec::new());
        let outcome = run(
            &input,
            &|proposal| {
                asked.lock().unwrap().push(proposal.lines());
                false
            },
            world.as_ref(),
            &writes,
        );
        assert_eq!(outcome, Ok(None));
        assert_eq!(asked.lock().unwrap().len(), 1, "the person was asked once");
        assert!(world.state().calls.is_empty(), "{:?}", world.state().calls);
        assert!(world.state().files.is_empty());
        assert!(world.open_prs().is_empty());
    }
}

#[test]
fn propose_reads_and_writes_nothing() {
    // `propose` takes no forge and no writes: it cannot call either. It is a pure function of the
    // input, which a second call proves.
    let input = separate();
    assert_eq!(proposal_of(&input), proposal_of(&input));
}

#[test]
fn a_yes_applies_and_a_no_does_not() {
    let world = World::new();
    all_secrets(&world);
    let report = run(
        &separate(),
        &|_| true,
        world.as_ref(),
        &GitWrites(world.clone()),
    )
    .unwrap()
    .expect("a report after a yes");
    assert!(!report.has_failures(), "{:?}", report.lines());
    assert_eq!(world.open_prs().len(), 1);
}

#[test]
fn a_second_run_with_unchanged_files_opens_nothing() {
    for (input, base, repo) in [(separate(), "trunk", HOST), (in_project(), "main", PROJECT)] {
        let world = World::new();
        all_secrets(&world);
        let proposal = proposal_of(&input);
        let first = apply_to(&world, &proposal);
        assert!(!first.has_failures(), "{:?}", first.lines());

        // Before the merge: the branch holds the files and the pull request is open.
        world.clear_calls();
        let second = apply_to(&world, &proposal);
        let calls = world.mutating();
        for call in ["push_branch", "pr_open", "land"] {
            assert!(!calls.iter().any(|c| c == call), "{call} in {calls:?}");
        }
        assert!(!second.has_failures(), "{:?}", second.lines());

        // After the merge: the files are on the base; nothing is pushed, opened or landed.
        merge(&world, repo, base);
        world.clear_calls();
        let third = apply_to(&world, &proposal);
        let calls = world.mutating();
        for call in ["push_branch", "pr_open", "land"] {
            assert!(!calls.iter().any(|c| c == call), "{call} in {calls:?}");
        }
        assert_eq!(world.open_prs().len(), usize::from(repo == HOST));
        assert!(!third.has_failures(), "{:?}", third.lines());
    }
}

#[test]
fn a_denied_environment_call_is_reported_and_set_up_goes_on() {
    let world = World::new();
    all_secrets(&world);
    world.fail("environment_put", ForgeError::Denied);
    let report = apply_to(&world, &proposal_of(&separate()));
    assert_eq!(failed_steps(&report), ["timer environment"]);
    let line = report
        .lines()
        .into_iter()
        .find(|line| line.starts_with("timer environment"))
        .unwrap();
    assert!(
        line.contains("FAILED") && line.contains("access denied"),
        "{line}"
    );
    assert!(
        report
            .lines()
            .iter()
            .any(|line| line.starts_with("disable bongos-timer.yml: PENDING")),
        "the disables were still tried: {:?}",
        report.lines()
    );
    assert_eq!(world.open_prs().len(), 1, "the pull request was opened");
}

#[test]
fn an_existing_timer_environment_is_left_alone_without_admin_rights() {
    let world = World::new();
    all_secrets(&world);
    world.state().environment = Some(EnvironmentInfo {
        exists: true,
        wait_timer: Some(5),
    });
    world.fail("environment_put", ForgeError::Forbidden);
    let report = apply_to(&world, &proposal_of(&separate()));
    assert!(failed_steps(&report).is_empty(), "{:?}", report.lines());
    let line = report
        .lines()
        .into_iter()
        .find(|line| line.starts_with("timer environment"))
        .unwrap();
    assert!(line.contains("left as is"), "{line}");
    assert_eq!(world.count("environment_put"), 0);
}

#[test]
fn a_forbidden_environment_put_names_the_admin_action() {
    let world = World::new();
    all_secrets(&world);
    world.state().environment = Some(EnvironmentInfo {
        exists: false,
        wait_timer: None,
    });
    world.fail("environment_put", ForgeError::Forbidden);
    let report = apply_to(&world, &proposal_of(&separate()));
    assert_eq!(failed_steps(&report), ["timer environment"]);
    let line = report
        .lines()
        .into_iter()
        .find(|line| line.starts_with("timer environment"))
        .unwrap();
    assert!(
        line.contains("admin") && line.contains("bongos-timer") && line.contains("wait timer"),
        "{line}"
    );
    assert!(
        report
            .lines()
            .iter()
            .any(|line| line.starts_with("disable bongos-timer.yml")),
        "the disables were still tried: {:?}",
        report.lines()
    );
}

#[test]
fn both_workflows_end_disabled() {
    for input in [separate(), in_project()] {
        let world = World::new();
        all_secrets(&world);
        let proposal = proposal_of(&input);
        let mut report = apply_to(&world, &proposal);
        if proposal.via == Via::PullRequest {
            // The workflows reach the default branch when the pull request merges; the rerun
            // then disables them.
            merge(&world, HOST, "trunk");
            world.clear_calls();
            report = apply_to(&world, &proposal);
        }
        assert!(!report.has_failures(), "{:?}", report.lines());
        let host = proposal.host.to_string();
        assert_eq!(
            disabled(&world),
            [
                format!("{host} bongos-dispatch.yml"),
                format!("{host} bongos-timer.yml")
            ]
        );
        assert_eq!(
            world
                .state()
                .calls
                .iter()
                .filter(|c| c.starts_with("environment "))
                .cloned()
                .collect::<Vec<_>>(),
            [format!("environment {host} bongos-timer")]
        );
    }
}

#[test]
fn local_authority_is_refused_with_its_reason_and_nothing_changes() {
    let mut input = separate();
    input.local_authority = true;
    assert_refused(&input, Refusal::LocalAuthority, AUTHORITY_REFUSAL);
}

#[test]
fn a_missing_release_source_is_refused_with_its_reason() {
    for mut fixture in [private_with_host(), host_is_project()] {
        fixture.hosted.release_source = None;
        let input = input(&fixture);
        assert_refused(&input, Refusal::MissingReleaseSource, "release_source");
    }
}

#[test]
fn a_code_repository_sharing_the_project_token_is_refused_with_its_reason() {
    let mut fixture = private_with_host();
    fixture.hosted.tokens.project = Some("APP_TOKEN".into());
    let input = input(&fixture);
    let Err(refusal) = propose(&input) else {
        panic!("a proposal for a plan that shares the project token");
    };
    assert!(matches!(refusal, Refusal::Plan(_)), "{refusal:?}");
    let text = refusal.to_string();
    assert!(
        text.contains("APP_TOKEN") && text.contains("project token"),
        "{text}"
    );
    assert_nothing_changes(&input);
}

#[test]
fn an_unknown_host_repository_is_refused() {
    let mut input = separate();
    input.project_repository = None;
    let Err(refusal) = propose(&input) else {
        panic!("a proposal without a project repository");
    };
    assert!(matches!(refusal, Refusal::UnknownRepository(_)));
    assert!(refusal.to_string().contains("project repository"));
    assert_nothing_changes(&input);

    let mut input = in_project();
    input.project_repository = None;
    let Err(refusal) = propose(&input) else {
        panic!("a proposal without a host");
    };
    assert!(matches!(refusal, Refusal::UnknownRepository(_)));
    assert_nothing_changes(&input);
}

fn assert_refused(input: &SetUpInput, expected: Refusal, words: &str) {
    assert_eq!(propose(input).unwrap_err(), expected);
    assert!(expected.to_string().contains(words), "{expected}");
    assert_nothing_changes(input);
}

/// `run` refuses without asking, and without a single call to the forge or the writes: no switch
/// or file changes.
fn assert_nothing_changes(input: &SetUpInput) {
    let world = World::new();
    let asked = Mutex::new(false);
    let outcome = run(
        input,
        &|_| {
            *asked.lock().unwrap() = true;
            true
        },
        world.as_ref(),
        &GitWrites(world.clone()),
    );
    assert!(outcome.is_err());
    assert!(!*asked.lock().unwrap(), "a refusal asks nothing");
    assert!(world.state().calls.is_empty());
    assert!(world.state().files.is_empty());
}

#[test]
fn first_use_with_no_workflow_file_on_the_host_proposes_every_file() {
    let world = World::new();
    all_secrets(&world);
    let proposal = proposal_of(&separate());
    let report = apply_to(&world, &proposal);
    let pushed = report
        .steps
        .iter()
        .find(|step| step.name == format!("push {BRANCH}"))
        .unwrap();
    let Outcome::Done(paths) = &pushed.outcome else {
        panic!("{pushed:?}");
    };
    for file in proposal
        .files
        .iter()
        .filter(|f| f.target == FileTarget::WorkflowHost)
    {
        assert!(paths.contains(&file.path), "{paths}");
    }
    let landed = report
        .steps
        .iter()
        .find(|step| step.name == "land wake workflow")
        .unwrap();
    assert!(matches!(&landed.outcome, Outcome::Done(p) if p.contains(WAKE_FILE)));
}

#[test]
fn only_the_files_that_differ_are_pushed() {
    let world = World::new();
    all_secrets(&world);
    let proposal = proposal_of(&separate());
    let same = &proposal.files[0];
    world.put(HOST, "trunk", &same.path, &same.content);
    let report = apply_to(&world, &proposal);
    let pushed = report
        .steps
        .iter()
        .find(|step| step.name == format!("push {BRANCH}"))
        .unwrap();
    let Outcome::Done(paths) = &pushed.outcome else {
        panic!("{pushed:?}");
    };
    assert!(!paths.contains(&same.path), "{paths}");
}

#[test]
fn a_file_edited_by_hand_is_left_alone_and_reported() {
    let world = World::new();
    all_secrets(&world);
    let proposal = proposal_of(&separate());
    let edited = &proposal.files[0];
    let hand = edited.content.replacen("name:", "name: edited", 1);
    world.put(HOST, "trunk", &edited.path, &hand);
    let report = apply_to(&world, &proposal);
    assert_eq!(failed_steps(&report), [format!("read {}", edited.path)]);
    assert_eq!(world.get(HOST, BRANCH, &edited.path), None);
}

#[test]
fn a_transient_failure_of_each_call_is_reported_with_its_step_and_a_rerun_continues() {
    // (method that fails, the step name the report gives)
    let cases = [
        ("repo_view", "read the default branch of the project"),
        ("file_view", "read .github/workflows/bongos-dispatch.yml"),
        ("push_branch", "push bongos/workflows"),
        ("pr_find", "find the pull request"),
        ("pr_open", "open the pull request"),
        ("environment_put", "timer environment"),
        ("workflow_disable", "disable bongos-dispatch.yml"),
        ("secret_names", "list the secrets of"),
        ("land", "land wake workflow"),
    ];
    for (method, step) in cases {
        let world = World::new();
        all_secrets(&world);
        world.fail(method, ForgeError::Offline);
        // The host of the first case has a declared default branch; reading the project's
        // default branch fails for `repo_view`, which the separate host does not read.
        let proposal = proposal_of(&separate());
        let report = apply_to(&world, &proposal);
        let failed = failed_steps(&report);
        assert!(
            failed.iter().any(|name| name.starts_with(step)),
            "{method}: {failed:?}"
        );
        for line in report.lines().iter().filter(|l| l.contains("FAILED")) {
            assert!(line.contains("offline"), "{method}: {line}");
        }
        // The rerun finds everything it needs and ends clean.
        let rerun = apply_to(&world, &proposal);
        assert!(!rerun.has_failures(), "{method}: {:?}", rerun.lines());
        assert_eq!(world.open_prs().len(), 1, "{method}");
        assert!(world.get(PROJECT, "main", WAKE_FILE).is_some(), "{method}");
        for file in proposal
            .files
            .iter()
            .filter(|f| f.target == FileTarget::WorkflowHost)
        {
            assert!(world.get(HOST, BRANCH, &file.path).is_some(), "{method}");
        }
    }
}

#[test]
fn a_transient_failure_of_the_host_default_branch_read_is_reported() {
    // The project as host has no declared default branch, so it reads the repository.
    let world = World::new();
    all_secrets(&world);
    world.fail("repo_view", ForgeError::Offline);
    let proposal = proposal_of(&in_project());
    let report = apply_to(&world, &proposal);
    assert_eq!(
        failed_steps(&report),
        [
            "read the default branch of the host",
            "disable bongos-dispatch.yml",
            "disable bongos-timer.yml"
        ]
    );
    assert_eq!(world.count("land"), 0);
    let rerun = apply_to(&world, &proposal);
    assert!(!rerun.has_failures(), "{:?}", rerun.lines());
    assert_eq!(world.count("land"), 1);
}

#[test]
fn each_workflow_disable_failing_is_reported_by_its_step() {
    for (nth, step, other) in [
        (0, "disable bongos-dispatch.yml", "bongos-timer.yml"),
        (1, "disable bongos-timer.yml", "bongos-dispatch.yml"),
    ] {
        let world = World::new();
        all_secrets(&world);
        let proposal = proposal_of(&in_project());
        world.fail_nth("workflow_disable", nth, ForgeError::Offline);
        let first = apply_to(&world, &proposal);
        assert_eq!(failed_steps(&first), [step]);
        assert_eq!(disabled(&world), [format!("{PROJECT} {other}")]);
        let rerun = apply_to(&world, &proposal);
        assert!(!rerun.has_failures(), "{:?}", rerun.lines());
        assert_eq!(disabled(&world).len(), 3);
    }
}

#[test]
fn a_branch_pushed_with_no_pull_request_is_reused_by_the_rerun() {
    let world = World::new();
    all_secrets(&world);
    let proposal = proposal_of(&separate());
    // The crash: the branch was pushed, then nothing.
    for file in proposal
        .files
        .iter()
        .filter(|f| f.target == FileTarget::WorkflowHost)
    {
        world.put(HOST, BRANCH, &file.path, &file.content);
    }
    let report = apply_to(&world, &proposal);
    assert!(!report.has_failures(), "{:?}", report.lines());
    assert_eq!(
        world.count("push_branch"),
        0,
        "the branch is not pushed again"
    );
    assert_eq!(world.count("pr_open"), 1);
    assert_eq!(world.open_prs().len(), 1);

    // And when the pull request exists too, it is found, not opened again.
    world.clear_calls();
    let again = apply_to(&world, &proposal);
    assert!(!again.has_failures(), "{:?}", again.lines());
    assert_eq!(world.count("pr_open"), 0);
    assert_eq!(world.count("push_branch"), 0);
    assert_eq!(world.open_prs().len(), 1);
}

#[test]
fn a_crash_between_the_push_and_the_pull_request_is_found_by_pr_find() {
    let world = World::new();
    all_secrets(&world);
    world.fail("pr_open", ForgeError::Offline);
    let proposal = proposal_of(&separate());
    let first = apply_to(&world, &proposal);
    assert!(failed_steps(&first).contains(&"open the pull request".to_string()));
    assert_eq!(world.count("push_branch"), 1);
    assert!(world.open_prs().is_empty());
    let second = apply_to(&world, &proposal);
    assert!(!second.has_failures(), "{:?}", second.lines());
    assert_eq!(world.count("push_branch"), 1, "pushed once in all");
    assert_eq!(world.open_prs().len(), 1);
}

#[test]
fn two_windows_with_the_same_branch_open_one_pull_request() {
    let world = World::new();
    all_secrets(&world);
    let proposal = proposal_of(&separate());
    let first = apply_to(&world, &proposal);
    assert!(!first.has_failures(), "{:?}", first.lines());
    let second = apply_to(&world, &proposal);
    assert!(!second.has_failures(), "{:?}", second.lines());
    assert_eq!(world.open_prs().len(), 1);
    assert_eq!(first.pull_request, second.pull_request);
    assert_eq!(world.count("pr_open"), 1);
}

#[test]
fn a_pull_request_opened_between_the_find_and_the_open_is_adopted() {
    let world = World::new();
    all_secrets(&world);
    let proposal = proposal_of(&separate());
    // The other window opened its pull request after this window's find answered.
    world.pr(HOST, 41);
    world.state().blind_finds = 1;
    let report = apply_to(&world, &proposal);
    assert!(!report.has_failures(), "{:?}", report.lines());
    assert_eq!(world.open_prs().len(), 1, "no second pull request");
    assert_eq!(report.pull_request.map(|pr| pr.number), Some(41));
}

#[test]
fn the_missing_secrets_are_listed_by_name_only() {
    let world = World::new();
    world.state().secrets = vec!["PROJECT_TOKEN".into(), "ACTIONS_TOKEN".into()];
    let proposal = proposal_of(&separate());
    let report = apply_to(&world, &proposal);
    assert!(!report.has_failures(), "{:?}", report.lines());
    assert!(!report.missing_secrets.is_empty());
    assert!(
        !report
            .missing_secrets
            .contains(&"PROJECT_TOKEN".to_string())
    );
    assert!(
        !report
            .missing_secrets
            .contains(&"ACTIONS_TOKEN".to_string())
    );
    assert!(report.missing_secrets.contains(&"WAKE_TOKEN".to_string()));
    let mut sorted = report.missing_secrets.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(sorted, report.missing_secrets, "sorted, no repeats");
    let last = report.lines().last().cloned().unwrap();
    assert!(last.starts_with("secrets to add (names only): "), "{last}");

    all_secrets(&world);
    let report = apply_to(&world, &proposal);
    assert!(report.missing_secrets.is_empty());
    assert!(
        !report
            .lines()
            .iter()
            .any(|line| line.contains("secrets to add"))
    );
}

#[test]
fn a_plan_that_cannot_be_written_safely_is_refused_with_its_reason() {
    let mut input = separate();
    input.options.definitions_commit = "abc123".into();
    let Err(refusal) = propose(&input) else {
        panic!("a proposal for an invalid definitions commit");
    };
    assert!(matches!(refusal, Refusal::Generate(_)), "{refusal:?}");
    assert!(refusal.to_string().contains("40 hexadecimal"), "{refusal}");
    assert_nothing_changes(&input);
}

#[test]
fn on_the_pull_request_path_the_first_run_reports_the_disables_as_pending() {
    let proposal = proposal_of(&separate());
    let world = World::new();
    all_secrets(&world);
    let report = apply_to(&world, &proposal);
    assert!(!report.has_failures(), "{:?}", report.lines());
    assert!(disabled(&world).is_empty(), "{:?}", disabled(&world));
    for name in ["bongos-dispatch.yml", "bongos-timer.yml"] {
        let step = report
            .steps
            .iter()
            .find(|step| step.name == format!("disable {name}"))
            .expect("a disable step");
        match &step.outcome {
            Outcome::Pending(text) => {
                assert!(text.contains("not on the default branch"), "{text}");
                assert!(
                    text.contains("run set up again after the pull request merges"),
                    "{text}"
                );
            }
            other => panic!("{other:?}"),
        }
    }
    // The steps after the disables still ran.
    assert_eq!(world.open_prs().len(), 1);
}

#[test]
fn a_rerun_after_the_pull_request_merges_disables_both_workflows() {
    let proposal = proposal_of(&separate());
    let world = World::new();
    all_secrets(&world);
    apply_to(&world, &proposal);
    merge(&world, HOST, "trunk");
    let report = apply_to(&world, &proposal);
    assert!(!report.has_failures(), "{:?}", report.lines());
    assert!(
        !report
            .steps
            .iter()
            .any(|step| matches!(step.outcome, Outcome::Pending(_))),
        "{:?}",
        report.lines()
    );
    assert_eq!(
        disabled(&world),
        vec![
            format!("{HOST} bongos-dispatch.yml"),
            format!("{HOST} bongos-timer.yml")
        ]
    );
}

#[test]
fn the_landing_path_disables_in_the_same_run() {
    let proposal = proposal_of(&in_project());
    let world = World::new();
    all_secrets(&world);
    let report = apply_to(&world, &proposal);
    assert!(!report.has_failures(), "{:?}", report.lines());
    assert_eq!(disabled(&world).len(), 2, "{:?}", disabled(&world));
}

const OLD_FILE: &str = ".github/workflows/bongos-retired.yml";

/// Puts every generated file of `proposal` on the default branch of its repository.
fn put_generated(world: &World, proposal: &Proposal) {
    for file in &proposal.files {
        let repo = match file.target {
            FileTarget::WorkflowHost => proposal.host.as_str(),
            FileTarget::ProjectRepository => PROJECT,
        };
        let base = World::default_branch_of(&world.state(), repo);
        world.put(repo, &base, &file.path, &file.content);
    }
}

/// An older generation of `content`: another body, with a header that matches it.
fn stale_of(content: &str) -> String {
    let marker_end = content.find(HASH_MARKER).unwrap();
    let line_end = content[marker_end..].find('\n').unwrap() + marker_end + 1;
    let body = format!("{}# an older generation\n", &content[line_end..]);
    let head = &content[..marker_end];
    format!(
        "{head}{}{}\n{body}",
        HASH_MARKER,
        bongos_hosted_model::generate::content_hash(&body)
    )
}

fn regenerate(
    world: &Arc<World>,
    proposal: &Proposal,
    existing: &[(FileTarget, String)],
    choices: &Choices,
) -> (crate::set_up::RegeneratePlan, Report) {
    let plan = plan_regenerate(proposal, &CallOptions::default(), world.as_ref(), existing)
        .expect("a plan");
    let report = apply_regenerate(
        proposal,
        &plan,
        choices,
        &CallOptions::default(),
        world.as_ref(),
        &GitWrites(world.clone()),
    );
    (plan, report)
}

fn change_of(plan: &crate::set_up::RegeneratePlan, path: &str) -> FileChange {
    plan.files
        .iter()
        .find(|file| file.path == path)
        .unwrap_or_else(|| panic!("{path} is not in the plan"))
        .change
}

#[test]
fn an_unedited_stale_file_is_replaced() {
    let world = World::new();
    let proposal = proposal_of(&in_project());
    put_generated(&world, &proposal);
    let new = proposal
        .files
        .iter()
        .find(|f| f.path == DISPATCH_FILE)
        .unwrap();
    let base = World::default_branch_of(&world.state(), PROJECT);
    world.put(PROJECT, &base, DISPATCH_FILE, &stale_of(&new.content));
    let (plan, report) = regenerate(&world, &proposal, &[], &Choices::default());
    assert_eq!(change_of(&plan, DISPATCH_FILE), FileChange::Replace);
    assert_eq!(world.mutating(), vec!["land"], "{:?}", report.lines());
    assert_eq!(
        world.get(PROJECT, &base, DISPATCH_FILE).unwrap(),
        new.content
    );
}

#[test]
fn an_edited_file_is_shown_and_kept_unless_the_person_replaces_it() {
    let world = World::new();
    let proposal = proposal_of(&in_project());
    put_generated(&world, &proposal);
    let new = proposal
        .files
        .iter()
        .find(|f| f.path == TIMER_FILE)
        .unwrap();
    let base = World::default_branch_of(&world.state(), PROJECT);
    let edited = format!("{}# by hand\n", new.content);
    world.put(PROJECT, &base, TIMER_FILE, &edited);

    let (plan, report) = regenerate(&world, &proposal, &[], &Choices::default());
    assert_eq!(change_of(&plan, TIMER_FILE), FileChange::KeepEdited);
    assert!(plan.has_changes());
    let shown = plan.files.iter().find(|f| f.path == TIMER_FILE).unwrap();
    assert!(shown.shows_diff());
    assert_eq!(shown.current.as_deref(), Some(edited.as_str()));
    assert!(world.mutating().is_empty(), "{:?}", report.lines());
    assert_eq!(world.get(PROJECT, &base, TIMER_FILE).unwrap(), edited);

    let mut choices = Choices::default();
    choices.replace_edited.insert(TIMER_FILE.to_string());
    let (_, report) = regenerate(&world, &proposal, &[], &choices);
    assert_eq!(world.mutating(), vec!["land"], "{:?}", report.lines());
    assert_eq!(world.get(PROJECT, &base, TIMER_FILE).unwrap(), new.content);
}

#[test]
fn a_file_the_generator_no_longer_writes_is_offered_and_never_deleted_silently() {
    let world = World::new();
    let proposal = proposal_of(&in_project());
    put_generated(&world, &proposal);
    let base = World::default_branch_of(&world.state(), PROJECT);
    world.put(PROJECT, &base, OLD_FILE, "# bongos-generated: gone\n");
    let existing = [
        (FileTarget::WorkflowHost, OLD_FILE.to_string()),
        (
            FileTarget::WorkflowHost,
            ".github/workflows/ci.yml".to_string(),
        ),
    ];

    let (plan, report) = regenerate(&world, &proposal, &existing, &Choices::default());
    assert_eq!(change_of(&plan, OLD_FILE), FileChange::OfferDelete);
    assert_eq!(
        plan.questions().len(),
        1,
        "a file bongos did not write is not offered"
    );
    assert!(world.mutating().is_empty(), "{:?}", report.lines());
    assert!(world.get(PROJECT, &base, OLD_FILE).is_some());

    let mut choices = Choices::default();
    choices.delete.insert(OLD_FILE.to_string());
    let (_, report) = regenerate(&world, &proposal, &existing, &choices);
    assert_eq!(world.mutating(), vec!["land"], "{:?}", report.lines());
    assert!(world.get(PROJECT, &base, OLD_FILE).is_none());
}

#[test]
fn nothing_changed_opens_nothing() {
    for input in [in_project(), separate()] {
        let world = World::new();
        let proposal = proposal_of(&input);
        put_generated(&world, &proposal);
        let (plan, report) = regenerate(&world, &proposal, &[], &Choices::default());
        assert!(!plan.has_changes());
        assert!(world.mutating().is_empty(), "{:?}", report.lines());
        assert!(world.open_prs().is_empty());
        assert!(matches!(report.steps[0].outcome, Outcome::Unchanged(_)));
    }
}

#[test]
fn a_separate_host_gets_one_pull_request_for_the_stale_files() {
    let world = World::new();
    let proposal = proposal_of(&separate());
    put_generated(&world, &proposal);
    let base = World::default_branch_of(&world.state(), HOST);
    let new = proposal
        .files
        .iter()
        .find(|f| f.path == DISPATCH_FILE)
        .unwrap();
    world.put(HOST, &base, DISPATCH_FILE, &stale_of(&new.content));
    world.put(HOST, &base, OLD_FILE, "# bongos-generated: gone\n");
    let existing = [(FileTarget::WorkflowHost, OLD_FILE.to_string())];
    let mut choices = Choices::default();
    choices.delete.insert(OLD_FILE.to_string());
    let (_, report) = regenerate(&world, &proposal, &existing, &choices);
    assert_eq!(world.count("pr_open"), 1, "{:?}", report.lines());
    assert_eq!(world.count("push_branch"), 1);
    assert_eq!(world.get(HOST, BRANCH, DISPATCH_FILE).unwrap(), new.content);
    assert!(world.get(HOST, BRANCH, OLD_FILE).is_none());
}

#[test]
fn no_generated_file_names_the_private_project_repository() {
    for fixture in [private_with_host(), host_is_project()] {
        let mut input = input(&fixture);
        input.project_repository = RepoRef::parse("quillmoor-owner/quillmoor-ledger");
        let proposal = proposal_of(&input);
        assert!(!proposal.files.is_empty());
        for file in &proposal.files {
            let text = format!("{}\n{}", file.path, file.content).to_lowercase();
            assert!(
                !text.contains("quillmoor"),
                "{} names the project",
                file.path
            );
        }
    }
}

const OTHER_COMMIT: &str = "fedcba9876543210fedcba9876543210fedcba98";

fn with_commit(mut input: SetUpInput, commit: &str) -> SetUpInput {
    input.options.definitions_commit = commit.into();
    input
}

#[test]
fn a_new_definitions_commit_with_the_same_bodies_opens_nothing() {
    for (input, base, repo) in [(separate(), "trunk", HOST), (in_project(), "main", PROJECT)] {
        let world = World::new();
        all_secrets(&world);
        let old = proposal_of(&input);
        let first = apply_to(&world, &old);
        assert!(!first.has_failures(), "{:?}", first.lines());
        merge(&world, repo, base);

        let new = proposal_of(&with_commit(input, OTHER_COMMIT));
        assert_ne!(new.files[0].content, old.files[0].content);
        world.clear_calls();
        let report = apply_to(&world, &new);
        let calls = world.mutating();
        for call in ["push_branch", "pr_open", "land"] {
            assert!(!calls.iter().any(|c| c == call), "{call} in {calls:?}");
        }
        assert!(!report.has_failures(), "{:?}", report.lines());
    }
}

#[test]
fn a_new_definitions_commit_with_the_same_bodies_regenerates_as_unchanged() {
    let world = World::new();
    let old = proposal_of(&in_project());
    put_generated(&world, &old);
    let new = proposal_of(&with_commit(in_project(), OTHER_COMMIT));
    let (plan, report) = regenerate(&world, &new, &[], &Choices::default());
    for file in &new.files {
        assert_eq!(change_of(&plan, &file.path), FileChange::Unchanged);
    }
    assert!(!plan.has_changes());
    assert!(world.mutating().is_empty(), "{:?}", report.lines());
}

#[test]
fn a_new_definitions_commit_still_replaces_a_changed_body_and_keeps_a_hand_edit() {
    let world = World::new();
    let old = proposal_of(&in_project());
    put_generated(&world, &old);
    let base = World::default_branch_of(&world.state(), PROJECT);
    let stale = old.files.iter().find(|f| f.path == DISPATCH_FILE).unwrap();
    world.put(PROJECT, &base, DISPATCH_FILE, &stale_of(&stale.content));
    let hand = old.files.iter().find(|f| f.path == TIMER_FILE).unwrap();
    let edited = hand.content.replacen("name:", "name: edited", 1);
    world.put(PROJECT, &base, TIMER_FILE, &edited);

    let new = proposal_of(&with_commit(in_project(), OTHER_COMMIT));
    let (plan, _) = regenerate(&world, &new, &[], &Choices::default());
    assert_eq!(change_of(&plan, DISPATCH_FILE), FileChange::Replace);
    assert_eq!(change_of(&plan, TIMER_FILE), FileChange::KeepEdited);
}
