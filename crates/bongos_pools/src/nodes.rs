//! Workflow nodes that wait for their pools: feature 20's [`NodeAdmission`] served by the pool
//! brokers, registered with the engine once `pools.enabled` is on.
//!
//! - A node's `needs` is asked of the broker of its run's project as one request of the holder
//!   `Step { key }` of owner `<run id>`. The first start of the key answers `Wait`; the broker's
//!   grant marks it granted and wakes the engine, whose next start of the key goes ahead
//!   (`Go`), so nothing of the try (its process, its time cap) begins before the grant. A refusal
//!   of the request itself (undeclared pool, kind clash, bad need, deadlock) answers `Refused`
//!   and the try fails `pool request refused`. A node with no `needs` always goes.
//! - A key whose broker is not open yet (or whose run's project is not known yet), or whose
//!   broker drains or closes, keeps waiting with no request, and is asked again when a broker is
//!   opened or its broker undrains or starts. A key whose store failed keeps waiting too and is
//!   asked again at its next start (the engine's next tick), or when a broker opens or starts;
//!   nothing wakes the engine for it, so a failing store is not asked in a loop, and its failure
//!   is logged once until the key gets another answer.
//! - A drain takes back the holds of a granted key not started yet: the key waits again with no
//!   request and is asked again once its broker undrains or starts. So does a grant that lands
//!   while the broker drains, or whose holds the drain removed after it landed. The run's own
//!   holds (`Level::Run`) are asked again by the broker itself when it starts; when a fresh
//!   broker takes the drained one's place (a start after a finished handover), the run asks the
//!   fresh one for them, and every key the drained one gave up is asked of the fresh one.
//! - The runtime is locked while it asks, so [`PoolsNodeAdmission`] only reads and writes the
//!   slots it shares with [`PoolsNodes`] and sends it a message; [`PoolsNodes`] owns the waits and
//!   the leases on the foreground and handles the messages in order.
//! - Holds: the lease is bound to the node's process when it starts (a built-in, pid 0, keeps its
//!   holds with the host) and released at the try's end, its stop, or the run's wait for a person.
//!   The holds of a `hold_while_waiting` pool are kept apart from the process; when the node
//!   finishes they become the run's (`Level::Run`), which satisfy later nodes of the run asking
//!   for that pool, and go when the run ends.
//! - Waiters: a key's wait is dropped (its rows leave every pool's line) when it is no longer
//!   offered, when its run waits for a person and when its run ends.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet};
use std::rc::Rc;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use bongos_pools_model::{
    Holder, HolderLabel, HolderPath, HostRef, Level, Need, OwnerKey, parse_need,
};
use bongos_workflow::process::ProcessRecord;
use bongos_workflow::{
    Admission, NodeAdmission, NodeNeeds, NodeStatus, NodeStatusSource, NodeWait,
};
use bongos_workflow_model::definition::Node;
use bongos_workflow_model::{Definition, Diagnostic, NodeKey, Severity};
use futures::StreamExt as _;
use futures::channel::mpsc;
use gpui::{App, ForegroundExecutor, Task};

use crate::broker::{Lease, PoolBroker, Refused, Request, StatusSource, WaitStatus51};
use crate::checks::PoolsForChecks;

/// The needs of `node`: each entry of its `needs`, an array of entries or one entry.
pub fn node_needs(node: &Node) -> Result<Vec<Need>, String> {
    let Some(needs) = &node.needs else {
        return Ok(Vec::new());
    };
    match &needs.value {
        toml::Value::Array(entries) => entries.iter().map(parse_need).collect(),
        entry => parse_need(entry).map(|need| vec![need]),
    }
}

/// The validator of a node's `needs` ([`NodeNeeds::set`]): while `pools.enabled` is off it is
/// not available; otherwise each entry must parse. Whether each pool is declared is the
/// `pool-references` check's.
pub fn validate_node_needs(node: &Node) -> Vec<Diagnostic> {
    if !crate::enabled() {
        return NodeNeeds::not_available(node).into_iter().collect();
    }
    parse_node_needs(node)
}

/// The problems of a node's `needs` with pools on: each entry must parse. It reads no process
/// state, so a check with no app judges `needs` with it under its own settings.
pub fn parse_node_needs(node: &Node) -> Vec<Diagnostic> {
    let Some(needs) = &node.needs else {
        return Vec::new();
    };
    match node_needs(node) {
        Ok(_) => Vec::new(),
        Err(message) => vec![Diagnostic {
            node: Some(node.name.clone()),
            line: needs.line,
            severity: Severity::Error,
            message,
        }],
    }
}

/// Where the request of one key stands, as the runtime sees it.
#[derive(Debug, Clone, PartialEq)]
enum SlotState {
    /// Asked of the broker, not granted yet.
    Asked,
    /// Granted: the next start goes.
    Granted,
    /// Never granted, with why.
    Refused(String),
    /// The key's try runs.
    Started,
}

struct Slot {
    id: u64,
    state: SlotState,
    wait: NodeWait,
    /// Its store failed: the next start of the key asks again.
    retry: bool,
    /// Its store's failure was logged; logged again only after an answer of another kind.
    store_warned: bool,
    /// The process of the key's try, once it started.
    process: Option<ProcessRecord>,
}

#[derive(Default)]
struct Slots {
    next: u64,
    by_key: BTreeMap<(String, NodeKey), Slot>,
    /// The key of each slot by its request id, so a lookup by id does not scan every slot.
    keys: BTreeMap<u64, (String, NodeKey)>,
}

impl Slots {
    fn by_id(&mut self, id: u64) -> Option<&mut Slot> {
        let key = self.keys.get(&id)?;
        self.by_key.get_mut(key)
    }

    fn insert(&mut self, key: (String, NodeKey), slot: Slot) {
        self.keys.insert(slot.id, key.clone());
        if let Some(old) = self.by_key.insert(key, slot) {
            self.keys.remove(&old.id);
        }
    }

    fn remove(&mut self, key: &(String, NodeKey)) -> Option<Slot> {
        let slot = self.by_key.remove(key)?;
        self.keys.remove(&slot.id);
        Some(slot)
    }

    /// Keeps the slots `keep` answers true for; returns the ids of the others.
    fn retain(&mut self, mut keep: impl FnMut(&(String, NodeKey), &Slot) -> bool) -> Vec<u64> {
        let mut dropped = Vec::new();
        self.by_key.retain(|key, slot| {
            let kept = keep(key, slot);
            if !kept {
                dropped.push(slot.id);
            }
            kept
        });
        for id in &dropped {
            self.keys.remove(id);
        }
        dropped
    }

    /// Sets the state of the slot of request `id`, when it is still that request's.
    fn set(&mut self, id: u64, state: SlotState) {
        if let Some(slot) = self.by_id(id) {
            slot.state = state;
        }
    }
}

enum Message {
    Ask {
        id: u64,
        run: String,
        key: NodeKey,
        needs: Vec<Need>,
    },
    /// The key whose store failed starts again: ask again.
    Retry {
        id: u64,
    },
    Started {
        id: u64,
        process: ProcessRecord,
    },
    Finished {
        id: u64,
        ran: bool,
    },
    Drop {
        ids: Vec<u64>,
    },
    RunEnded {
        run: String,
    },
}

/// Feature 20's admission over the pools, handed to the engine's runtime.
pub struct PoolsNodeAdmission {
    slots: Arc<Mutex<Slots>>,
    messages: mpsc::UnboundedSender<Message>,
}

impl PoolsNodeAdmission {
    fn slots(&self) -> std::sync::MutexGuard<'_, Slots> {
        self.slots.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn send(&self, message: Message) {
        // The worker is gone only when its app is: nothing is held for anyone then.
        self.messages.unbounded_send(message).ok();
    }
}

impl NodeAdmission for PoolsNodeAdmission {
    fn admit(&mut self, run: &str, definition: &Definition, key: &NodeKey) -> Admission {
        let Some(node) = definition.node(&key.node) else {
            return Admission::Go;
        };
        let needs = match node_needs(node) {
            Ok(needs) => needs,
            Err(message) => return Admission::Refused(message),
        };
        if needs.is_empty() {
            return Admission::Go;
        }
        let mut slots = self.slots();
        if let Some(slot) = slots.by_key.get_mut(&(run.to_string(), key.clone())) {
            if slot.retry {
                slot.retry = false;
                let id = slot.id;
                self.send(Message::Retry { id });
            }
            return match &slot.state {
                SlotState::Asked => Admission::Wait(slot.wait.clone()),
                SlotState::Granted | SlotState::Started => Admission::Go,
                SlotState::Refused(text) => Admission::Refused(text.clone()),
            };
        }
        if self.messages.is_closed() {
            return Admission::Refused(Refused::Closed.to_string());
        }
        slots.next += 1;
        let id = slots.next;
        let wait = NodeWait {
            text: format!("waiting for pool {}", needs[0].pool),
        };
        slots.insert(
            (run.to_string(), key.clone()),
            Slot {
                id,
                state: SlotState::Asked,
                wait: wait.clone(),
                retry: false,
                store_warned: false,
                process: None,
            },
        );
        drop(slots);
        self.send(Message::Ask {
            id,
            run: run.to_string(),
            key: key.clone(),
            needs,
        });
        Admission::Wait(wait)
    }

    fn started(&mut self, run: &str, key: &NodeKey, process: ProcessRecord) {
        let id = {
            let mut slots = self.slots();
            let Some(slot) = slots.by_key.get_mut(&(run.to_string(), key.clone())) else {
                return;
            };
            slot.state = SlotState::Started;
            slot.process = Some(process);
            slot.id
        };
        self.send(Message::Started { id, process });
    }

    fn finished(&mut self, run: &str, key: &NodeKey) {
        let Some(slot) = self.slots().remove(&(run.to_string(), key.clone())) else {
            return;
        };
        self.send(Message::Finished {
            id: slot.id,
            ran: slot.state == SlotState::Started,
        });
    }

    fn run_waiting(&mut self, run: &str) {
        let ids = self
            .slots()
            .retain(|(slot_run, _), slot| slot_run != run || slot.state == SlotState::Started);
        if !ids.is_empty() {
            self.send(Message::Drop { ids });
        }
    }

    fn run_ended(&mut self, run: &str) {
        let ids = self.slots().retain(|(slot_run, _), _| slot_run != run);
        if !ids.is_empty() {
            self.send(Message::Drop { ids });
        }
        self.send(Message::RunEnded {
            run: run.to_string(),
        });
    }
}

/// One key's request on the foreground.
struct Entry {
    run: String,
    key: NodeKey,
    needs: Vec<Need>,
    broker: Rc<PoolBroker>,
    /// Where the wait stands, until it is granted.
    status: Option<StatusSource>,
    /// Awaits the grant; dropping it drops the wait.
    waiting: Option<Task<()>>,
    /// The granted holds the node's process holds.
    lease: Option<Lease>,
    /// The lease is bound to the node's process.
    bound: bool,
    /// The granted holds of `hold_while_waiting` pools, which go to the run at the finish.
    keep: Option<Lease>,
}

/// The wait of one ask of a run's own hold, with a flag that says when it has finished, so the
/// finished ones are dropped at the next ask instead of at the run's end.
struct RunWait {
    done: Rc<Cell<bool>>,
    _task: Task<()>,
}

/// Sets its flag when dropped: at every end of the wait's future.
struct DoneFlag(Rc<Cell<bool>>);

impl Drop for DoneFlag {
    fn drop(&mut self) {
        self.0.set(true);
    }
}

/// A key that waits with no request: asked again later.
struct Parked {
    run: String,
    key: NodeKey,
    needs: Vec<Need>,
}

/// Finds the project of a run: the id of the broker its nodes ask.
pub type ProjectOf = Box<dyn Fn(&str) -> Option<String>>;

struct Worker {
    brokers: Rc<PoolsForChecks>,
    project_of: ProjectOf,
    wake: Option<Rc<dyn Fn()>>,
    /// Schedules [`Worker::resync`] once on the foreground.
    poke: Rc<dyn Fn()>,
    slots: Arc<Mutex<Slots>>,
    foreground: ForegroundExecutor,
    entries: BTreeMap<u64, Entry>,
    /// The keys waiting with no request, by request id.
    parked: BTreeMap<u64, Parked>,
    /// The holds each run keeps until it ends (`hold_while_waiting`).
    run_holds: BTreeMap<String, Vec<Lease>>,
    /// The run holds a drain gave up before their node finished, to ask again (at `Level::Run`)
    /// once their broker is open and not draining.
    run_parked: Vec<(String, Vec<Need>)>,
    /// The waits of those asks, by run; dropped when the run ends.
    run_waits: BTreeMap<String, Vec<RunWait>>,
    /// How many store failures were logged as warnings.
    store_warnings: usize,
}

/// The waits and leases of the workflow nodes, on the foreground; also the status source of the
/// keys waiting for their pools.
pub struct PoolsNodes {
    worker: Rc<RefCell<Worker>>,
    _messages: Task<()>,
}

impl PoolsNodes {
    /// The nodes' side over `brokers` (the brokers of the projects this process writes), finding
    /// a run's project with `project_of` (the only broker when it answers none), and the admission
    /// to hand to the runtime.
    pub fn new(
        brokers: Rc<PoolsForChecks>,
        project_of: ProjectOf,
        foreground: ForegroundExecutor,
    ) -> (Rc<PoolsNodes>, PoolsNodeAdmission) {
        let slots = Arc::new(Mutex::new(Slots::default()));
        let (sender, mut receiver) = mpsc::unbounded();
        let worker = Rc::new_cyclic(|weak: &std::rc::Weak<RefCell<Worker>>| {
            let scheduled = Rc::new(Cell::new(false));
            let weak = weak.clone();
            let executor = foreground.clone();
            let poke: Rc<dyn Fn()> = Rc::new(move || {
                if scheduled.replace(true) {
                    return;
                }
                let scheduled = scheduled.clone();
                let weak = weak.clone();
                executor
                    .spawn(async move {
                        scheduled.set(false);
                        if let Some(worker) = weak.upgrade() {
                            Worker::resync(&worker);
                        }
                    })
                    .detach();
            });
            RefCell::new(Worker {
                brokers: brokers.clone(),
                project_of,
                wake: None,
                poke,
                slots: slots.clone(),
                foreground: foreground.clone(),
                entries: BTreeMap::new(),
                parked: BTreeMap::new(),
                run_holds: BTreeMap::new(),
                run_parked: Vec::new(),
                run_waits: BTreeMap::new(),
                store_warnings: 0,
            })
        });
        // A broker opened, drained, undrained or started: the keys waiting with no request may be
        // asked now, and a drain takes back what granted keys not started yet held. The take-back
        // is at once, not at the resync: the engine may ask before the resync runs.
        let poke = worker.borrow().poke.clone();
        let weak = Rc::downgrade(&worker);
        brokers.on_insert(move |broker| {
            let on_writer = poke.clone();
            let weak = weak.clone();
            broker.on_writer(move || {
                // Busy only when a handler of the worker drains: the resync settles then.
                if let Some(worker) = weak.upgrade()
                    && let Ok(mut worker) = worker.try_borrow_mut()
                {
                    worker.settle();
                }
                on_writer();
            });
            poke();
        });
        let weak = Rc::downgrade(&worker);
        let messages = foreground.spawn(async move {
            while let Some(message) = receiver.next().await {
                let Some(worker) = weak.upgrade() else {
                    return;
                };
                Worker::handle(&worker, message);
            }
        });
        let nodes = Rc::new(PoolsNodes {
            worker,
            _messages: messages,
        });
        let admission = PoolsNodeAdmission {
            slots,
            messages: sender,
        };
        (nodes, admission)
    }

    /// Calls `wake` after a grant or a refusal, so the engine starts or fails the key now.
    pub fn set_wake(&self, wake: impl Fn() + 'static) {
        self.worker.borrow_mut().wake = Some(Rc::new(wake));
    }

    /// Where the wait of `key` of run `run` stands, while it waits for its pools: what the run
    /// view shows and a stall watcher asks.
    pub fn waiting_node(&self, run: &str, key: &NodeKey) -> Option<WaitStatus51> {
        let worker = self.worker.borrow();
        let entry = worker
            .entries
            .values()
            .find(|entry| entry.run == run && &entry.key == key)?;
        entry.status.as_ref().map(StatusSource::status)
    }

    /// The pools run `run` keeps for itself (`hold_while_waiting`), by name.
    pub fn run_pools(&self, run: &str) -> Vec<String> {
        let worker = self.worker.borrow();
        let mut pools: Vec<String> = worker
            .run_holds
            .get(run)
            .into_iter()
            .flatten()
            .flat_map(|lease| lease.hold_ids().into_iter().map(|hold| hold.pool))
            .collect();
        pools.sort();
        pools.dedup();
        pools
    }

    /// The pools the try of `key` of run `run` holds now, by name.
    pub fn node_pools(&self, run: &str, key: &NodeKey) -> Vec<String> {
        let worker = self.worker.borrow();
        let mut pools: Vec<String> = worker
            .entries
            .values()
            .filter(|entry| entry.run == run && &entry.key == key)
            .flat_map(|entry| entry.lease.iter().chain(entry.keep.iter()))
            .flat_map(|lease| lease.hold_ids().into_iter().map(|hold| hold.pool))
            .collect();
        pools.sort();
        pools.dedup();
        pools
    }

    /// Releases the run's own holds (`Level::Run`) in the pools `chosen` answers true for, and
    /// forgets the asks of them a drain left to make again; returns the needs released. The
    /// holds of other pools stay. The waiters behind the released holds are granted by the
    /// release's transaction.
    pub fn release_run(&self, run: &str, chosen: &dyn Fn(&str) -> bool) -> Vec<Need> {
        let (released, dropped) = {
            let mut worker = self.worker.borrow_mut();
            let mut released = Vec::new();
            let mut dropped = Vec::new();
            if let Some(leases) = worker.run_holds.get_mut(run) {
                let mut kept = Vec::new();
                for lease in std::mem::take(leases) {
                    let held: BTreeSet<String> =
                        lease.hold_ids().into_iter().map(|hold| hold.pool).collect();
                    let going: BTreeSet<String> =
                        held.iter().filter(|pool| chosen(pool)).cloned().collect();
                    if going.is_empty() {
                        kept.push(lease);
                        continue;
                    }
                    released.extend(
                        lease
                            .needs()
                            .iter()
                            .filter(|need| going.contains(&need.pool))
                            .cloned(),
                    );
                    if going.len() == held.len() {
                        dropped.push(lease);
                    } else {
                        dropped.extend(lease.split_off(&going));
                        kept.push(lease);
                    }
                }
                *leases = kept;
            }
            if worker.run_holds.get(run).is_some_and(Vec::is_empty) {
                worker.run_holds.remove(run);
            }
            for (parked, needs) in &mut worker.run_parked {
                if parked != run {
                    continue;
                }
                let (going, staying): (Vec<Need>, Vec<Need>) = std::mem::take(needs)
                    .into_iter()
                    .partition(|need| chosen(&need.pool));
                released.extend(going);
                *needs = staying;
            }
            worker.run_parked.retain(|(_, needs)| !needs.is_empty());
            (released, dropped)
        };
        // Dropped outside the borrow: a release goes to the broker's queue.
        drop(dropped);
        released
    }

    /// Asks `broker` again for `needs` as run `run`'s own holds (`Level::Run`), in line behind the
    /// requests already waiting for them; the task resolves once they are held (kept until the
    /// run ends, as the holds it released were) or refused.
    pub fn reacquire_run(
        &self,
        broker: &Rc<PoolBroker>,
        run: &str,
        needs: Vec<Need>,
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
                level: Level::Run,
            },
            label: HolderLabel(format!("run {run}")),
            host: HostRef { pid: 0, start: 0 },
            process: None,
        };
        let waiting = broker.acquire(Request { needs, holder });
        let weak = Rc::downgrade(&self.worker);
        let run = run.to_string();
        broker.foreground().spawn(async move {
            let lease = waiting.ready().await?;
            if let Some(worker) = weak.upgrade() {
                worker
                    .borrow_mut()
                    .run_holds
                    .entry(run)
                    .or_default()
                    .push(lease);
            }
            Ok(())
        })
    }

    /// How many store failures were logged as warnings (once per key until another answer).
    #[cfg(test)]
    pub(crate) fn store_warnings(&self) -> usize {
        self.worker.borrow().store_warnings
    }

    /// The line the run view shows under a waiting key.
    fn line(&self, run: &str, key: &NodeKey) -> Option<String> {
        let status = self.waiting_node(run, key)?;
        let now = {
            let worker = self.worker.borrow();
            let entry = worker
                .entries
                .values()
                .find(|entry| entry.run == run && &entry.key == key)?;
            entry.broker.now()
        };
        Some(wait_line(&status, now.0))
    }
}

/// "waiting: gpu, place 2, held by run 42, 4m".
pub fn wait_line(status: &WaitStatus51, now_ms: u64) -> String {
    let mut parts = vec![format!("waiting: {}", status.pool)];
    if status.position > 0 {
        parts.push(format!("place {}", status.position));
    }
    if !status.holders.is_empty() {
        let holders: Vec<&str> = status
            .holders
            .iter()
            .map(|holder| holder.0.as_str())
            .collect();
        parts.push(format!("held by {}", holders.join(", ")));
    }
    let waited = Duration::from_millis(now_ms.saturating_sub(status.since.0));
    parts.push(if waited.as_secs() >= 60 {
        format!("{}m", waited.as_secs() / 60)
    } else {
        format!("{}s", waited.as_secs())
    });
    parts.join(", ")
}

impl NodeStatusSource for PoolsNodes {
    fn status(&self, run_id: &str, key: &NodeKey, _cx: &App) -> Option<NodeStatus> {
        let status = self.waiting_node(run_id, key)?;
        Some(NodeStatus {
            line: self.line(run_id, key)?,
            detail: status.blocked_text(),
        })
    }
}

impl Worker {
    /// The broker of run `run`'s project, or the only one open.
    fn broker_of(&self, run: &str) -> Option<Rc<PoolBroker>> {
        if let Some(project) = (self.project_of)(run) {
            return self.brokers.broker(&project);
        }
        self.brokers.only()
    }

    fn handle(this: &Rc<RefCell<Worker>>, message: Message) {
        match message {
            Message::Ask {
                id,
                run,
                key,
                needs,
            } => Self::ask(this, id, run, key, needs),
            Message::Retry { id } => {
                let parked = this.borrow_mut().parked.remove(&id);
                if let Some(parked) = parked {
                    Self::ask(this, id, parked.run, parked.key, parked.needs);
                }
            }
            Message::Started { id, process } => {
                if let Some(entry) = this.borrow_mut().entries.get_mut(&id) {
                    entry.bind(process);
                }
            }
            Message::Finished { id, ran } => {
                let mut worker = this.borrow_mut();
                worker.parked.remove(&id);
                let Some(entry) = worker.entries.remove(&id) else {
                    return;
                };
                let Entry {
                    run,
                    keep,
                    lease,
                    needs,
                    broker,
                    ..
                } = entry;
                drop(lease);
                let Some(keep) = keep.filter(|_| ran) else {
                    return;
                };
                if keep.is_given_up() {
                    // A drain removed the kept holds and the broker has not granted them again:
                    // the run asks for them itself once its broker accepts requests.
                    drop(keep);
                    let kept: Vec<Need> = needs
                        .into_iter()
                        .filter(|need| broker.holds_while_waiting(&need.pool))
                        .collect();
                    worker.run_parked.push((run, kept));
                    let poke = worker.poke.clone();
                    drop(worker);
                    poke();
                    return;
                }
                let label = HolderLabel(format!("run {run}"));
                let held = keep.into_level(Level::Run, label);
                worker.run_holds.entry(run).or_default().push(held);
            }
            Message::Drop { ids } => {
                let dropped: Vec<Entry> = {
                    let mut worker = this.borrow_mut();
                    for id in &ids {
                        worker.parked.remove(id);
                    }
                    ids.iter()
                        .filter_map(|id| worker.entries.remove(id))
                        .collect()
                };
                drop(dropped);
            }
            Message::RunEnded { run } => {
                let (held, waits) = {
                    let mut worker = this.borrow_mut();
                    worker.run_parked.retain(|(parked, _)| *parked != run);
                    (worker.run_holds.remove(&run), worker.run_waits.remove(&run))
                };
                drop(held);
                drop(waits);
            }
        }
    }

    /// Asks the broker of `run` for `needs` as request `id`; with no broker open for it, or one
    /// that drains or is closed, the key waits with no request until a broker opens or starts.
    fn ask(this: &Rc<RefCell<Worker>>, id: u64, run: String, key: NodeKey, needs: Vec<Need>) {
        let mut worker = this.borrow_mut();
        let broker = match worker.broker_of(&run) {
            Some(broker) if !broker.is_draining() => broker,
            _ => {
                worker.parked.insert(id, Parked { run, key, needs });
                return;
            }
        };
        let holder = Holder {
            // The broker sets its own project and host.
            project: String::new(),
            path: HolderPath {
                owner: OwnerKey(run.clone()),
                level: Level::Step {
                    key: key.to_string(),
                },
            },
            label: HolderLabel(format!("node {key} of run {run}")),
            host: HostRef { pid: 0, start: 0 },
            process: None,
        };
        let waiting = broker.acquire(Request {
            needs: needs.clone(),
            holder,
        });
        let status = waiting.status_source();
        let weak = Rc::downgrade(this);
        let task = worker.foreground.spawn(async move {
            let answer = waiting.ready().await;
            if let Some(worker) = weak.upgrade() {
                Worker::resolved(&worker, id, answer);
            }
        });
        worker.entries.insert(
            id,
            Entry {
                run,
                key,
                needs,
                broker,
                status: Some(status),
                waiting: Some(task),
                lease: None,
                bound: false,
                keep: None,
            },
        );
    }

    fn resolved(this: &Rc<RefCell<Worker>>, id: u64, answer: Result<Lease, Refused>) {
        let after = {
            let mut guard = this.borrow_mut();
            let worker = &mut *guard;
            let Some(mut entry) = worker.entries.remove(&id) else {
                // Dropped meanwhile: a lease is released as it drops here.
                return;
            };
            if let Some(task) = entry.waiting.take() {
                task.detach();
            }
            entry.status = None;
            let mut slots = worker.slots.lock().unwrap_or_else(PoisonError::into_inner);
            let store_failed = matches!(answer, Err(Refused::Store { .. }));
            let warn = slots.by_id(id).is_none_or(|slot| {
                let first = !slot.store_warned;
                slot.store_warned = store_failed;
                first
            });
            match answer {
                // Granted while the broker drains (the grant was in flight when the drain began):
                // the drain removes its holds, so the key waits again with no request and is
                // asked again once its broker undrains or starts.
                Ok(lease) if entry.broker.is_draining() => {
                    drop(lease);
                    worker.parked.insert(id, Parked::of(entry));
                    None
                }
                Ok(lease) => {
                    let keep: BTreeSet<String> = lease
                        .hold_ids()
                        .into_iter()
                        .map(|hold| hold.pool)
                        .filter(|pool| entry.broker.holds_while_waiting(pool))
                        .collect();
                    entry.keep = lease.split_off(&keep);
                    entry.lease = Some(lease);
                    slots.set(id, SlotState::Granted);
                    worker.entries.insert(id, entry);
                    worker.wake.clone()
                }
                // The writer moves or closes: the key waits with no request until a broker opens
                // or starts; a broker already open in its place is asked at once.
                Err(Refused::Draining | Refused::Closed) => {
                    let moved = worker.broker_of(&entry.run).is_some_and(|broker| {
                        !Rc::ptr_eq(&broker, &entry.broker) && !broker.is_draining()
                    });
                    worker.parked.insert(id, Parked::of(entry));
                    moved.then(|| worker.poke.clone())
                }
                // Nothing to do with the request: asked again at the key's next start. Logged
                // once until the key gets another answer, not at every tick.
                Err(refused @ Refused::Store { .. }) => {
                    if warn {
                        worker.store_warnings += 1;
                        log::warn!(
                            "pools: node {} of run {}: {refused}; asking again at its next start",
                            entry.key,
                            entry.run
                        );
                    } else {
                        log::debug!(
                            "pools: node {} of run {}: {refused}; asking again at its next start",
                            entry.key,
                            entry.run
                        );
                    }
                    if let Some(slot) = slots.by_id(id) {
                        slot.retry = true;
                    }
                    worker.parked.insert(id, Parked::of(entry));
                    None
                }
                Err(refused) => {
                    slots.set(id, SlotState::Refused(refused.to_string()));
                    worker.wake.clone()
                }
            }
        };
        if let Some(after) = after {
            after();
        }
    }

    /// Takes back the granted keys not started yet whose broker drains, or whose holds a drain
    /// removed and the broker has not granted again (a grant that landed after the drain's own
    /// resync), and asks again every key waiting with no request whose broker is open and not
    /// draining.
    fn resync(this: &Rc<RefCell<Worker>>) {
        let parked = {
            let mut guard = this.borrow_mut();
            let worker = &mut *guard;
            worker.settle();
            let mut slots = worker.slots.lock().unwrap_or_else(PoisonError::into_inner);
            let parked: Vec<u64> = worker
                .parked
                .iter()
                .filter(|(id, _)| slots.by_id(**id).is_some())
                .map(|(id, _)| *id)
                .collect();
            drop(slots);
            parked
        };
        for id in parked {
            let parked = this.borrow_mut().parked.remove(&id);
            if let Some(parked) = parked {
                Self::ask(this, id, parked.run, parked.key, parked.needs);
            }
        }
        let asks: Vec<(Rc<PoolBroker>, String, Vec<Need>)> = {
            let mut guard = this.borrow_mut();
            let worker = &mut *guard;
            worker.carry_run_holds();
            let mut ready = Vec::new();
            let mut kept = Vec::new();
            for (run, needs) in std::mem::take(&mut worker.run_parked) {
                match worker.broker_of(&run) {
                    Some(broker) if !broker.is_draining() => ready.push((broker, run, needs)),
                    _ => kept.push((run, needs)),
                }
            }
            worker.run_parked = kept;
            ready
        };
        for (broker, run, needs) in asks {
            Self::ask_run_hold(this, &broker, run, needs);
        }
    }

    /// Asks `broker` for the run's own hold of `needs` (`Level::Run`), kept until the run ends.
    /// A broker that drains or closes meanwhile parks the ask again.
    fn ask_run_hold(
        this: &Rc<RefCell<Worker>>,
        broker: &Rc<PoolBroker>,
        run: String,
        needs: Vec<Need>,
    ) {
        if needs.is_empty() {
            return;
        }
        let holder = Holder {
            // The broker sets its own project and host.
            project: String::new(),
            path: HolderPath {
                owner: OwnerKey(run.clone()),
                level: Level::Run,
            },
            label: HolderLabel(format!("run {run}")),
            host: HostRef { pid: 0, start: 0 },
            process: None,
        };
        let waiting = broker.acquire(Request {
            needs: needs.clone(),
            holder,
        });
        let weak = Rc::downgrade(this);
        let for_run = run.clone();
        let done = Rc::new(Cell::new(false));
        let flag = DoneFlag(done.clone());
        let task = this.borrow().foreground.spawn(async move {
            let _flag = flag;
            let answer = waiting.ready().await;
            let Some(worker) = weak.upgrade() else {
                return;
            };
            let mut worker = worker.borrow_mut();
            match answer {
                Ok(lease) => worker.run_holds.entry(for_run).or_default().push(lease),
                Err(Refused::Draining | Refused::Closed) => {
                    worker.run_parked.push((for_run, needs));
                }
                Err(refused) => {
                    log::warn!("pools: run {for_run} could not keep its pools again: {refused}");
                }
            }
        });
        let mut worker = this.borrow_mut();
        let waits = worker.run_waits.entry(run).or_default();
        waits.retain(|wait| !wait.done.get());
        waits.push(RunWait { done, _task: task });
    }

    /// A run's own holds that a drain gave up in a broker that is no longer the run's (a start
    /// after a finished handover opened a fresh one, and the drained one never grants them
    /// again) leave the run and are asked again of the run's broker, at `Level::Run`.
    fn carry_run_holds(&mut self) {
        let runs: Vec<String> = self.run_holds.keys().cloned().collect();
        for run in runs {
            let Some(broker) = self.broker_of(&run) else {
                continue;
            };
            let Some(leases) = self.run_holds.get_mut(&run) else {
                continue;
            };
            let (stale, kept): (Vec<Lease>, Vec<Lease>) = std::mem::take(leases)
                .into_iter()
                .partition(|lease| lease.is_given_up() && !lease.is_of(&broker));
            *leases = kept;
            if leases.is_empty() {
                self.run_holds.remove(&run);
            }
            for lease in stale {
                self.run_parked.push((run.clone(), lease.needs().to_vec()));
            }
        }
    }

    /// What a broker's writer change needs at once, before the engine can ask again: binds the
    /// leases of the keys started since (so a drain keeps their holds), and takes back the
    /// granted keys not started yet whose broker drains or whose holds a drain gave up, so the
    /// next start of the key waits.
    fn settle(&mut self) {
        let mut slots = self.slots.lock().unwrap_or_else(PoisonError::into_inner);
        for (id, entry) in &mut self.entries {
            if let Some(process) = slots.by_id(*id).and_then(|slot| slot.process) {
                entry.bind(process);
            }
        }
        let drained: Vec<u64> = self
            .entries
            .iter()
            .filter(|(id, entry)| {
                let given_up = entry
                    .lease
                    .iter()
                    .chain(entry.keep.iter())
                    .any(Lease::is_given_up);
                entry.lease.is_some()
                    && (entry.broker.is_draining() || given_up)
                    && slots
                        .by_id(**id)
                        .is_some_and(|slot| slot.state == SlotState::Granted)
            })
            .map(|(id, _)| *id)
            .collect();
        for id in drained {
            if let Some(entry) = self.entries.remove(&id) {
                slots.set(id, SlotState::Asked);
                // The drain removes its holds anyway (releasing a removed row does nothing); its
                // lease goes with it.
                self.parked.insert(id, Parked::of(entry));
            }
        }
    }
}

impl Entry {
    /// Binds the lease to the try's `process`, once. A built-in has no process of its own: its
    /// holds stay with the host.
    fn bind(&mut self, process: ProcessRecord) {
        if self.bound || process.pid == 0 {
            return;
        }
        if let Some(lease) = &self.lease {
            lease.bind_process(process);
            self.bound = true;
        }
    }
}

impl Parked {
    fn of(entry: Entry) -> Parked {
        Parked {
            run: entry.run,
            key: entry.key,
            needs: entry.needs,
        }
    }
}
