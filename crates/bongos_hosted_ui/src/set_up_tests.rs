use std::sync::{Arc, Mutex};
use std::time::Duration;

use bongos_forge::{
    ActionsPermissions, CallOptions, FakeForge, FileContent, ForgeError, RepoInfo, RepoRef,
    SelectedActions, Token, WorkflowInfo, WorkflowState,
};
use bongos_hosted::dispatch::VerifyRecord;
use bongos_hosted::github_words::AUTHORITY_REFUSAL;
use bongos_hosted::retry::Clock;
use bongos_hosted::scrub::{SECRET, Scrub, for_plan};
use bongos_hosted::set_up::{
    Outcome, Proposal, Refusal, Report, SetUpInput, Step, Writes, propose,
};
use bongos_hosted_model::generate::{
    FileTarget, GenerateOptions, GeneratedFile, HASH_MARKER, content_hash,
};
use bongos_hosted_model::plan::fixtures::{Fixture, host_is_project, private_with_host};
use bongos_hosted_model::requirements::TIMER_ENVIRONMENT;
use bongos_hosted_setup::session::{ProposeError, propose as propose_listing};
use bongos_hosted_setup::set_up::skipped_line;
use gpui::{TestAppContext, VisualTestContext};

use crate::actions::OpenedResults;
use crate::actions_tests::{only_repo, open_project, workspace_with_actions};
use crate::seam::Seam;
use crate::set_up::{
    SET_UP_TITLE, SetUpEvents, VERIFY_TITLE, confirmation_detail, files_not_landed_line,
    propose_error_text, refusal_text, report_text,
};

const PROJECT: &str = "owner/project";
const HOST: &str = "owner/actions-host";
const APP: &str = "owner/app";
/// The token of the call, which a forge error may echo.
const TOKEN: &str = "ghp_calltoken9f8e7d";

fn input_of(fixture: &Fixture) -> SetUpInput {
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

/// A proposal for a separate workflow host: files for the host and for the project repository.
pub(crate) fn proposal() -> Proposal {
    propose(&input_of(&private_with_host())).expect("a proposal")
}

/// An older generation of `content`: another body, with a header that matches it.
fn stale_of(content: &str) -> String {
    let marker_end = content.find(HASH_MARKER).unwrap();
    let line_end = content[marker_end..].find('\n').unwrap() + marker_end + 1;
    let body = format!("{}# an older generation\n", &content[line_end..]);
    let head = &content[..marker_end];
    format!("{head}{HASH_MARKER}{}\n{body}", content_hash(&body))
}

/// A forge in one fixed state: the files of `proposal`, in order, are as generated, missing,
/// stale and edited by hand, over again.
pub(crate) fn forge_in_state(proposal: &Proposal) -> Arc<FakeForge> {
    let forge = FakeForge::new();
    forge.default_repo_view(Ok(RepoInfo {
        default_branch: "main".into(),
        visibility: "private".into(),
        private: true,
        allow_merge_commit: false,
        allow_squash_merge: true,
        allow_rebase_merge: false,
    }));
    for (index, generated) in proposal.files.iter().enumerate() {
        let text = |text: String| {
            Ok(FileContent {
                text,
                sha: "s".into(),
            })
        };
        forge.push_file_view(match index % 4 {
            0 => text(generated.content.clone()),
            1 => Err(ForgeError::NotFound),
            2 => text(stale_of(&generated.content)),
            _ => text(format!("{}# by hand\n", generated.content)),
        });
    }
    forge
}

#[test]
fn the_confirmation_detail_is_the_scrubbed_listing() {
    let proposal = proposal();
    let input = input_of(&private_with_host());
    let forge = forge_in_state(&proposal);
    let Ok(proposed) = propose_listing(&input, &*forge) else {
        panic!("a listing");
    };
    let lines = proposed.listing.lines();
    assert!(lines.len() >= 4, "{lines:?}");
    assert_eq!(
        confirmation_detail(&proposed.listing, &Scrub::default()),
        lines.join("\n")
    );
    let scrub = for_plan(&proposal.plan, proposal.project.as_ref(), |_| None);
    let detail = confirmation_detail(&proposed.listing, &scrub);
    assert!(!detail.contains(PROJECT), "{detail}");
    assert!(detail.contains("<repository 1>"), "{detail}");
}

#[test]
fn an_unreadable_repository_is_a_read_error_not_an_unknown_repository() {
    let forge = FakeForge::new();
    forge.default_repo_view(Err(ForgeError::Offline));
    let error = match propose_listing(&input_of(&private_with_host()), &*forge) {
        Ok(_) => panic!("the read fails"),
        Err(error) => error,
    };
    assert!(matches!(error, ProposeError::Read(_)), "{error:?}");
    let text = propose_error_text(&error);
    assert!(
        text.starts_with("the repositories could not be read: "),
        "{text}"
    );
    assert!(!text.contains("is not known to bongos"), "{text}");
}

#[test]
fn the_report_buffer_has_one_line_per_step_and_the_secret_names() {
    let report = Report {
        steps: vec![Step {
            name: "timer environment".into(),
            outcome: Outcome::Failed("access denied".into()),
        }],
        pull_request: None,
        missing_secrets: vec!["WAKE_TOKEN".into()],
    };
    assert_eq!(
        report_text(&report, &Scrub::default()),
        "timer environment: FAILED, access denied\nsecrets to add (names only): WAKE_TOKEN\n"
    );
}

#[test]
fn the_report_buffer_is_scrubbed_but_keeps_the_secret_names() {
    let plan = private_with_host().build().unwrap();
    let project = RepoRef::parse(PROJECT).unwrap();
    let scrub = for_plan(&plan, Some(&project), |name| {
        (name == "APP_TOKEN").then(|| "ghp_app123".to_string())
    });
    let report = Report {
        steps: vec![Step {
            name: "push owner/app".into(),
            outcome: Outcome::Failed("denied ghp_app123 on owner/project".into()),
        }],
        pull_request: None,
        missing_secrets: vec!["APP_TOKEN".into()],
    };
    assert_eq!(
        report_text(&report, &scrub),
        "push <repository 2>: FAILED, denied <secret> on <repository 1>\n\
         secrets to add (names only): APP_TOKEN\n"
    );
}

#[test]
fn a_refusal_shows_its_reason() {
    assert!(refusal_text(&Refusal::MissingReleaseSource).contains("release_source"));
}

// The window's set up over the fake seam: the session runs on its own thread, so each test waits
// for the events the set up notes (the scheduler's park guard bounds every wait).

/// Every secret any fixture's requirements look for.
const ALL_SECRETS: [&str; 9] = [
    "AGENT_TOKEN",
    "APP_TOKEN",
    "APP_READ_TOKEN",
    "PROJECT_TOKEN",
    "PROJECT_REPOSITORY",
    "ACTIONS_TOKEN",
    "WAKE_TOKEN",
    "HOST_TOKEN",
    "DEPLOY_TOKEN",
];

/// A forge whose repositories `repos` (`(slug, default branch)`) are seeded and in which every
/// read the requirements make answers well.
fn green_forge(repos: &[(&str, &str)]) -> Arc<FakeForge> {
    let forge = FakeForge::new();
    for (slug, branch) in repos {
        let repo = RepoRef::parse(slug).unwrap();
        forge.set_default_branch(&repo, branch);
        for secret in ALL_SECRETS {
            forge.put_repo_secret(&repo, secret);
        }
        forge.put_environment(&repo, TIMER_ENVIRONMENT, Some(5));
    }
    forge.default_workflow_dispatch(Ok(()));
    forge.set_branch_required_checks(vec!["ci".into()]);
    forge.set_branch_rules(Vec::new());
    forge.set_actions_permissions(ActionsPermissions {
        enabled: true,
        allowed_actions: Some("all".into()),
    });
    forge.set_selected_actions(SelectedActions {
        github_owned_allowed: false,
        verified_allowed: false,
        patterns_allowed: Vec::new(),
    });
    forge.default_runs_list(Ok(Vec::new()));
    // The requirements read the generated workflows as enabled (the set up disables two of them in
    // the store), as the headless tests' forge does.
    for _ in 0..16 {
        forge.push_workflow_view(Ok(WorkflowInfo {
            id: 1,
            path: ".github/workflows/lane.yml".into(),
            state: WorkflowState::Enabled,
        }));
    }
    forge
}

/// Git writes into the fake's store, each noted in its call log as `push_branch` or `land`; a
/// landing goes to `main` of the project repository, and fails when `fail_land` is set.
struct StoreWrites {
    forge: Arc<FakeForge>,
    project: RepoRef,
    fail_land: bool,
}

impl StoreWrites {
    fn put(&self, repo: &RepoRef, git_ref: &str, files: &[GeneratedFile], removals: &[String]) {
        for file in files {
            self.forge
                .put_file(repo, git_ref, &file.path, &file.content);
        }
        for path in removals {
            self.forge.remove_file(repo, git_ref, path);
        }
    }
}

impl Writes for StoreWrites {
    fn push_branch(
        &self,
        repo: &RepoRef,
        base: &str,
        branch: &str,
        files: &[GeneratedFile],
        message: &str,
    ) -> Result<(), String> {
        self.push_branch_removing(repo, base, branch, files, &[], message)
    }

    fn land(&self, files: &[GeneratedFile], message: &str) -> Result<(), String> {
        self.land_removing(files, &[], message)
    }

    fn push_branch_removing(
        &self,
        repo: &RepoRef,
        _base: &str,
        branch: &str,
        files: &[GeneratedFile],
        removals: &[String],
        _message: &str,
    ) -> Result<(), String> {
        self.forge
            .note_call("push_branch", vec![repo.to_string(), branch.to_string()])
            .map_err(|error| error.to_string())?;
        self.put(repo, branch, files, removals);
        Ok(())
    }

    fn land_removing(
        &self,
        files: &[GeneratedFile],
        removals: &[String],
        _message: &str,
    ) -> Result<(), String> {
        self.forge
            .note_call("land", vec![self.project.to_string()])
            .map_err(|error| error.to_string())?;
        if self.fail_land {
            return Err("the landing was refused".into());
        }
        self.put(&self.project, "main", files, removals);
        Ok(())
    }
}

/// A clock that only moves when the code under test sleeps.
#[derive(Default)]
struct StepClock(Mutex<Duration>);

impl Clock for StepClock {
    fn now(&self) -> Duration {
        *self.0.lock().unwrap()
    }

    fn sleep(&self, duration: Duration) {
        *self.0.lock().unwrap() += duration;
    }
}

/// What a test sets up: the input, the forge, whether the landing fails and the verify record.
struct Setting {
    fixture: Fixture,
    local_authority: bool,
    forge: Arc<FakeForge>,
    fail_land: bool,
    record: Option<String>,
}

impl Setting {
    fn new(fixture: Fixture, forge: Arc<FakeForge>) -> Self {
        Self {
            fixture,
            local_authority: false,
            forge,
            fail_land: false,
            record: None,
        }
    }

    fn seam(self) -> Seam {
        let Setting {
            fixture,
            local_authority,
            forge,
            fail_land,
            record,
        } = self;
        let call = CallOptions::with_token(Token::new(TOKEN));
        let project = RepoRef::parse(PROJECT).unwrap();
        Seam {
            forge: forge.clone(),
            call: Arc::new(move || call.clone()),
            input: Arc::new(move |_, _| {
                Ok(SetUpInput {
                    local_authority,
                    ..input_of(&fixture)
                })
            }),
            writes: Arc::new(move |_| {
                Box::new(StoreWrites {
                    forge: forge.clone(),
                    project: project.clone(),
                    fail_land,
                })
            }),
            record: Arc::new(move |_| Ok(record.clone())),
            clock: Arc::new(StepClock::default()),
            ..Seam::default()
        }
    }
}

/// A window with one open project and `seam` installed; the events of its set up arrive on the
/// returned receiver.
async fn window_with(
    seam: Seam,
    cx: &mut TestAppContext,
) -> (
    gpui::Entity<workspace::Workspace>,
    &mut VisualTestContext,
    tempfile::TempDir,
    smol::channel::Receiver<String>,
) {
    cx.executor().allow_parking();
    let (workspace, cx) = workspace_with_actions(cx).await;
    let project = open_project("project-1", cx);
    let (events, received) = smol::channel::unbounded();
    cx.update(|_, cx| {
        cx.set_global(seam);
        cx.set_global(SetUpEvents(Some(events)));
    });
    (workspace, cx, project, received)
}

fn start(workspace: &gpui::Entity<workspace::Workspace>, cx: &mut VisualTestContext) {
    let repo = only_repo(cx);
    workspace.update_in(cx, |workspace, window, cx| {
        crate::actions::set_up_for(repo, workspace, window, cx)
    });
}

/// The events noted until `wanted`, in order; it ends with `wanted`.
async fn until(events: &smol::channel::Receiver<String>, wanted: &str) -> Vec<String> {
    let mut seen = Vec::new();
    loop {
        let event = events
            .recv()
            .await
            .unwrap_or_else(|_| panic!("{wanted} never came; seen {seen:?}"));
        let done = event == wanted;
        seen.push(event);
        if done {
            return seen;
        }
    }
}

fn opened(cx: &mut TestAppContext) -> Vec<(String, String)> {
    cx.update(|cx| {
        cx.try_global::<OpenedResults>()
            .map(|opened| opened.0.clone())
            .unwrap_or_default()
    })
}

fn buffer(opened: &[(String, String)], title: &str) -> String {
    let texts: Vec<&String> = opened
        .iter()
        .filter(|(shown, _)| shown == title)
        .map(|(_, text)| text)
        .collect();
    assert_eq!(texts.len(), 1, "one {title} buffer in {opened:?}");
    texts[0].clone()
}

fn count(forge: &FakeForge, method: &str) -> usize {
    forge
        .calls()
        .iter()
        .filter(|call| call.method == method)
        .count()
}

/// Answers the confirmation with yes once it is asked, and waits for the window's task to end.
async fn confirm_and_finish(
    events: &smol::channel::Receiver<String>,
    cx: &mut VisualTestContext,
) -> Vec<String> {
    until(events, "prompt").await;
    cx.simulate_prompt_answer("Set up");
    until(events, "done").await
}

/// The generated files bound for the host of `fixture`: `(path, text)`.
fn host_files(fixture: &Fixture) -> Vec<(String, String)> {
    propose(&input_of(fixture))
        .expect("a proposal")
        .files
        .into_iter()
        .filter(|file| file.target == FileTarget::WorkflowHost)
        .map(|file| (file.path, file.content))
        .collect()
}

/// A `hosted/verify` body: `nonce` verified `files`.
fn record(nonce: &str, passed: bool, files: &[(String, String)]) -> String {
    toml::to_string(&VerifyRecord {
        nonce: nonce.into(),
        passed,
        contents: files
            .iter()
            .map(|(path, text)| (path.clone(), content_hash(text)))
            .collect(),
        ..VerifyRecord::default()
    })
    .unwrap()
}

#[gpui::test]
async fn a_failed_step_is_reported_and_no_verify_is_started(cx: &mut TestAppContext) {
    let mut setting = Setting::new(
        host_is_project(),
        green_forge(&[(PROJECT, "main"), (APP, "main")]),
    );
    setting.fail_land = true;
    let forge = setting.forge.clone();
    let (workspace, cx, _project, events) = window_with(setting.seam(), cx).await;
    start(&workspace, cx);
    confirm_and_finish(&events, cx).await;
    let opened = opened(cx);
    let set_up = buffer(&opened, SET_UP_TITLE);
    assert!(set_up.contains("land workflow files: FAILED"), "{set_up}");
    let verify = buffer(&opened, VERIFY_TITLE);
    assert!(verify.starts_with(&skipped_line()), "{verify}");
    assert!(
        verify.starts_with("verify: NOT STARTED, a step failed or a requirement is missing; "),
        "{verify}"
    );
    assert_eq!(count(&forge, "workflow_dispatch"), 0);
    // The set up buffer opens before the verify buffer.
    assert_eq!(opened[0].0, SET_UP_TITLE);
}

#[gpui::test]
async fn an_open_pull_request_stops_before_the_verify(cx: &mut TestAppContext) {
    let setting = Setting::new(
        private_with_host(),
        green_forge(&[(PROJECT, "main"), (HOST, "trunk"), (APP, "main")]),
    );
    let forge = setting.forge.clone();
    let (workspace, cx, _project, events) = window_with(setting.seam(), cx).await;
    start(&workspace, cx);
    confirm_and_finish(&events, cx).await;
    let opened = opened(cx);
    let set_up = buffer(&opened, SET_UP_TITLE);
    assert!(set_up.contains("pull request"), "{set_up}");
    let verify = buffer(&opened, VERIFY_TITLE);
    let host = RepoRef::parse(HOST).unwrap();
    assert!(
        verify.starts_with(&files_not_landed_line(&host)),
        "{verify}"
    );
    // No wait for the pull request to merge, and no dispatch.
    assert_eq!(count(&forge, "workflow_dispatch"), 0);
    assert_eq!(count(&forge, "pr_open"), 1);
}

#[gpui::test]
async fn the_last_verify_of_the_same_files_is_reported(cx: &mut TestAppContext) {
    let fixture = host_is_project();
    let mut setting = Setting::new(
        fixture.clone(),
        green_forge(&[(PROJECT, "main"), (APP, "main")]),
    );
    setting.record = Some(record("n-earlier", true, &host_files(&fixture)));
    let forge = setting.forge.clone();
    let (workspace, cx, _project, events) = window_with(setting.seam(), cx).await;
    start(&workspace, cx);
    confirm_and_finish(&events, cx).await;
    let verify = buffer(&opened(cx), VERIFY_TITLE);
    let lines: Vec<&str> = verify.lines().collect();
    assert_eq!(
        lines.first().copied(),
        Some("last verify of these files: passed (nonce n-earlier)"),
        "{verify}"
    );
    // The earlier record is only reported: this verify dispatched and waits for its own nonce.
    assert_eq!(count(&forge, "workflow_dispatch"), 1);
    assert!(
        lines
            .iter()
            .any(|line| line.starts_with("verify: PENDING, dispatched with nonce ")),
        "{verify}"
    );
}

#[gpui::test]
async fn an_offline_refusal_asks_nothing_and_writes_nothing(cx: &mut TestAppContext) {
    let mut setting = Setting::new(
        host_is_project(),
        green_forge(&[(PROJECT, "main"), (APP, "main")]),
    );
    setting.local_authority = true;
    let forge = setting.forge.clone();
    let (workspace, cx, _project, events) = window_with(setting.seam(), cx).await;
    start(&workspace, cx);
    let seen = until(&events, "done").await;
    assert_eq!(seen, ["done"]);
    assert!(cx.pending_prompt().is_none());
    assert_eq!(
        opened(cx),
        [(SET_UP_TITLE.to_string(), format!("{AUTHORITY_REFUSAL}\n"))]
    );
    assert!(forge.calls().is_empty(), "{:?}", forge.calls());
}

#[gpui::test]
async fn another_action_runs_while_the_confirmation_waits(cx: &mut TestAppContext) {
    let setting = Setting::new(
        host_is_project(),
        green_forge(&[(PROJECT, "main"), (APP, "main")]),
    );
    let forge = setting.forge.clone();
    let mut seam = setting.seam();
    seam.source = Arc::new(|_, _, forge| Box::new(RunsSource(forge)));
    let (workspace, cx, _project, events) = window_with(seam, cx).await;
    start(&workspace, cx);
    until(&events, "prompt").await;
    // The confirmation is up and the session waits for it; the window still runs a sync.
    let repo = only_repo(cx);
    workspace.update_in(cx, |workspace, window, cx| {
        crate::actions::sync_for(repo, workspace, window, cx)
    });
    cx.run_until_parked();
    assert_eq!(count(&forge, "runs_list"), 1);
    assert_eq!(
        count(&forge, "land"),
        0,
        "nothing is written before the yes"
    );
    cx.simulate_prompt_answer("Set up");
    until(&events, "done").await;
    assert_eq!(count(&forge, "land"), 1);
    let opened = opened(cx);
    buffer(&opened, SET_UP_TITLE);
    buffer(&opened, VERIFY_TITLE);
}

/// A source whose sync lists the runs of the project through the forge.
struct RunsSource(Arc<dyn bongos_forge::Forge>);

impl crate::HostedSource for RunsSource {
    fn local_authority(&self) -> bool {
        false
    }
    fn requirements(&self) -> Result<crate::source::RequirementsData, String> {
        Err("not read".to_string())
    }
    fn status(&self) -> Result<crate::render::StatusData, String> {
        Err("not read".to_string())
    }
    fn sync(&self) -> Result<crate::render::SyncData, String> {
        let repo = RepoRef::parse(PROJECT).unwrap();
        self.0
            .runs_list(&CallOptions::default(), &repo, "lane.yml", 1)
            .map_err(|error| error.to_string())?;
        Ok(crate::render::SyncData {
            changed: Vec::new(),
            read_at: None,
            runs: Vec::new(),
        })
    }
}

#[gpui::test]
async fn the_call_token_is_redacted_in_both_buffers(cx: &mut TestAppContext) {
    // The project has no timer environment yet, so the set up writes it.
    let forge = green_forge(&[(APP, "main")]);
    let project = RepoRef::parse(PROJECT).unwrap();
    forge.set_default_branch(&project, "main");
    for secret in ALL_SECRETS {
        forge.put_repo_secret(&project, secret);
    }
    // Errors that echo the token of the call: a write the set up buffer shows, and a requirement
    // read the verify buffer shows.
    forge.fail_always(
        "environment_put",
        ForgeError::Other(format!("denied for {TOKEN}")),
    );
    forge.default_actions_permissions(Err(ForgeError::Other(format!("bad token {TOKEN}"))));
    let setting = Setting::new(host_is_project(), forge);
    let (workspace, cx, _project, events) = window_with(setting.seam(), cx).await;
    start(&workspace, cx);
    confirm_and_finish(&events, cx).await;
    let opened = opened(cx);
    let set_up = buffer(&opened, SET_UP_TITLE);
    let verify = buffer(&opened, VERIFY_TITLE);
    assert!(
        set_up.contains(&format!("timer environment: FAILED, denied for {SECRET}")),
        "{set_up}"
    );
    assert!(verify.contains(&format!("bad token {SECRET}")), "{verify}");
    for text in [&set_up, &verify] {
        assert!(!text.contains(TOKEN), "{text}");
    }
}

#[gpui::test]
async fn a_closed_window_drops_the_pending_confirmation_and_writes_nothing(
    cx: &mut TestAppContext,
) {
    let setting = Setting::new(
        host_is_project(),
        green_forge(&[(PROJECT, "main"), (APP, "main")]),
    );
    let forge = setting.forge.clone();
    let (workspace, cx, _project, events) = window_with(setting.seam(), cx).await;
    start(&workspace, cx);
    until(&events, "prompt").await;
    let calls_before = forge.calls().len();
    cx.update(|window, _| window.remove_window());
    // The window's task ends and the session declines, in either order.
    let mut seen = until(&events, "session declined").await;
    if !seen.iter().any(|event| event == "done") {
        seen.extend(until(&events, "done").await);
    }
    assert!(
        !seen.iter().any(|event| event.starts_with("report")),
        "{seen:?}"
    );
    // An answer that comes after the close is not taken.
    cx.simulate_prompt_answer("Set up");
    // Let the executor run whatever the late answer woke, then look at the calls.
    cx.run_until_parked();
    let calls = forge.calls();
    assert_eq!(calls.len(), calls_before, "{calls:?}");
    for method in [
        "land",
        "push_branch",
        "pr_open",
        "environment_put",
        "workflow_disable",
    ] {
        assert_eq!(count(&forge, method), 0, "{method}");
    }
    assert!(opened(cx).is_empty());
    drop(workspace);
}

/// One set up session on its own forge, as a window runs it: `confirm` is what the window answers
/// (`None` is a closed window, whose asks nobody receives). Returns whether the session finished.
fn session_of_a_window(forge: &Arc<FakeForge>, nonce: &str, confirm: Option<bool>) -> bool {
    use bongos_hosted::verify_wait::VerifyTimes;
    use bongos_hosted_setup::session::{SetUpEnding, SetUpSession};
    use bongos_hosted_setup::set_up::SetUpVerify;

    let fixture = host_is_project();
    let input = input_of(&fixture);
    let proposed = match propose_listing(&input, &**forge) {
        Ok(proposed) => proposed,
        Err(error) => panic!("no proposal: {error:?}"),
    };
    let writes = StoreWrites {
        forge: forge.clone(),
        project: RepoRef::parse(PROJECT).unwrap(),
        fail_land: false,
    };
    let clock = StepClock::default();
    let wait_clock = crate::set_up::WaitClock(&clock);
    let verified = record(nonce, true, &host_files(&fixture));
    let mut read_record = move || Ok(Some(verified.clone()));
    let (asks, answers) = smol::channel::unbounded();
    let front = crate::set_up::WindowFrontEnd::new(asks, Scrub::default());
    // A closed window has no one receiving its asks.
    let answers = confirm.map(|_| answers);
    let ending = std::thread::scope(|scope| {
        let session = scope.spawn(|| {
            let ending = smol::block_on(
                SetUpSession {
                    input: &input,
                    forge: &**forge,
                    writes: &writes,
                    limits: bongos_hosted::requirements_api::ApiLimits::default(),
                    clock: &clock,
                    verify: Some(SetUpVerify {
                        times: VerifyTimes::from_seconds(60, 120, 10),
                        nonce: nonce.to_string(),
                        no_wait: false,
                        clock: &wait_clock,
                        read_record: &mut read_record,
                        rules: bongos_hosted::offline::RULES,
                    }),
                }
                .run(&proposed, &front),
            );
            drop(front);
            ending
        });
        if let (Some(answers), Some(yes)) = (answers, confirm) {
            while let Ok(ask) = answers.recv_blocking() {
                if let crate::set_up::WindowAsk::Confirm(_, answer) = ask {
                    answer.try_send(yes).ok();
                }
            }
        }
        session.join().unwrap()
    });
    matches!(ending, SetUpEnding::Finished(_))
}

#[test]
fn two_windows_with_two_nonces_the_second_finishes_and_the_closed_one_writes_nothing() {
    let first = green_forge(&[(PROJECT, "main"), (APP, "main")]);
    let second = green_forge(&[(PROJECT, "main"), (APP, "main")]);
    let (closed, finished) = std::thread::scope(|scope| {
        let closed = scope.spawn(|| session_of_a_window(&first, "n-closed", None));
        let finished = scope.spawn(|| session_of_a_window(&second, "n-open", Some(true)));
        (closed.join().unwrap(), finished.join().unwrap())
    });
    assert!(!closed, "the closed window's session is declined");
    assert!(finished, "the open window's session finishes");
    for method in [
        "land",
        "push_branch",
        "pr_open",
        "environment_put",
        "workflow_disable",
        "workflow_dispatch",
    ] {
        assert_eq!(count(&first, method), 0, "closed: {method}");
    }
    assert_eq!(count(&second, "land"), 1, "{:?}", second.calls());
    let nonces: Vec<String> = second
        .calls()
        .into_iter()
        .filter(|call| call.method == "workflow_dispatch")
        .filter_map(|call| {
            call.args
                .iter()
                .find_map(|arg| arg.strip_prefix("nonce=").map(str::to_string))
        })
        .collect();
    assert_eq!(nonces, ["n-open"]);
}
