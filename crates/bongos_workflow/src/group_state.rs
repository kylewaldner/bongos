//! What the engine's wiring holds for the group built-ins: the source of the landing checks of
//! `land-group` and the reader of the steps' remote records of `group-finish-guard`. Each slot is
//! read where it is used, with no lock held across a callback, so a value set while nodes start is
//! seen by the next start.

use std::sync::RwLock;

use crate::builtin_group_guard::StepResults;
use crate::builtin_land_group::ChecksSource;
use crate::extensions::EngineWiring;

/// The group values the engine's wiring holds; both are unset (`None`) until the app sets them.
#[derive(Default)]
pub struct GroupState {
    checks_source: RwLock<Option<ChecksSource>>,
    step_results: RwLock<Option<StepResults>>,
}

impl EngineWiring {
    /// Makes the registered `land-group` node choose each leaf's landing checks through
    /// `source`. Replaces an earlier one.
    pub fn set_checks_source(&self, source: ChecksSource) {
        *self
            .group
            .checks_source
            .write()
            .unwrap_or_else(|poison| poison.into_inner()) = Some(source);
    }

    /// The landing checks source, when one is set; none set runs no checks.
    pub fn checks_source(&self) -> Option<ChecksSource> {
        self.group
            .checks_source
            .read()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone()
    }

    /// Makes the registered `group-finish-guard` read its steps' remote records through
    /// `results`. Replaces an earlier one.
    pub fn set_step_results(&self, results: StepResults) {
        *self
            .group
            .step_results
            .write()
            .unwrap_or_else(|poison| poison.into_inner()) = Some(results);
    }

    /// The step results reader, when one is set; none set fails a read under a remote authority.
    pub fn step_results(&self) -> Option<StepResults> {
        self.group
            .step_results
            .read()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone()
    }
}
