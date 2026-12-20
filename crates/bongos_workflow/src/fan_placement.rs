//! The spread limit of the project's hosted settings, held where workflow validation can read it
//! without depending on the hosted crates. The hosted file's reader sets it; the validation
//! context carries it.

use std::sync::RwLock;

pub use bongos_workflow_model::SpreadLimit;

static SPREAD_LIMIT: RwLock<Option<SpreadLimit>> = RwLock::new(None);

/// Sets the widest spread fan-out a definition may declare; `None` lifts the limit.
pub fn set_spread_limit(limit: Option<SpreadLimit>) {
    let mut held = SPREAD_LIMIT
        .write()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    *held = limit;
}

/// The widest spread fan-out a definition may declare, when there is a limit.
pub fn spread_limit() -> Option<SpreadLimit> {
    SPREAD_LIMIT
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .clone()
}
