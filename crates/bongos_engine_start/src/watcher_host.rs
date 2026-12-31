//! `bongos --watcher-host <project id>`: the process with no window that runs the watchers of one
//! project over the snapshot its writer leaves (see [`bongos_supervision::watcher_host`]). It
//! starts only what it needs (paths, settings, the file system, the program runner), never opens
//! the project's store for writing and never writes run state. A second watcher host of the same
//! project exits at once. It logs to `<logs>/watcher-host-<12 hex>.log` and exits when the snapshot
//! says the work is over. The writer of the project starts it while a run or lane is live (the
//! supervision participant `bongos_supervision::init_writer` registers, through
//! `ProgramHostSpawner`), and only while `supervision.enabled` is on.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::Path;
use std::process;
use std::sync::Arc;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use bongos_engine_host::project_hex;
use bongos_engine_protocol::exit::ExitClass;
use bongos_lanes::LanesSettings;
use bongos_notify::{Event, Presence, Source};
use bongos_project_profile::ProfileDrive;
use bongos_project_repo::{Git, Location};
use bongos_supervision::bongos_supervision_model::host_exit::Decision;
use bongos_supervision::bongos_supervision_model::pass::Inputs;
use bongos_supervision::bongos_supervision_model::snapshot::{Snapshot, Writer};
use bongos_supervision::watcher_folder::{shipped_layer_dir, write_shipped_layer};
use bongos_supervision::watcher_host::{
    HostConfig, HostPaths, Probe, Seams, StartError, WatcherHost,
};
use bongos_supervision::watcher_reader::VerifiedDefinitions;
use bongos_supervision::watcher_scripts::ProgramScripts;
use bongos_supervision::{SupervisionSettings, watch_thresholds};
use bongos_unattended::UnattendedRunsSettings;
use bongos_unattended::mounts::{MountCheck, SystemMounts, expected_present};
use bongos_workflow::process::{ProcessRecord, record_alive};
use fs::{Fs, RealFs};
use futures::StreamExt as _;
use futures::channel::mpsc;
use gpui::App;
use settings::Settings;
use util::rotating_log::RotatingLogFile;

use crate::engine_host::{find_location, load_user_settings};

fn fail(class: ExitClass, message: impl std::fmt::Display) -> ! {
    eprintln!("bongos watcher host: {message}");
    process::exit(class.code())
}

/// `<logs dir>/watcher-host-<project 12 hex>.log`.
pub(crate) fn watcher_log_path(logs_dir: &Path, project_id: &str) -> std::path::PathBuf {
    logs_dir.join(format!("watcher-host-{}.log", project_hex(project_id)))
}

/// The process and the disks, read live.
struct SystemProbe;

impl Probe for SystemProbe {
    fn writer_alive(&self, writer: &Writer) -> bool {
        writer.pid != 0
            && record_alive(ProcessRecord {
                pid: writer.pid,
                start_time: writer.start_time.max(0) as u64,
            })
    }

    fn inputs(&self, snapshot: &Snapshot) -> Inputs {
        let mut inputs = Inputs::default();
        if !snapshot.locations.is_empty() {
            let disks = sysinfo::Disks::new_with_refreshed_list();
            for location in &snapshot.locations {
                let path = Path::new(&location.path);
                let Some(existing) = path
                    .ancestors()
                    .find(|ancestor| ancestor.exists())
                    .and_then(|existing| existing.canonicalize().ok())
                else {
                    continue;
                };
                if let Some(disk) = disks
                    .list()
                    .iter()
                    .filter(|disk| existing.starts_with(disk.mount_point()))
                    .max_by_key(|disk| disk.mount_point().as_os_str().len())
                {
                    inputs.free_bytes.insert(
                        location.name.clone(),
                        (disk.available_space(), disk.total_space()),
                    );
                }
            }
        }
        for drive in &snapshot.drives {
            let profile_drive = ProfileDrive {
                name: drive.name.clone(),
                mount: drive.mount.clone().into(),
                label: None,
                role: String::new(),
                floor_bytes: None,
                hint: None,
            };
            let present = !matches!(
                expected_present(&profile_drive, &SystemMounts, None),
                MountCheck::Missing
            );
            inputs.mounts_present.insert(drive.name.clone(), present);
        }
        inputs
    }
}

fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |elapsed| elapsed.as_millis() as i64)
}

/// Sends this process's log to the project's watcher host log, rotated at
/// `lanes.host.log_max_bytes`.
fn init_log(project_id: &str, max_bytes: u64) {
    let path = watcher_log_path(paths::logs_dir(), project_id);
    let file = match RotatingLogFile::open(&path, max_bytes) {
        Ok(file) => file,
        Err(error) => fail(ExitClass::Refused, format!("{error:#}")),
    };
    env_logger::Builder::new()
        .filter_level(log::LevelFilter::Info)
        .format(|buf, record| {
            writeln!(
                buf,
                "{} {} {}: {}",
                chrono::Utc::now().to_rfc3339(),
                record.level(),
                record.target(),
                record.args()
            )
        })
        .target(env_logger::Target::Pipe(Box::new(file)))
        .init();
}

/// What the pass loop needs from the settings, read once at start.
struct Started {
    location: Location,
    config: HostConfig,
    /// Where the pass thread's notices go to be sent on the main thread.
    notices: mpsc::UnboundedSender<Event>,
}

/// The notification event of a watcher notice: a run event, keyed by its text.
fn notice_event(title: &str, body: &str) -> Event {
    Event {
        source: Source::Runs,
        kind: None,
        title: title.to_string(),
        body: body.to_string(),
        target: None,
        key: format!("watcher:{title}:{body}"),
    }
}

/// Sets up the notifier of this process, which has no window and so is always detached.
fn init_notifier(cx: &mut App) {
    bongos_notify::init(cx);
    set_presence(cx);
}

fn set_presence(cx: &mut App) {
    bongos_notify::set_presence_provider(cx, Box::new(|_| Presence::Detached));
}

/// Starts the one foreground task that sends what the pass thread hands over; the sender of
/// those events.
fn start_notices(cx: &mut App) -> mpsc::UnboundedSender<Event> {
    let (sender, mut receiver) = mpsc::unbounded::<Event>();
    cx.spawn(async move |cx| {
        while let Some(event) = receiver.next().await {
            cx.update(|cx| bongos_notify::notify(event, cx));
        }
    })
    .detach();
    sender
}

/// The watcher host's way to show a notice: hands it to the foreground task.
fn notice_sender(notices: mpsc::UnboundedSender<Event>) -> Box<dyn FnMut(&str, &str)> {
    Box::new(move |title, body| {
        if notices.unbounded_send(notice_event(title, body)).is_err() {
            log::warn!("watchers: the main thread stopped taking notifications: {title}");
        }
    })
}

/// Runs the watcher host of `project_id` and never returns.
pub fn run(project_id: String) -> ! {
    let file_errors = crate::init_paths();
    if !file_errors.is_empty() {
        fail(
            ExitClass::Refused,
            format!("cannot create directories: {file_errors:?}"),
        );
    }
    let app_version = crate::engine_host::process_version();
    let version = format!(
        "{}.{}.{}",
        app_version.major, app_version.minor, app_version.patch
    );

    let app = gpui_platform::headless();
    let fs = Arc::new(RealFs::new(None, app.background_executor()));

    app.run(move |cx| {
        release_channel::init(app_version, cx);
        settings::init(cx);
        load_user_settings(cx);
        <dyn Fs>::set_global(fs, cx);
        bongos_supervision::init(cx);
        bongos_confine::init();

        let supervision = SupervisionSettings::get_global(cx).clone();
        if !supervision.enabled {
            fail(
                ExitClass::Refused,
                "supervision is off (supervision.enabled)",
            );
        }
        let lanes = LanesSettings::get_global(cx).host.clone();
        init_log(&project_id, lanes.log_max_bytes);
        UnattendedRunsSettings::register(cx);
        let long_hours = UnattendedRunsSettings::get_global(cx)
            .waits
            .long
            .num_hours()
            .max(0) as u64;
        let dirs = bongos_work::WorkDirs::new(util::paths::home_dir(), paths::data_dir());
        let location = match find_location(&project_id, dirs.locations.as_deref()) {
            Ok(location) => location,
            Err(exit) => exit.exit(),
        };
        if let Err(error) = write_shipped_layer(&shipped_layer_dir(paths::data_dir(), &version)) {
            log::warn!("watchers: could not write the shipped declarations: {error}");
        }
        init_notifier(cx);
        let notices = start_notices(cx);
        let pid = process::id();
        let started = Started {
            location,
            config: HostConfig {
                thresholds: watch_thresholds(
                    &supervision.watch,
                    lanes.handover_timeout.as_secs(),
                    long_hours,
                ),
                script_timeout: supervision.watch.script,
                pid,
                start_time: bongos_workflow::process::start_time(pid).unwrap_or(0),
                bongos_version: version.clone(),
            },
            notices,
        };
        log::info!("watcher host of {project_id} starting (pid {pid})");
        // The passes block on files, git and scripts, so they run on a thread of their own.
        // A panic that escapes the guarded calls would end this thread and leave the process
        // holding the lock with nothing running, so it ends the process instead.
        std::thread::spawn(move || {
            if std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| pass_loop(started)))
                .is_err()
            {
                log::error!("watchers: the pass thread panicked; the watcher host exits");
                process::exit(ExitClass::Refused.code())
            }
        });
    });
    process::exit(ExitClass::Done.code())
}

/// The shortest wait between two passes.
const MIN_WAIT: Duration = Duration::from_secs(1);

fn pass_loop(started: Started) {
    let Started {
        location,
        config,
        notices,
    } = started;
    let git = match Git::locate() {
        Ok(git) => git,
        Err(error) => fail(ExitClass::Refused, error),
    };
    let seams = Seams {
        reader: Box::new(VerifiedDefinitions::new(location.clone(), git)),
        probe: Box::new(SystemProbe),
        scripts: Box::new(ProgramScripts::new(
            std::env::vars().collect::<BTreeMap<_, _>>(),
        )),
        notify: notice_sender(notices),
    };
    let mut host = match WatcherHost::start(HostPaths::new(&location.state), config, seams) {
        Ok(host) => host,
        Err(StartError::Held) => {
            log::info!("watchers: another watcher host holds the lock; exiting");
            process::exit(ExitClass::Done.code())
        }
        Err(error) => fail(ExitClass::Refused, error),
    };
    loop {
        let now = now_ms();
        match host.pass(now) {
            Ok(report) if report.decision == Decision::Exit => {
                log::info!("watchers: the work is over; the watcher host exits");
                process::exit(ExitClass::Done.code())
            }
            Ok(_) => {}
            Err(error) => log::error!("watchers: the pass stopped: {error}"),
        }
        std::thread::sleep(host.next_wait(now_ms(), MIN_WAIT));
    }
}

#[cfg(test)]
#[path = "watcher_host_tests.rs"]
mod tests;
