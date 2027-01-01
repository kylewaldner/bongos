//! `bongos --watcher-host <project id>`: the process with no window that runs the watchers of one
//! project over the snapshot its writer leaves (see [`bongos_supervision::watch::watcher_host`]). It
//! starts only what it needs (paths, settings, the file system, the program runner), never opens
//! the project's store for writing and never writes run state. A second watcher host of the same
//! project exits at once. It logs to `<logs>/watcher-host-<12 hex>.log` and exits when the snapshot
//! says the work is over. The writer of the project starts it while a run or lane is live (the
//! supervision participant `bongos_supervision::init_writer` registers, through
//! `RealHostPort`), and only while `supervision.enabled` is on.

use std::collections::BTreeMap;
use std::io::Write as _;
use std::path::Path;
use std::process;
use std::sync::Arc;
use std::time::Duration;

use bongos_confine::protected::ProtectedLocations;
use bongos_core::time::{Clock as _, SystemClock};
use bongos_engine_host::project_hex;
use bongos_engine_protocol::exit::ExitClass;
use bongos_lanes::LanesSettings;
use bongos_notify::{Event, Notifier, Presence, Source};
use bongos_project_repo::{Git, Location};
use bongos_supervision::bongos_supervision_model::host_exit::Decision;
use bongos_supervision::watch::host_port::RealHostPort;
use bongos_supervision::watch::watcher_folder::{shipped_layer_dir, write_shipped_layer};
use bongos_supervision::watch::watcher_host::{
    HostConfig, HostPaths, Seams, StartError, WatcherHost,
};
use bongos_supervision::watch::watcher_reader::VerifiedDefinitions;
use bongos_supervision::watch::watcher_scripts::ProgramScripts;
use bongos_supervision::{SupervisionSettings, WatchContext};
use bongos_unattended::UnattendedRunsSettings;
use fs::{Fs, RealFs};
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

fn now_ms() -> i64 {
    SystemClock.now().unix_millis()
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
    notices: Notifier,
    /// The locations no watcher script may write.
    protected: ProtectedLocations,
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

/// The notifier's handle the pass thread sends its notices through, taken once after the
/// notifier is set up; the main thread takes them in the order they arrive.
fn start_notices(cx: &mut App) -> Notifier {
    Notifier::from_app(cx)
}

/// The watcher host's way to show a notice: hands it to the main thread through `notices`.
fn notice_sender(notices: Notifier) -> Box<dyn FnMut(&str, &str)> {
    Box::new(move |title, body| notices.send(notice_event(title, body)))
}

/// Runs the watcher host of `project_id` and never returns.
pub fn run(project_id: String, protected: ProtectedLocations) -> ! {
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
                thresholds: supervision.watch.thresholds(WatchContext::from_app(cx)),
                script_timeout: supervision.watch.script,
                pid,
                start_time: bongos_workflow::process::start_time(pid).unwrap_or(0),
                bongos_version: version.clone(),
            },
            notices,
            protected,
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
        protected,
    } = started;
    let git = match Git::locate() {
        Ok(git) => git,
        Err(error) => fail(ExitClass::Refused, error),
    };
    let seams = Seams {
        port: Arc::new(RealHostPort::for_watcher_host(
            VerifiedDefinitions::new(location.clone(), git),
            ProgramScripts::new(std::env::vars().collect::<BTreeMap<_, _>>(), protected),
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
