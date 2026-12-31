use std::time::Duration;

use settings::{RegisterSetting, Settings, SettingsContent};

const DEFINED: &str = "default.json defines every `supervision` setting";

/// The `supervision` settings (user level).
#[derive(Clone, Debug, PartialEq, RegisterSetting)]
pub struct SupervisionSettings {
    /// Whether supervision is on (`enabled`).
    pub enabled: bool,
    pub heal: HealSettings,
    pub watch: WatchSettings,
    pub roll: RollSettings,
}

/// The `supervision.heal` settings.
#[derive(Clone, Debug, PartialEq)]
pub struct HealSettings {
    pub enabled: bool,
    pub max_per_job: u32,
    pub same_key_limit: u32,
    pub fix_rounds: u32,
    pub timeout_minutes: u32,
    pub rerun: bool,
    pub context_limit_percent: u32,
    pub notes_path: String,
    pub notes_max_lines: u32,
    pub recurrence_runs: u32,
    pub recurrence_days: u32,
    pub triage_tier: String,
    pub fix_tier: String,
    /// Whether the heal coordinator may stop a try that overran (`heal.overrun_cancel`).
    pub overrun_cancel: bool,
    pub review: ReviewSettings,
}

/// The `supervision.heal.review` settings.
#[derive(Clone, Debug, PartialEq)]
pub struct ReviewSettings {
    pub rounds: u32,
    pub tier: String,
}

/// Which alerts wake a person (`supervision.watch.wake`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wake {
    Alerts,
    /// A person is told once per finished job; alerts to them are only recorded.
    Jobs,
    /// Nobody is told; alerts to a person are only recorded.
    Never,
}

impl Wake {
    /// The wake policy `text` names; anything but `jobs` or `never` is `alerts`.
    pub fn parse(text: &str) -> Self {
        let text = text.trim();
        if text.eq_ignore_ascii_case("never") {
            Wake::Never
        } else if text.eq_ignore_ascii_case("jobs") {
            Wake::Jobs
        } else {
            Wake::Alerts
        }
    }
}

/// The `supervision.watch.disk_floor` settings: a disk with less free space than either bound
/// raises an alert.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DiskFloor {
    pub min_bytes: u64,
    pub min_percent: u32,
}

/// The `supervision.watch` settings.
#[derive(Clone, Debug, PartialEq)]
pub struct WatchSettings {
    pub interval: Duration,
    pub stall_minutes: u64,
    pub heartbeat_minutes: u64,
    pub disk_floor: DiskFloor,
    pub disk_rearm_percent: u32,
    pub repeat_minutes: u64,
    pub wake: Wake,
    pub debounce: Duration,
    pub linger_minutes: u64,
    pub script: Duration,
    pub host_restarts_per_hour: u32,
    pub alert_retention_days: u64,
    pub stuck_hold_hours: u64,
    pub starved_minutes: u64,
    pub estimate_history: u64,
    pub estimate_min_jobs: u64,
    pub estimate_margin_percent: u64,
    pub overrun_cold_minutes: u64,
    pub overrun_extend_factor: u64,
    pub overrun_wait_extra: u64,
    pub overrun_silence_minutes: u64,
    pub overrun_stale_minutes: u64,
    pub overrun_limit_guard_minutes: u64,
}

/// The two values the pass thresholds take from outside `supervision.watch`:
/// `lanes.host.handover_timeout_seconds` and `unattended_runs.wait.long_hours`.
/// The default is `(0, 0)`, for callers that do not judge handover or long waits.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WatchContext {
    pub handover_timeout_seconds: u64,
    pub long_hours: u64,
}

impl WatchContext {
    /// Reads both values from the settings, once; a setting that is not registered reads as 0.
    pub fn from_app(cx: &gpui::App) -> Self {
        Self {
            handover_timeout_seconds: bongos_lanes::LanesSettings::try_get(cx)
                .map_or(0, |lanes| lanes.host.handover_timeout.as_secs()),
            long_hours: bongos_unattended::UnattendedRunsSettings::try_get(cx).map_or(0, |runs| {
                u64::try_from(runs.waits.long.num_hours().max(0)).unwrap_or(0)
            }),
        }
    }
}

impl WatchSettings {
    /// The pass thresholds these settings give over the built-in defaults, with the values of
    /// `context`. Every caller takes its thresholds from here, so one place reads the settings.
    pub fn thresholds(&self, context: WatchContext) -> bongos_supervision_model::pass::Thresholds {
        bongos_supervision_model::pass::Thresholds {
            stall_minutes: self.stall_minutes,
            heartbeat_minutes: self.heartbeat_minutes,
            repeat_minutes: self.repeat_minutes,
            debounce_seconds: self.debounce.as_secs(),
            linger_minutes: self.linger_minutes,
            long_hours: context.long_hours,
            stuck_hold_hours: self.stuck_hold_hours,
            starved_minutes: self.starved_minutes,
            overrun_cold_minutes: self.overrun_cold_minutes,
            overrun_extend_factor: self.overrun_extend_factor,
            overrun_wait_extra: self.overrun_wait_extra,
            overrun_silence_minutes: self.overrun_silence_minutes,
            overrun_stale_minutes: self.overrun_stale_minutes,
            overrun_limit_guard_minutes: self.overrun_limit_guard_minutes,
            stall_enabled: true,
            disk_min_bytes: self.disk_floor.min_bytes,
            disk_min_percent: u64::from(self.disk_floor.min_percent),
            disk_rearm_percent: u64::from(self.disk_rearm_percent),
            interval_seconds: self.interval.as_secs(),
            handover_timeout_seconds: context.handover_timeout_seconds,
        }
    }

    /// The estimate parameters `watch.estimate_*` give.
    pub fn estimate_params(&self) -> bongos_supervision_model::estimate::EstimateParams {
        bongos_supervision_model::estimate::EstimateParams {
            history: self.estimate_history as usize,
            min_jobs: self.estimate_min_jobs as usize,
            margin_percent: self.estimate_margin_percent,
        }
    }
}

/// The `supervision.roll` settings.
#[derive(Clone, Debug, PartialEq)]
pub struct RollSettings {
    pub canary_jobs: u32,
    pub automatic: bool,
}

impl Settings for SupervisionSettings {
    fn from_settings(content: &SettingsContent) -> Self {
        let supervision = content.supervision.clone().expect(DEFINED);
        let heal = supervision.heal.expect(DEFINED);
        let review = heal.review.expect(DEFINED);
        let watch = supervision.watch.expect(DEFINED);
        let floor = watch.disk_floor.expect(DEFINED);
        let roll = supervision.roll.expect(DEFINED);
        Self {
            enabled: supervision.enabled.expect(DEFINED),
            heal: HealSettings {
                enabled: heal.enabled.expect(DEFINED),
                max_per_job: heal.max_per_job.expect(DEFINED),
                same_key_limit: heal.same_key_limit.expect(DEFINED),
                fix_rounds: heal.fix_rounds.expect(DEFINED),
                timeout_minutes: heal.timeout_minutes.expect(DEFINED),
                rerun: heal.rerun.expect(DEFINED),
                context_limit_percent: heal.context_limit_percent.expect(DEFINED),
                notes_path: heal.notes_path.expect(DEFINED),
                notes_max_lines: heal.notes_max_lines.expect(DEFINED),
                recurrence_runs: heal.recurrence_runs.expect(DEFINED),
                recurrence_days: heal.recurrence_days.expect(DEFINED),
                triage_tier: heal.triage_tier.expect(DEFINED),
                fix_tier: heal.fix_tier.expect(DEFINED),
                overrun_cancel: heal.overrun_cancel.expect(DEFINED),
                review: ReviewSettings {
                    rounds: review.rounds.expect(DEFINED),
                    tier: review.tier.expect(DEFINED),
                },
            },
            watch: WatchSettings {
                interval: Duration::from_secs(watch.interval_seconds.expect(DEFINED).max(1)),
                stall_minutes: watch.stall_minutes.expect(DEFINED),
                heartbeat_minutes: watch.heartbeat_minutes.expect(DEFINED),
                disk_floor: DiskFloor {
                    min_bytes: floor.min_bytes.expect(DEFINED),
                    min_percent: floor.min_percent.expect(DEFINED),
                },
                disk_rearm_percent: watch.disk_rearm_percent.expect(DEFINED),
                repeat_minutes: watch.repeat_minutes.expect(DEFINED),
                wake: Wake::parse(&watch.wake.expect(DEFINED)),
                debounce: Duration::from_secs(watch.debounce_seconds.expect(DEFINED)),
                linger_minutes: watch.linger_minutes.expect(DEFINED),
                script: Duration::from_secs(watch.script_seconds.expect(DEFINED)),
                host_restarts_per_hour: watch.host_restarts_per_hour.expect(DEFINED),
                alert_retention_days: watch.alert_retention_days.expect(DEFINED),
                stuck_hold_hours: watch.stuck_hold_hours.expect(DEFINED),
                starved_minutes: watch.starved_minutes.expect(DEFINED),
                estimate_history: watch.estimate_history.expect(DEFINED),
                estimate_min_jobs: watch.estimate_min_jobs.expect(DEFINED),
                estimate_margin_percent: watch.estimate_margin_percent.expect(DEFINED),
                overrun_cold_minutes: watch.overrun_cold_minutes.expect(DEFINED),
                overrun_extend_factor: watch.overrun_extend_factor.expect(DEFINED),
                overrun_wait_extra: watch.overrun_wait_extra.expect(DEFINED),
                overrun_silence_minutes: watch.overrun_silence_minutes.expect(DEFINED),
                overrun_stale_minutes: watch.overrun_stale_minutes.expect(DEFINED),
                overrun_limit_guard_minutes: watch.overrun_limit_guard_minutes.expect(DEFINED),
            },
            roll: RollSettings {
                canary_jobs: roll.canary_jobs.expect(DEFINED),
                automatic: roll.automatic.expect(DEFINED),
            },
        }
    }
}
