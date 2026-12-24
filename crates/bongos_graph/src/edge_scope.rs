//! Which tasks a graph edit may join, following `work.cross_task_edges`: any two tasks of the
//! project while it is on, siblings only while it is off. The value is kept in an atomic the
//! settings store updates, so code that runs off the main thread (the rebalancer's jobs) reads
//! it without an app context.

use std::sync::atomic::{AtomicBool, Ordering};

use bongos_work_model::EdgeScope;
use gpui::App;
use settings::Settings as _;

static CROSS_TASK_EDGES: AtomicBool = AtomicBool::new(false);

/// The scope `work.cross_task_edges` stands for.
pub fn edge_scope_for(cross_task_edges: bool) -> EdgeScope {
    if cross_task_edges {
        EdgeScope::Project
    } else {
        EdgeScope::Siblings
    }
}

/// The scope of the setting as of its last change.
pub fn edge_scope() -> EdgeScope {
    edge_scope_for(CROSS_TASK_EDGES.load(Ordering::SeqCst))
}

fn read(cx: &App) -> bool {
    bongos_work_engine::WorkSettings::try_get(cx).is_some_and(|settings| settings.cross_task_edges)
}

/// Reads the setting now and again after every change of the settings.
pub fn follow(cx: &mut App) {
    CROSS_TASK_EDGES.store(read(cx), Ordering::SeqCst);
    cx.observe_global::<::settings::SettingsStore>(|cx| {
        CROSS_TASK_EDGES.store(read(cx), Ordering::SeqCst);
    })
    .detach();
}
