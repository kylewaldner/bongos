//! The trigger step of the hosted dispatcher pass.
//!
//! Under a runner label only the dispatcher pass sweeps the timers and the push triggers (the
//! engine of the pass, [`crate::HostedRole::Dispatcher`], does not); this module is what the pass
//! sweeps with. [`PassSweep`] says which triggers are due at a time over the declarations at the
//! commit the pass reads, and [`PassEffects`] makes the remote writes of a firing, both over the
//! triggers' remote marks ([`RemoteTriggerMarks`]), so two passes never fire one due time or one
//! tip. The pass itself ([`bongos_hosted::triggers::HostedTriggers`]) claims the mark and writes
//! the firing record in that same swap; a job fires it ([`crate::TriggersCommand`]'s `inputs`).
//!
//! - A timer is due at the latest slot of its schedule after its mark's `last_slot`, not later than
//!   now and not older than the tolerance (the same decision as the engine's scheduler,
//!   [`bongos_pools_model::decide_slots`]). An `every` timer with no mark has its first
//!   evaluation recorded as the mark and fires one interval later; an `at` timer with no mark
//!   fires its first due slot. Missed slots are not noted: the remote has no history.
//! - A push trigger asks the declared repository's remote for the branch tip (as
//!   [`crate::trigger_push::ls_remote_tip`] does, with the repository's token in the environment
//!   of that one command) and is due with that tip; the swap of the mark decides whether it
//!   fires.
//! - An action's `inputs` and push `fields` are resolved here, to the texts the firing stores: a
//!   trigger that reads a source it cannot (`item.<field>` with no item, `push.sha` on a timer) is
//!   not due, and the reason is logged.
//!
//! Queue, condition and `run_ended` triggers are not swept here.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bongos_hosted::checkouts::{Repository, credential_helper};
use bongos_hosted::dispatch::PassWrite;
use bongos_hosted::triggers::{DueTrigger, TipClaim, TriggerAction, TriggerEffects, TriggerSweep};
use bongos_pools_model::{Action, On, TriggerDecl, decide_slots, effective_schedule};
use bongos_project_repo::RecordWrite;
use bongos_project_repo_model::declared_repositories;
use bongos_project_repo_model::layout::{DEFINITIONS_DIR, PROJECT_FILE};
use chrono::{DateTime, Utc};
use gpui::App;
use settings::Settings as _;

use crate::remote_queues::RemoteQueueStore;
use crate::remote_triggers::{MarkOutcome, RemoteTriggerMarks, TipOutcome};
use crate::trigger_push::{LS_REMOTE_LIMIT, PushRemote, PushToken, ls_remote_tip};
use crate::trigger_scheduler::{MAX_SLOTS, Zone, slots_between, tail_window};
use crate::triggers::{TriggerLimits, push_fields, source_text};
use bongos_lanes::github_host::{PassTriggers, PassTriggersRequest};

/// The folder of the state directory the push triggers' `git ls-remote` runs in: outside every
/// job root, and not a repository.
const SWEEP_DIR: &str = "trigger-sweep";

/// How a push trigger's repository is asked for a branch tip: the real way runs `git ls-remote`.
pub trait TipAsk: Send {
    /// The tip of `branch` on `remote`: `Ok(None)` when the remote has no such branch.
    fn tip(&mut self, remote: &PushRemote, branch: &str) -> Result<Option<String>, String>;
}

/// `git ls-remote`, run on the thread that calls it, given up on after [`LS_REMOTE_LIMIT`] by
/// `executor`'s timer.
pub struct LsRemote {
    pub executor: gpui::BackgroundExecutor,
}

impl TipAsk for LsRemote {
    fn tip(&mut self, remote: &PushRemote, branch: &str) -> Result<Option<String>, String> {
        let remote = remote.clone();
        let branch = branch.to_string();
        let asking = async move {
            ls_remote_tip(&remote, &branch)
                .await
                .map_err(|e| format!("{e:#}"))
        };
        let limit = async {
            self.executor.timer(LS_REMOTE_LIMIT).await;
            Err(format!(
                "git ls-remote did not answer in {} seconds",
                LS_REMOTE_LIMIT.as_secs()
            ))
        };
        smol::block_on(futures::future::select(Box::pin(asking), Box::pin(limit)))
            .factor_first()
            .0
    }
}

/// The remote a push trigger asks for the tip of `repository`'s branch: its declared url, its
/// token from the environment when set (the name of its secret), the credential helper that
/// answers git with it (the one [`bongos_hosted::checkouts`] configures for a clone), and a
/// directory to run in.
pub fn push_remote_for(
    repository: &Repository,
    headless: &Path,
    git_dir: PathBuf,
    lookup: &dyn Fn(&str) -> Option<std::ffi::OsString>,
) -> PushRemote {
    let token = Some(&repository.token_variable)
        .filter(|variable| !variable.is_empty())
        .and_then(|variable| lookup(variable))
        .filter(|value| !value.is_empty())
        .map(|value| PushToken {
            variable: repository.token_variable.clone(),
            value,
        });
    let credential_helper = token
        .as_ref()
        .and_then(|_| credential_helper(headless, &repository.token_variable).ok());
    PushRemote {
        url: repository.url.clone(),
        git_dir,
        token,
        credential_helper,
        envs: Vec::new(),
    }
}

/// The directory `git ls-remote` of the push triggers runs in: under the state directory, outside
/// the job roots; created when missing.
pub fn sweep_dir() -> Option<PathBuf> {
    let dir = paths::state_dir().join(SWEEP_DIR);
    std::fs::create_dir_all(&dir).ok()?;
    Some(dir)
}

/// The remote of the declared code repository `repository` of `project`, from its project file
/// as the checkout shows it, for the push triggers of an engine that sweeps them itself. `None`
/// when the project is not open here, the repository is not declared or has no url.
pub fn declared_push_remote(project: &str, repository: &str, cx: &App) -> Option<PushRemote> {
    let repo = bongos_work_engine::project_repos::OpenProjectRepos::listed(cx)
        .into_iter()
        .map(|loaded| loaded.repo().clone())
        .find(|repo| repo.location().id == project)?;
    let file = repo
        .location()
        .repository
        .join(DEFINITIONS_DIR)
        .join(PROJECT_FILE);
    let text = std::fs::read_to_string(file).ok()?;
    let declared = declared_repository_in(&text, repository)?;
    Some(push_remote_for(
        &declared,
        &std::env::current_exe().ok()?,
        sweep_dir()?,
        &|name| std::env::var_os(name),
    ))
}

/// The declared code repository `repository` of a project file's text, when it names a url. Its
/// token variable is empty when it names no token.
pub(crate) fn declared_repository_in(project_file: &str, repository: &str) -> Option<Repository> {
    let file: bongos_work_model::ProjectFile = toml::from_str(project_file).ok()?;
    let declared = declared_repositories(&file)
        .into_iter()
        .find(|declared| declared.name == repository)?;
    if declared.url.trim().is_empty() {
        return None;
    }
    Some(Repository {
        name: declared.name,
        url: declared.url,
        token_variable: declared.token.unwrap_or_default(),
    })
}

/// Which triggers are due at a time, over the declarations of one commit.
pub struct PassSweep {
    pub project: String,
    pub decls: Arc<Vec<TriggerDecl>>,
    pub marks: Arc<RemoteTriggerMarks>,
    /// The remote of each declared repository that has a url, by name.
    pub remotes: BTreeMap<String, PushRemote>,
    pub tips: Box<dyn TipAsk>,
    pub tolerance_minutes: u32,
    pub zone: Zone,
}

impl PassSweep {
    /// The action of `decl` with its sources read: the texts a firing stores. `Err` says which
    /// source cannot be read, and the trigger is not due.
    fn action(decl: &TriggerDecl, tip: Option<&str>) -> Result<TriggerAction, String> {
        match &decl.action {
            Action::Dispatcher => Ok(TriggerAction::Dispatcher),
            Action::Push { queue, fields } => Ok(TriggerAction::QueuePush {
                queue: queue.clone(),
                fields: push_fields(&decl.name, fields, None, tip)?,
            }),
            Action::Workflow { inputs, .. } => {
                let mut texts = BTreeMap::new();
                for (name, source) in inputs {
                    if let Some(text) = source_text(&decl.name, name, source, None, tip)? {
                        texts.insert(name.clone(), text);
                    }
                }
                Ok(TriggerAction::Workflow { inputs: texts })
            }
        }
    }

    fn due_timer(
        &self,
        decl: &TriggerDecl,
        default: &bongos_pools_model::Schedule,
        now: DateTime<Utc>,
    ) -> Option<DateTime<Utc>> {
        let schedule = effective_schedule(None, default, decl.catch_up);
        let mark = match smol::block_on(self.marks.read(&decl.name)) {
            Ok(mark) => mark,
            Err(error) => {
                log::warn!(
                    "triggers: {}: reading the mark of {}: {error:#}",
                    self.project,
                    decl.name
                );
                return None;
            }
        };
        let last = mark.as_ref().and_then(|mark| mark.last_slot());
        let oldest_due = now - chrono::Duration::minutes(i64::from(self.tolerance_minutes));
        // An `every` timer counts its slots from its first evaluation: with no mark that is now,
        // recorded so the next pass counts from it.
        if last.is_none() && matches!(schedule.schedule, bongos_pools_model::Schedule::Every(_)) {
            if let Err(error) = smol::block_on(self.marks.mark(&decl.name, now)) {
                log::warn!(
                    "triggers: {}: recording the first evaluation of {}: {error:#}",
                    self.project,
                    decl.name
                );
            }
            return None;
        }
        let anchor = last.unwrap_or(now);
        let lower = last.unwrap_or(oldest_due - chrono::Duration::seconds(1));
        let (mut slots, more) = slots_between(
            &schedule.schedule,
            lower,
            now,
            &anchor,
            self.zone,
            MAX_SLOTS,
        );
        if more {
            let tail = (now - tail_window(&schedule.schedule)).max(lower);
            slots.extend(
                slots_between(&schedule.schedule, tail, now, &anchor, self.zone, MAX_SLOTS).0,
            );
        }
        decide_slots(
            &slots,
            last.as_ref(),
            &now,
            self.tolerance_minutes,
            schedule.catch_up,
        )
        .fire
    }
}

impl TriggerSweep for PassSweep {
    fn due(&mut self, now: u64) -> Result<Vec<DueTrigger>, String> {
        let at = i64::try_from(now)
            .ok()
            .and_then(|seconds| DateTime::<Utc>::from_timestamp(seconds, 0))
            .ok_or_else(|| format!("{now} is not a time"))?;
        let mut due = Vec::new();
        let decls = self.decls.clone();
        for decl in decls.iter() {
            let (when, tip) = match &decl.on {
                On::Timer(default) => match self.due_timer(decl, default, at) {
                    Some(slot) => (u64::try_from(slot.timestamp()).unwrap_or(0), None),
                    None => continue,
                },
                On::Push { repository, branch } => {
                    let Some(remote) = self.remotes.get(repository) else {
                        log::warn!(
                            "triggers: {}: {}: repository {repository} has no url here; not swept",
                            self.project,
                            decl.name
                        );
                        continue;
                    };
                    match self.tips.tip(remote, branch) {
                        Ok(Some(tip)) => (now, Some(tip)),
                        Ok(None) => continue,
                        Err(error) => {
                            log::warn!(
                                "triggers: {}: {}: asking for the branch tip failed: {error}",
                                self.project,
                                decl.name
                            );
                            continue;
                        }
                    }
                }
                On::Queue { .. } | On::TaskDone(_) | On::AllDone(_) | On::RunEnded { .. } => {
                    continue;
                }
            };
            match Self::action(decl, tip.as_deref()) {
                Ok(action) => due.push(DueTrigger {
                    name: decl.name.clone(),
                    due: when,
                    tip,
                    action,
                }),
                Err(error) => log::warn!("triggers: {}: {error}", self.project),
            }
        }
        Ok(due)
    }
}

/// The remote writes of a firing: the marks and the queues of the project's remote authority.
pub struct PassEffects {
    pub marks: Arc<RemoteTriggerMarks>,
    pub queues: Arc<RemoteQueueStore>,
}

/// The pass's writes of a firing as writes of the shared state.
fn record_writes(firing: Vec<PassWrite>) -> Vec<RecordWrite> {
    firing
        .into_iter()
        .map(|write| RecordWrite {
            key: write.key,
            expected: write.expected,
            body: Some(write.body),
        })
        .collect()
}

impl TriggerEffects for PassEffects {
    fn claim_mark(&self, trigger: &str, due: u64, firing: Vec<PassWrite>) -> Result<bool, String> {
        let due = i64::try_from(due)
            .ok()
            .and_then(|seconds| DateTime::<Utc>::from_timestamp(seconds, 0))
            .ok_or_else(|| format!("{due} is not a time"))?;
        smol::block_on(self.marks.mark_with(trigger, due, record_writes(firing)))
            .map(|outcome| outcome == MarkOutcome::Won)
            .map_err(|error| format!("{error:#}"))
    }

    fn claim_tip(
        &self,
        trigger: &str,
        tip: &str,
        firing: Vec<PassWrite>,
    ) -> Result<TipClaim, String> {
        smol::block_on(
            self.marks
                .mark_tip_with(trigger, tip, record_writes(firing)),
        )
        .map(|outcome| match outcome {
            TipOutcome::Recorded => TipClaim::Recorded,
            TipOutcome::Won { .. } => TipClaim::Moved,
            TipOutcome::Unchanged { .. } | TipOutcome::Claimed { .. } => TipClaim::Unchanged,
        })
        .map_err(|error| format!("{error:#}"))
    }

    fn push_queue(
        &self,
        trigger: &str,
        queue: &str,
        fields: &BTreeMap<String, String>,
    ) -> Result<(), String> {
        let id = bongos_work_model::new_id();
        let by = format!("trigger {trigger}");
        smol::block_on(
            self.queues
                .enqueue_with(queue, &id, fields.clone(), None, &by),
        )
        .map(drop)
        .map_err(|error| format!("{error:#}"))
    }
}

/// What the pass sweeps over: the declarations in `request`, the remote marks and queues over its
/// authority, and the remotes of its declared repositories.
pub fn pass_triggers(
    request: PassTriggersRequest,
    limits: TriggerLimits,
    remotes: BTreeMap<String, PushRemote>,
    background: &gpui::BackgroundExecutor,
) -> PassTriggers {
    let decls = bongos_pools_model::parse_triggers(&request.triggers_text)
        .map(|parsed| parsed.decls)
        .unwrap_or_default();
    let clock: crate::remote_queues::SecondsClock = Arc::new(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs())
    });
    let waiter = Arc::new(bongos_lanes::ExecutorWaiter::new(background.clone()));
    let marks = Arc::new(RemoteTriggerMarks::new(
        request.engine.clone(),
        request.state.clone(),
        clock.clone(),
        request.retry,
        waiter.clone(),
    ));
    let queues = Arc::new(RemoteQueueStore::new(
        request.engine,
        request.state,
        clock,
        request.retry,
        waiter,
        crate::DEFAULT_LOCK_EXPIRY_SECONDS,
    ));
    PassTriggers {
        sweep: Box::new(PassSweep {
            project: request.project,
            decls: Arc::new(decls),
            marks: marks.clone(),
            remotes,
            tips: Box::new(LsRemote {
                executor: background.clone(),
            }),
            tolerance_minutes: limits.tolerance_minutes,
            zone: Zone::Local,
        }),
        effects: Box::new(PassEffects { marks, queues }),
    }
}

/// Gives the hosted dispatcher pass its trigger step. With `pools.enabled` off the pass has none.
pub fn install(cx: &mut App) {
    bongos_lanes::github_host::set_pass_triggers(
        std::rc::Rc::new(|request, cx| {
            if !crate::PoolsSettings::get_global(cx).enabled {
                return None;
            }
            let limits = crate::TriggersSettings::try_get(cx)
                .map(TriggerLimits::from_settings)
                .unwrap_or_default();
            let headless = std::env::current_exe().ok()?;
            let git_dir = sweep_dir()?;
            let lookup = |name: &str| std::env::var_os(name);
            let remotes = request
                .repositories
                .iter()
                .filter(|repository| !repository.url.trim().is_empty())
                .map(|repository| {
                    (
                        repository.name.clone(),
                        push_remote_for(repository, &headless, git_dir.clone(), &lookup),
                    )
                })
                .collect();
            Some(pass_triggers(
                request,
                limits,
                remotes,
                cx.background_executor(),
            ))
        }),
        cx,
    );
}
