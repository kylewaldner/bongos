//! Supervision for bongos: the `supervision` settings, the landing check `heal-tiers` (which
//! refuses a change that names a healing tier the routing table does not declare), the
//! tool-call guard of heal runs ([`heal_guard`]), the `watchers/` definition folder and the
//! watcher host, which runs the watchers over the writer's snapshot in a process of its own
//! (`bongos --watcher-host <project id>`).

pub mod heal_guard;
mod heal_tiers;
mod supervision_settings;
pub mod test_mode;
pub mod watcher_folder;
pub mod watcher_host;
pub mod watcher_reader;
pub mod watcher_scripts;

#[cfg(test)]
mod heal_guard_tests;
#[cfg(test)]
mod heal_tiers_tests;
#[cfg(test)]
mod perf_tests;
#[cfg(test)]
mod test_mode_tests;
#[cfg(test)]
mod watcher_host_tests;

use std::sync::Arc;

use bongos_project_repo::{DefinitionFolders, LandingChecks};
use gpui::App;
use settings::{Settings as _, SettingsStore};

pub use bongos_supervision_model;
pub use heal_guard::{HealGuard, register_heal_guard};
pub use heal_tiers::{HEAL_TIERS_CHECK, HealTiers, HealTree, heal_tier_problems};
pub use supervision_settings::{
    DiskFloor, HealSettings, ReviewSettings, RollSettings, SupervisionSettings, Wake, WatchSettings,
};

/// Registers the `supervision` settings, the `heal-tiers` landing check, the `watchers`
/// definition folder and the heal guard. The check reads the routing table's path and whether
/// supervision is on when it runs, so a settings change is seen by the next one. The guard
/// applies to every run the healer started, whatever the settings say.
pub fn init(cx: &mut App) {
    install(cx);
}

/// What [`init`] does, returning the registered check.
fn install(cx: &mut App) -> HealTiers {
    SupervisionSettings::register(cx);
    DefinitionFolders::register(
        watcher_folder::WATCHERS_FOLDER,
        watcher_folder::validate_folder,
        cx,
    );
    let check = HealTiers::new();
    check.sync(cx);
    let observed = check.clone();
    cx.observe_global::<SettingsStore>(move |cx| observed.sync(cx))
        .detach();
    LandingChecks::register(Arc::new(check.clone()), cx);
    register_heal_guard(cx);
    check
}

/// The pass thresholds the `supervision.watch` settings give, over the built-in defaults;
/// `handover_timeout_seconds` is `lanes.host.handover_timeout_seconds` and `long_hours`
/// `unattended_runs.wait.long_hours`, which the caller reads.
pub fn watch_thresholds(
    watch: &WatchSettings,
    handover_timeout_seconds: u64,
    long_hours: u64,
) -> bongos_supervision_model::pass::Thresholds {
    bongos_supervision_model::pass::Thresholds {
        stall_minutes: watch.stall_minutes,
        heartbeat_minutes: watch.heartbeat_minutes,
        repeat_minutes: watch.repeat_minutes,
        debounce_seconds: watch.debounce.as_secs(),
        linger_minutes: watch.linger_minutes,
        long_hours,
        disk_min_bytes: watch.disk_floor.min_bytes,
        disk_min_percent: u64::from(watch.disk_floor.min_percent),
        disk_rearm_percent: u64::from(watch.disk_rearm_percent),
        interval_seconds: watch.interval.as_secs(),
        handover_timeout_seconds,
    }
}
