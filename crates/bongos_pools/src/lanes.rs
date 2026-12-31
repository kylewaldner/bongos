//! Lane job pools: the lane table keys this feature reads, and the job hook that holds a
//! lane binding's `pools` for the whole of each job.
//!
//! - The keys `kind.pulls`, `kind.binding.pools` and `kind.binding.hooks` are accepted by the lane
//!   table while `pools.enabled` is on ([`sync_keys`]). Their values are read with
//!   [`lane_fields`] from `lanes/lanes.toml` at the job's definition commit. Only `pools` acts
//!   here; `hooks` run through [`crate::hooks`], plugged in with [`JobPools::set_after_grant`],
//!   [`JobPools::set_job_end`] and [`JobPools::set_tree_created`], and `pulls` is read by
//!   [`crate::queues::QueuePulls`] in the picks.
//! - [`JobPools::before_job`] asks the binding's `pools` as one request of the holder `Job` of
//!   owner `<the job's run id>`, with no process: the hold lives as long as this host. While the
//!   request is blocked the lane shows `Waiting` with [`WaitReason::Pool`], whose text names what
//!   holds it up ("waiting for `jobs` (release check holds it exclusive, queued 03:00)"). A
//!   refusal answers [`BeforeJob::Refuse`]; so does a failing step after the grant, which drops
//!   the lease first (the dispatcher calls no `after_job` for a refusal). Otherwise the lease is
//!   kept for the job and the answer is [`BeforeJob::Go`].
//! - A picker job (not a queue item's) whose pools are granted after a queue its lane pulls
//!   before the picker got a takeable item is not started: the lease is dropped, the answer is
//!   [`BeforeJob::Refuse`] with no attempt counted, and the lane's next pick takes the item first
//!   ([`JobPools::set_arrived_first`]).
//! - [`JobPools::after_job`] drops the job's lease, on every end the dispatcher reports after
//!   `Go` (the run's end, a refused start, a stop before the run started). A second call, or one
//!   for a job that held nothing, does nothing.
//! - A binding with no `pools` asks for nothing: the job starts as it would without pools (its
//!   before-job hook still runs).
//! - The job-end step (the after-job hook) runs before the lease is dropped.
//! - Dropping the pending `before_job` future (a stop, a lost claim) drops its wait, so its rows
//!   leave every pool's line, and a lease it was holding until a later step answered.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::rc::{Rc, Weak};
use std::sync::Arc;

use bongos_lanes::{BEFORE_JOB, BeforeJob, JobEnd, JobHook, JobHookCx, JobHooks, LaneTableFields};
use bongos_lanes_model::{JobRecord, LaneId, RunSubject, WaitReason};
use bongos_pools_model::{
    Blocked, Holder, HolderLabel, HolderPath, HostRef, Level, Need, NeedMode, OwnerKey, PoolKind,
    PoolState, PoolTable, RequestId, Timestamp, lane_fields, parse_need,
};
use bongos_work_engine::project_repos::OpenProjectRepos;
use gpui::{App, AppContext as _, ForegroundExecutor, Global, Task};

use crate::broker::{Lease, PoolBroker, Refused, Request, StatusSource, WaitStatus51};
use crate::checks::PoolsForChecks;
use crate::goals::TaskGoals;
use crate::references::LANE_TABLE_KEYS;

/// Accepts this feature's lane table keys while `enabled`, refuses them again otherwise.
pub fn sync_keys(enabled: bool, cx: &mut App) {
    for key in LANE_TABLE_KEYS {
        if enabled {
            LaneTableFields::register(key, cx);
        } else {
            LaneTableFields::unregister(key, cx);
        }
    }
}

/// The parsed `pools` of lane kind `kind` in the lane table `lanes_toml`; empty when the kind or
/// its binding names none. An entry that does not parse is an error naming its line (the
/// `pool-references` check refuses such a table when it lands).
pub fn binding_needs(lanes_toml: &str, kind: &str) -> Result<Vec<Need>, String> {
    let kinds = lane_fields(lanes_toml)
        .map_err(|error| format!("lanes/lanes.toml line {}: {}", error.line, error.message))?;
    let Some(fields) = kinds.get(kind) else {
        return Ok(Vec::new());
    };
    fields
        .pools
        .iter()
        .map(|entry| {
            parse_need(&entry.value)
                .map_err(|message| format!("lanes/lanes.toml line {}: {message}", entry.line))
        })
        .collect()
}

/// The text of a lane waiting on a pool: "waiting for `jobs` (release check holds it exclusive,
/// queued 03:00)". Registered with the lanes' wait text formatters.
pub fn pool_wait_text(reason: &WaitReason) -> Option<String> {
    let WaitReason::Pool { name, detail } = reason else {
        return None;
    };
    Some(if detail.is_empty() {
        format!("waiting for `{name}`")
    } else {
        format!("waiting for `{name}` ({detail})")
    })
}

/// A time of the pools' clock (milliseconds since the epoch) as the local wall time, "03:00".
pub fn clock_text(at: Timestamp) -> String {
    i64::try_from(at.0)
        .ok()
        .and_then(chrono::DateTime::from_timestamp_millis)
        .map(|time| {
            time.with_timezone(&chrono::Local)
                .format("%H:%M")
                .to_string()
        })
        .unwrap_or_default()
}

fn need_mode(pool: &PoolState, need: &Need) -> Option<NeedMode> {
    (pool.kind == PoolKind::Rw).then(|| need.mode.unwrap_or(NeedMode::Shared))
}

/// What holds a waiting request up, as the lane's wait shows it: an exclusive holder, else the
/// oldest exclusive request queued ahead of it (the writer a turnstile waits behind: "release
/// check holds it exclusive, queued 03:00"), else the request ahead or the holders that leave no
/// room, else the broker's own reason.
pub fn wait_detail(status: &WaitStatus51, project: &PoolTable, machine: &PoolTable) -> String {
    let pool = project
        .pools
        .get(&status.pool)
        .or_else(|| machine.pools.get(&status.pool));
    let fallback = || {
        status.blocked_text().unwrap_or_else(|| {
            if status.position > 0 {
                format!("place {}", status.position)
            } else {
                "asking".to_string()
            }
        })
    };
    let Some(pool) = pool else {
        return fallback();
    };
    let exclusive_hold = pool
        .holds
        .iter()
        .find(|hold| need_mode(pool, &hold.need) == Some(NeedMode::Exclusive));
    let held_exclusive = |hold: &bongos_pools_model::Hold| {
        format!(
            "{} holds it exclusive, since {}",
            hold.holder.label.0,
            clock_text(hold.since)
        )
    };
    match &status.blocked {
        Some(Blocked::Behind { ticket, .. }) => {
            if let Some(hold) = exclusive_hold {
                return held_exclusive(hold);
            }
            let mut ahead: Vec<&bongos_pools_model::Waiter> = pool
                .waiters
                .iter()
                .filter(|waiter| waiter.ticket <= *ticket)
                .collect();
            ahead.sort_by_key(|waiter| waiter.ticket);
            if let Some(writer) = ahead
                .iter()
                .find(|waiter| need_mode(pool, &waiter.need) == Some(NeedMode::Exclusive))
            {
                return format!(
                    "{} holds it exclusive, queued {}",
                    writer.holder.label.0,
                    clock_text(writer.since)
                );
            }
            match ahead.iter().find(|waiter| waiter.ticket == *ticket) {
                Some(waiter) => format!(
                    "{} is ahead, queued {}",
                    waiter.holder.label.0,
                    clock_text(waiter.since)
                ),
                None => fallback(),
            }
        }
        Some(Blocked::Busy { .. }) if !pool.holds.is_empty() => {
            if let Some(hold) = exclusive_hold {
                return held_exclusive(hold);
            }
            let labels: Vec<&str> = pool
                .holds
                .iter()
                .map(|hold| hold.holder.label.0.as_str())
                .collect();
            let verb = if labels.len() == 1 { "holds" } else { "hold" };
            let how = match pool.kind {
                PoolKind::Rw => "it shared".to_string(),
                PoolKind::Mutex => "it".to_string(),
                _ => format!("all {} of its slots", pool.size),
            };
            format!("{} {verb} {how}", labels.join(", "))
        }
        _ => fallback(),
    }
}

/// Reads `lanes/lanes.toml` of a project at a commit (`None`: the verified commit): `None` when
/// the commit has no lane table.
pub type LaneTableAt =
    Rc<dyn Fn(&str, Option<&str>, &mut App) -> Task<Result<Option<String>, String>>>;

/// A step run after the job's pools are granted (or at once for a binding with no pools) and
/// before the job may start: the before-job hook. It may show the lane's wait with the context;
/// an error refuses the job with that reason.
pub type AfterGrant =
    Rc<dyn Fn(&LaneId, &JobRecord, JobHookCx, &mut App) -> Task<Result<(), WaitReason>>>;

/// Asked as a picker job of `lane` asks for its pools, with the lane table text: a check, asked
/// once they are granted, that names a queue the lane pulls before the picker which got an item
/// it may take meanwhile. A job that waited for its pools would otherwise start ahead of that
/// item, which the lane takes only at its next pick.
pub type ArrivedFirst = Rc<dyn Fn(&LaneId, &JobHookCx, &str) -> Option<ArrivedCheck>>;

/// The check an [`ArrivedFirst`] gives: the queue that got an item first, if any.
pub type ArrivedCheck = Box<dyn FnOnce() -> Option<String>>;

/// The reason a lane shows for the moment between a job dropped for a queue item and its next
/// pick.
pub fn arrived_first_reason(queue: &str) -> WaitReason {
    WaitReason::Other(format!(
        "queue {queue} got an item while the job waited for its pools; picking again"
    ))
}

/// A step run when a job ends, while it still holds its pools: the after-job hook.
pub type JobEndStep = Rc<dyn Fn(&LaneId, &JobRecord, &JobEnd, &mut App) -> Task<()>>;

/// A step run after a lane tree of a project is made: the tree-created hook.
pub type TreeCreatedStep =
    Rc<dyn Fn(&str, &LaneId, &str, &Path, &mut App) -> Task<Result<(), String>>>;

/// Reads the lane table from the project's open repository, with `git` off the main thread.
pub fn repository_lane_table() -> LaneTableAt {
    Rc::new(|project, commit, cx| {
        let Some(repo) = OpenProjectRepos::listed(cx)
            .into_iter()
            .map(|loaded| loaded.repo().clone())
            .find(|repo| repo.location().id == project)
        else {
            return Task::ready(Err(format!("project {project} has no open repository")));
        };
        let commit = match commit {
            Some(commit) => commit.to_string(),
            None => match repo.verified_commit() {
                Ok(Some(commit)) => commit.0,
                Ok(None) => return Task::ready(Ok(None)),
                Err(error) => return Task::ready(Err(format!("{error:#}"))),
            },
        };
        cx.background_spawn(async move {
            bongos_lanes::lane_table_at(&repo, &commit)
                .await
                .map_err(|error| format!("{error:#}"))
        })
    })
}

/// One job whose request waits.
struct Waiter {
    token: u64,
    hcx: JobHookCx,
    status: StatusSource,
    broker: Weak<PoolBroker>,
}

struct Inner {
    brokers: Rc<PoolsForChecks>,
    table_at: LaneTableAt,
    after_grant: RefCell<Option<AfterGrant>>,
    arrived_first: RefCell<Option<ArrivedFirst>>,
    job_end: RefCell<Option<JobEndStep>>,
    tree_created: RefCell<Option<TreeCreatedStep>>,
    goals: RefCell<Option<TaskGoals>>,
    /// The lease of each job that said `Go`, by run id, until its `after_job`.
    held: RefCell<BTreeMap<String, Lease>>,
    /// The other leases a job holds beside its own, by run id: what it kept while it asked
    /// again for holds it released during a wait. Dropped at its `after_job` too.
    kept: RefCell<BTreeMap<String, Vec<Lease>>>,
    /// The jobs whose request waits, by run id.
    waiting: RefCell<BTreeMap<String, Waiter>>,
    next_token: Cell<u64>,
    refresh_scheduled: Cell<bool>,
    foreground: ForegroundExecutor,
}

/// Removes its job's waiter when the wait ends or its future is dropped.
pub(crate) struct WaitGuard {
    inner: Weak<Inner>,
    run: String,
    token: u64,
}

impl Drop for WaitGuard {
    fn drop(&mut self) {
        if let Some(inner) = self.inner.upgrade() {
            let mut waiting = inner.waiting.borrow_mut();
            if waiting
                .get(&self.run)
                .is_some_and(|waiter| waiter.token == self.token)
            {
                waiting.remove(&self.run);
            }
        }
    }
}

/// What [`release_from`] took of a lease.
enum Released {
    /// It holds none of the chosen pools.
    Nothing,
    /// It holds only chosen pools: dropping the lease releases them.
    All,
    /// Its holds of the chosen pools, split off to be dropped; the rest stay with the lease.
    Part(Option<Lease>),
}

/// Takes the holds of `lease` in the pools `chosen` answers true for, adding their needs to
/// `released`.
fn release_from(
    lease: &Lease,
    chosen: &dyn Fn(&str) -> bool,
    released: &mut Vec<Need>,
) -> Released {
    let pools: BTreeSet<String> = lease.hold_ids().into_iter().map(|hold| hold.pool).collect();
    let going: BTreeSet<String> = pools.iter().filter(|pool| chosen(pool)).cloned().collect();
    if going.is_empty() {
        return Released::Nothing;
    }
    released.extend(
        lease
            .needs()
            .iter()
            .filter(|need| going.contains(&need.pool))
            .cloned(),
    );
    if going.len() == pools.len() {
        Released::All
    } else {
        Released::Part(lease.split_off(&going))
    }
}

/// The pools of lane jobs, over the brokers of the projects this process writes. Kept as a
/// global; the job hook registered with [`JobHooks`] finds it there.
#[derive(Clone)]
pub struct JobPools {
    inner: Rc<Inner>,
}

impl Global for JobPools {}

impl JobPools {
    /// Lane job pools over `brokers`, reading lane tables with `table_at`. Every broker open now
    /// or inserted later tells it when its tables change, so the waits' texts follow.
    pub fn new(
        brokers: Rc<PoolsForChecks>,
        table_at: LaneTableAt,
        foreground: ForegroundExecutor,
    ) -> JobPools {
        let inner = Rc::new(Inner {
            brokers: brokers.clone(),
            table_at,
            after_grant: RefCell::new(None),
            arrived_first: RefCell::new(None),
            job_end: RefCell::new(None),
            tree_created: RefCell::new(None),
            goals: RefCell::new(None),
            held: RefCell::new(BTreeMap::new()),
            kept: RefCell::new(BTreeMap::new()),
            waiting: RefCell::new(BTreeMap::new()),
            next_token: Cell::new(0),
            refresh_scheduled: Cell::new(false),
            foreground,
        });
        let weak = Rc::downgrade(&inner);
        brokers.on_insert(move |broker| {
            let weak = weak.clone();
            broker.subscribe(move |_event| {
                if let Some(inner) = weak.upgrade() {
                    Inner::schedule_refresh(&inner);
                }
            });
        });
        JobPools { inner }
    }

    /// Sets this as the app's lane job pools and registers the job hook that serves them.
    pub fn install(&self, cx: &mut App) {
        cx.set_global(self.clone());
        JobHooks::register(Arc::new(PoolsJobHook), cx);
    }

    /// The step run between the grant and the job's start (the before-job hook).
    pub fn set_after_grant(&self, step: AfterGrant) {
        *self.inner.after_grant.borrow_mut() = Some(step);
    }

    /// What finds a queue item that arrived while a picker job waited for its pools.
    pub fn set_arrived_first(&self, check: ArrivedFirst) {
        *self.inner.arrived_first.borrow_mut() = Some(check);
    }

    /// The step run when a job ends, before its pools are released (the after-job hook).
    pub fn set_job_end(&self, step: JobEndStep) {
        *self.inner.job_end.borrow_mut() = Some(step);
    }

    /// The step run after a lane tree is made (the tree-created hook).
    pub fn set_tree_created(&self, step: TreeCreatedStep) {
        *self.inner.tree_created.borrow_mut() = Some(step);
    }

    /// Where the labels find a task's goal; without one a job is named by its task id.
    pub fn set_task_goals(&self, goals: TaskGoals) {
        *self.inner.goals.borrow_mut() = Some(goals);
    }

    /// The pools the job of run `run` holds now, by name.
    pub fn job_pools(&self, run: &str) -> Vec<String> {
        let held = self.inner.held.borrow();
        let kept = self.inner.kept.borrow();
        let mut pools: Vec<String> = held
            .get(run)
            .into_iter()
            .chain(kept.get(run).into_iter().flatten())
            .flat_map(|lease| lease.hold_ids().into_iter().map(|hold| hold.pool))
            .collect();
        pools.sort();
        pools.dedup();
        pools
    }

    /// Releases the holds of the job of run `run` in the pools `chosen` answers true for; returns
    /// the needs released and its holder's label. The holds of other pools stay with the job.
    /// The holds kept from before a reacquire (see [`JobPools::reacquire_job`]) are released the
    /// same way.
    pub fn release_job(&self, run: &str, chosen: &dyn Fn(&str) -> bool) -> (Vec<Need>, String) {
        let mut released = Vec::new();
        let mut label = None;
        let mut dropped = Vec::new();
        {
            let mut held = self.inner.held.borrow_mut();
            let mut kept = self.inner.kept.borrow_mut();
            if let Some(lease) = held.get(run) {
                label = Some(lease.label().0.clone());
                match release_from(lease, chosen, &mut released) {
                    Released::Nothing => {}
                    Released::All => dropped.extend(held.remove(run)),
                    Released::Part(part) => dropped.extend(part),
                }
            }
            if let Some(leases) = kept.get_mut(run) {
                let mut staying = Vec::new();
                for lease in std::mem::take(leases) {
                    label.get_or_insert_with(|| lease.label().0.clone());
                    match release_from(&lease, chosen, &mut released) {
                        Released::Nothing => staying.push(lease),
                        Released::All => dropped.push(lease),
                        Released::Part(part) => {
                            dropped.extend(part);
                            staying.push(lease);
                        }
                    }
                }
                if staying.is_empty() {
                    kept.remove(run);
                } else {
                    *leases = staying;
                }
            }
        }
        // Dropped outside the borrows: a release goes to the broker's queue.
        drop(dropped);
        (released, label.unwrap_or_default())
    }

    /// Asks `broker` again for `needs` as the job of run `run` (`Level::Job`, labeled `label`), in
    /// line behind the requests already waiting for them; the task resolves once they are held
    /// (released at the job's end, as before) or refused.
    pub fn reacquire_job(
        &self,
        broker: &Rc<PoolBroker>,
        run: &str,
        needs: Vec<Need>,
        label: String,
    ) -> Task<Result<(), Refused>> {
        if needs.is_empty() {
            return Task::ready(Ok(()));
        }
        if broker.is_draining() {
            return Task::ready(Err(Refused::Draining));
        }
        let holder = Holder {
            // The broker sets its own project and host.
            project: String::new(),
            path: HolderPath {
                owner: OwnerKey(run.to_string()),
                level: Level::Job,
            },
            label: HolderLabel(label),
            host: HostRef { pid: 0, start: 0 },
            process: None,
        };
        let waiting = broker.acquire(Request { needs, holder });
        let weak = Rc::downgrade(&self.inner);
        let run = run.to_string();
        broker.foreground().spawn(async move {
            let lease = waiting.ready().await?;
            if let Some(inner) = weak.upgrade() {
                let replaced = inner.held.borrow_mut().remove(&run);
                let joined = match replaced {
                    // The job kept holds of other pools: both stay with it until its end.
                    Some(kept) => {
                        inner
                            .kept
                            .borrow_mut()
                            .entry(run.clone())
                            .or_default()
                            .push(kept);
                        lease
                    }
                    None => lease,
                };
                inner.held.borrow_mut().insert(run, joined);
            }
            Ok(())
        })
    }

    /// The runs whose job holds a lease now.
    pub fn held_jobs(&self) -> Vec<String> {
        self.inner.held.borrow().keys().cloned().collect()
    }

    /// The runs whose job waits for its pools now.
    pub fn waiting_jobs(&self) -> Vec<String> {
        self.inner.waiting.borrow().keys().cloned().collect()
    }

    /// The pool requests of the job of `run` that wait now, by the host that asked and the
    /// request's id (what the wait graph names a pool request by).
    pub fn pending_requests(&self, run: &str) -> Vec<(HostRef, RequestId)> {
        let waiting = self.inner.waiting.borrow();
        waiting
            .get(run)
            .and_then(|waiter| {
                let broker = waiter.broker.upgrade()?;
                Some((broker.host(), waiter.status.request()))
            })
            .into_iter()
            .collect()
    }

    fn label(&self, lane: &LaneId, job: &JobRecord) -> HolderLabel {
        let subject = match &job.subject {
            RunSubject::Task(task) => {
                let goal = self
                    .inner
                    .goals
                    .borrow()
                    .as_ref()
                    .and_then(|goals| goals.goal(&task.0));
                format!("job on {}", goal.unwrap_or_else(|| task.0.clone()))
            }
            RunSubject::Other(text) => format!("job {text}"),
        };
        HolderLabel(format!("lane {lane}, {subject}"))
    }

    /// Asks for the binding's pools of `lane`'s kind as one request of the job; see the module
    /// documentation.
    pub fn before_job(
        &self,
        lane: &LaneId,
        job: &JobRecord,
        hcx: JobHookCx,
        cx: &mut App,
    ) -> Task<BeforeJob> {
        let this = self.clone();
        if let Some(goals) = self.inner.goals.borrow().as_ref() {
            goals.watch(cx);
        }
        let reading = (self.inner.table_at)(hcx.project(), job.definition_commit.as_deref(), cx);
        let lane = lane.clone();
        let job = job.clone();
        cx.spawn(async move |cx| {
            let refuse = |message: String| BeforeJob::Refuse {
                reason: WaitReason::Hook {
                    point: BEFORE_JOB.to_string(),
                    message,
                },
            };
            let text = match reading.await {
                Ok(Some(text)) => text,
                // No lane table: no binding names a pool.
                Ok(None) => return BeforeJob::Go,
                Err(error) => return refuse(format!("reading lanes/lanes.toml: {error}")),
            };
            let needs = match binding_needs(&text, &lane.kind) {
                Ok(needs) => needs,
                Err(message) => return refuse(message),
            };
            let lease = match needs.first().map(|need| need.pool.clone()) {
                // A binding with no pools asks for nothing; its hooks may still run.
                None => None,
                Some(first) => {
                    let Some(broker) = this.inner.brokers.broker(hcx.project()) else {
                        return BeforeJob::Refuse {
                            reason: WaitReason::Pool {
                                name: first,
                                detail: "the pools of this project are not open yet".to_string(),
                            },
                        };
                    };
                    let holder = Holder {
                        // The broker sets its own project and host.
                        project: String::new(),
                        path: HolderPath {
                            owner: OwnerKey(job.run_id.clone()),
                            level: Level::Job,
                        },
                        label: this.label(&lane, &job),
                        host: HostRef { pid: 0, start: 0 },
                        process: None,
                    };
                    // Marked before the wait, so only an item pushed during it counts. An
                    // extension job (a queue item's) is never put behind another item.
                    let arrived_first = this.inner.arrived_first.borrow().clone();
                    let arrived = match arrived_first {
                        Some(arrived_first) if job.extension.is_none() => {
                            arrived_first(&lane, &hcx, &text)
                        }
                        _ => None,
                    };
                    let waiting = broker.acquire(Request { needs, holder });
                    let guard =
                        this.track(&job.run_id, hcx.clone(), waiting.status_source(), &broker);
                    let answer = waiting.ready().await;
                    drop(guard);
                    match answer {
                        Ok(lease) => {
                            if let Some(queue) = arrived.and_then(|check| check()) {
                                log::info!(
                                    "pools: {lane} does not start run {}: queue {queue} got an \
                                     item meanwhile",
                                    job.run_id
                                );
                                drop(lease);
                                hcx.pick_again();
                                return BeforeJob::Refuse {
                                    reason: arrived_first_reason(&queue),
                                };
                            }
                            Some(lease)
                        }
                        Err(refused) => {
                            log::info!(
                                "pools: {lane} does not start run {}: {refused}",
                                job.run_id
                            );
                            return BeforeJob::Refuse {
                                reason: WaitReason::Pool {
                                    name: refused.pool().map_or(first, str::to_string),
                                    detail: refused.to_string(),
                                },
                            };
                        }
                    }
                }
            };
            // The lease is the future's until the job may start: dropping the future, or a
            // refusal of the step after the grant, releases it once.
            let after_grant = this.inner.after_grant.borrow().clone();
            if let Some(step) = after_grant {
                let step = cx.update(|cx| step(&lane, &job, hcx.clone(), cx));
                if let Err(reason) = step.await {
                    drop(lease);
                    return BeforeJob::Refuse { reason };
                }
            }
            let Some(lease) = lease else {
                return BeforeJob::Go;
            };
            let replaced = this
                .inner
                .held
                .borrow_mut()
                .insert(job.run_id.clone(), lease);
            drop(replaced);
            BeforeJob::Go
        })
    }

    /// Ends `job`: runs the job-end step (the job still holds its pools), then drops its lease.
    pub fn finish_job(
        &self,
        lane: &LaneId,
        job: &JobRecord,
        end: &JobEnd,
        cx: &mut App,
    ) -> Task<()> {
        let step = self.inner.job_end.borrow().clone();
        let done = step.map(|step| step(lane, job, end, cx));
        let this = self.clone();
        let (lane, job, end) = (lane.clone(), job.clone(), end.clone());
        cx.spawn(async move |_| {
            if let Some(done) = done {
                done.await;
            }
            this.after_job(&lane, &job, &end);
        })
    }

    /// Drops the lease of `job`, if it holds one.
    pub fn after_job(&self, lane: &LaneId, job: &JobRecord, end: &JobEnd) {
        let lease = self.inner.held.borrow_mut().remove(&job.run_id);
        let kept = self.inner.kept.borrow_mut().remove(&job.run_id);
        drop(kept);
        if let Some(lease) = lease {
            log::debug!(
                "pools: {lane} job {} ended ({end:?}); releasing {:?}",
                job.run_id,
                lease.hold_ids()
            );
        }
    }

    /// Records the wait of the job of `run` so its text follows the broker's tables.
    pub(crate) fn track(
        &self,
        run: &str,
        hcx: JobHookCx,
        status: StatusSource,
        broker: &Rc<PoolBroker>,
    ) -> WaitGuard {
        let token = self.inner.next_token.get() + 1;
        self.inner.next_token.set(token);
        self.inner.waiting.borrow_mut().insert(
            run.to_string(),
            Waiter {
                token,
                hcx,
                status,
                broker: Rc::downgrade(broker),
            },
        );
        Inner::schedule_refresh(&self.inner);
        WaitGuard {
            inner: Rc::downgrade(&self.inner),
            run: run.to_string(),
            token,
        }
    }
}

impl Inner {
    /// Refreshes the texts of the waiting jobs once, on the foreground, after the event that
    /// asked: never inside a broker's own call.
    fn schedule_refresh(this: &Rc<Inner>) {
        if this.refresh_scheduled.replace(true) {
            return;
        }
        let weak = Rc::downgrade(this);
        this.foreground
            .spawn(async move {
                if let Some(inner) = weak.upgrade() {
                    inner.refresh_scheduled.set(false);
                    inner.refresh();
                }
            })
            .detach();
    }

    /// Shows each blocked job's lane waiting with what holds it up. A request not written yet,
    /// or one its host grants at its next transaction, shows nothing.
    fn refresh(&self) {
        let shown: Vec<(JobHookCx, WaitReason)> = self
            .waiting
            .borrow()
            .values()
            .filter_map(|waiter| {
                let status = waiter.status.status();
                status.blocked.as_ref()?;
                let broker = waiter.broker.upgrade()?;
                let (project, machine) = broker.tables();
                let reason = WaitReason::Pool {
                    detail: wait_detail(&status, &project, &machine),
                    name: status.pool,
                };
                Some((waiter.hcx.clone(), reason))
            })
            .collect();
        for (hcx, reason) in shown {
            hcx.set_wait(reason);
        }
    }
}

/// The job hook of the lane job pools; the pools themselves are the app's [`JobPools`].
struct PoolsJobHook;

impl JobHook for PoolsJobHook {
    fn before_job(
        &self,
        lane: &LaneId,
        job: &JobRecord,
        hcx: JobHookCx,
        cx: &mut App,
    ) -> Task<BeforeJob> {
        match cx.try_global::<JobPools>().cloned() {
            Some(pools) => pools.before_job(lane, job, hcx, cx),
            None => Task::ready(BeforeJob::Go),
        }
    }

    fn after_job(&self, lane: &LaneId, job: &JobRecord, end: &JobEnd, cx: &mut App) -> Task<()> {
        match cx.try_global::<JobPools>().cloned() {
            Some(pools) => pools.finish_job(lane, job, end, cx),
            None => Task::ready(()),
        }
    }

    fn after_tree_created(
        &self,
        project: &str,
        lane: &LaneId,
        repo: &str,
        path: &Path,
        cx: &mut App,
    ) -> Task<Result<(), String>> {
        let step = cx
            .try_global::<JobPools>()
            .and_then(|pools| pools.inner.tree_created.borrow().clone());
        match step {
            Some(step) => step(project, lane, repo, path, cx),
            None => Task::ready(Ok(())),
        }
    }
}
