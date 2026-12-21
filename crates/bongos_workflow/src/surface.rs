//! The Runs view as a buffer: while the buffer model is on, the Runs view is a surface buffer in
//! `runs-mode`, shown in a window at the bottom and made hidden when a workspace is set up.
//! Showing it in a second window makes a second view. A run view is in `run-mode`.

use std::rc::Rc;

use bongos_buffers_core::modes::{Mode, ModeKind, ModeRegistry};
use bongos_buffers_core::surface::{self, Side, SurfaceSize, SurfaceSpec, SurfaceView};
use bongos_buffers_model::{ModeName, ShowRule};
use gpui::{App, AppContext as _, Global};
use settings::Settings as _;
use util::ResultExt as _;

use crate::WorkflowsSettings;
use crate::runs_panel::RunsPanel;

/// The major mode of the Runs buffer.
pub const RUNS_MODE: &str = "runs-mode";

/// The major mode of a run view.
pub const RUN_MODE: &str = "run-mode";

/// The height of the Runs window, in pixels.
const HEIGHT: f32 = 240.;

impl SurfaceView for RunsPanel {
    const KIND: &'static str = "RunsPanel";
}

/// Set once the surface is registered.
struct Registered;

impl Global for Registered {}

fn register_mode(name: &str, doc: &str, cx: &mut App) {
    let registry = cx.default_global::<ModeRegistry>();
    let mode = ModeName::new(name);
    if !registry.contains(&mode) {
        registry
            .register(Mode::new(mode, ModeKind::Major, doc))
            .log_err();
    }
}

/// Registers `runs-mode` and `run-mode`, and makes [`RunsPanel`] a surface type shown at the
/// bottom. Calling it again changes nothing.
pub(crate) fn register_runs_surface(cx: &mut App) {
    register_mode(
        RUNS_MODE,
        "The runs of every task, shown below the main window",
        cx,
    );
    register_mode(RUN_MODE, "One run of a workflow", cx);
    if cx.has_global::<Registered>() {
        return;
    }
    cx.set_global(Registered);
    surface::register_surface(
        SurfaceSpec::<RunsPanel> {
            title: "Runs".into(),
            mode: ModeName::new(RUNS_MODE),
            side: Side::Bottom,
            size: SurfaceSize::Pixels(HEIGHT),
            constructor: Rc::new(|workspace, _, cx| {
                if !WorkflowsSettings::get_global(cx).enabled {
                    return None;
                }
                Some(cx.new(|cx| RunsPanel::new(workspace, cx)))
            }),
            on_active: None,
            // A second window gets a second view of the same runs.
            show_rule: ShowRule::Twice,
        },
        cx,
    );
}
