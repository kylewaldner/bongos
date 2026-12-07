//! The sampler and the throughput offer: two timers of the [`UnattendedParticipant`] that run
//! only in the process holding a project's writer and stop at a handover's drain.
//!
//! While any lane is live (the dispatcher record has a live host and a lane is not stopped), every
//! `ledger.sample_seconds` the sampler writes a `sample/<at>` row: the machine's load, memory,
//! swap and I/O, the free bytes of every named location, and the first output line of each
//! `[[ledger.samplers]]` script (cut off after [`SCRIPT_CAP`]). Once a day the rows older than
//! `ledger.sample_retention_days` are deleted; the exporter writes the samples as daily summaries
//! only. The offer notices the throughput report once, `ledger.throughput_offer_minutes` after a
//! dispatcher starts on a lane-table commit not offered before, or after every lane's job took a
//! new definition commit.
//!
//! Everything the timers read of the machine and the clock goes through [`SampleSources`], so
//! tests run them on a fake clock.

use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::time::Duration;

use bongos_lanes::{
    DISPATCHER_KEY, DispatcherRecord, LANES_NAMESPACE, LanesHost as _, ProjectLanesHost,
};
use bongos_unattended_model::ledger::{ExtraSample, FreeSpace, SampleRow};
use bongos_unattended_model::throughput::{OfferWatch, offer_candidates};
use chrono::{DateTime, SecondsFormat, Utc};
use futures::future::{Either, select};
use gpui::{App, AppContext as _, Global, Task};
use settings::Settings as _;
use util::command::{Stdio, new_command};

use crate::UnattendedRunsSettings;
use crate::ledger::Ledger;
use crate::unattended_settings::SamplerSetting;

/// How long a sampler script may run.
pub const SCRIPT_CAP: Duration = Duration::from_secs(10);

/// How often the offer timer looks at the commits.
pub const OFFER_POLL: Duration = Duration::from_secs(60);

/// What is read of the machine at one sample.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct MachineReading {
    pub load1: f64,
    pub mem_available: u64,
    /// Percent of memory in use.
    pub mem_pressure: f64,
    pub swap_used: u64,
    pub io_read: u64,
    pub io_write: u64,
}

/// What the timers read: the clock, the machine, the project's state and the scripts.
pub trait SampleSources {
    fn now(&self) -> DateTime<Utc>;
    fn machine(&self) -> MachineReading;
    fn free_bytes(&self, path: &Path) -> Option<u64>;
    /// The ledger of `project`, where this process holds its writer.
    fn ledger(&self, project: &str, cx: &App) -> Option<Ledger>;
    /// The named places whose free space is sampled.
    fn locations(&self, project: &str, cx: &App) -> Vec<(String, PathBuf)>;
    /// Whether any lane of `project` is live.
    fn lanes_live(&self, project: &str, cx: &App) -> bool;
    /// The lane-table commit the dispatcher of `project` runs on.
    fn table_commit(&self, project: &str, cx: &App) -> Option<String>;
    /// The definition commit of the job each working lane holds.
    fn definition_commits(&self, project: &str, cx: &App) -> Vec<Option<String>>;
    /// The first output line of `sampler`, cut off after [`SCRIPT_CAP`].
    fn run_sampler(&self, sampler: &SamplerSetting, cx: &mut App) -> Task<Option<String>>;
    /// Tells a person.
    fn notify(&self, title: &str, body: &str, cx: &mut App);
}

#[derive(Clone)]
struct Installed(Rc<dyn SampleSources>);

impl Global for Installed {}

/// Replaces the sources of this process (a test's fakes).
pub fn install(sources: Rc<dyn SampleSources>, cx: &mut App) {
    cx.set_global(Installed(sources));
}

fn sources(cx: &App) -> Rc<dyn SampleSources> {
    cx.try_global::<Installed>()
        .map(|installed| installed.0.clone())
        .unwrap_or_else(|| Rc::new(SystemSampleSources))
}

/// The machine, the clock and the project state of this process.
pub struct SystemSampleSources;

fn first_line(text: &str) -> Option<String> {
    text.lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(|line| line.chars().take(200).collect())
}

impl SampleSources for SystemSampleSources {
    fn now(&self) -> DateTime<Utc> {
        Utc::now()
    }

    fn machine(&self) -> MachineReading {
        let mut system = sysinfo::System::new();
        system.refresh_memory();
        let total = system.total_memory();
        let available = system.available_memory();
        let disks = sysinfo::Disks::new_with_refreshed_list();
        let (mut read, mut written) = (0u64, 0u64);
        for disk in disks.list() {
            let usage = disk.usage();
            read += usage.total_read_bytes;
            written += usage.total_written_bytes;
        }
        MachineReading {
            load1: sysinfo::System::load_average().one,
            mem_available: available,
            mem_pressure: if total > 0 {
                100.0 * total.saturating_sub(available) as f64 / total as f64
            } else {
                0.0
            },
            swap_used: system.used_swap(),
            io_read: read,
            io_write: written,
        }
    }

    fn free_bytes(&self, path: &Path) -> Option<u64> {
        bongos_project_profile::machine_facts::fake_free_bytes()
            .or_else(|| bongos_workflow::worktrees::disk_free_bytes(path))
    }

    fn ledger(&self, project: &str, cx: &App) -> Option<Ledger> {
        crate::ledger::ledger_of(project, cx)
    }

    fn locations(&self, project: &str, cx: &App) -> Vec<(String, PathBuf)> {
        let mut out: Vec<(String, PathBuf)> = Vec::new();
        if let Some(profiles) = bongos_project_profile::ProjectProfiles::try_global(cx) {
            out.extend(profiles.sample_locations(project));
        }
        if let Some(repo) = crate::engine_waits::repo_of(project, cx) {
            let root = repo.location().files.clone();
            if !out.iter().any(|(_, path)| *path == root) {
                out.push(("project".to_string(), root));
            }
        }
        out
    }

    fn lanes_live(&self, project: &str, cx: &App) -> bool {
        let Some(repo) = crate::engine_waits::repo_of(project, cx) else {
            return false;
        };
        let Some(state) = repo.state() else {
            return false;
        };
        let record = state.read(|read| {
            Ok(read
                .kv(LANES_NAMESPACE)
                .get(DISPATCHER_KEY)?
                .and_then(|value| value.try_into::<DispatcherRecord>().ok()))
        });
        let Ok(Some(record)) = record else {
            return false;
        };
        if record.ended.is_some() || !ProjectLanesHost::new(repo.clone()).host_live(&record.host) {
            return false;
        }
        state
            .read(bongos_lanes::read_state)
            .map(|lanes| {
                lanes
                    .lanes
                    .values()
                    .any(|lane| lane.state != bongos_lanes_model::LaneState::Stopped)
            })
            .unwrap_or(false)
    }

    fn table_commit(&self, project: &str, cx: &App) -> Option<String> {
        let repo = crate::engine_waits::repo_of(project, cx)?;
        let state = repo.state()?;
        let record = state
            .read(|read| {
                Ok(read
                    .kv(LANES_NAMESPACE)
                    .get(DISPATCHER_KEY)?
                    .and_then(|value| value.try_into::<DispatcherRecord>().ok()))
            })
            .ok()??;
        record.table_commit.filter(|_| record.ended.is_none())
    }

    fn definition_commits(&self, project: &str, cx: &App) -> Vec<Option<String>> {
        let Some(repo) = crate::engine_waits::repo_of(project, cx) else {
            return Vec::new();
        };
        let Some(state) = repo.state() else {
            return Vec::new();
        };
        state
            .read(bongos_lanes::read_state)
            .map(|lanes| {
                lanes
                    .lanes
                    .values()
                    .filter_map(|lane| lane.job.as_ref())
                    .map(|job| job.definition_commit.clone())
                    .collect()
            })
            .unwrap_or_default()
    }

    fn run_sampler(&self, sampler: &SamplerSetting, cx: &mut App) -> Task<Option<String>> {
        let run = sampler.run.clone();
        let name = sampler.name.clone();
        let executor = cx.background_executor().clone();
        let mut command = new_command("sh");
        command
            .arg("-c")
            .arg(&run)
            .stdin(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true);
        cx.background_spawn(async move {
            let output = Box::pin(async move { command.output().await });
            match select(output, Box::pin(executor.timer(SCRIPT_CAP))).await {
                Either::Left((Ok(output), _)) => {
                    first_line(&String::from_utf8_lossy(&output.stdout))
                }
                Either::Left((Err(error), _)) => {
                    log::warn!("ledger: sampler {name} did not run: {error}");
                    None
                }
                // Dropping the run drops the child, which `kill_on_drop` stops.
                Either::Right(_) => {
                    log::warn!("ledger: sampler {name} ran past its cap and was stopped");
                    None
                }
            }
        })
    }

    fn notify(&self, title: &str, body: &str, cx: &mut App) {
        crate::wait_keeping::tell(title, body, cx);
    }
}

fn time_text(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(SecondsFormat::Millis, true)
}

/// What one tick of the sampler decided.
struct Plan {
    ledger: Ledger,
    now: DateTime<Utc>,
    live: bool,
    machine: MachineReading,
    free: Vec<FreeSpace>,
    scripts: Vec<(String, Task<Option<String>>)>,
    retention_days: u64,
}

fn plan(project: &str, cx: &mut App) -> Option<Plan> {
    if !crate::is_enabled(cx) {
        return None;
    }
    let sources = sources(cx);
    let ledger = sources.ledger(project, cx)?;
    let settings = UnattendedRunsSettings::get_global(cx).clone();
    let live = sources.lanes_live(project, cx);
    let (machine, free, scripts) = if live {
        let free = sources
            .locations(project, cx)
            .into_iter()
            .filter_map(|(location, path)| {
                sources
                    .free_bytes(&path)
                    .map(|bytes| FreeSpace { location, bytes })
            })
            .collect();
        let scripts = settings
            .ledger_samplers
            .iter()
            .map(|sampler| (sampler.name.clone(), sources.run_sampler(sampler, cx)))
            .collect();
        (sources.machine(), free, scripts)
    } else {
        (MachineReading::default(), Vec::new(), Vec::new())
    };
    Some(Plan {
        ledger,
        now: sources.now(),
        live,
        machine,
        free,
        scripts,
        retention_days: settings.ledger_sample_retention_days,
    })
}

/// One tick: a sample when a lane is live, and the retention once a day. `last_prune` is when
/// samples were last deleted.
async fn tick(project: &str, last_prune: &mut Option<DateTime<Utc>>, cx: &mut gpui::AsyncApp) {
    let Some(plan) = cx.update(|cx| plan(project, cx)) else {
        return;
    };
    let Plan {
        ledger,
        now,
        live,
        machine,
        free,
        scripts,
        retention_days,
    } = plan;
    if live {
        let mut extra = Vec::new();
        for (name, script) in scripts {
            if let Some(value) = script.await {
                extra.push(ExtraSample { name, value });
            }
        }
        let row = SampleRow {
            at: time_text(now),
            load1: machine.load1,
            mem_available: machine.mem_available,
            mem_pressure: machine.mem_pressure,
            swap_used: machine.swap_used,
            free,
            io_read: machine.io_read,
            io_write: machine.io_write,
            extra,
        };
        if let Err(error) = ledger.write_sample(row) {
            log::error!("ledger: writing a sample of {project}: {error:#}");
        }
    }
    let due = last_prune.is_none_or(|last| now - last >= chrono::Duration::days(1));
    if due {
        *last_prune = Some(now);
        let days = i64::try_from(retention_days).unwrap_or(i64::MAX / 100_000);
        if let Err(error) = ledger.prune_samples(now - chrono::Duration::days(days)) {
            log::error!("ledger: deleting old samples of {project}: {error:#}");
        }
    }
}

/// One look of the offer timer: notices the throughput report once for each commit that is due.
fn offer_tick(project: &str, watch: &mut OfferWatch, cx: &mut App) {
    if !crate::is_enabled(cx) {
        return;
    }
    let sources = sources(cx);
    let Some(ledger) = sources.ledger(project, cx) else {
        return;
    };
    if !sources.lanes_live(project, cx) {
        return;
    }
    let minutes = UnattendedRunsSettings::get_global(cx).ledger_throughput_offer_minutes;
    let candidates = offer_candidates(
        sources.table_commit(project, cx).as_deref(),
        &sources.definition_commits(project, cx),
    );
    let due = watch.due(
        &candidates,
        |commit| ledger.was_offered(commit).unwrap_or(true),
        sources.now(),
        chrono::Duration::minutes(i64::try_from(minutes).unwrap_or(i64::MAX / 100_000)),
    );
    for commit in due {
        if let Err(error) = ledger.mark_offered(&commit, sources.now()) {
            log::error!("ledger: recording the throughput offer of {project}: {error:#}");
            continue;
        }
        sources.notify("Throughput report ready", "ledger: throughput report", cx);
    }
}

/// Starts the sampler and the offer timer of `project`; dropping the task stops both.
pub fn watch(project: &str, cx: &mut App) -> Task<()> {
    let executor = cx.background_executor().clone();
    let sampler = {
        let project = project.to_string();
        let executor = executor.clone();
        cx.spawn(async move |cx| {
            let mut last_prune = None;
            loop {
                let seconds = cx.update(|cx| {
                    UnattendedRunsSettings::try_get(cx)
                        .map_or(60, |settings| settings.ledger_sample_seconds)
                });
                executor.timer(Duration::from_secs(seconds.max(1))).await;
                tick(&project, &mut last_prune, cx).await;
            }
        })
    };
    let offer = {
        let project = project.to_string();
        cx.spawn(async move |cx| {
            let mut watch = OfferWatch::default();
            loop {
                cx.update(|cx| offer_tick(&project, &mut watch, cx));
                executor.timer(OFFER_POLL).await;
            }
        })
    };
    cx.spawn(async move |_| {
        let _keep = (sampler, offer);
        std::future::pending::<()>().await;
    })
}
