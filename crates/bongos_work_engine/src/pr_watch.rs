//! Merged is read from the provider: every task whose result is a pull request in state `open`
//! or `approved` has its pull request read from the provider, and when it was merged (by anyone)
//! the result's state is written `merged`, or `closed` when it was closed. A task waiting on that
//! result with `unblock = "merged"` is then ready, by the same derivation that reads any result.
//!
//! The pieces are small and each takes what it needs, so a test injects them: [`Watch`] decides
//! whether a poll is due (from a clock the caller passes in), [`watched`] lists the pull requests
//! to read, [`poll`] reads them through a [`Forge`] and [`record`] is the command that writes the
//! result through the work store. [`run`] puts them together for the callers inside the app: the
//! dispatcher's timer tick and the end of a `ship PR` or `babysit PR` run. The hosted dispatcher
//! pass uses [`watched`], [`poll`], [`with_verdicts`] and [`apply`] itself.
//!
//! Nothing here runs while `github_lanes.enabled` is off. Under the local authority it also waits
//! for `gh` to be signed in, with one log line. A provider error changes nothing: the result keeps
//! its state until a later poll reads the pull request.

use std::sync::{Arc, Mutex, PoisonError};

use bongos_forge::{CallOptions, Forge, ForgeError, GhForge, PrState, RepoRef, Token};
use bongos_hosted_model::generate::{ACTIONS_API_ENV, GITHUB_TOKEN_ENV};
use bongos_project_repo::GithubLanesSettings;
use bongos_work_model::commands::{Context, Outcome, set_result};
use bongos_work_model::groups::branch_group_of;
use bongos_work_model::store::WorkTree;
use bongos_work_model::{Extra, Landed, ResultKind, ResultState, TaskResult, now};
use gpui::{App, AppContext as _, Global, Task};
use settings::Settings as _;

use crate::store::WorkStore;

/// What the history entries of the writes name as their author.
pub const AUTHOR: &str = "pr-watch";

/// Which authority the project is under.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Authority {
    /// The local authority: the provider is reached through the person's own `gh` sign-in.
    Local,
    /// A remote (GitHub) authority: the provider is reached with the token the job holds.
    Remote,
}

/// What asks for a poll.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Trigger {
    /// A timer tick: a poll happens at most every `pr_poll_seconds`.
    Tick,
    /// A `ship PR` or `babysit PR` run ended: one poll now.
    RunEnded,
}

/// The two settings a poll follows (`github_lanes.enabled` and `github_lanes.pr_poll_seconds`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PollSettings {
    pub enabled: bool,
    pub poll_seconds: u32,
}

impl PollSettings {
    /// The settings now; `None` while they are not registered (a headless test, say).
    pub fn current(cx: &App) -> Option<Self> {
        GithubLanesSettings::try_get(cx).map(|settings| Self {
            enabled: settings.enabled,
            poll_seconds: settings.pr_poll_seconds,
        })
    }
}

/// Why a poll did not happen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Skip {
    /// `github_lanes.enabled` is off.
    Off,
    /// The last poll was less than `pr_poll_seconds` ago.
    NotDue,
    /// The local authority, and `gh` is not signed in.
    SignedOut,
}

/// When the last poll happened, and whether the missing sign-in was logged.
#[derive(Debug, Default)]
pub struct Watch {
    last_poll: Option<u64>,
    signed_out_logged: bool,
}

impl Watch {
    /// Whether a poll is due now (`now` in unix seconds); if so it counts as the last one. A
    /// [`Trigger::RunEnded`] poll is always due.
    pub fn due(&mut self, settings: PollSettings, trigger: Trigger, now: u64) -> Result<(), Skip> {
        if !settings.enabled {
            return Err(Skip::Off);
        }
        if trigger == Trigger::Tick
            && let Some(last) = self.last_poll
            && now.saturating_sub(last) < u64::from(settings.poll_seconds)
        {
            return Err(Skip::NotDue);
        }
        // Counted before the sign-in is looked at: a signed-out machine asks once per interval.
        self.last_poll = Some(now);
        Ok(())
    }

    /// Whether the poll that is due may go on: under the local authority only while `gh` is
    /// signed in. A missing sign-in is logged once, until it is back.
    pub fn sign_in(&mut self, authority: Authority, signed_in: bool) -> Result<(), Skip> {
        if authority == Authority::Remote || signed_in {
            self.signed_out_logged = false;
            return Ok(());
        }
        if !self.signed_out_logged {
            log::info!("pr watch: gh is not signed in; pull requests are not polled");
            self.signed_out_logged = true;
        }
        Err(Skip::SignedOut)
    }

    /// [`Self::due`], then [`Self::sign_in`]; `signed_in` is asked only under the local authority
    /// and only for a poll that is due, as it may start a process.
    pub fn admit(
        &mut self,
        settings: PollSettings,
        authority: Authority,
        trigger: Trigger,
        now: u64,
        signed_in: impl FnOnce() -> bool,
    ) -> Result<(), Skip> {
        self.due(settings, trigger, now)?;
        let signed = authority == Authority::Remote || signed_in();
        self.sign_in(authority, signed)
    }
}

/// A pull request to read: the result of one task.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WatchedPr {
    pub task: String,
    pub url: String,
}

/// What the provider says became of a watched pull request.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Verdict {
    pub task: String,
    pub url: String,
    /// `Merged` or `Closed`.
    pub state: ResultState,
    /// The commit the provider says a merged pull request made; `None` for a closed one, or when
    /// the provider did not name it.
    pub merge_commit: Option<String>,
}

/// The pull requests to read: every task whose result is a `pr` in state `open` or `approved`.
pub fn watched(tree: &WorkTree) -> Vec<WatchedPr> {
    tree.tasks()
        .into_iter()
        .filter_map(|task| {
            let file = task.file.as_ref()?;
            let result = file.result.as_ref()?;
            let url = result.url.clone()?;
            (result.kind == ResultKind::Pr
                && matches!(
                    result.state,
                    Some(ResultState::Open | ResultState::Approved)
                ))
            .then(|| WatchedPr {
                task: file.id.clone(),
                url,
            })
        })
        .collect()
}

/// The repository and number of `https://github.com/<owner>/<name>/pull/<number>`, with a path, a
/// query or a fragment after the number allowed. Any other host is not read: the provider is
/// asked about `github.com` only.
pub fn parse_pr_url(url: &str) -> Option<(RepoRef, u64)> {
    let rest = url.trim().strip_prefix("https://")?;
    let (host, path) = rest.split_once('/')?;
    if !host.eq_ignore_ascii_case("github.com") {
        return None;
    }
    let path = path.split(['?', '#']).next()?;
    let mut parts = path.split('/');
    let (owner, name, pull, number) = (parts.next()?, parts.next()?, parts.next()?, parts.next()?);
    if pull != "pull" || number.is_empty() || !number.bytes().all(|byte| byte.is_ascii_digit()) {
        return None;
    }
    let number: u64 = number.parse().ok().filter(|number| *number > 0)?;
    Some((RepoRef::parse(&format!("{owner}/{name}"))?, number))
}

/// Reads each pull request of `prs` and returns those that were merged or closed. A pull request
/// the provider cannot answer for (an error, an unreadable address) is left out and so changes
/// nothing; a rate limit ends the reading.
pub fn poll(prs: &[WatchedPr], forge: &dyn Forge, call: &CallOptions) -> Vec<Verdict> {
    let mut verdicts = Vec::new();
    for pr in prs {
        let Some((repo, number)) = parse_pr_url(&pr.url) else {
            continue;
        };
        let (state, merge_commit) = match forge.pr_view(call, &repo, number) {
            Ok(info) => match info.state {
                PrState::Merged => (ResultState::Merged, info.merge_commit),
                PrState::Closed => (ResultState::Closed, None),
                PrState::Open => continue,
            },
            Err(ForgeError::RateLimited { .. }) => {
                log::info!("pr watch: the provider's rate limit ended the poll");
                break;
            }
            Err(error) => {
                log::info!("pr watch: reading {}: {error}", pr.url);
                continue;
            }
        };
        verdicts.push(Verdict {
            task: pr.task.clone(),
            url: pr.url.clone(),
            state,
            merge_commit,
        });
    }
    verdicts
}

/// The command that writes `verdict` as the task's result state, through `set_result`. It writes
/// only while the task's result is still that pull request in state `open` or `approved`, so a
/// result cleared or replaced since the poll is left as it is.
pub fn record(verdict: Verdict) -> impl Fn(&WorkTree, &Context) -> Outcome + Send + 'static {
    move |tree, ctx| {
        let current = tree
            .task_by_id(&verdict.task)
            .and_then(|task| task.file.as_ref())
            .and_then(|file| file.result.as_ref());
        let unchanged = current.is_some_and(|result| {
            result.kind == ResultKind::Pr
                && result.url.as_deref() == Some(verdict.url.as_str())
                && matches!(
                    result.state,
                    Some(ResultState::Open | ResultState::Approved)
                )
        });
        if !unchanged {
            return Err(format!(
                "the result of {} changed since its pull request was read",
                verdict.task
            ));
        }
        let mut result = TaskResult {
            kind: ResultKind::Pr,
            url: Some(verdict.url.clone()),
            state: Some(verdict.state),
            urls: Vec::new(),
            extra: Extra::new(),
        };
        result.set_landed(landed_of(&verdict, tree, ctx.at));
        set_result(tree, ctx, &verdict.task, result)
    }
}

/// Where `verdict`'s task landed, at `at`: a leaf of a branch group whose pull request merged
/// landed on the group's branch at its merge commit; `None` otherwise.
pub fn landed_of(
    verdict: &Verdict,
    tree: &WorkTree,
    at: bongos_work_model::Timestamp,
) -> Option<Landed> {
    if verdict.state != ResultState::Merged {
        return None;
    }
    let commit = verdict.merge_commit.as_ref()?;
    let task = tree.task_by_id(&verdict.task)?;
    let group = branch_group_of(task, tree)?;
    let branch = group.file.as_ref()?.group_branch.as_ref()?;
    Some(Landed {
        into: branch.name.clone(),
        commit: commit.clone(),
        at,
    })
}

/// Lays `verdicts` over `tree` in memory, as [`record`] would write them: each task whose result
/// is still that pull request in state `open` or `approved` gets the verdict's state. Returns how
/// many results changed. The hosted dispatcher pass reads the tree at a commit, where a merge the
/// provider reports is not written yet, and picks over it with the merges laid on.
pub fn with_verdicts(tree: &mut WorkTree, verdicts: &[Verdict]) -> usize {
    let mut changed = 0;
    let mut visit = |task: &mut bongos_work_model::store::Task| {
        let Some(file) = task.file.as_mut() else {
            return;
        };
        let Some(verdict) = verdicts.iter().find(|verdict| verdict.task == file.id) else {
            return;
        };
        let Some(result) = file.result.as_mut() else {
            return;
        };
        if result.kind == ResultKind::Pr
            && result.url.as_deref() == Some(verdict.url.as_str())
            && matches!(
                result.state,
                Some(ResultState::Open | ResultState::Approved)
            )
        {
            result.state = Some(verdict.state);
            changed += 1;
        }
    };
    for project in &mut tree.projects {
        project.task.walk_mut(&mut visit);
    }
    for activity in &mut tree.activities {
        for oneoff in &mut activity.oneoffs {
            oneoff.walk_mut(&mut visit);
        }
    }
    changed
}

/// Writes each verdict to the work store, and resolves with how many were written. Without a work
/// store nothing is written.
pub fn apply(verdicts: Vec<Verdict>, cx: &mut App) -> Task<usize> {
    let Some(store) = WorkStore::global(cx) else {
        return Task::ready(0);
    };
    cx.spawn(async move |cx| {
        let mut written = 0;
        for verdict in verdicts {
            let task = verdict.task.clone();
            let ctx = Context::new(AUTHOR, now());
            let write =
                cx.update(|cx| store.update(cx, |store, cx| store.write(ctx, record(verdict), cx)));
            match write.await {
                Ok(_) => written += 1,
                Err(error) => log::info!("pr watch: recording the pull request of {task}: {error}"),
            }
        }
        written
    })
}

/// How the app reaches the provider: the forge, the token of its calls and the sign-in check.
#[derive(Clone)]
pub struct Provider {
    pub forge: Arc<dyn Forge>,
    pub call: CallOptions,
    pub signed_in: Arc<dyn Fn() -> bool + Send + Sync>,
}

impl Provider {
    /// The `gh` command line: the token of a workflow run (the actions token, else the job's own)
    /// when there is one, else `gh`'s own sign-in.
    pub fn gh() -> Self {
        let call = [ACTIONS_API_ENV, GITHUB_TOKEN_ENV]
            .iter()
            .find_map(|name| std::env::var(name).ok().filter(|value| !value.is_empty()))
            .map(|token| CallOptions::with_token(Token::new(token)))
            .unwrap_or_default();
        Self {
            forge: Arc::new(GhForge::new()),
            call,
            signed_in: Arc::new(gh_signed_in),
        }
    }
}

/// Whether `gh auth status` succeeds. It waits for the process, so it is asked off the main thread.
fn gh_signed_in() -> bool {
    futures::executor::block_on(async {
        util::command::new_command("gh")
            .args(["auth", "status"])
            .stdin(util::command::Stdio::null())
            .stdout(util::command::Stdio::null())
            .stderr(util::command::Stdio::null())
            .status()
            .await
            .is_ok_and(|status| status.success())
    })
}

/// The seconds since the unix epoch now.
fn unix_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_secs())
}

/// The app's one [`Watch`], and what a test replaces: the provider and the clock.
#[derive(Clone)]
struct Runtime {
    watch: Arc<Mutex<Watch>>,
    provider: Option<Provider>,
    clock: fn() -> u64,
}

impl Default for Runtime {
    fn default() -> Self {
        Self {
            watch: Arc::default(),
            provider: None,
            clock: unix_now,
        }
    }
}

impl Global for Runtime {}

/// Replaces the provider and the clock the app's polls use (a test's fake forge and clock).
pub fn set_provider(provider: Provider, clock: fn() -> u64, cx: &mut App) {
    let runtime = cx.default_global::<Runtime>();
    runtime.provider = Some(provider);
    runtime.clock = clock;
}

/// A poll for `trigger`: when the settings allow it and it is due, reads the pull requests of the
/// work store's tasks and writes what was merged or closed. Resolves with how many results were
/// written; `None` when there was no poll to start (the setting is off or not registered, no work
/// store, or the poll is not due yet).
pub fn run(trigger: Trigger, authority: Authority, cx: &mut App) -> Option<Task<usize>> {
    let settings = PollSettings::current(cx).filter(|settings| settings.enabled)?;
    let store = WorkStore::global(cx)?;
    let tree = store.read(cx).snapshot()?;
    let runtime = cx.default_global::<Runtime>().clone();
    let now = (runtime.clock)();
    let provider = runtime.provider.clone().unwrap_or_else(Provider::gh);
    runtime
        .watch
        .lock()
        .unwrap_or_else(PoisonError::into_inner)
        .due(settings, trigger, now)
        .ok()?;
    // The sign-in check may start a process, so it runs with the poll, off the main thread.
    let polling = cx.background_spawn(async move {
        let signed_in = authority == Authority::Remote || (provider.signed_in)();
        let allowed = runtime
            .watch
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .sign_in(authority, signed_in);
        if allowed.is_err() {
            return Vec::new();
        }
        poll(&watched(&tree), provider.forge.as_ref(), &provider.call)
    });
    Some(cx.spawn(async move |cx| {
        let verdicts = polling.await;
        if verdicts.is_empty() {
            return 0;
        }
        cx.update(|cx| apply(verdicts, cx)).await
    }))
}
