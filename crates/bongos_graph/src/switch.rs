//! Whether graph edits are registered now; the validation check, the approval hook and the
//! summary lines read it.

use std::sync::atomic::{AtomicBool, Ordering};

static ON: AtomicBool = AtomicBool::new(false);

/// Whether graph edits are on now.
pub fn is_on() -> bool {
    ON.load(Ordering::SeqCst)
}

pub(crate) fn set_on(on: bool) {
    ON.store(on, Ordering::SeqCst);
}
