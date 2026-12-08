use std::time::Duration;

use bongos_unattended_model::usage::UsageSchedule;
use bongos_unattended_model::waits::WaitSettings;
use settings::{RegisterSetting, Settings, SettingsContent};

const DEFINED: &str = "default.json defines every `unattended_runs` setting";

/// The `unattended_runs` settings (user level). No path, drive, model, price, slot count or
/// threshold of any one machine or project is a default.
#[derive(Clone, Debug, PartialEq, RegisterSetting)]
pub struct UnattendedRunsSettings {
    /// Whether unattended runs are on.
    pub enabled: bool,
    /// The user default of whether a run is unattended (`runs_unattended`), under a project's
    /// `runs.unattended`.
    pub runs_unattended: bool,
    /// How long between checks of whether a wait has cleared (`wait.recheck_seconds`).
    pub recheck: Duration,
    /// How many cleanups run before a disk below its floor asks a person (`wait.cleanup_tries`).
    pub cleanup_tries: u32,
    /// How a run waits on a usage limit (`wait.usage_*` and `wait.max_resumes`).
    pub usage: UsageSchedule,
    /// When a waiting run lets all its pools go, and when a wait is long
    /// (`wait.hold_limit_minutes`, `wait.long_hours`).
    pub waits: WaitSettings,
    /// Which model tier a step runs on (`routing.*`).
    pub routing: RoutingSettings,
    /// How many prerequisites one node may report before its wait cannot arrive
    /// (`unattended.max_prereq_reports`).
    pub max_prereq_reports: u32,
    /// Whether a judge reads a run's success end after its checks passed, for a workflow that
    /// does not say (`judge`).
    pub judge: bool,
    /// How many lines of text events from the end of a run the judge reads
    /// (`judge_tail_lines`).
    pub judge_tail_lines: u32,
    /// The patterns that mark text as a secret, added to the project repository's own
    /// (`unattended.secret_patterns`).
    pub secret_patterns: Vec<String>,
    /// Days a ledger refusal row is kept before it is only counted
    /// (`ledger.refusal_retention_days`).
    pub ledger_refusal_retention_days: u64,
    /// Seconds between samples of the machine while a lane is live (`ledger.sample_seconds`).
    pub ledger_sample_seconds: u64,
    /// Days a sample is kept (`ledger.sample_retention_days`).
    pub ledger_sample_retention_days: u64,
    /// Minutes after a start before the throughput report is offered
    /// (`ledger.throughput_offer_minutes`).
    pub ledger_throughput_offer_minutes: u64,
    /// The work kinds the throughput report counts; empty is all (`ledger.throughput_kinds`).
    pub ledger_throughput_kinds: Vec<String>,
    /// The scripts added to each sample (`ledger.samplers`).
    pub ledger_samplers: Vec<SamplerSetting>,
}

/// A script a project adds to each sample of the machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SamplerSetting {
    pub name: String,
    pub run: String,
}

/// The `unattended_runs.routing` settings.
#[derive(Clone, Debug, PartialEq)]
pub struct RoutingSettings {
    /// The routing table's path in the project (`routing.table`).
    pub table: String,
    /// The heaviest tier a step may use (`routing.ceiling`); `None` is the heaviest declared.
    pub ceiling: Option<String>,
    /// Whether a failed round moves the next try up a tier (`routing.escalate`).
    pub escalate: Option<bool>,
}

/// `seconds` as a duration of the usage schedule.
fn seconds(seconds: u64) -> chrono::Duration {
    chrono::Duration::seconds(i64::try_from(seconds).unwrap_or(i64::MAX / 1_000_000))
}

impl Settings for UnattendedRunsSettings {
    fn from_settings(content: &SettingsContent) -> Self {
        let unattended = content.unattended_runs.clone().expect(DEFINED);
        let wait = unattended.wait.expect(DEFINED);
        let minutes = |minutes: u64| seconds(minutes.saturating_mul(60));
        let ledger = unattended.ledger.clone().expect(DEFINED);
        Self {
            enabled: unattended.enabled.expect(DEFINED),
            runs_unattended: unattended.runs_unattended.expect(DEFINED),
            recheck: Duration::from_secs(wait.recheck_seconds.expect(DEFINED).max(1)),
            cleanup_tries: wait.cleanup_tries.expect(DEFINED),
            usage: UsageSchedule {
                margin: seconds(wait.usage_margin_seconds.expect(DEFINED)),
                retry: minutes(wait.usage_retry_minutes.expect(DEFINED).max(1)),
                chunk: minutes(wait.usage_chunk_minutes.expect(DEFINED).max(1)),
                max_resumes: wait.max_resumes.expect(DEFINED),
                ceiling: seconds(
                    wait.usage_ceiling_hours
                        .expect(DEFINED)
                        .saturating_mul(3600),
                ),
            },
            waits: WaitSettings {
                hold_limit: minutes(wait.hold_limit_minutes.expect(DEFINED)),
                long: seconds(wait.long_hours.expect(DEFINED).saturating_mul(3600)),
            },
            routing: {
                let routing = unattended.routing.expect(DEFINED);
                RoutingSettings {
                    table: routing.table.expect(DEFINED),
                    ceiling: routing.ceiling,
                    escalate: routing.escalate,
                }
            },
            max_prereq_reports: unattended
                .unattended
                .as_ref()
                .and_then(|unattended| unattended.max_prereq_reports)
                .unwrap_or(crate::prereq_waits::DEFAULT_MAX_REPORTS),
            judge: unattended.judge.expect(DEFINED),
            judge_tail_lines: unattended.judge_tail_lines.expect(DEFINED),
            secret_patterns: unattended
                .unattended
                .and_then(|unattended| unattended.secret_patterns)
                .unwrap_or_default(),
            ledger_refusal_retention_days: ledger.refusal_retention_days.expect(DEFINED),
            ledger_sample_seconds: ledger.sample_seconds.expect(DEFINED).max(1),
            ledger_sample_retention_days: ledger.sample_retention_days.expect(DEFINED),
            ledger_throughput_offer_minutes: ledger.throughput_offer_minutes.expect(DEFINED),
            ledger_throughput_kinds: ledger.throughput_kinds.unwrap_or_default(),
            ledger_samplers: ledger
                .samplers
                .unwrap_or_default()
                .into_iter()
                .map(|sampler| SamplerSetting {
                    name: sampler.name,
                    run: sampler.run,
                })
                .collect(),
        }
    }
}

impl UnattendedRunsSettings {
    /// The settings environment rechecks step by.
    pub fn env(&self) -> bongos_unattended_model::env::EnvSettings {
        bongos_unattended_model::env::EnvSettings {
            recheck: chrono::Duration::from_std(self.recheck)
                .unwrap_or_else(|_| chrono::Duration::seconds(60)),
            cleanup_tries: self.cleanup_tries,
            network_retry: self.usage.retry,
        }
    }
}
