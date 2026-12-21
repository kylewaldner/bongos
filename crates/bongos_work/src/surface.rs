//! The Work view as a buffer: while the buffer model is on, the Work view is a surface buffer in
//! `work-mode`, shown in a window on the left at `work.default_width` and made hidden when a
//! workspace is set up. Showing it in a second window moves it.

use std::rc::Rc;

use bongos_buffers_core::modes::{Mode, ModeKind, ModeRegistry};
use bongos_buffers_core::surface::{self, Side, SurfaceSize, SurfaceSpec, SurfaceView};
use bongos_buffers_model::{ModeName, ShowRule};
use gpui::{App, AppContext as _, Global};
use settings::Settings as _;
use util::ResultExt as _;

use crate::WorkSettings;
use crate::panel::WorkPanel;

/// The major mode of the Work buffer.
pub const WORK_MODE: &str = "work-mode";

impl SurfaceView for WorkPanel {
    const KIND: &'static str = "WorkPanel";
}

/// The major mode of a task detail view.
pub const TASK_DETAIL_MODE: &str = "task-detail-mode";

/// The width the surface was last registered with.
struct RegisteredWidth(f32);

impl Global for RegisteredWidth {}

/// Registers `work-mode` and makes [`WorkPanel`] a surface type shown on the left at
/// `work.default_width`. Called again whenever settings change, it registers the surface again
/// when the width changed, so the width applies to the next Work buffer made.
pub(crate) fn register_work_surface(cx: &mut App) {
    let registry = cx.default_global::<ModeRegistry>();
    let mode = ModeName::new(WORK_MODE);
    if !registry.contains(&mode) {
        registry
            .register(Mode::new(
                mode,
                ModeKind::Major,
                "The Work tree, shown beside the main window",
            ))
            .log_err();
    }
    let detail = ModeName::new(TASK_DETAIL_MODE);
    let registry = cx.default_global::<ModeRegistry>();
    if !registry.contains(&detail) {
        registry
            .register(Mode::new(
                detail,
                ModeKind::Major,
                "One task of the Work tree, with its todos and artifacts",
            ))
            .log_err();
    }
    let width = WorkSettings::get_global(cx).default_width;
    if cx
        .try_global::<RegisteredWidth>()
        .is_some_and(|registered| registered.0 == width)
    {
        return;
    }
    cx.set_global(RegisteredWidth(width));
    surface::register_surface(
        SurfaceSpec::<WorkPanel> {
            title: "Work".into(),
            mode: ModeName::new(WORK_MODE),
            side: Side::Left,
            size: SurfaceSize::Pixels(width),
            constructor: Rc::new(|workspace, window, cx| {
                if !WorkSettings::get_global(cx).enabled {
                    return None;
                }
                // Not read from the workspace: it is being updated while its surface is made.
                let fs = <dyn fs::Fs>::global(cx);
                Some(cx.new(|cx| WorkPanel::new(workspace, fs, window, cx)))
            }),
            on_active: Some(Rc::new(|panel, active, _, cx| {
                if active {
                    panel.shown(cx);
                }
            })),
            // One view per workspace: showing it in a second window moves it.
            show_rule: ShowRule::Moves,
        },
        cx,
    );
}
