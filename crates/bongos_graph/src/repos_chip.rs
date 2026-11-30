//! The `repos` row chip: "partly landed: app merged, docs failed" on a task whose active run's
//! last merge key has some but not all of its repositories merged. The run's own failure is
//! reported by the needs-you source of the workflows; the chip says what stands in the repositories.

use std::rc::Rc;

use bongos_graph_model::repos::task_repositories;
use bongos_work::{RowChipsRegistry, RowChipsSource, WorkStore};
use bongos_workflow::WorkflowEngine;
use bongos_workflow::merge_repos::partly_landed;
use gpui::{App, SharedString};

/// The name of the source in the registry.
pub const SOURCE: &str = "repos";

/// The chip text of a task that landed some of its repositories.
pub fn chip_text(landed: &bongos_workflow::merge_repos::PartlyLanded) -> String {
    format!("partly landed: {}", landed.text())
}

struct ReposChips;

impl RowChipsSource for ReposChips {
    fn chips(&self, task_id: &str, cx: &App) -> Vec<SharedString> {
        let Some(engine) = cx.try_global::<WorkflowEngine>() else {
            return Vec::new();
        };
        let Some(run) = engine.active_run_id(task_id) else {
            return Vec::new();
        };
        let Some(live) = engine.live_run(&run) else {
            return Vec::new();
        };
        let Some(store) = WorkStore::global(cx) else {
            return Vec::new();
        };
        let Some(tree) = store.read(cx).snapshot() else {
            return Vec::new();
        };
        let Some(file) = tree.task_by_id(task_id).and_then(|task| task.file.as_ref()) else {
            return Vec::new();
        };
        partly_landed(&live.state, &live.definition, &task_repositories(file))
            .map(|landed| vec![SharedString::from(chip_text(&landed))])
            .unwrap_or_default()
    }
}

/// Registers the source.
pub fn install(cx: &mut App) {
    RowChipsRegistry::add_source(SOURCE, Rc::new(ReposChips), cx);
}
