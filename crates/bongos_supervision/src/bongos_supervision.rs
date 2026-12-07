//! Supervision for bongos: the `supervision` settings, the landing check `heal-tiers`, which
//! refuses a change that names a healing tier the routing table does not declare, and the
//! tool-call guard of heal runs ([`heal_guard`]).

pub mod heal_guard;
mod heal_tiers;
mod supervision_settings;
pub mod test_mode;

#[cfg(test)]
mod heal_guard_tests;
#[cfg(test)]
mod heal_tiers_tests;
#[cfg(test)]
mod test_mode_tests;

use std::sync::Arc;

use bongos_project_repo::LandingChecks;
use gpui::App;
use settings::{Settings as _, SettingsStore};

pub use heal_guard::{HealGuard, register_heal_guard};
pub use heal_tiers::{HEAL_TIERS_CHECK, HealTiers, HealTree, heal_tier_problems};
pub use supervision_settings::{
    DiskFloor, HealSettings, ReviewSettings, RollSettings, SupervisionSettings, Wake, WatchSettings,
};

/// Registers the `supervision` settings, the `heal-tiers` landing check and the heal guard. The
/// check reads the routing table's path and whether supervision is on when it runs, so a settings
/// change is seen by the next one. The guard applies to every run the healer started, whatever
/// the settings say.
pub fn init(cx: &mut App) {
    install(cx);
}

/// What [`init`] does, returning the registered check.
fn install(cx: &mut App) -> HealTiers {
    SupervisionSettings::register(cx);
    let check = HealTiers::new();
    check.sync(cx);
    let observed = check.clone();
    cx.observe_global::<SettingsStore>(move |cx| observed.sync(cx))
        .detach();
    LandingChecks::register(Arc::new(check.clone()), cx);
    register_heal_guard(cx);
    check
}
