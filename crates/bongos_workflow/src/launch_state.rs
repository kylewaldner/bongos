//! What the engine's wiring holds for the launch of a node: the launch seam of Claude nodes, the
//! engine-only secrets, the validator of the nodes' `needs` and the widest spread fan-out. Each
//! slot is read where it is used, with no lock held across a callback, so a value set while nodes
//! start is seen by the next start.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, RwLock};

use bongos_workflow_model::SpreadLimit;

use crate::NeedsValidator;
use crate::definitions::NeedsJudge;
use crate::extensions::EngineWiring;
use crate::launch_extras::NodeLaunchExtras;

/// The launch values the engine's wiring holds.
#[derive(Default)]
pub struct LaunchState {
    extras: Mutex<Option<Arc<dyn NodeLaunchExtras>>>,
    engine_only: RwLock<BTreeSet<String>>,
    needs_validator: Mutex<Option<NeedsValidator>>,
    spread_limit: RwLock<Option<SpreadLimit>>,
}

impl EngineWiring {
    /// Installs the launch seam of Claude nodes. Replaces an earlier one.
    pub fn set_node_launch_extras(&self, extras: impl NodeLaunchExtras + 'static) {
        *self
            .launch
            .extras
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = Some(Arc::new(extras));
    }

    /// Removes the launch seam.
    pub fn clear_node_launch_extras(&self) {
        *self
            .launch
            .extras
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = None;
    }

    /// The launch seam, when one is set.
    pub(crate) fn node_launch_extras(&self) -> Option<Arc<dyn NodeLaunchExtras>> {
        self.launch
            .extras
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone()
    }

    /// Sets the declared engine-only secrets a `wait` node refuses in `with.env`, besides the
    /// fixed ones; an empty name is ignored. A later call replaces the earlier names.
    pub fn set_engine_only_secrets(&self, names: impl IntoIterator<Item = String>) {
        *self
            .launch
            .engine_only
            .write()
            .unwrap_or_else(|poison| poison.into_inner()) =
            names.into_iter().filter(|name| !name.is_empty()).collect();
    }

    /// Whether `name` is a variable only the engine may hold: a declared engine-only secret or
    /// one of the fixed names.
    pub fn is_engine_only_secret(&self, name: &str) -> bool {
        crate::builtin_run::is_fixed_engine_only(name)
            || self
                .launch
                .engine_only
                .read()
                .unwrap_or_else(|poison| poison.into_inner())
                .contains(name)
    }

    /// Judges every node's `needs` with `validator` from now on.
    pub fn set_needs_validator(&self, validator: NeedsValidator) {
        *self
            .launch
            .needs_validator
            .lock()
            .unwrap_or_else(|poison| poison.into_inner()) = Some(validator);
    }

    /// The validator of the nodes' `needs`; `None` while nothing reads them.
    pub fn needs_validator(&self) -> Option<NeedsValidator> {
        *self
            .launch
            .needs_validator
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    /// The judge of the nodes' `needs` this wiring has now.
    pub fn needs_judge(&self) -> NeedsJudge {
        NeedsJudge::Exactly(self.needs_validator())
    }

    /// Sets the widest spread fan-out a definition may declare; `None` lifts the limit.
    pub fn set_spread_limit(&self, limit: Option<SpreadLimit>) {
        *self
            .launch
            .spread_limit
            .write()
            .unwrap_or_else(|poison| poison.into_inner()) = limit;
    }

    /// The widest spread fan-out a definition may declare, when there is a limit.
    pub fn spread_limit(&self) -> Option<SpreadLimit> {
        self.launch
            .spread_limit
            .read()
            .unwrap_or_else(|poison| poison.into_inner())
            .clone()
    }
}
