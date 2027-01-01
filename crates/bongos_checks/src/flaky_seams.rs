//! The seams of the flaky test registry: the fix queue it files sightings in, and whether this
//! process is the hosted runner. Nothing here knows a concrete queue; one is set at startup.

use std::rc::Rc;

use bongos_checks_model::flaky::Platform;
use bongos_pools_model::ItemState;
use gpui::{App, Global, Task};
use serde::{Deserialize, Serialize};

use crate::error::ChecksError;

/// Writes an item's state under the names it has always had, with `None` as `Missing`.
mod legacy_item_state {
    use bongos_pools_model::ItemState;
    use serde::{Deserialize, Deserializer, Serialize, Serializer};

    #[derive(Serialize, Deserialize)]
    enum Written {
        Open,
        Claimed,
        Done,
        Exhausted,
        Closed,
        Missing,
    }

    pub fn serialize<S: Serializer>(
        state: &Option<ItemState>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match state {
            Some(ItemState::Open) => Written::Open,
            Some(ItemState::Claimed) => Written::Claimed,
            Some(ItemState::Done) => Written::Done,
            Some(ItemState::Exhausted) => Written::Exhausted,
            Some(ItemState::Closed) => Written::Closed,
            None => Written::Missing,
        }
        .serialize(serializer)
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<ItemState>, D::Error> {
        Ok(match Written::deserialize(deserializer)? {
            Written::Open => Some(ItemState::Open),
            Written::Claimed => Some(ItemState::Claimed),
            Written::Done => Some(ItemState::Done),
            Written::Exhausted => Some(ItemState::Exhausted),
            Written::Closed => Some(ItemState::Closed),
            Written::Missing => None,
        })
    }
}

/// The refusal of every call while no fix queue is set.
pub const NO_QUEUE: &str = "no fix queue is available";

/// A test seen failing and passing on the same tree.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sighting {
    pub check: String,
    pub key: String,
    pub group: Option<String>,
    pub signature: String,
    pub task: String,
    pub run: Option<String>,
    pub evidence: String,
    pub first_time: bool,
    pub note: Option<String>,
    /// The platform the test was seen on; the default is left out of what is written, so a
    /// sighting that names none reads as the default.
    #[serde(default, skip_serializing_if = "Platform::is_default")]
    pub platform: Platform,
}

/// A fix queue item.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ItemRef {
    pub queue: String,
    /// `queue#seq`.
    pub id: String,
    /// `None` when the item has no record. Written as the names `Open` to `Missing`.
    #[serde(with = "legacy_item_state")]
    pub state: Option<ItemState>,
    pub attempts: u32,
    pub sightings: u32,
}

pub trait FlakyQueue: 'static {
    /// Files `sighting` in `queue`, or adds it to the open item of the same signature.
    fn file(&self, queue: &str, sighting: &Sighting) -> Task<Result<ItemRef, ChecksError>>;
    fn item(&self, queue: &str, id: &str) -> Task<Result<ItemRef, ChecksError>>;
    /// Opens a Done item again, counting it as another attempt.
    fn reopen_counted(
        &self,
        queue: &str,
        id: &str,
        why: &str,
    ) -> Task<Result<ItemRef, ChecksError>>;
    fn close(&self, queue: &str, id: &str, why: &str) -> Task<Result<ItemRef, ChecksError>>;
    /// Puts `note` on the item, replacing an earlier note; its state does not change.
    fn note(&self, queue: &str, id: &str, note: &str) -> Task<Result<ItemRef, ChecksError>>;
    /// The Done items of `queue`, each with its signature.
    fn done_items(&self, queue: &str) -> Task<Result<Vec<(ItemRef, String)>, ChecksError>>;
    /// Calls `callback` whenever an item changes.
    fn changed(&self, callback: Box<dyn Fn(&mut App)>);
}

/// The queue used while none is set: it refuses everything.
pub struct NoFlakyQueue;

impl FlakyQueue for NoFlakyQueue {
    fn file(&self, _queue: &str, _sighting: &Sighting) -> Task<Result<ItemRef, ChecksError>> {
        Task::ready(Err(ChecksError::NoQueue))
    }

    fn item(&self, _queue: &str, _id: &str) -> Task<Result<ItemRef, ChecksError>> {
        Task::ready(Err(ChecksError::NoQueue))
    }

    fn reopen_counted(
        &self,
        _queue: &str,
        _id: &str,
        _why: &str,
    ) -> Task<Result<ItemRef, ChecksError>> {
        Task::ready(Err(ChecksError::NoQueue))
    }

    fn close(&self, _queue: &str, _id: &str, _why: &str) -> Task<Result<ItemRef, ChecksError>> {
        Task::ready(Err(ChecksError::NoQueue))
    }

    fn note(&self, _queue: &str, _id: &str, _note: &str) -> Task<Result<ItemRef, ChecksError>> {
        Task::ready(Err(ChecksError::NoQueue))
    }

    fn done_items(&self, _queue: &str) -> Task<Result<Vec<(ItemRef, String)>, ChecksError>> {
        Task::ready(Err(ChecksError::NoQueue))
    }

    fn changed(&self, _callback: Box<dyn Fn(&mut App)>) {}
}

#[derive(Default)]
pub struct FlakyQueueRegistry {
    queue: Option<Rc<dyn FlakyQueue>>,
}

impl Global for FlakyQueueRegistry {}

impl FlakyQueueRegistry {
    pub fn set(queue: Rc<dyn FlakyQueue>, cx: &mut App) {
        cx.default_global::<Self>().queue = Some(queue);
    }

    /// The registered queue, or one that refuses every call.
    pub fn get(cx: &App) -> Rc<dyn FlakyQueue> {
        cx.try_global::<Self>()
            .and_then(|registry| registry.queue.clone())
            .unwrap_or_else(|| Rc::new(NoFlakyQueue))
    }
}

/// Whether this process is the hosted runner.
#[derive(Default)]
pub struct HostedRunner(bool);

impl Global for HostedRunner {}

impl HostedRunner {
    pub fn set(hosted: bool, cx: &mut App) {
        cx.set_global(HostedRunner(hosted));
    }

    pub fn get(cx: &App) -> bool {
        cx.try_global::<Self>().is_some_and(|runner| runner.0)
    }
}
