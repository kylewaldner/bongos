//! The engine's read-only access to its runs ([`WorkflowEngine::read`]), the placement seam's
//! install, and the guard that catches a read calling back into the engine.

use std::cell::Cell;
use std::sync::{MutexGuard, PoisonError};

use super::{EngineRunner, WorkflowEngine};
use crate::fan_placement::FanPlacement;
use crate::lifecycle::Lifecycle;
use crate::runs_view::RunsView;

thread_local! {
    /// Whether this thread is inside a [`WorkflowEngine::read`] closure, which holds the lock.
    static READING: Cell<bool> = const { Cell::new(false) };
}

/// Clears [`READING`] when the closure returns or panics.
struct Reading;

impl Reading {
    fn enter() -> Self {
        #[cfg(debug_assertions)]
        assert_not_reading("WorkflowEngine::read");
        READING.with(|reading| reading.set(true));
        Reading
    }
}

impl Drop for Reading {
    fn drop(&mut self) {
        READING.with(|reading| reading.set(false));
    }
}

/// Panics when this thread is inside a [`WorkflowEngine::read`] closure: `what` would take the
/// lock the closure holds and deadlock.
#[cfg(debug_assertions)]
pub(super) fn assert_not_reading(what: &str) {
    if READING.with(Cell::get) {
        panic!(
            "{what} was called inside WorkflowEngine::read: the read holds the runs lock, so \
             calling back into the engine would deadlock"
        );
    }
}

impl WorkflowEngine {
    /// Runs `f` over a read-only view of the runs, holding the lock for the closure only. The
    /// closure must not call back into the engine (debug builds panic when it does).
    pub fn read<T>(&self, f: impl FnOnce(&RunsView<'_>) -> T) -> T {
        let _reading = Reading::enter();
        let lifecycle = self.runs.lock().unwrap_or_else(PoisonError::into_inner);
        f(&RunsView::new(&lifecycle))
    }

    /// Offers every spreading fan-out to `placement` from now on
    /// ([`crate::runtime::Runtime::set_fan_placement`]).
    pub fn install_fan_placement(&self, placement: Box<dyn FanPlacement>) {
        self.lifecycle().runtime_mut().set_fan_placement(placement);
    }

    /// The lock of the runs, for other crates' tests that set up through it.
    #[cfg(feature = "test-support")]
    pub fn test_lifecycle(&self) -> MutexGuard<'_, Lifecycle<EngineRunner>> {
        self.lifecycle()
    }

    pub(super) fn lock_runs(&self) -> MutexGuard<'_, Lifecycle<EngineRunner>> {
        #[cfg(debug_assertions)]
        assert_not_reading("WorkflowEngine::lifecycle");
        self.runs.lock().unwrap_or_else(PoisonError::into_inner)
    }
}
