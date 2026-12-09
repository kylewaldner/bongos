//! The action `wait: explain`. Its handler lives in the work crate, which has the minibuffer
//! and the read-only buffer; it is unbound.

use gpui::actions;

actions!(
    wait,
    [
        /// Opens a buffer that says why a waiting item waits: its chain to where it ends.
        Explain,
    ]
);
