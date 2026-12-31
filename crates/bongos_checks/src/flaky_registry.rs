//! The state the engine keeps for the flaky test machinery: the filer and the closer, each made
//! at first use, and whether the engine follows the changes of the fix queue.

use std::rc::Rc;

use crate::flaky_close::Closer;
use crate::flaky_file::Filer;

/// What [`crate::engine::ChecksEngine`] holds for filing and closing flaky tests.
#[derive(Default)]
pub(crate) struct FlakyRegistry {
    /// Files flaky tests and retries what they owe ([`crate::flaky_file`]), made at first use.
    filer: Option<Rc<Filer>>,
    /// Whether the engine follows the changes of the fix queue.
    watching: bool,
    /// Closes the fix items of flaky tests after repeat runs ([`crate::flaky_close`]), made at
    /// first use.
    closer: Option<Rc<Closer>>,
}

impl FlakyRegistry {
    /// The filer, when it was made.
    pub(crate) fn filer(&self) -> Option<Rc<Filer>> {
        self.filer.clone()
    }

    /// Keeps `filer` as the engine's.
    pub(crate) fn set_filer(&mut self, filer: Rc<Filer>) {
        self.filer = Some(filer);
    }

    /// The closer, when it was made.
    pub(crate) fn closer(&self) -> Option<Rc<Closer>> {
        self.closer.clone()
    }

    /// Keeps `closer` as the engine's.
    pub(crate) fn set_closer(&mut self, closer: Rc<Closer>) {
        self.closer = Some(closer);
    }

    /// Marks the engine as following the fix queue; `true` when it was not before.
    pub(crate) fn start_watching(&mut self) -> bool {
        !std::mem::replace(&mut self.watching, true)
    }
}
