//! `WatchSettings::thresholds` gives what the per-caller copies of the threshold computation gave.

use std::time::Duration;

use bongos_supervision_model::pass::Thresholds;
use gpui::TestAppContext;
use settings::{Settings as _, SettingsStore};

use crate::SupervisionSettings;
use crate::supervision_settings::{DiskFloor, WatchContext, WatchSettings};

/// The computation as the callers each carried it.
fn reference(watch: &WatchSettings, handover_timeout_seconds: u64, long_hours: u64) -> Thresholds {
    Thresholds {
        stall_minutes: watch.stall_minutes,
        heartbeat_minutes: watch.heartbeat_minutes,
        repeat_minutes: watch.repeat_minutes,
        debounce_seconds: watch.debounce.as_secs(),
        linger_minutes: watch.linger_minutes,
        long_hours,
        stuck_hold_hours: watch.stuck_hold_hours,
        starved_minutes: watch.starved_minutes,
        overrun_cold_minutes: watch.overrun_cold_minutes,
        overrun_extend_factor: watch.overrun_extend_factor,
        overrun_wait_extra: watch.overrun_wait_extra,
        overrun_silence_minutes: watch.overrun_silence_minutes,
        overrun_stale_minutes: watch.overrun_stale_minutes,
        overrun_limit_guard_minutes: watch.overrun_limit_guard_minutes,
        stall_enabled: true,
        disk_min_bytes: watch.disk_floor.min_bytes,
        disk_min_percent: u64::from(watch.disk_floor.min_percent),
        disk_rearm_percent: u64::from(watch.disk_rearm_percent),
        interval_seconds: watch.interval.as_secs(),
        handover_timeout_seconds,
    }
}

fn default_watch(cx: &mut TestAppContext) -> WatchSettings {
    cx.update(|cx| {
        let store = SettingsStore::new(cx, &settings::default_settings());
        SupervisionSettings::from_settings(store.raw_default_settings()).watch
    })
}

#[gpui::test]
fn the_default_settings_give_the_reference_thresholds(cx: &mut TestAppContext) {
    let watch = default_watch(cx);
    let context = WatchContext {
        handover_timeout_seconds: 90,
        long_hours: 4,
    };
    assert_eq!(watch.thresholds(context), reference(&watch, 90, 4));
}

#[gpui::test]
fn a_full_override_gives_the_reference_thresholds(cx: &mut TestAppContext) {
    let mut watch = default_watch(cx);
    watch.interval = Duration::from_secs(7);
    watch.stall_minutes = 11;
    watch.heartbeat_minutes = 12;
    watch.disk_floor = DiskFloor {
        min_bytes: 13,
        min_percent: 14,
    };
    watch.disk_rearm_percent = 15;
    watch.repeat_minutes = 16;
    watch.debounce = Duration::from_secs(17);
    watch.linger_minutes = 18;
    watch.stuck_hold_hours = 19;
    watch.starved_minutes = 20;
    watch.overrun_cold_minutes = 21;
    watch.overrun_extend_factor = 22;
    watch.overrun_wait_extra = 23;
    watch.overrun_silence_minutes = 24;
    watch.overrun_stale_minutes = 25;
    watch.overrun_limit_guard_minutes = 26;
    let context = WatchContext {
        handover_timeout_seconds: 27,
        long_hours: 28,
    };
    let thresholds = watch.thresholds(context);
    assert_eq!(thresholds, reference(&watch, 27, 28));
    assert_eq!(thresholds.handover_timeout_seconds, 27);
    assert_eq!(thresholds.long_hours, 28);
    assert_eq!(thresholds.overrun_limit_guard_minutes, 26);
}

#[gpui::test]
fn the_zero_context_gives_the_zero_reference(cx: &mut TestAppContext) {
    let watch = default_watch(cx);
    assert_eq!(
        WatchContext::default(),
        WatchContext {
            handover_timeout_seconds: 0,
            long_hours: 0,
        }
    );
    assert_eq!(
        watch.thresholds(WatchContext::default()),
        reference(&watch, 0, 0)
    );
}
