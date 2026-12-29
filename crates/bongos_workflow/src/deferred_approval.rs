//! A hook for a run halted until a person approves it in a verified window, while the project's
//! authority gives approvals elsewhere. The crate that keeps those halts sets it
//! ([`DeferredApprovalHook::set`]); with none set every approval goes through the engine as
//! before.
//!
//! While such a halt is open, the engine's own ways of letting the run go on (approving its gate,
//! unblocking its step, resuming it) are refused with the hook's answer, and `workflow: approve`
//! in a window releases the halt through the hook instead.

use std::path::Path;
use std::sync::Arc;

use anyhow::Result;
use bongos_work_model::PersonAtKeyboard;
use gpui::{App, Task};

use crate::extensions::EngineExtensions;
use crate::lifecycle::{Refusal, RefusalKind, RunId};

/// Why the run (with its run directory) may not be let go on by the engine itself: `None` when it
/// is not halted for a deferred approval. Called with the engine unlocked.
pub type DeferredRefusal = fn(&str, &Path, &App) -> Option<String>;

/// Releases the run halted for a deferred approval for the person at a window: `None` when the
/// run is not so halted (the engine approves as usual); the task resolves once the run resumed
/// or the release was refused.
pub type DeferredRelease = fn(&RunId, PersonAtKeyboard, &mut App) -> Option<Task<Result<()>>>;

/// The hook of this process, when one is set, held by [`EngineExtensions::deferred_approval`].
#[derive(Clone, Copy)]
pub struct DeferredApprovalHook {
    refusal: DeferredRefusal,
    release: DeferredRelease,
}

impl DeferredApprovalHook {
    /// Uses `refusal` and `release` from now on; a later call replaces them.
    pub fn set(refusal: DeferredRefusal, release: DeferredRelease, cx: &mut App) {
        EngineExtensions::update(cx, |extensions| {
            extensions
                .deferred_approval
                .set(Arc::new(Self { refusal, release }))
        });
    }

    /// The refusal of an engine path that would let `run` (in `run_dir`) go on while it is halted
    /// for a deferred approval.
    pub fn refuse(run: &str, run_dir: Option<&Path>, cx: &App) -> Result<(), Refusal> {
        let hook = EngineExtensions::try_read(cx)
            .and_then(|extensions| extensions.deferred_approval.get());
        let (Some(hook), Some(run_dir)) = (hook, run_dir) else {
            return Ok(());
        };
        match (hook.refusal)(run, run_dir, cx) {
            Some(message) => Err(Refusal::new(RefusalKind::WrongState, message, "")),
            None => Ok(()),
        }
    }

    /// The release of `run` for the person at a window, when it is halted for a deferred
    /// approval.
    pub fn release(
        run: &RunId,
        person: PersonAtKeyboard,
        cx: &mut App,
    ) -> Option<Task<Result<()>>> {
        let hook = *EngineExtensions::try_read(cx)?.deferred_approval.get()?;
        (hook.release)(run, person, cx)
    }
}
