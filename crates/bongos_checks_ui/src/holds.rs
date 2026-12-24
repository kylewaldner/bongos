//! The row chip of a held task: "checks N", N its unsatisfied required checks (missing, failing,
//! stale or without a verdict). It is not "needs you": a held task waits on its checks, not on
//! the owner. The hold itself is the engine's (`bongos_checks::holds`); this registers the chip
//! while `task_checks.enabled` is on and removes it while it is off.

use std::rc::Rc;
use std::sync::Arc;

use bongos_checks::{ChecksHolds, TaskChecksSettings};
use bongos_work::{RowChipsRegistry, RowChipsSource};
use gpui::{App, SharedString};
use settings::{Settings as _, SettingsStore};

/// The name of the row chips source of held tasks.
pub const CHECKS_CHIPS_SOURCE: &str = "checks";

/// The row chip of a held task: "checks N", N its unsatisfied required checks. Not "needs you".
pub struct ChecksChips(pub Arc<ChecksHolds>);

impl RowChipsSource for ChecksChips {
    fn chips(&self, task_id: &str, _cx: &App) -> Vec<SharedString> {
        match self.0.unsatisfied(task_id) {
            Some(count) if count > 0 => vec![SharedString::from(format!("checks {count}"))],
            _ => Vec::new(),
        }
    }

    fn badges(&self, task_id: &str, _cx: &App) -> Vec<ui::Badge> {
        match self.0.unsatisfied(task_id) {
            Some(count) if count > 0 => vec![ui::Badge::checks(count as u64)],
            _ => Vec::new(),
        }
    }
}

struct Registered(bool);

impl gpui::Global for Registered {}

/// Registers the chips source while the setting is on, and follows the setting. Call after
/// `bongos_checks::init`, which creates the holds.
pub(crate) fn init(cx: &mut App) {
    cx.set_global(Registered(false));
    sync_registration(cx);
    cx.observe_global::<SettingsStore>(sync_registration)
        .detach();
}

fn sync_registration(cx: &mut App) {
    let enabled = TaskChecksSettings::get_global(cx).enabled;
    let Some(registered) = cx.try_global::<Registered>().map(|registered| registered.0) else {
        return;
    };
    if registered == enabled {
        return;
    }
    let Some(holds) = ChecksHolds::global(cx) else {
        return;
    };
    cx.global_mut::<Registered>().0 = enabled;
    if enabled {
        RowChipsRegistry::add_source(CHECKS_CHIPS_SOURCE, Rc::new(ChecksChips(holds)), cx);
    } else {
        RowChipsRegistry::remove_source(CHECKS_CHIPS_SOURCE, cx);
    }
}
