use std::sync::{Arc, Mutex};

use bongos_forge::{CallOptions, FakeForge, ForgeError, PrInfo, PrState, RepoRef};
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

fn repo(name: &str) -> RepoRef {
    RepoRef::parse(name).expect("a repository name")
}

/// The shared fake forge with the two repositories of the tests seeded: the host's default
/// branch is `trunk`, the project's is `main`, and a workflow can be disabled only once its file
/// is on the default branch.
fn world() -> Arc<FakeForge> {
    let world = FakeForge::new();
    for name in [HOST, PROJECT] {
        world.seed(&repo(name));
        world.require_workflow_file_to_disable(&repo(name));
    }
    world.set_default_branch(&repo(HOST), "trunk");
    world
}

/// The default branch of a repository of the tests.
fn base_of(name: &str) -> &'static str {
    if name == HOST { "trunk" } else { "main" }
}

fn fail(world: &FakeForge, method: &'static str, error: ForgeError) {
    fail_nth(world, method, 0, error);
}

/// Makes call number `nth` (from 0, counting from now) of `method` fail.
fn fail_nth(world: &FakeForge, method: &'static str, nth: u64, error: ForgeError) {
    world.fail_nth(method, nth + 1, error);
}

fn count(world: &FakeForge, method: &str) -> usize {
    world
        .calls()
        .iter()
        .filter(|call| call.method == method)
        .count()
}

fn mutating(world: &FakeForge) -> Vec<String> {
    world
        .calls()
        .iter()
        .filter(|call| MUTATING.contains(&call.method))
        .map(|call| call.method.to_string())
        .collect()
}

fn put(world: &FakeForge, name: &str, git_ref: &str, path: &str, text: &str) {
    world.put_file(&repo(name), git_ref, path, text);
}

fn get(world: &FakeForge, name: &str, git_ref: &str, path: &str) -> Option<String> {
    world.file(&repo(name), git_ref, path).map(|file| file.text)
}

/// Every pull request of the two repositories, whatever its state.
fn open_prs(world: &FakeForge) -> Vec<PrInfo> {
    let mut prs = world.prs(&repo(HOST));
    prs.extend(world.prs(&repo(PROJECT)));
    prs
}

/// A pull request for the branch exists on the repository.
fn pr(world: &FakeForge, name: &str, number: u64) {
    world.put_pr(
        &repo(name),
        PrInfo {
            number,
            url: format!("https://example.com/{name}/pull/{number}"),
            state: PrState::Open,
            head_branch: BRANCH.into(),
            base_branch: String::new(),
            merge_commit: None,
        },
    );
}

/// Git writes on the same world: a pushed branch holds the files; a landing puts them on the
/// default branch of the project repository.
struct GitWrites(Arc<FakeForge>);

impl Writes for GitWrites {
    fn push_branch(
        &self,
        name: &RepoRef,
        _base: &str,
        branch: &str,
        files: &[GeneratedFile],
        _message: &str,
    ) -> Result<(), String> {
        self.0
            .note_call("push_branch", vec![name.to_string(), branch.to_string()])
            .map_err(|e| e.to_string())?;
        for file in files {
            self.0.put_file(name, branch, &file.path, &file.content);
        }
        Ok(())
    }

    fn land(&self, files: &[GeneratedFile], _message: &str) -> Result<(), String> {
        self.0
            .note_call("land", vec![PROJECT.to_string()])
            .map_err(|e| e.to_string())?;
        for file in files {
            put(
                &self.0,
                PROJECT,
                base_of(PROJECT),
                &file.path,
                &file.content,
            );
        }
        Ok(())
    }

    fn push_branch_removing(
        &self,
        name: &RepoRef,
        base: &str,
        branch: &str,
        files: &[GeneratedFile],
        removals: &[String],
        message: &str,
    ) -> Result<(), String> {
        self.push_branch(name, base, branch, files, message)?;
        for path in removals {
            self.0.remove_file(name, branch, path);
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
        for path in removals {
            self.0.remove_file(&repo(PROJECT), base_of(PROJECT), path);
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

fn set_secrets(world: &FakeForge, names: &[&str]) {
    for name in [HOST, PROJECT] {
        for secret in names {
            world.put_repo_secret(&repo(name), secret);
        }
    }
}

fn all_secrets(world: &FakeForge) {
    set_secrets(
        world,
        &[
            "PROJECT_TOKEN",
            "PROJECT_REPOSITORY",
            "ACTIONS_TOKEN",
            "WAKE_TOKEN",
            "HOST_TOKEN",
            "APP_TOKEN",
            "APP_READ_TOKEN",
            "DEPLOY_TOKEN",
            "AGENT_TOKEN",
        ],
    );
}

fn apply_to(world: &Arc<FakeForge>, proposal: &Proposal) -> Report {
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

fn disabled(world: &FakeForge) -> Vec<String> {
    world
        .disabled_workflows()
        .into_iter()
        .map(|(name, workflow)| format!("{name} {workflow}"))
        .collect()
}

/// Merges the pull request of the repository, if it has one open: the files of the branch are on
/// the base.
fn merge(world: &FakeForge, name: &str) {
    for pr in world.prs(&repo(name)) {
        if pr.state == PrState::Open {
            world.merge_pr(&repo(name), pr.number).unwrap();
        }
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

    let world = world();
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
            get(&world, HOST, BRANCH, &file.path).as_deref(),
            Some(file.content.as_str())
        );
        assert_eq!(get(&world, HOST, "trunk", &file.path), None);
    }
    // The wake workflow was landed in the project repository.
    assert!(get(&world, PROJECT, "main", WAKE_FILE).is_some());
    assert_eq!(open_prs(&world).len(), 1);
    assert_eq!(report.pull_request, open_prs(&world).first().cloned());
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
    let world = world();
    all_secrets(&world);
    let report = apply_to(&world, &proposal);
    assert!(!report.has_failures(), "{:?}", report.lines());
    assert_eq!(count(&world, "land"), 1);
    assert_eq!(count(&world, "push_branch"), 0);
    assert_eq!(count(&world, "pr_open"), 0);
    for file in &proposal.files {
        assert_eq!(
            get(&world, PROJECT, "main", &file.path).as_deref(),
            Some(file.content.as_str())
        );
    }
}

#[test]
fn nothing_is_written_before_the_confirmation() {
    for input in [separate(), in_project()] {
        let world = world();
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
        assert!(world.calls().is_empty(), "{:?}", world.calls());
        assert!(!world.has_files());
        assert!(open_prs(&world).is_empty());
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
    let world = world();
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
    assert_eq!(open_prs(&world).len(), 1);
}

#[test]
fn a_second_run_with_unchanged_files_opens_nothing() {
    for (input, repo) in [(separate(), HOST), (in_project(), PROJECT)] {
        let world = world();
        all_secrets(&world);
        let proposal = proposal_of(&input);
        let first = apply_to(&world, &proposal);
        assert!(!first.has_failures(), "{:?}", first.lines());

        // Before the merge: the branch holds the files and the pull request is open.
        world.clear_calls();
        let second = apply_to(&world, &proposal);
        let calls = mutating(&world);
        for call in ["push_branch", "pr_open", "land"] {
            assert!(!calls.iter().any(|c| c == call), "{call} in {calls:?}");
        }
        assert!(!second.has_failures(), "{:?}", second.lines());

        // After the merge: the files are on the base; nothing is pushed, opened or landed.
        merge(&world, repo);
        world.clear_calls();
        let third = apply_to(&world, &proposal);
        let calls = mutating(&world);
        for call in ["push_branch", "pr_open", "land"] {
            assert!(!calls.iter().any(|c| c == call), "{call} in {calls:?}");
        }
        assert_eq!(open_prs(&world).len(), usize::from(repo == HOST));
        assert!(!third.has_failures(), "{:?}", third.lines());
    }
}

#[test]
fn a_denied_environment_call_is_reported_and_set_up_goes_on() {
    let world = world();
    all_secrets(&world);
    fail(&world, "environment_put", ForgeError::Denied);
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
    assert_eq!(open_prs(&world).len(), 1, "the pull request was opened");
}

#[test]
fn an_existing_timer_environment_is_left_alone_without_admin_rights() {
    let world = world();
    all_secrets(&world);
    world.put_environment(&repo(HOST), "bongos-timer", Some(5));
    fail(&world, "environment_put", ForgeError::Forbidden);
    let report = apply_to(&world, &proposal_of(&separate()));
    assert!(failed_steps(&report).is_empty(), "{:?}", report.lines());
    let line = report
        .lines()
        .into_iter()
        .find(|line| line.starts_with("timer environment"))
        .unwrap();
    assert!(line.contains("left as is"), "{line}");
    assert_eq!(count(&world, "environment_put"), 0);
}

#[test]
fn a_forbidden_environment_put_names_the_admin_action() {
    let world = world();
    all_secrets(&world);
    fail(&world, "environment_put", ForgeError::Forbidden);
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
        let world = world();
        all_secrets(&world);
        let proposal = proposal_of(&input);
        let mut report = apply_to(&world, &proposal);
        if proposal.via == Via::PullRequest {
            // The workflows reach the default branch when the pull request merges; the rerun
            // then disables them.
            merge(&world, HOST);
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
                .calls()
                .iter()
                .filter(|c| c.method == "environment_put")
                .map(|c| format!("environment {} {}", c.args[0], c.args[1]))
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
    let world = world();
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
    assert!(world.calls().is_empty());
    assert!(!world.has_files());
}

#[test]
fn first_use_with_no_workflow_file_on_the_host_proposes_every_file() {
    let world = world();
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
    let world = world();
    all_secrets(&world);
    let proposal = proposal_of(&separate());
    let same = &proposal.files[0];
    put(&world, HOST, "trunk", &same.path, &same.content);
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
    let world = world();
    all_secrets(&world);
    let proposal = proposal_of(&separate());
    let edited = &proposal.files[0];
    let hand = edited.content.replacen("name:", "name: edited", 1);
    put(&world, HOST, "trunk", &edited.path, &hand);
    let report = apply_to(&world, &proposal);
    assert_eq!(failed_steps(&report), [format!("read {}", edited.path)]);
    assert_eq!(get(&world, HOST, BRANCH, &edited.path), None);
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
        let world = world();
        all_secrets(&world);
        fail(&world, method, ForgeError::Offline);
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
        assert_eq!(open_prs(&world).len(), 1, "{method}");
        assert!(
            get(&world, PROJECT, "main", WAKE_FILE).is_some(),
            "{method}"
        );
        for file in proposal
            .files
            .iter()
            .filter(|f| f.target == FileTarget::WorkflowHost)
        {
            assert!(get(&world, HOST, BRANCH, &file.path).is_some(), "{method}");
        }
    }
}

#[test]
fn a_transient_failure_of_the_host_default_branch_read_is_reported() {
    // The project as host has no declared default branch, so it reads the repository.
    let world = world();
    all_secrets(&world);
    fail(&world, "repo_view", ForgeError::Offline);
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
    assert_eq!(count(&world, "land"), 0);
    let rerun = apply_to(&world, &proposal);
    assert!(!rerun.has_failures(), "{:?}", rerun.lines());
    assert_eq!(count(&world, "land"), 1);
}

#[test]
fn each_workflow_disable_failing_is_reported_by_its_step() {
    for (nth, step, other) in [
        (0, "disable bongos-dispatch.yml", "bongos-timer.yml"),
        (1, "disable bongos-timer.yml", "bongos-dispatch.yml"),
    ] {
        let world = world();
        all_secrets(&world);
        let proposal = proposal_of(&in_project());
        fail_nth(&world, "workflow_disable", nth, ForgeError::Offline);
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
    let world = world();
    all_secrets(&world);
    let proposal = proposal_of(&separate());
    // The crash: the branch was pushed, then nothing.
    for file in proposal
        .files
        .iter()
        .filter(|f| f.target == FileTarget::WorkflowHost)
    {
        put(&world, HOST, BRANCH, &file.path, &file.content);
    }
    let report = apply_to(&world, &proposal);
    assert!(!report.has_failures(), "{:?}", report.lines());
    assert_eq!(
        count(&world, "push_branch"),
        0,
        "the branch is not pushed again"
    );
    assert_eq!(count(&world, "pr_open"), 1);
    assert_eq!(open_prs(&world).len(), 1);

    // And when the pull request exists too, it is found, not opened again.
    world.clear_calls();
    let again = apply_to(&world, &proposal);
    assert!(!again.has_failures(), "{:?}", again.lines());
    assert_eq!(count(&world, "pr_open"), 0);
    assert_eq!(count(&world, "push_branch"), 0);
    assert_eq!(open_prs(&world).len(), 1);
}

#[test]
fn a_crash_between_the_push_and_the_pull_request_is_found_by_pr_find() {
    let world = world();
    all_secrets(&world);
    fail(&world, "pr_open", ForgeError::Offline);
    let proposal = proposal_of(&separate());
    let first = apply_to(&world, &proposal);
    assert!(failed_steps(&first).contains(&"open the pull request".to_string()));
    assert_eq!(count(&world, "push_branch"), 1);
    assert!(open_prs(&world).is_empty());
    let second = apply_to(&world, &proposal);
    assert!(!second.has_failures(), "{:?}", second.lines());
    assert_eq!(count(&world, "push_branch"), 1, "pushed once in all");
    assert_eq!(open_prs(&world).len(), 1);
}

#[test]
fn two_windows_with_the_same_branch_open_one_pull_request() {
    let world = world();
    all_secrets(&world);
    let proposal = proposal_of(&separate());
    let first = apply_to(&world, &proposal);
    assert!(!first.has_failures(), "{:?}", first.lines());
    let second = apply_to(&world, &proposal);
    assert!(!second.has_failures(), "{:?}", second.lines());
    assert_eq!(open_prs(&world).len(), 1);
    assert_eq!(first.pull_request, second.pull_request);
    assert_eq!(count(&world, "pr_open"), 1);
}

#[test]
fn a_pull_request_opened_between_the_find_and_the_open_is_adopted() {
    let world = world();
    all_secrets(&world);
    let proposal = proposal_of(&separate());
    // The other window opened its pull request after this window's find answered.
    pr(&world, HOST, 41);
    world.push_pr_find(Ok(None));
    world.push_pr_open(Err(ForgeError::Other(
        "a pull request already exists".into(),
    )));
    let report = apply_to(&world, &proposal);
    assert!(!report.has_failures(), "{:?}", report.lines());
    assert_eq!(open_prs(&world).len(), 1, "no second pull request");
    assert_eq!(report.pull_request.map(|pr| pr.number), Some(41));
}

#[test]
fn the_missing_secrets_are_listed_by_name_only() {
    let world = world();
    set_secrets(&world, &["PROJECT_TOKEN", "ACTIONS_TOKEN"]);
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
    let world = world();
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
    assert_eq!(open_prs(&world).len(), 1);
}

#[test]
fn a_rerun_after_the_pull_request_merges_disables_both_workflows() {
    let proposal = proposal_of(&separate());
    let world = world();
    all_secrets(&world);
    apply_to(&world, &proposal);
    merge(&world, HOST);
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
    let world = world();
    all_secrets(&world);
    let report = apply_to(&world, &proposal);
    assert!(!report.has_failures(), "{:?}", report.lines());
    assert_eq!(disabled(&world).len(), 2, "{:?}", disabled(&world));
}

const OLD_FILE: &str = ".github/workflows/bongos-retired.yml";

/// Puts every generated file of `proposal` on the default branch of its repository.
fn put_generated(world: &FakeForge, proposal: &Proposal) {
    for file in &proposal.files {
        let repo = match file.target {
            FileTarget::WorkflowHost => proposal.host.as_str(),
            FileTarget::ProjectRepository => PROJECT,
        };
        let base = base_of(repo).to_string();
        put(&world, repo, &base, &file.path, &file.content);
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
    world: &Arc<FakeForge>,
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
    let world = world();
    let proposal = proposal_of(&in_project());
    put_generated(&world, &proposal);
    let new = proposal
        .files
        .iter()
        .find(|f| f.path == DISPATCH_FILE)
        .unwrap();
    let base = base_of(PROJECT).to_string();
    put(
        &world,
        PROJECT,
        &base,
        DISPATCH_FILE,
        &stale_of(&new.content),
    );
    let (plan, report) = regenerate(&world, &proposal, &[], &Choices::default());
    assert_eq!(change_of(&plan, DISPATCH_FILE), FileChange::Replace);
    assert_eq!(mutating(&world), vec!["land"], "{:?}", report.lines());
    assert_eq!(
        get(&world, PROJECT, &base, DISPATCH_FILE).unwrap(),
        new.content
    );
}

#[test]
fn an_edited_file_is_shown_and_kept_unless_the_person_replaces_it() {
    let world = world();
    let proposal = proposal_of(&in_project());
    put_generated(&world, &proposal);
    let new = proposal
        .files
        .iter()
        .find(|f| f.path == TIMER_FILE)
        .unwrap();
    let base = base_of(PROJECT).to_string();
    let edited = format!("{}# by hand\n", new.content);
    put(&world, PROJECT, &base, TIMER_FILE, &edited);

    let (plan, report) = regenerate(&world, &proposal, &[], &Choices::default());
    assert_eq!(change_of(&plan, TIMER_FILE), FileChange::KeepEdited);
    assert!(plan.has_changes());
    let shown = plan.files.iter().find(|f| f.path == TIMER_FILE).unwrap();
    assert!(shown.shows_diff());
    assert_eq!(shown.current.as_deref(), Some(edited.as_str()));
    assert!(mutating(&world).is_empty(), "{:?}", report.lines());
    assert_eq!(get(&world, PROJECT, &base, TIMER_FILE).unwrap(), edited);

    let mut choices = Choices::default();
    choices.replace_edited.insert(TIMER_FILE.to_string());
    let (_, report) = regenerate(&world, &proposal, &[], &choices);
    assert_eq!(mutating(&world), vec!["land"], "{:?}", report.lines());
    assert_eq!(
        get(&world, PROJECT, &base, TIMER_FILE).unwrap(),
        new.content
    );
}

#[test]
fn a_file_the_generator_no_longer_writes_is_offered_and_never_deleted_silently() {
    let world = world();
    let proposal = proposal_of(&in_project());
    put_generated(&world, &proposal);
    let base = base_of(PROJECT).to_string();
    put(
        &world,
        PROJECT,
        &base,
        OLD_FILE,
        "# bongos-generated: gone\n",
    );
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
    assert!(mutating(&world).is_empty(), "{:?}", report.lines());
    assert!(get(&world, PROJECT, &base, OLD_FILE).is_some());

    let mut choices = Choices::default();
    choices.delete.insert(OLD_FILE.to_string());
    let (_, report) = regenerate(&world, &proposal, &existing, &choices);
    assert_eq!(mutating(&world), vec!["land"], "{:?}", report.lines());
    assert!(get(&world, PROJECT, &base, OLD_FILE).is_none());
}

#[test]
fn nothing_changed_opens_nothing() {
    for input in [in_project(), separate()] {
        let world = world();
        let proposal = proposal_of(&input);
        put_generated(&world, &proposal);
        let (plan, report) = regenerate(&world, &proposal, &[], &Choices::default());
        assert!(!plan.has_changes());
        assert!(mutating(&world).is_empty(), "{:?}", report.lines());
        assert!(open_prs(&world).is_empty());
        assert!(matches!(report.steps[0].outcome, Outcome::Unchanged(_)));
    }
}

#[test]
fn a_separate_host_gets_one_pull_request_for_the_stale_files() {
    let world = world();
    let proposal = proposal_of(&separate());
    put_generated(&world, &proposal);
    let base = base_of(HOST).to_string();
    let new = proposal
        .files
        .iter()
        .find(|f| f.path == DISPATCH_FILE)
        .unwrap();
    put(&world, HOST, &base, DISPATCH_FILE, &stale_of(&new.content));
    put(&world, HOST, &base, OLD_FILE, "# bongos-generated: gone\n");
    let existing = [(FileTarget::WorkflowHost, OLD_FILE.to_string())];
    let mut choices = Choices::default();
    choices.delete.insert(OLD_FILE.to_string());
    let (_, report) = regenerate(&world, &proposal, &existing, &choices);
    assert_eq!(count(&world, "pr_open"), 1, "{:?}", report.lines());
    assert_eq!(count(&world, "push_branch"), 1);
    assert_eq!(
        get(&world, HOST, BRANCH, DISPATCH_FILE).unwrap(),
        new.content
    );
    assert!(get(&world, HOST, BRANCH, OLD_FILE).is_none());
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
