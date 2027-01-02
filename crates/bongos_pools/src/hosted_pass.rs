//! The trigger step of the hosted dispatcher pass.
//!
//! Under a runner label only the dispatcher pass sweeps the triggers (the engine of the pass,
//! [`crate::HostedRole::Dispatcher`], does not); this module is what the pass sweeps with.
//! [`PassSweep`] says which triggers are due in a pass over the declarations at the commit the
//! pass reads, and [`PassEffects`] makes the remote writes of a firing, both over the triggers'
//! remote marks ([`RemoteTriggerMarks`]), so two passes never fire one due time, one tip or one
//! item twice. The pass itself ([`bongos_hosted::triggers::HostedTriggers`]) claims the mark and
//! writes the firing record in that same swap; a job fires it ([`crate::TriggersCommand`]'s
//! `inputs`).
//!
//! - A timer is due at the latest slot of its schedule after its mark's `last_slot`, not later than
//!   now and not older than the tolerance (the same decision as the engine's scheduler,
//!   [`bongos_pools_model::decide_slots`]). An `every` timer with no mark has its first
//!   evaluation recorded as the mark and fires one interval later; an `at` timer with no mark
//!   fires its first due slot. Missed slots are not noted: the remote has no history.
//! - A push trigger asks the declared repository's remote for the branch tip (as
//!   [`crate::trigger_push::ls_remote_tip`] does, with the repository's token in the environment
//!   of that one command) and is due with that tip; the swap of the mark decides whether it
//!   fires. The tips of every push trigger of a pass are asked at once.
//! - A condition (`task_done`, `all_done`) is evaluated over the tasks of the graph at the commit
//!   the pass reads ([`bongos_pools_model::evaluate`]). Its mark holds the value last seen as its
//!   tip: a newly declared condition only records its value, a condition that turns true fires
//!   once, and one that turns false only moves the mark ([`TriggerAction::Record`]), so it fires
//!   again when it next turns true.
//! - A queue trigger's mark holds the `seq` of the last item it fired for as its due time. A
//!   copying trigger (`consume = false`) fires once for each item pushed after its first
//!   evaluation, which records the newest item without firing. A consumer (`consume = true`)
//!   fires for the oldest open item after its mark, one per pass, with the item's fields as the
//!   sources `item.<field>` read. The pass does not take the item: its job works on a copy.
//! - A `run_ended` trigger fires once for each lane run of the pass's listing that ended with its
//!   result (`success` is succeeded; `failure` and `timed_out` are failed). The runs are taken in
//!   id order up to the first one still live, and the mark holds the id of the last one judged as
//!   its due time, so a run that ends after a later one still fires. Its first evaluation records
//!   the runs ended so far without firing. A trigger that names a workflow is not swept: a hosted
//!   lane run does not say which workflows it ran.
//! - An action's `inputs` and push `fields` are resolved here, to the texts the firing stores: a
//!   trigger that reads a source it cannot (`item.<field>` with no item, `push.sha` on a timer) is
//!   not due, and the reason is logged.
//! - A `push` action's item is checked as a push from the app is ([`PushChecks`]): the queue is
//!   declared at that commit, the fields follow its declaration and none matches a secret pattern.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bongos_forge::RunInfo;
use bongos_hosted::checkouts::{Repository, credential_helper};
use bongos_hosted::dispatch::{PassStore, PassWrite, SeamInput, SeamReport};
use bongos_hosted::triggers::{
    DueTrigger, SweepInput, TipClaim, TriggerAction, TriggerEffects, TriggerSweep,
};
use bongos_hosted_model::tokens::TokenRef;
use bongos_pools_model::{
    Action, Item, On, QueueDecl, RunResult, TaskFacts, TriggerDecl, check_fields, decide_slots,
    effective_schedule, evaluate, secret_field,
};
use bongos_project_repo::{ProjectRepositorySettings, RecordWrite};
use bongos_project_repo_model::authority::RecordKey;
use bongos_project_repo_model::checks::compile_secret_patterns;
use bongos_project_repo_model::declared_repositories;
use bongos_work_model::ProjectFile;
use chrono::{DateTime, Utc};
use gpui::App;
use settings::Settings as _;

use crate::queues::{PushRefused, QueueLimits};
use crate::remote_queues::RemoteQueueStore;
use crate::remote_triggers::{MarkOutcome, RemoteTriggerMarks, TipOutcome};
use crate::trigger_push::{LS_REMOTE_LIMIT, PushRemote, PushToken, ls_remote_tip};
use crate::trigger_scheduler::{MAX_SLOTS, Zone, slots_between, tail_window};
use crate::triggers::{TriggerLimits, push_fields, source_text};
use bongos_hosted_model::parts::{Gate, Gated};
use bongos_project_repo_model::authority::{EngineId, RetryPolicy};

/// What the trigger step of the dispatcher pass is built from: the project, its authority's
/// shared state, the triggers file at the commit the pass reads, and the declared code
/// repositories.
pub struct PassTriggersRequest {
    pub project: String,
    pub engine: EngineId,
    pub state: Arc<dyn bongos_project_repo::SharedState>,
    pub retry: RetryPolicy,
    /// The text of the triggers file
    /// ([`bongos_lanes::github_host::TRIGGERS_DEFINITIONS_FILE`]) at that commit; empty when
    /// there is none.
    pub triggers_text: String,
    /// The text of the queues file ([`bongos_lanes::github_host::QUEUES_DEFINITIONS_FILE`]) at
    /// that commit; empty when there is none.
    pub queues_text: String,
    /// The tasks of the graph at that commit, for the `task_done` and `all_done` conditions.
    pub tasks: Vec<TaskFacts>,
    pub repositories: Vec<Repository>,
    /// The `[self_healing]` table and `approvals.unattended`, for the sink a failed trigger run of
    /// the pass's own is filed through.
    pub self_healing: bongos_hosted_model::SelfHealing,
    pub unattended_approvals: bool,
}

/// The pass's trigger step: which triggers are due, and the remote writes of a firing. Both run
/// on the pass's own thread.
pub struct PassTriggers {
    pub sweep: Box<dyn TriggerSweep + Send>,
    pub effects: Box<dyn TriggerEffects + Send + Sync>,
}

/// What the dead-hold step of the dispatcher pass is built from: the project and the pools file
/// at the commit the pass reads.
pub struct PassHoldsRequest {
    pub project: String,
    /// The text of the pools file ([`bongos_lanes::github_host::POOLS_DEFINITIONS_FILE`]) at that
    /// commit; empty when there is none.
    pub pools_text: String,
}

/// The pass's dead-hold step: releases the pool holds of hosted jobs whose run is gone. It runs on
/// the pass's own thread, in the health step after the give-backs, over the pass's store.
pub trait PassHolds: Send {
    fn release(&mut self, store: &dyn PassStore, input: &SeamInput) -> SeamReport;
}

/// What the queue-item give-back of the dispatcher pass is built from: the pass's engine and
/// shared state, the project, its `[self_healing]` table and the queues file at the commit the
/// pass reads.
pub struct ItemGiveBackRequest {
    pub project: String,
    pub engine: EngineId,
    pub state: Arc<dyn bongos_project_repo::SharedState>,
    pub retry: RetryPolicy,
    pub self_healing: bongos_hosted_model::SelfHealing,
    /// The text of the queues file ([`bongos_lanes::github_host::QUEUES_DEFINITIONS_FILE`]) at
    /// that commit; empty when there is none.
    pub queues_text: String,
}

/// Gives back a queue item whose hosted run was lost: the health step's
/// [`bongos_hosted::health::HealthSeams::give_back_item`], over the queue records this crate owns.
/// It runs on the pass's own thread and blocks it.
pub trait ItemGiveBack: Send {
    /// Gives item `seq` of `queue` back after the run `run_id` of `holder` was lost (`why`), one
    /// try used; `Ok(false)` when it is no longer claimed by `holder` under `run_id`.
    fn give_back(
        &mut self,
        queue: &str,
        seq: u64,
        holder: &str,
        run_id: &str,
        why: &str,
    ) -> Result<bool, bongos_hosted::health::WriteError>;
}

/// The folder of the state directory the push triggers' `git ls-remote` runs in: outside every
/// job root, and not a repository.
const SWEEP_DIR: &str = "trigger-sweep";

/// The tip a condition's mark holds while it is true.
pub const CONDITION_TRUE: &str = "true";
/// The tip a condition's mark holds while it is false.
pub const CONDITION_FALSE: &str = "false";

/// How a push trigger's repository is asked for a branch tip: the real way runs `git ls-remote`.
pub trait TipAsk: Send {
    /// The tip of `branch` on `remote`: `Ok(None)` when the remote has no such branch.
    fn tip(&mut self, remote: &PushRemote, branch: &str) -> Result<Option<String>, String>;

    /// The tips of every `(remote, branch)` of `asks`, in order. One after the other unless the
    /// way of asking can ask them at once.
    fn tips(&mut self, asks: &[(PushRemote, String)]) -> Vec<Result<Option<String>, String>> {
        asks.iter()
            .map(|(remote, branch)| self.tip(remote, branch))
            .collect()
    }
}

/// `git ls-remote`, run on the thread that calls it, each given up on after [`LS_REMOTE_LIMIT`]
/// by `executor`'s timer. The asks of one sweep run at once.
pub struct LsRemote {
    pub executor: gpui::BackgroundExecutor,
}

/// `git ls-remote` of `branch` on `remote`, given up on after [`LS_REMOTE_LIMIT`].
async fn ls_remote_limited(
    executor: gpui::BackgroundExecutor,
    remote: PushRemote,
    branch: String,
) -> Result<Option<String>, String> {
    let asking = async move {
        ls_remote_tip(&remote, &branch)
            .await
            .map_err(|e| format!("{e:#}"))
    };
    let limit = async move {
        executor.timer(LS_REMOTE_LIMIT).await;
        Err(format!(
            "git ls-remote did not answer in {} seconds",
            LS_REMOTE_LIMIT.as_secs()
        ))
    };
    futures::future::select(Box::pin(asking), Box::pin(limit))
        .await
        .factor_first()
        .0
}

impl TipAsk for LsRemote {
    fn tip(&mut self, remote: &PushRemote, branch: &str) -> Result<Option<String>, String> {
        smol::block_on(ls_remote_limited(
            self.executor.clone(),
            remote.clone(),
            branch.to_string(),
        ))
    }

    fn tips(&mut self, asks: &[(PushRemote, String)]) -> Vec<Result<Option<String>, String>> {
        let asking = asks.iter().map(|(remote, branch)| {
            ls_remote_limited(self.executor.clone(), remote.clone(), branch.clone())
        });
        smol::block_on(futures::future::join_all(asking))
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

/// The remote of the declared code repository `repository` of `project`, from its project file at
/// the verified commit (the definitions the writer holds, never the checkout's working files), for
/// the push triggers of an engine that sweeps them itself. `None` when the project is not open
/// here with its writer, or the repository is not declared or has no url.
pub fn declared_push_remote(project: &str, repository: &str, cx: &App) -> Option<PushRemote> {
    let repo = bongos_work_engine::project_repos::OpenProjectRepos::listed(cx)
        .into_iter()
        .map(|loaded| loaded.repo().clone())
        .find(|repo| repo.location().id == project)?;
    let definitions = repo.state()?.writer()?.definitions();
    let declared = declared_repository_of(definitions.project.as_ref()?, repository)?;
    Some(push_remote_for(
        &declared,
        &std::env::current_exe().ok()?,
        sweep_dir()?,
        &|name| std::env::var_os(name),
    ))
}

/// The declared code repository `repository` of a project file's text, when it names a url. Its
/// token variable is empty when it names no token.
#[cfg(test)]
pub(crate) fn declared_repository_in(project_file: &str, repository: &str) -> Option<Repository> {
    let file: ProjectFile = toml::from_str(project_file).ok()?;
    declared_repository_of(&file, repository)
}

/// The declared code repository `repository` of `file`, when it names a url.
pub(crate) fn declared_repository_of(file: &ProjectFile, repository: &str) -> Option<Repository> {
    let declared = declared_repositories(file)
        .into_iter()
        .find(|declared| declared.name == repository)?;
    if declared.url.trim().is_empty() {
        return None;
    }
    Some(Repository::new(
        declared.name,
        declared.url,
        TokenRef::new(declared.token.unwrap_or_default()),
        Vec::new(),
    ))
}

/// The time `seconds` stands for in a mark: a queue item's `seq` and a run's id are kept as due
/// times, so a mark at or after them never fires them again.
fn as_time(seconds: u64) -> Option<DateTime<Utc>> {
    DateTime::<Utc>::from_timestamp(i64::try_from(seconds).ok()?, 0)
}

/// The result a run's conclusion gives: `None` for one that neither succeeded nor failed (a
/// cancel, a skip).
pub(crate) fn run_result(run: &RunInfo) -> Option<RunResult> {
    match run.conclusion.as_deref()? {
        "success" => Some(RunResult::Succeeded),
        "failure" | "timed_out" => Some(RunResult::Failed),
        _ => None,
    }
}

/// Which triggers are due in a pass, over the declarations of one commit.
pub struct PassSweep {
    pub project: String,
    pub decls: Arc<Vec<TriggerDecl>>,
    pub marks: Arc<RemoteTriggerMarks>,
    /// The remote queues, read for the queue triggers.
    pub queues: Arc<RemoteQueueStore>,
    /// The remote of each declared repository that has a url, by name.
    pub remotes: BTreeMap<String, PushRemote>,
    pub tips: Box<dyn TipAsk>,
    /// The tasks of the graph at the commit, for the conditions.
    pub tasks: Arc<Vec<TaskFacts>>,
    pub tolerance_minutes: u32,
    pub zone: Zone,
    /// Where the pass's own trigger runs that read failed are filed as stops.
    pub stops: crate::trigger_stops::PassStops,
}

impl PassSweep {
    /// The action of `decl` with its sources read (`item` for `item.<field>`, `sha` for
    /// `push.sha`): the texts a firing stores. `Err` says which source cannot be read, and the
    /// trigger is not due.
    fn action(
        decl: &TriggerDecl,
        item: Option<&Item>,
        sha: Option<&str>,
    ) -> Result<TriggerAction, String> {
        match &decl.action {
            Action::Dispatcher => Ok(TriggerAction::Dispatcher),
            Action::Push { queue, fields, .. } => Ok(TriggerAction::QueuePush {
                queue: queue.clone(),
                fields: push_fields(&decl.name, fields, item, sha)?,
            }),
            Action::Workflow { inputs, .. } => {
                let mut texts = BTreeMap::new();
                for (name, source) in inputs {
                    if let Some(text) = source_text(&decl.name, name, source, item, sha)? {
                        texts.insert(name.clone(), text);
                    }
                }
                Ok(TriggerAction::Workflow { inputs: texts })
            }
        }
    }

    /// `decl` due at `due` with the mark tip `tip`, its sources read; `None` (logged) when a
    /// source cannot be read.
    fn entry(
        &self,
        decl: &TriggerDecl,
        due: u64,
        tip: Option<String>,
        item: Option<&Item>,
        sha: Option<&str>,
    ) -> Option<DueTrigger> {
        match Self::action(decl, item, sha) {
            Ok(action) => Some(DueTrigger {
                name: decl.name.clone(),
                due,
                tip,
                action,
            }),
            Err(error) => {
                log::warn!("triggers: {}: {error}", self.project);
                None
            }
        }
    }

    /// The mark of `decl`'s due time, in unix seconds: `Ok(None)` with no mark; `Err` (logged)
    /// when it cannot be read.
    fn marked_seconds(&self, decl: &TriggerDecl) -> Result<Option<u64>, ()> {
        match smol::block_on(self.marks.read(&decl.name)) {
            Ok(mark) => Ok(mark
                .and_then(|mark| mark.last_slot())
                .map(|slot| u64::try_from(slot.timestamp()).unwrap_or(0))),
            Err(error) => {
                log::warn!(
                    "triggers: {}: reading the mark of {}: {error:#}",
                    self.project,
                    decl.name
                );
                Err(())
            }
        }
    }

    /// Records `seconds` as `decl`'s mark without firing: a first evaluation.
    fn record_first(&self, decl: &TriggerDecl, seconds: u64) {
        let Some(at) = as_time(seconds) else {
            return;
        };
        if let Err(error) = smol::block_on(self.marks.mark(&decl.name, at)) {
            log::warn!(
                "triggers: {}: recording the first evaluation of {}: {error:#}",
                self.project,
                decl.name
            );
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

    /// A condition's entry: due with its value as the tip, firing its action while it is true
    /// and only recording it while it is false.
    fn due_condition(&self, decl: &TriggerDecl, now: u64) -> Option<DueTrigger> {
        if evaluate(&decl.on, &*self.tasks) {
            self.entry(decl, now, Some(CONDITION_TRUE.to_string()), None, None)
        } else {
            Some(DueTrigger {
                name: decl.name.clone(),
                due: now,
                tip: Some(CONDITION_FALSE.to_string()),
                action: TriggerAction::Record,
            })
        }
    }

    /// A queue trigger's entries: one per item after its mark (a consumer: the oldest open one).
    fn due_items(&self, decl: &TriggerDecl, queue: &str, consume: bool) -> Vec<DueTrigger> {
        let view = match smol::block_on(self.queues.view(queue)) {
            Ok(view) => view,
            Err(error) => {
                log::warn!(
                    "triggers: {}: {}: reading queue {queue}: {error:#}",
                    self.project,
                    decl.name
                );
                return Vec::new();
            }
        };
        let Ok(marked) = self.marked_seconds(decl) else {
            return Vec::new();
        };
        let last = match marked {
            Some(last) => last,
            // A copying trigger copies the items pushed after its first evaluation; a consumer
            // takes any open item.
            None if !consume => {
                let newest = view.items.iter().map(|item| item.item.seq).max();
                self.record_first(decl, newest.unwrap_or(0));
                return Vec::new();
            }
            None => 0,
        };
        let mut after: Vec<&Item> = view
            .items
            .iter()
            .filter(|item| item.item.seq > last)
            .filter(|item| !consume || (item.holder.is_none() && item.item.is_takeable()))
            .map(|item| &item.item)
            .collect();
        after.sort_by_key(|item| item.seq);
        if consume {
            after.truncate(1);
        }
        after
            .into_iter()
            .filter_map(|item| self.entry(decl, item.seq, None, Some(item), None))
            .collect()
    }

    /// A `run_ended` trigger's entries: one per lane run that ended with `result` after its mark.
    fn due_runs(
        &self,
        decl: &TriggerDecl,
        workflow: Option<&str>,
        result: RunResult,
        runs: Option<&[RunInfo]>,
    ) -> Vec<DueTrigger> {
        if let Some(workflow) = workflow {
            log::info!(
                "triggers: {}: {} waits for runs of {workflow}; a hosted lane run does not say \
                 which workflows it ran, so it is not swept",
                self.project,
                decl.name
            );
            return Vec::new();
        }
        // A listing cut short judges nothing.
        let Some(runs) = runs else {
            return Vec::new();
        };
        let mut runs: Vec<&RunInfo> = runs.iter().collect();
        runs.sort_by_key(|run| run.id);
        runs.dedup_by_key(|run| run.id);
        // The runs ended in order: each before the first that is still live.
        let ended: Vec<&RunInfo> = runs
            .into_iter()
            .take_while(|run| run.status == "completed")
            .collect();
        let Ok(marked) = self.marked_seconds(decl) else {
            return Vec::new();
        };
        let Some(last) = marked else {
            let newest = ended.iter().map(|run| run.id).max().unwrap_or(0);
            self.record_first(decl, newest);
            return Vec::new();
        };
        ended
            .into_iter()
            .filter(|run| run.id > last && run_result(run) == Some(result))
            .filter_map(|run| self.entry(decl, run.id, None, None, None))
            .collect()
    }
}

impl TriggerSweep for PassSweep {
    fn due(&mut self, now: u64) -> Result<Vec<DueTrigger>, String> {
        self.due_in(&SweepInput {
            now,
            runs: None,
            own_runs: &BTreeMap::new(),
            claimed_runs: &BTreeMap::new(),
        })
    }

    fn unfiled_runs(&self) -> BTreeSet<u64> {
        self.stops.unfiled()
    }

    fn due_in(&mut self, input: &SweepInput) -> Result<Vec<DueTrigger>, String> {
        // The pass's own trigger runs that read failed are filed as stops; a listing cut short
        // judges nothing.
        if let Some(runs) = input.runs {
            let claimed = input
                .claimed_runs
                .iter()
                .map(|(run, claimed)| (*run, (claimed.trigger.clone(), claimed.task.clone())))
                .collect();
            self.stops.file(runs, input.own_runs, &claimed);
        }
        let now = input.now;
        let at = i64::try_from(now)
            .ok()
            .and_then(|seconds| DateTime::<Utc>::from_timestamp(seconds, 0))
            .ok_or_else(|| format!("{now} is not a time"))?;
        let decls = self.decls.clone();
        // Every push trigger's tip is asked at once.
        let mut pushes = Vec::new();
        for (index, decl) in decls.iter().enumerate() {
            let On::Push { repository, branch } = &decl.on else {
                continue;
            };
            match self.remotes.get(repository) {
                Some(remote) => pushes.push((index, (remote.clone(), branch.clone()))),
                None => log::warn!(
                    "triggers: {}: {}: repository {repository} has no url here; not swept",
                    self.project,
                    decl.name
                ),
            }
        }
        let asks: Vec<(PushRemote, String)> = pushes.iter().map(|(_, ask)| ask.clone()).collect();
        let answers = if asks.is_empty() {
            Vec::new()
        } else {
            self.tips.tips(&asks)
        };
        let mut tips: BTreeMap<usize, Result<Option<String>, String>> = pushes
            .iter()
            .map(|(index, _)| *index)
            .zip(answers)
            .collect();
        let mut due = Vec::new();
        for (index, decl) in decls.iter().enumerate() {
            match &decl.on {
                On::Timer(default) => {
                    if let Some(slot) = self.due_timer(decl, default, at) {
                        let when = u64::try_from(slot.timestamp()).unwrap_or(0);
                        due.extend(self.entry(decl, when, None, None, None));
                    }
                }
                On::Push { .. } => match tips.remove(&index) {
                    Some(Ok(Some(tip))) => {
                        due.extend(self.entry(decl, now, Some(tip.clone()), None, Some(&tip)));
                    }
                    Some(Ok(None)) | None => {}
                    Some(Err(error)) => log::warn!(
                        "triggers: {}: {}: asking for the branch tip failed: {error}",
                        self.project,
                        decl.name
                    ),
                },
                On::TaskDone(_) | On::AllDone(_) => due.extend(self.due_condition(decl, now)),
                On::Queue { queue, consume } => due.extend(self.due_items(decl, queue, *consume)),
                // A stop trigger fires from a run stopping, never from a sweep.
                On::Halt | On::Alert { .. } => {}
                On::RunEnded { workflow, result } => {
                    due.extend(self.due_runs(decl, workflow.as_deref(), *result, input.runs));
                }
            }
        }
        Ok(due)
    }
}

/// What a `push` action's item is checked against, as a push from the app is: the queues declared
/// at the commit the pass reads, the tasks of its graph and the secret patterns.
#[derive(Clone, Debug, Default)]
pub struct PushChecks {
    pub queues: Vec<QueueDecl>,
    pub tasks: BTreeSet<String>,
    pub secret_patterns: Vec<String>,
}

impl PushChecks {
    /// Whether `fields` may be pushed onto `queue`: the queue is declared, the fields follow its
    /// declaration and none holds a secret.
    pub fn check(&self, queue: &str, fields: &BTreeMap<String, String>) -> Result<(), PushRefused> {
        let decl = self
            .queues
            .iter()
            .find(|decl| decl.name == queue)
            .ok_or_else(|| PushRefused::NoQueue(queue.to_string()))?;
        check_fields(decl, fields, |task| self.tasks.contains(task))
            .map_err(PushRefused::Fields)?;
        let patterns =
            compile_secret_patterns(&self.secret_patterns).map_err(PushRefused::Patterns)?;
        if let Some(field) = secret_field(fields, |text| {
            patterns.iter().any(|pattern| pattern.is_match(text))
        }) {
            return Err(PushRefused::Secret {
                field: field.to_string(),
            });
        }
        Ok(())
    }
}

/// The remote writes of a firing: the marks and the queues of the project's remote authority.
pub struct PassEffects {
    pub marks: Arc<RemoteTriggerMarks>,
    pub queues: Arc<RemoteQueueStore>,
    /// What a pushed item is checked against before it is written.
    pub checks: PushChecks,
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
        let due = as_time(due).ok_or_else(|| format!("{due} is not a time"))?;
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
        self.checks
            .check(queue, fields)
            .map_err(|refused| refused.to_string())?;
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
/// authority, the remotes of its declared repositories and the secret patterns a pushed item must
/// not match; its own trigger runs that read failed are filed through `stops`.
pub fn pass_triggers(
    request: PassTriggersRequest,
    limits: TriggerLimits,
    remotes: BTreeMap<String, PushRemote>,
    secret_patterns: Vec<String>,
    stops: crate::trigger_stops::StopGate,
    background: &gpui::BackgroundExecutor,
) -> PassTriggers {
    pass_triggers_with_store(request, limits, remotes, secret_patterns, stops, background).0
}

/// [`pass_triggers`], and the remote queue store its pushes go through.
fn pass_triggers_with_store(
    request: PassTriggersRequest,
    limits: TriggerLimits,
    remotes: BTreeMap<String, PushRemote>,
    secret_patterns: Vec<String>,
    stops: crate::trigger_stops::StopGate,
    background: &gpui::BackgroundExecutor,
) -> (PassTriggers, Arc<RemoteQueueStore>) {
    let decls = bongos_pools_model::parse_triggers(&request.triggers_text)
        .map(|parsed| parsed.decls)
        .unwrap_or_default();
    let queue_decls = bongos_pools_model::parse_queues(&request.queues_text)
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
    let checks = PushChecks {
        queues: queue_decls,
        tasks: request.tasks.iter().map(|task| task.id.clone()).collect(),
        secret_patterns,
    };
    let store = queues.clone();
    let triggers = PassTriggers {
        sweep: Box::new(PassSweep {
            project: request.project,
            decls: Arc::new(decls),
            marks: marks.clone(),
            queues: queues.clone(),
            remotes,
            tips: Box::new(LsRemote {
                executor: background.clone(),
            }),
            tasks: Arc::new(request.tasks),
            tolerance_minutes: limits.tolerance_minutes,
            zone: Zone::Local,
            stops: crate::trigger_stops::PassStops::new(stops),
        }),
        effects: Box::new(PassEffects {
            marks,
            queues,
            checks,
        }),
    };
    (triggers, store)
}

/// The gate the pass of `request` files its own failed trigger runs through:
/// `workflows.project_writes`, and the stop sink under the project's `[self_healing]` table (none
/// while either is off, so the queues are not even asked for).
pub fn pass_stop_gate(
    request: &PassTriggersRequest,
    cx: &mut App,
) -> crate::trigger_stops::StopGate {
    let project_writes = bongos_workflow::WorkflowsSettings::try_get(cx)
        .is_some_and(|settings| settings.project_writes);
    let sink = if project_writes && request.self_healing.enabled {
        bongos_lanes::github_host::stop_sink(
            &request.project,
            &request.self_healing,
            request.unattended_approvals,
            cx,
        )
    } else {
        None
    };
    crate::trigger_stops::StopGate {
        sink,
        project_writes,
        time_limits: crate::trigger_stops::run_reporting(cx),
    }
}

/// The trigger step of the hosted dispatcher pass of `request`: off while `pools.enabled` is off
/// (then the pass has no trigger step), or while this executable or the sweep directory is not
/// known.
pub fn gated_pass_triggers(request: PassTriggersRequest, cx: &mut App) -> Gated<PassTriggers> {
    gated_pass_triggers_with(request, std::env::current_exe().ok(), sweep_dir, cx)
}

/// [`gated_pass_triggers`] with this executable `headless` and the sweep directory `sweep_dir`
/// given; the directory is only asked for while pools are on and the executable is known.
pub(crate) fn gated_pass_triggers_with(
    request: PassTriggersRequest,
    headless: Option<PathBuf>,
    sweep_dir: impl FnOnce() -> Option<PathBuf>,
    cx: &mut App,
) -> Gated<PassTriggers> {
    if !crate::PoolsSettings::try_get(cx).is_some_and(|settings| settings.enabled) {
        return Gated::Off(Gate::PoolsOff);
    }
    let limits = crate::TriggersSettings::try_get(cx)
        .map(TriggerLimits::from_settings)
        .unwrap_or_default();
    let secret_patterns = ProjectRepositorySettings::try_get(cx)
        .map(|settings| settings.secret_patterns.clone())
        .unwrap_or_default();
    let Some(headless) = headless else {
        return Gated::Off(Gate::NoExecutable);
    };
    let Some(git_dir) = sweep_dir() else {
        return Gated::Off(Gate::NoSweepDir);
    };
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
    let stops = pass_stop_gate(&request, cx);
    let (triggers, store) = pass_triggers_with_store(
        request,
        limits,
        remotes,
        secret_patterns,
        stops,
        cx.background_executor(),
    );
    crate::remote_queues::follow_item_scrub(&store, cx);
    Gated::On(triggers)
}

/// The dead-hold step of the hosted dispatcher pass of `request`: off while `pools.enabled` is
/// off (then the pass releases no hold), otherwise the step over the project pools its pools
/// file declares.
pub fn gated_pass_holds(request: PassHoldsRequest, cx: &mut App) -> Gated<Box<dyn PassHolds>> {
    if !crate::PoolsSettings::try_get(cx).is_some_and(|settings| settings.enabled) {
        return Gated::Off(Gate::PoolsOff);
    }
    Gated::On(Box::new(pass_holds(&request.pools_text)))
}

/// The queue-item give-back of the hosted dispatcher pass of `request`: off while `pools.enabled`
/// is off (then the health step has no queue to write, so it gives back no item), otherwise the
/// give-back over the queues its queues file declares, under the `queues` settings' limits.
pub fn gated_item_give_back(
    request: ItemGiveBackRequest,
    cx: &mut App,
) -> Gated<Box<dyn ItemGiveBack>> {
    if !crate::PoolsSettings::try_get(cx).is_some_and(|settings| settings.enabled) {
        return Gated::Off(Gate::PoolsOff);
    }
    let limits = crate::QueuesSettings::try_get(cx)
        .map(|settings| QueueLimits {
            max_attempts: settings.max_attempts,
            failures_kept: settings.failures_kept,
        })
        .unwrap_or_default();
    Gated::On(Box::new(pass_item_give_back(
        request,
        limits,
        cx.background_executor(),
    )))
}

/// Gives the hosted dispatcher pass its pools hooks (the trigger, dead-hold, item give-back and
/// queue-name steps it calls directly, through [`gated_pass_triggers`], [`gated_pass_holds`],
/// [`gated_item_give_back`] and [`pass_queue_names`]).
pub fn install(cx: &mut App) {
    bongos_lanes::github_host::set_stop_sink(
        std::rc::Rc::new(|project, settings, unattended_approvals, cx| {
            crate::self_healing::stop_sink_for(settings, unattended_approvals, || {
                crate::host_commands::queues_of(project, cx)
            })
        }),
        cx,
    );
    bongos_lanes::github_host::set_stop_triggers(
        std::rc::Rc::new(|project, cx| {
            let decls = crate::trigger_book(cx)
                .and_then(|book| book.get(project))
                .map(|triggers| triggers.decls().as_ref().clone())
                .unwrap_or_default();
            crate::self_healing::stop_triggers_for(decls, || {
                crate::host_commands::queues_of(project, cx)
            })
        }),
        cx,
    );
    bongos_lanes::github_host::set_heal_budget(
        std::rc::Rc::new(|project, settings, unattended_approvals, cx| {
            // The task graph is only needed to file a stop, which only a budget that is on does.
            let source = crate::host_commands::queues_source(project, settings.enabled, cx)?;
            Some(Box::new(
                crate::self_healing::PoolsHealBudget::new(source, settings.clone())
                    .with_unattended_approvals(unattended_approvals),
            ))
        }),
        cx,
    );
    bongos_lanes::github_host::set_changed_records(std::rc::Rc::new(changed_records), cx);
}

/// The health step's give-back of queue items whose hosted run was lost: through a store of the
/// pass's engine that follows self-healing's repair rule, so an item exhausted by a give-back
/// files its repair or owes its needs-you item as a settle does.
pub struct PassItemGiveBack {
    store: RemoteQueueStore,
    limits: QueueLimits,
    /// The `max_attempts` each queue declares, by queue.
    max_attempts: BTreeMap<String, u32>,
}

/// The give-back of `request`, under `limits` where a queue sets no `max_attempts`.
pub fn pass_item_give_back(
    request: ItemGiveBackRequest,
    limits: QueueLimits,
    background: &gpui::BackgroundExecutor,
) -> PassItemGiveBack {
    let decls = bongos_pools_model::parse_queues(&request.queues_text)
        .map(|parsed| parsed.decls)
        .unwrap_or_default();
    let clock: crate::remote_queues::SecondsClock = Arc::new(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_secs())
    });
    let store = RemoteQueueStore::new(
        request.engine,
        request.state,
        clock,
        request.retry,
        Arc::new(bongos_lanes::ExecutorWaiter::new(background.clone())),
        crate::DEFAULT_LOCK_EXPIRY_SECONDS,
    );
    let rule = crate::queues::RepairRule::from_settings(&request.self_healing).map(|rule| {
        let decl = decls.iter().find(|decl| decl.name == rule.queue);
        rule.declared_by(decl)
    });
    store.set_repair(rule, &request.project);
    PassItemGiveBack {
        store,
        limits,
        max_attempts: decls
            .iter()
            .filter_map(|decl| Some((decl.name.clone(), decl.max_attempts?)))
            .collect(),
    }
}

impl ItemGiveBack for PassItemGiveBack {
    fn give_back(
        &mut self,
        queue: &str,
        seq: u64,
        holder: &str,
        run_id: &str,
        why: &str,
    ) -> Result<bool, bongos_hosted::health::WriteError> {
        let max_attempts = self
            .max_attempts
            .get(queue)
            .copied()
            .unwrap_or(self.limits.max_attempts);
        let now = crate::triggers::stamp(&Utc::now());
        smol::block_on(self.store.give_back_lost(
            queue,
            seq,
            holder,
            run_id,
            why,
            self.limits,
            max_attempts,
            &now,
        ))
        .map_err(|error| bongos_hosted::health::WriteError::Remote(format!("{error:#}")))
    }
}

/// Whether a give-back writes the changed-file records of the tasks it pushed: `queues.fix_scope`.
pub(crate) fn changed_records(cx: &gpui::App) -> bool {
    crate::QueuesSettings::try_get(cx).is_some_and(|settings| settings.fix_scope)
}

/// The queues the dispatcher pass reads.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PassQueueNames {
    /// The queues whose fixes' links the plan follows; empty while `queues.links` is off.
    pub links: Vec<String>,
    /// The fix queue, read for the health step while self-healing is on; `None` while it is off.
    pub fix: Option<String>,
    /// Whether `queues.fix_scope` is on.
    pub fix_scope: bool,
}

impl PassQueueNames {
    /// Every queue the pass reads, each once.
    pub fn read(&self) -> Vec<String> {
        let mut names = self.links.clone();
        if let Some(fix) = &self.fix
            && !names.contains(fix)
        {
            names.push(fix.clone());
        }
        names
    }
}

/// The queues whose records the dispatcher pass reads, from the settings in `cx`: the queues the
/// hosted kinds of `kinds` pull while `queues.links` is on, none while it is off (then the pass
/// reads no queue record and plans as it did without links); the fix queue of `healing` while
/// self-healing is on, for the health step to release the records its ended items hold; and
/// whether `queues.fix_scope` is on. Unregistered queues settings read as their defaults.
pub fn pass_queue_names(
    table: &bongos_lanes_model::LaneTable,
    kinds: &[String],
    healing: &bongos_hosted_model::SelfHealing,
    cx: &gpui::App,
) -> PassQueueNames {
    let settings = crate::QueuesSettings::try_get(cx);
    let links = settings.is_some_and(|settings| settings.links);
    let fix_scope = settings.is_some_and(|settings| settings.fix_scope);
    PassQueueNames {
        links: pass_queues(links, table, kinds),
        fix: fix_pass_queue(healing),
        fix_scope,
    }
}

/// The queues whose records the hosted dispatcher pass reads for the links of their fixes: every
/// queue a hosted kind of `kinds` pulls while `links` (`queues.links`) is on, none while it is
/// off. A name that cannot be a record is left out, so it never fails the pass's read.
pub fn pass_queues(
    links: bool,
    table: &bongos_lanes_model::LaneTable,
    kinds: &[String],
) -> Vec<String> {
    if !links {
        return Vec::new();
    }
    let names: BTreeSet<String> = kinds
        .iter()
        .flat_map(|kind| crate::queues::pulled_queues(table, kind))
        .filter(|name| crate::remote_queues::queue_key(name).is_ok())
        .collect();
    names.into_iter().collect()
}

/// The fix queue the hosted dispatcher pass also reads while self-healing is on (`[self_healing]
/// queue`), for its health step to release the records the queue's ended items hold; none while
/// self-healing is off, or when the name cannot be a record.
pub fn fix_pass_queue(healing: &bongos_hosted_model::SelfHealing) -> Option<String> {
    if !healing.enabled {
        return None;
    }
    healing
        .queue
        .clone()
        .filter(|name| crate::remote_queues::queue_key(name).is_ok())
}

/// The start of the name of a released dead hold's decision record
/// (`hosted/released-<pool>-<engine>-<ticket>-<since>`).
pub const RELEASED_PREFIX: &str = "released-";

/// How many decision records of released holds are kept; the oldest beyond them are deleted.
pub const RELEASED_KEPT: usize = 50;

/// The body of `hosted/released-<pool>-<engine>-<ticket>-<since>`: a dead hold the pass released,
/// and why.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ReleasedRecord {
    pub pool: String,
    pub engine: String,
    pub ticket: u64,
    /// When the hold was granted, in unix milliseconds.
    pub since: u64,
    pub reason: String,
    /// The slot's run the pass judged from: `run <id> (<status>)`, or `no run`.
    pub run: String,
    /// When the pass released it, in unix seconds.
    pub at: u64,
}

/// The decision record of the release of `engine`'s hold `ticket` of `pool`, granted at `since`
/// (unix milliseconds), when the name can be a record. Each engine counts its own tickets, and a
/// later job of the same slot starts its count again, so the key names the engine and the grant
/// time as well: no two holds share a key, and the create-only write never meets an older record.
pub fn released_key(pool: &str, engine: &str, ticket: u64, since: u64) -> Option<RecordKey> {
    RecordKey::Hosted(format!("{RELEASED_PREFIX}{pool}-{engine}-{ticket}-{since}"))
        .validated()
        .ok()
}

/// Whether `engine` is the slot engine (`hosted-<kind>-<slot>`) of a kind in `kinds`: only those
/// slots' runs are listed, so only their holds are judged.
fn listed_slot(engine: &str, kinds: &[String]) -> bool {
    engine
        .strip_prefix(bongos_pools_model::SLOT_ENGINE_PREFIX)
        .and_then(|rest| rest.rsplit_once('-'))
        .is_some_and(|(kind, slot)| {
            slot.parse::<u32>().is_ok() && kinds.iter().any(|listed| listed == kind)
        })
}

/// The dead-hold step of the dispatcher pass over the declared project pools: a hold of a hosted
/// job's engine (`hosted-<kind>-<slot>`) whose run is gone stays on the remote, so the pass judges
/// the holds of those engines ([`bongos_pools_model::judge_dead_holds`]) and releases the dead.
/// Only the slots of the pass's hosted kinds are judged, since only their runs are listed.
///
/// - Each dead hold is released with one swap of two writes: the pool record without the hold, at
///   the version read, and a create-only decision record ([`ReleasedRecord`]). A lost or failed
///   swap leaves both for the next pass; a job releasing its own hold, or a person's release,
///   changes the record's version, so the pass's swap loses.
/// - No declared pool, or no pool record, reads nothing more and writes nothing. A failed read or
///   a run listing cut short judges nothing.
/// - With `health_actions` off or under `--report` nothing is written: the holds it would release
///   are named in the notes.
/// - The newest [`RELEASED_KEPT`] decision records are kept; older ones are deleted at their
///   version.
pub struct PassDeadHolds {
    /// The declared pools of project scope.
    pub pools: Vec<String>,
}

/// The dead-hold step over the project pools the pools file `pools_text` declares.
pub fn pass_holds(pools_text: &str) -> PassDeadHolds {
    let pools = bongos_pools_model::parse_pools(pools_text)
        .map(|parsed| parsed.decls)
        .unwrap_or_default()
        .into_iter()
        .filter(|decl| decl.scope == bongos_pools_model::PoolScope::Project)
        .map(|decl| decl.name)
        .collect();
    PassDeadHolds { pools }
}

/// One pool's record as read.
struct ReadPool {
    key: RecordKey,
    version: String,
    record: crate::remote_pools::PoolRecord,
}

/// The engine of the slot a lane run's name (`bongos <kind>-<slot>`) names.
fn run_engine(run: &RunInfo) -> Option<String> {
    let rest = run.name.strip_prefix("bongos ")?;
    Some(format!("{}{rest}", bongos_pools_model::SLOT_ENGINE_PREFIX))
}

/// What the pass's listing and its previous record say of each slot's runs: `None` when the
/// listing was cut short. A live run whose creation time cannot be read counts as created at the
/// epoch, so it keeps every hold of its slot.
fn slot_runs(input: &SeamInput) -> Option<Vec<bongos_pools_model::SlotRuns>> {
    use bongos_hosted::dispatch::{PASS_RECORD, PassRecord, run_created, run_state, slot_engine};
    use bongos_hosted_model::dispatch::RunState;
    use bongos_pools_model::{SlotRuns, Timestamp};
    let runs = input.runs?;
    let mut slots: BTreeMap<String, SlotRuns> = BTreeMap::new();
    fn slot(slots: &mut BTreeMap<String, SlotRuns>, engine: String) -> &mut SlotRuns {
        slots.entry(engine.clone()).or_insert(SlotRuns {
            engine,
            live_run_created_at: None,
            recent_start: None,
        })
    }
    for run in runs {
        let Some(engine) = run_engine(run) else {
            continue;
        };
        if run_state(&run.status) == RunState::Completed {
            continue;
        }
        let created = Timestamp(run_created(run).unwrap_or(0).saturating_mul(1000));
        let entry = slot(&mut slots, engine);
        entry.live_run_created_at = entry.live_run_created_at.max(Some(created));
    }
    let previous = input
        .records
        .get(&RecordKey::Hosted(PASS_RECORD.to_string()))
        .and_then(|stored| PassRecord::parse(&stored.body))
        .unwrap_or_default();
    for start in previous.pending.iter().chain(&previous.started) {
        let engine = slot_engine(&start.kind, start.slot);
        let at = Timestamp(start.at.saturating_mul(1000));
        let entry = slot(&mut slots, engine);
        entry.recent_start = entry.recent_start.max(Some(at));
    }
    Some(slots.into_values().collect())
}

/// The run of `engine`'s slot a decision record names: its newest live run, else its newest
/// listed run.
fn run_evidence(engine: &str, runs: Option<&[RunInfo]>) -> String {
    use bongos_hosted::dispatch::{run_created, run_state};
    use bongos_hosted_model::dispatch::RunState;
    let of_slot: Vec<&RunInfo> = runs
        .unwrap_or_default()
        .iter()
        .filter(|run| run_engine(run).as_deref() == Some(engine))
        .collect();
    let live = of_slot
        .iter()
        .filter(|run| run_state(&run.status) != RunState::Completed)
        .max_by_key(|run| (run_created(run), run.id));
    match live.or_else(|| of_slot.iter().max_by_key(|run| run.id)) {
        Some(run) => format!("run {} ({})", run.id, run.status),
        None => "no run".to_string(),
    }
}

/// One line naming a dead hold.
fn dead_line(dead: &bongos_pools_model::DeadHold) -> String {
    format!(
        "pool {}: ticket {} of {} ({})",
        dead.pool,
        dead.ticket,
        dead.engine,
        dead.reason.text()
    )
}

impl PassDeadHolds {
    /// The declared pools' records, read fresh: `Err` when the read fails or a record cannot be
    /// read (then nothing is judged).
    fn read_pools(&self, store: &dyn PassStore) -> Result<BTreeMap<String, ReadPool>, String> {
        let keyed: Vec<(String, RecordKey)> = self
            .pools
            .iter()
            .filter_map(|pool| Some((pool.clone(), crate::remote_pools::pool_key(pool).ok()?)))
            .collect();
        if keyed.is_empty() {
            return Ok(BTreeMap::new());
        }
        let keys: Vec<RecordKey> = keyed.iter().map(|(_, key)| key.clone()).collect();
        let mut read = store.read_fresh(&keys)?;
        let mut pools = BTreeMap::new();
        for (pool, key) in keyed {
            let Some(stored) = read.remove(&key) else {
                continue;
            };
            let record = toml::from_str(&stored.body)
                .map_err(|error| format!("reading the record of pool {pool}: {error}"))?;
            pools.insert(
                pool,
                ReadPool {
                    key,
                    version: stored.version,
                    record,
                },
            );
        }
        Ok(pools)
    }

    /// Deletes the oldest decision records beyond [`RELEASED_KEPT`], each at its version.
    fn trim(store: &dyn PassStore, report: &mut SeamReport) {
        let names: Vec<String> = match store.list_hosted() {
            Ok(names) => names
                .into_iter()
                .filter(|name| name.starts_with(RELEASED_PREFIX))
                .collect(),
            Err(error) => {
                report.notes.push(format!(
                    "health: listing the released holds failed: {error}"
                ));
                return;
            }
        };
        if names.len() <= RELEASED_KEPT {
            return;
        }
        let keys: Vec<RecordKey> = names
            .iter()
            .map(|name| RecordKey::Hosted(name.clone()))
            .collect();
        let read = match store.read_fresh(&keys) {
            Ok(read) => read,
            Err(error) => {
                report.notes.push(format!(
                    "health: reading the released holds failed: {error}"
                ));
                return;
            }
        };
        // Newest first; a record that cannot be read is the oldest.
        let mut records: Vec<((u64, u64, String), RecordKey, String)> = read
            .into_iter()
            .map(|(key, stored)| {
                let (at, since) = toml::from_str::<ReleasedRecord>(&stored.body)
                    .map_or((0, 0), |record| (record.at, record.since));
                ((at, since, key.ref_name()), key, stored.version)
            })
            .collect();
        records.sort_by(|a, b| b.0.cmp(&a.0));
        let old: Vec<(RecordKey, String)> = records
            .into_iter()
            .skip(RELEASED_KEPT)
            .map(|(_, key, version)| (key, version))
            .collect();
        if old.is_empty() {
            return;
        }
        if let Err(error) = store.delete(old) {
            report.notes.push(format!(
                "health: deleting the oldest released holds failed: {error}"
            ));
        }
    }
}

impl PassHolds for PassDeadHolds {
    fn release(&mut self, store: &dyn PassStore, input: &SeamInput) -> SeamReport {
        let mut report = SeamReport::default();
        let mut pools = match self.read_pools(store) {
            Ok(pools) => pools,
            Err(error) => {
                report.notes.push(format!(
                    "health: reading the pool records failed: {error}; no hold is judged"
                ));
                return report;
            }
        };
        if pools.is_empty() {
            return report;
        }
        let holds: Vec<bongos_pools_model::PoolHold> = pools
            .iter()
            .flat_map(|(pool, read)| {
                read.record
                    .holds
                    .iter()
                    .filter(|hold| listed_slot(hold.engine.as_str(), input.kinds))
                    .map(|hold| bongos_pools_model::PoolHold {
                        pool: pool.clone(),
                        engine: hold.engine.to_string(),
                        ticket: hold.hold.ticket,
                        since: hold.hold.since,
                    })
            })
            .collect();
        let slots = slot_runs(input);
        let grace = input.settings.timing.start_grace_minutes.saturating_mul(60);
        let skew =
            u32::try_from(bongos_hosted::dispatch::START_CLOCK_SKEW_SECONDS).unwrap_or(u32::MAX);
        let now = bongos_pools_model::Timestamp(input.now.saturating_mul(1000));
        // A listing cut short of the oldest run that can still be live proves no slot's run gone.
        let whole = input.runs.is_some_and(|runs| {
            input.kinds.iter().all(|kind| {
                bongos_hosted::dispatch::listing_covers(runs, kind, input.now, input.settings)
            })
        });
        let dead =
            bongos_pools_model::judge_dead_holds(&holds, slots.as_deref(), whole, now, grace, skew);
        if dead.is_empty() {
            return report;
        }
        let acting = input.settings.switches.health_actions && !input.report_only;
        if !acting {
            let why_not = if input.report_only {
                "--report"
            } else {
                "health_actions is off"
            };
            for dead in &dead {
                report.notes.push(format!(
                    "health: would release hold {} ({why_not})",
                    dead_line(dead)
                ));
            }
            return report;
        }
        for dead in &dead {
            let line = dead_line(dead);
            // A pool whose swap lost or failed waits for the next pass.
            let Some(read) = pools.get(&dead.pool) else {
                continue;
            };
            let mut record = read.record.clone();
            let before = record.holds.len();
            record.holds.retain(|hold| {
                !(hold.engine.as_str() == dead.engine && hold.hold.ticket == dead.ticket)
            });
            if record.holds.len() == before {
                continue;
            }
            let Some(decision_key) =
                released_key(&dead.pool, &dead.engine, dead.ticket, dead.since.0)
            else {
                report.notes.push(format!(
                    "health: hold {line} is dead, but its release cannot be recorded"
                ));
                continue;
            };
            let decision = ReleasedRecord {
                pool: dead.pool.clone(),
                engine: dead.engine.clone(),
                ticket: dead.ticket,
                since: dead.since.0,
                reason: dead.reason.text(),
                run: run_evidence(&dead.engine, input.runs),
                at: input.now,
            };
            let bodies = toml::to_string(&record)
                .and_then(|pool_body| Ok((pool_body, toml::to_string(&decision)?)));
            let (pool_body, decision_body) = match bodies {
                Ok(bodies) => bodies,
                Err(error) => {
                    report
                        .notes
                        .push(format!("health: releasing hold {line}: {error}"));
                    continue;
                }
            };
            let key = read.key.clone();
            let swapped = store.swap(vec![
                PassWrite {
                    key: key.clone(),
                    expected: Some(read.version.clone()),
                    body: pool_body,
                },
                PassWrite {
                    key: decision_key,
                    expected: None,
                    body: decision_body,
                },
            ]);
            match swapped {
                Ok(()) => {
                    report.holds_released.push(line);
                    // The pool's next dead hold is released from the record as it is now.
                    let fresh = store
                        .read_fresh(std::slice::from_ref(&key))
                        .ok()
                        .and_then(|mut read| read.remove(&key))
                        .and_then(|stored| {
                            let record = toml::from_str(&stored.body).ok()?;
                            Some(ReadPool {
                                key: key.clone(),
                                version: stored.version,
                                record,
                            })
                        });
                    match fresh {
                        Some(fresh) => {
                            pools.insert(dead.pool.clone(), fresh);
                        }
                        None => {
                            pools.remove(&dead.pool);
                        }
                    }
                }
                Err(error) => {
                    report.notes.push(format!(
                        "health: hold {line} was not released ({error}); the next pass tries again"
                    ));
                    pools.remove(&dead.pool);
                }
            }
        }
        if !report.holds_released.is_empty() {
            Self::trim(store, &mut report);
        }
        report
    }
}
