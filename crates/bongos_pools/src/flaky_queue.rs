//! The fix queue of the flaky test registry.
//!
//! [`PoolsFlakyQueue`] implements [`FlakyQueue`] over the project's [`Queues`]. A sighting is one
//! push through the de-duplicating path ([`Queues::push_shared_folding`]): a local transaction, or
//! one swap of the queue's record on a remote authority, where the fold is decided again on the
//! new read after a lost swap. So two sightings of one signature (on this runner or two) become one
//! item with two sightings. The item is a free ticket: it links nothing. A write that fails files
//! nothing and answers why, so the caller keeps the sighting pending. A sighting whose signature's
//! item is done (its fix landed) reopens that item with an attempt counted
//! ([`Queues::reopen_counted`]), then folds into it, so it never opens a second item.
//!
//! The `changed` callbacks run after every write this fix queue makes and, for the app's fix
//! queue ([`install`]), after every write of the `queues` namespace of an open project's store
//! ([`queues_written`]): a fix job's run that ends makes its item `Done` there, which is what the
//! closer of the registry waits for.

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::future::Future;
use std::rc::Rc;

use bongos_checks::ChecksError;
use bongos_checks::flaky_seams::{FlakyItemState, FlakyQueue, ItemRef, Sighting};
use bongos_pools_model::{Item, ItemState};
use gpui::{App, AsyncApp, Global, Task};
use settings::Settings as _;

use crate::QueuesSettings;
use crate::queue_links::Links;
use crate::queues::{NotDone, QueueLimits, Queues};
use crate::scope_facts::{scope_links, sighting_scope};
use crate::self_healing::DEDUPE_REQUIRED;

/// Who the fix queue's flaky items are pushed and closed by.
const FILED_BY: &str = "checks-flaky";
/// The field the fix queue de-duplicates on.
const DEDUPE_FIELD: &str = "signature";
/// The `kind` field of a flaky test's item.
pub const FLAKY_KIND: &str = "flaky-test";

/// The queues the fix queue `queue` is kept in, looked up in the app when a call runs.
pub type FlakyQueuesFor = Rc<dyn Fn(&str, &App) -> Result<Queues, String>>;

type Callbacks = Rc<RefCell<Vec<Rc<dyn Fn(&mut App)>>>>;

/// The `changed` callbacks of the app's fix queue.
struct AppFlakyQueue(Callbacks);

impl Global for AppFlakyQueue {}

/// Makes `queue` the app's fix queue: its `changed` callbacks also run on [`queues_written`].
pub fn install(queue: &PoolsFlakyQueue, cx: &mut App) {
    cx.set_global(AppFlakyQueue(queue.callbacks.clone()));
}

/// A write of the `queues` namespace of an open project's store: runs the `changed` callbacks
/// of the app's fix queue, if one is installed.
pub fn queues_written(cx: &mut App) {
    let Some(callbacks) = cx.try_global::<AppFlakyQueue>().map(|app| app.0.clone()) else {
        return;
    };
    let callbacks = callbacks.borrow().clone();
    for callback in &callbacks {
        callback(cx);
    }
}

/// Files flaky test sightings as items of the fix queue.
pub struct PoolsFlakyQueue {
    cx: AsyncApp,
    queues: FlakyQueuesFor,
    callbacks: Callbacks,
}

impl PoolsFlakyQueue {
    /// A fix queue over the queues `queues` gives for a queue name.
    pub fn new(queues: FlakyQueuesFor, cx: &App) -> PoolsFlakyQueue {
        PoolsFlakyQueue {
            cx: cx.to_async(),
            queues,
            callbacks: Rc::default(),
        }
    }

    /// The fix queue of this app: the queues of the one open project, of those this process is
    /// the writer of, that declares the queue.
    pub fn for_app(cx: &App) -> PoolsFlakyQueue {
        PoolsFlakyQueue::new(Rc::new(app_queues), cx)
    }

    /// Runs `work` over the queues of `queue` on the foreground, once the calling update has
    /// ended; after a write (`writes`) that succeeded, the `changed` callbacks are called.
    fn spawn<R, F>(
        &self,
        queue: &str,
        writes: bool,
        work: impl FnOnce(Queues, String) -> F + 'static,
    ) -> Task<Result<R, ChecksError>>
    where
        R: 'static,
        F: Future<Output = Result<R, String>> + 'static,
    {
        let cx = self.cx.clone();
        let resolve = self.queues.clone();
        let callbacks = self.callbacks.clone();
        let queue = queue.to_string();
        self.cx.foreground_executor().spawn(async move {
            let queues = cx.update(|app| resolve(&queue, app)).map_err(failed)?;
            let answer = work(queues, queue).await.map_err(failed)?;
            if writes {
                let callbacks = callbacks.borrow().clone();
                cx.update(|app| {
                    for callback in &callbacks {
                        callback(app);
                    }
                });
            }
            Ok(answer)
        })
    }
}

/// A queue's failure text as the error of the seam.
fn failed(message: String) -> ChecksError {
    ChecksError::Failed(anyhow::anyhow!(message))
}

impl FlakyQueue for PoolsFlakyQueue {
    fn file(&self, queue: &str, sighting: &Sighting) -> Task<Result<ItemRef, ChecksError>> {
        let sighting = sighting.clone();
        self.spawn(queue, true, move |queues, queue| async move {
            file_sighting(&queues, &queue, &sighting).await
        })
    }

    fn item(&self, queue: &str, id: &str) -> Task<Result<ItemRef, ChecksError>> {
        let id = id.to_string();
        self.spawn(queue, false, move |queues, queue| async move {
            let seq = seq_of(&queue, &id)?;
            let items = read_queue(&queues, &queue).await?;
            Ok(items
                .iter()
                .find(|item| item.seq == seq)
                .map(item_ref)
                .unwrap_or_else(|| ItemRef {
                    queue: queue.clone(),
                    id: id.clone(),
                    state: FlakyItemState::Missing,
                    attempts: 0,
                    sightings: 0,
                }))
        })
    }

    fn reopen_counted(
        &self,
        queue: &str,
        id: &str,
        why: &str,
    ) -> Task<Result<ItemRef, ChecksError>> {
        let id = id.to_string();
        let why = why.to_string();
        self.spawn(queue, true, move |queues, queue| async move {
            let seq = seq_of(&queue, &id)?;
            let reopened = queues
                .reopen_counted(&queue, seq, &why, FILED_BY)
                .await
                .map_err(|error| format!("reopening {id}: {error:#}"))?;
            Ok(item_ref(&reopened))
        })
    }

    fn close(&self, queue: &str, id: &str, why: &str) -> Task<Result<ItemRef, ChecksError>> {
        let id = id.to_string();
        let why = why.to_string();
        self.spawn(queue, true, move |queues, queue| async move {
            let seq = seq_of(&queue, &id)?;
            let closed = queues
                .close_done_shared(&queue, seq, FILED_BY, &why)
                .await
                .map_err(|error| format!("{error:#}"))?;
            Ok(item_ref(&closed))
        })
    }

    fn note(&self, queue: &str, id: &str, note: &str) -> Task<Result<ItemRef, ChecksError>> {
        let id = id.to_string();
        let note = note.to_string();
        self.spawn(queue, true, move |queues, queue| async move {
            let seq = seq_of(&queue, &id)?;
            let noted = queues
                .note_shared(&queue, seq, &note)
                .await
                .map_err(|error| format!("noting {id}: {error:#}"))?;
            Ok(item_ref(&noted))
        })
    }

    fn done_items(&self, queue: &str) -> Task<Result<Vec<(ItemRef, String)>, ChecksError>> {
        self.spawn(queue, false, move |queues, queue| async move {
            Ok(read_queue(&queues, &queue)
                .await?
                .iter()
                .filter(|item| item.state == ItemState::Done)
                .map(|item| {
                    let signature = item.fields.get(DEDUPE_FIELD).cloned().unwrap_or_default();
                    (item_ref(item), signature)
                })
                .collect())
        })
    }

    fn changed(&self, callback: Box<dyn Fn(&mut App)>) {
        self.callbacks.borrow_mut().push(Rc::from(callback));
    }
}

/// The fields of the item a sighting is filed as.
pub fn sighting_fields(sighting: &Sighting) -> BTreeMap<String, String> {
    let mut fields = BTreeMap::new();
    for (name, value) in [
        (DEDUPE_FIELD, Some(sighting.signature.as_str())),
        ("kind", Some(FLAKY_KIND)),
        ("check", Some(sighting.check.as_str())),
        ("test", Some(sighting.key.as_str())),
        ("group", sighting.group.as_deref()),
        ("task", Some(sighting.task.as_str())),
        ("run", sighting.run.as_deref()),
        ("evidence", Some(sighting.evidence.as_str())),
    ] {
        if let Some(value) = value {
            fields.insert(name.to_string(), value.to_string());
        }
    }
    fields.insert("title".to_string(), format!("flaky test {}", sighting.key));
    fields
}

/// Files `sighting` in `queue`: one push, folded into the live item of its signature when there is
/// one (the sighting is then one more stop of that item). Refused on a queue that does not
/// de-duplicate on `signature`.
pub async fn file_sighting(
    queues: &Queues,
    queue: &str,
    sighting: &Sighting,
) -> Result<ItemRef, String> {
    let declared = queues
        .dedupe_field(queue)
        .map_err(|refused| refused.to_string())?;
    if declared.as_deref() != Some(DEDUPE_FIELD) {
        return Err(DEDUPE_REQUIRED.to_string());
    }
    // An item of this signature that is `Done` is not live, so a push would not fold into it: it
    // is reopened with an attempt counted first, then the push folds into it. These are two
    // writes; after a crash between them the item is open and the next filing only folds.
    if let Some(seq) = done_item_of(queues, queue, &sighting.signature).await? {
        let why = format!("flaky test {} seen failing again", sighting.key);
        match queues.reopen_counted(queue, seq, &why, FILED_BY).await {
            Ok(_) => {}
            // Another filing reopened it since the read: the push folds into it as it is.
            Err(error) if error.downcast_ref::<NotDone>().is_some() => {
                log::debug!("flaky: {error:#}; the sighting folds into it");
            }
            Err(error) => return Err(format!("reopening {queue}#{seq}: {error:#}")),
        }
    }
    let mut links = Links::default();
    if queues.fix_scope_on() {
        let facts = queues.scope_facts();
        scope_links(
            &mut links,
            sighting_scope(facts.as_ref(), &sighting.task, &sighting.check),
        );
    }
    let pushed = queues
        .push_shared_folding(queue, sighting_fields(sighting), None, links, FILED_BY)
        .await
        .map_err(|refused| refused.to_string())?;
    Ok(item_ref(&pushed.item))
}

/// The done item of `queue` a sighting of `signature` reopens: the newest done item of that
/// signature, while no live item of it is there (a sighting folds into that one).
async fn done_item_of(
    queues: &Queues,
    queue: &str,
    signature: &str,
) -> Result<Option<u64>, String> {
    let items = read_queue(queues, queue).await?;
    let of_signature =
        |item: &&Item| item.fields.get(DEDUPE_FIELD).map(String::as_str) == Some(signature);
    if items
        .iter()
        .filter(of_signature)
        .any(bongos_pools_model::links::is_live)
    {
        return Ok(None);
    }
    Ok(items
        .iter()
        .filter(of_signature)
        .filter(|item| item.state == ItemState::Done)
        .map(|item| item.seq)
        .max())
}

/// The items of `queue`, in push order: read fresh from the remote authority when the queues are
/// on one, else from this process's store.
async fn read_queue(queues: &Queues, queue: &str) -> Result<Vec<Item>, String> {
    match &queues.remote {
        Some(remote) => remote
            .view(queue)
            .await
            .map(|view| view.items.into_iter().map(|shown| shown.item).collect())
            .map_err(|error| format!("{error:#}")),
        None => queues.items(queue).map_err(|error| format!("{error:#}")),
    }
}

/// The sequence number of the item `id` (`queue#seq`) names in `queue`.
fn seq_of(queue: &str, id: &str) -> Result<u64, String> {
    id.rsplit_once('#')
        .filter(|(named, _)| *named == queue)
        .and_then(|(_, seq)| seq.parse::<u64>().ok())
        .ok_or_else(|| format!("{id} is not an item of {queue}"))
}

pub fn flaky_state(state: ItemState) -> FlakyItemState {
    match state {
        ItemState::Open => FlakyItemState::Open,
        ItemState::Claimed => FlakyItemState::Claimed,
        ItemState::Done => FlakyItemState::Done,
        ItemState::Exhausted => FlakyItemState::Exhausted,
        ItemState::Closed => FlakyItemState::Closed,
    }
}

/// `item` as the registry names it.
pub fn item_ref(item: &Item) -> ItemRef {
    ItemRef {
        queue: item.queue.clone(),
        id: format!("{}#{}", item.queue, item.seq),
        state: flaky_state(item.state),
        attempts: item.attempts,
        sightings: item.healing.as_ref().map_or(0, |healing| healing.count),
    }
}

/// The queues of the one open project this process is the writer of that declares `queue`, with
/// the attempt and failure limits of the user's `queues` settings.
pub(crate) fn app_queues(queue: &str, cx: &App) -> Result<Queues, String> {
    let queues = declaring_queues(queue, cx)?;
    Ok(match QueuesSettings::try_get(cx) {
        Some(settings) => queues.with_limits(QueueLimits {
            max_attempts: settings.max_attempts,
            failures_kept: settings.failures_kept,
        }),
        None => queues,
    })
}

fn declaring_queues(queue: &str, cx: &App) -> Result<Queues, String> {
    let book = crate::queue_book(cx).ok_or_else(|| "the queues are off".to_string())?;
    let mut declaring = book
        .projects()
        .into_iter()
        .filter(|project| book.queue(project, queue).is_some())
        .filter_map(|project| crate::host_commands::queues_of(&project, cx));
    let queues = declaring
        .next()
        .ok_or_else(|| format!("no open project declares the queue `{queue}`"))?;
    if declaring.next().is_some() {
        return Err(format!(
            "more than one open project declares the queue `{queue}`"
        ));
    }
    Ok(queues)
}
