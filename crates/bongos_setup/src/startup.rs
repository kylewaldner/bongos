//! What a start does about first-run setup.
//!
//! Before the app writes its initial config files, [`detect_then_ensure`] looks at what is on
//! disk, decides what this start does ([`FirstRun`]) and records it in the marker: `pending` for a
//! fresh machine, so a crash right after the config files are written still shows the setup flow
//! on the next start, and `done` for a machine that already has configuration. Only then does it
//! let the app write its config files. Once settings are loaded the decision goes into a global,
//! and [`init`] acts on it once per process, on the first workspace with a window: it opens the
//! flow, or resumes an apply a crash interrupted.

use std::cell::RefCell;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};

use futures::channel::oneshot;

use bongos_setup_model::{
    Marker, MarkerRead, ProbeInputs, exists, probe, read_marker, write_marker,
};
use gpui::{App, Context, Global, WeakEntity, Window};
use settings::Settings as _;
use workspace::notifications::NotificationId;
use workspace::{Toast, Workspace};

pub use bongos_setup_model::FirstRun;

use crate::SetupSettings;
use crate::actions::SetupToast;
use crate::apply::{ApplyEnv, ApplyReport, apply_with};
use crate::flow::{SetupFlowView, show_with_env};

/// The file a remembered settings profile is kept in, inside the state directory.
const ACTIVE_PROFILE_FILE: &str = "active-profile.json";

/// The paths a start looks at to decide whether this machine is new.
#[derive(Clone, Debug)]
pub struct StartupDirs {
    /// Where the marker and the remembered profile live.
    pub state_dir: PathBuf,
    pub settings_file: PathBuf,
    pub global_settings_file: PathBuf,
    pub keymap_file: PathBuf,
    /// `<home>/.bongos`, the work tree.
    pub bongos_dir: PathBuf,
    /// The record of this machine's project repositories.
    pub repositories_record: PathBuf,
}

impl StartupDirs {
    /// The app's paths.
    pub fn from_paths() -> Self {
        Self {
            state_dir: paths::state_dir().clone(),
            settings_file: paths::settings_file().clone(),
            global_settings_file: paths::global_settings_file().clone(),
            keymap_file: paths::keymap_file().clone(),
            bongos_dir: paths::home_dir().join(".bongos"),
            repositories_record: bongos_project_repo::RepositoryLocations::default_path(),
        }
    }

    fn probe_inputs(&self) -> ProbeInputs {
        ProbeInputs {
            marker: read_marker(&self.state_dir),
            settings_file: exists(&self.settings_file),
            global_settings_file: exists(&self.global_settings_file),
            keymap_file: exists(&self.keymap_file),
            bongos_dir: exists(&self.bongos_dir),
            active_profile: exists(&self.state_dir.join(ACTIVE_PROFILE_FILE)),
            repositories_dir: exists(&self.repositories_record),
        }
    }
}

/// Whether the embedded default settings turn setup on (`setup.enabled`). Read before any
/// settings load, so a user's own value cannot be seen yet.
pub fn gate_from_defaults() -> bool {
    gate_from_text(&settings::default_settings())
}

/// `setup.enabled` in a settings text with comments; false when it is absent or unparsable.
pub fn gate_from_text(text: &str) -> bool {
    settings::parse_json_with_comments::<serde_json::Value>(text)
        .ok()
        .and_then(|value| value.get("setup")?.get("enabled")?.as_bool())
        .unwrap_or(false)
}

/// Decides what this start does about setup, records it in the marker, and only then runs
/// `ensure`, which writes the app's initial config files.
///
/// With `gate` false nothing is looked at or written: `ensure` runs and the start counts as set
/// up. Otherwise a fresh machine gets the marker `pending` and one with configuration gets
/// `done`; a marker that is already there is never rewritten here. A marker write that fails is
/// reported on stderr (logging has not started yet) and the decision stands, so a fresh machine
/// still sees the flow.
pub fn detect_then_ensure(dirs: &StartupDirs, gate: bool, ensure: impl FnOnce()) -> FirstRun {
    if !gate {
        ensure();
        return FirstRun::SetUp;
    }
    let inputs = dirs.probe_inputs();
    let first_run = probe(&inputs);
    let marker = match (&first_run, &inputs.marker) {
        (FirstRun::Show, MarkerRead::Missing) => Some(Marker::pending()),
        (FirstRun::SetUpExisting, _) => Some(Marker::done()),
        _ => None,
    };
    if let Some(marker) = marker
        && let Err(error) = write_marker(&dirs.state_dir, &marker)
    {
        eprintln!(
            "first-run setup: could not write {:?} to {}: {error}",
            marker.state(),
            dirs.state_dir.display()
        );
    }
    ensure();
    first_run
}

/// What this start decided, set after settings are loaded.
pub struct StartupFirstRun(pub FirstRun);

impl Global for StartupFirstRun {}

/// Records what this start decided, for the startup hook. Call after `settings::init`.
pub fn set_first_run(first_run: FirstRun, cx: &mut App) {
    cx.set_global(StartupFirstRun(first_run));
}

/// What this start decided; `SetUp` when nothing was recorded (tests that never ran startup).
pub fn first_run(cx: &App) -> FirstRun {
    cx.try_global::<StartupFirstRun>()
        .map(|first_run| first_run.0.clone())
        .unwrap_or(FirstRun::SetUp)
}

/// Set once the startup hook has acted, with the workspace it opened the flow in, if any.
struct HookActed(Option<WeakEntity<Workspace>>);

impl Global for HookActed {}

/// Whether the first-run flow is open, or about to open on the first window, in this process.
/// Something else that would prompt on the first window waits until this is false.
pub fn first_run_flow_open(cx: &App) -> bool {
    if let Some(acted) = cx.try_global::<HookActed>() {
        return acted
            .0
            .as_ref()
            .and_then(WeakEntity::upgrade)
            .is_some_and(|workspace| {
                workspace
                    .read(cx)
                    .items_of_type::<SetupFlowView>(cx)
                    .next()
                    .is_some()
            });
    }
    first_run(cx) == FirstRun::Show && SetupSettings::get_global(cx).enabled
}

/// Resolves once the first-run flow is not open: at once when it is not open now, otherwise when
/// its tab closes (or its window goes away). A question for the first window waits on this, so it
/// never takes the keys from the flow.
pub fn first_run_flow_closed(cx: &mut App) -> oneshot::Receiver<()> {
    let (done, finished) = oneshot::channel();
    watch_flow(Rc::new(RefCell::new(Some(done))), cx);
    finished
}

type FlowDone = Rc<RefCell<Option<oneshot::Sender<()>>>>;

fn watch_flow(done: FlowDone, cx: &mut App) {
    if done.borrow().is_none() {
        return;
    }
    if !first_run_flow_open(cx) {
        if let Some(done) = done.borrow_mut().take() {
            done.send(()).ok();
        }
        return;
    }
    let opened_in = cx
        .try_global::<HookActed>()
        .and_then(|acted| acted.0.as_ref())
        .and_then(WeakEntity::upgrade);
    let Some(workspace) = opened_in else {
        // The flow is about to open: look again once the startup hook has acted.
        cx.observe_global::<HookActed>(move |cx| watch_flow(done.clone(), cx))
            .detach();
        return;
    };
    cx.subscribe(&workspace, {
        let done = done.clone();
        move |_, _: &workspace::Event, cx| {
            if !first_run_flow_open(cx)
                && let Some(done) = done.borrow_mut().take()
            {
                done.send(()).ok();
            }
        }
    })
    .detach();
    cx.observe_release(&workspace, move |_, _| {
        if let Some(done) = done.borrow_mut().take() {
            done.send(()).ok();
        }
    })
    .detach();
}

/// Whether the app's startup hook has acted; once per process.
static ACTED: AtomicBool = AtomicBool::new(false);

/// Acts on this start's decision on the first workspace with a window: opens the flow on `Show`,
/// resumes the apply on `Resume`. Every later workspace, a second window included, is left alone.
pub fn init(cx: &mut App) {
    register(&ACTED, None, cx);
}

/// [`init`] with its own once flag and, when given, `env` for the flow and the apply.
pub(crate) fn register(acted: &'static AtomicBool, env: Option<ApplyEnv>, cx: &mut App) {
    cx.observe_new(move |workspace: &mut Workspace, window, cx| {
        let Some(window) = window else {
            return;
        };
        if acted.swap(true, Ordering::SeqCst) {
            return;
        }
        act(workspace, env.clone(), window, cx);
    })
    .detach();
}

fn act(
    workspace: &mut Workspace,
    env: Option<ApplyEnv>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    if !SetupSettings::get_global(cx).enabled {
        cx.set_global(HookActed(None));
        return;
    }
    match first_run(cx) {
        FirstRun::Show => {
            log::info!("first-run setup: flow opened");
            let env = env.unwrap_or_else(|| ApplyEnv::from_app(cx));
            show_with_env(workspace, env, window, cx);
            let opened_in = cx.entity().downgrade();
            cx.set_global(HookActed(Some(opened_in)));
        }
        FirstRun::Resume(answers) => {
            cx.set_global(HookActed(None));
            let env = env.unwrap_or_else(|| ApplyEnv::from_app(cx));
            let applying = apply_with(env, answers, cx);
            cx.spawn_in(window, async move |workspace, cx| {
                let report = applying.await;
                workspace
                    .update(cx, |workspace, cx| {
                        let message = report_message(&report);
                        if report.failed.is_empty() {
                            log::info!("first-run setup resumed: {message}");
                        } else {
                            log::warn!("first-run setup resumed: {message}");
                        }
                        #[cfg(test)]
                        cx.set_global(crate::actions::LastToast(message.clone()));
                        workspace.show_toast(
                            Toast::new(NotificationId::unique::<SetupToast>(), message),
                            cx,
                        );
                    })
                    .ok();
            })
            .detach();
        }
        FirstRun::SetUp | FirstRun::SetUpExisting => {
            log::info!("first-run setup: no flow on this start");
            cx.set_global(HookActed(None));
        }
    }
}

/// The toast after a resumed apply.
pub(crate) fn report_message(report: &ApplyReport) -> String {
    if let Some(failed) = report.failed.first() {
        return format!("Setup could not finish: {}", failed.message);
    }
    format!(
        "Setup finished: {} written, {} already there",
        report.written.len(),
        report.skipped.len()
    )
}
