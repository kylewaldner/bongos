//! The running work the builder's diffs and prints are told about: every task of the tree with an
//! open chat or an active run, as feature 03's live-modes sources report them now. It is collected
//! on the foreground just before it is used and never stored.

use std::collections::BTreeSet;
use std::sync::Arc;

use bongos_builder_model::{Choices, LiveSet};
use bongos_work::model::store::WorkTree;
use bongos_work::{LiveModesRegistry, WorkSettings};
use gpui::{App, Global};
use settings::Settings;

/// Where the workflow names come from, once a registry exists.
struct WorkflowNames(Box<dyn Fn(&App) -> Option<BTreeSet<String>>>);

impl Global for WorkflowNames {}

/// Tells the builder where the known workflow names come from. `names` answers `None` while
/// there is no registry (a workflow name in a proposal is then a warning) and the set of known
/// names once there is one (an unknown name is then an error). Until this is called the names
/// are unknown.
pub fn set_workflow_names(
    names: impl Fn(&App) -> Option<BTreeSet<String>> + 'static,
    cx: &mut App,
) {
    cx.set_global(WorkflowNames(Box::new(names)));
}

/// The known workflow names now, shared so a background task may hold them.
pub(crate) fn workflow_names(cx: &App) -> Option<Arc<BTreeSet<String>>> {
    let names = cx.try_global::<WorkflowNames>()?;
    (names.0)(cx).map(Arc::new)
}

/// Where the named check set names come from.
struct CheckSetNames(Box<dyn Fn(&App) -> Option<BTreeSet<String>>>);

impl Global for CheckSetNames {}

/// Tells the builder where the named check sets come from. `names` answers `None` while they are
/// not known (a set name in a `checks` attribute is then a warning) and the set of known names
/// once they are (an unknown name is then an error). Until this is called they are unknown.
pub fn set_check_set_names(
    names: impl Fn(&App) -> Option<BTreeSet<String>> + 'static,
    cx: &mut App,
) {
    cx.set_global(CheckSetNames(Box::new(names)));
}

/// The names a proposal is checked against, shared so a background task may hold them.
#[derive(Clone, Debug, Default)]
pub(crate) struct KnownNames {
    pub workflows: Option<Arc<BTreeSet<String>>>,
    pub check_sets: Option<Arc<BTreeSet<String>>>,
    /// `work.cross_task_edges`: whether an `after` path names a task across levels.
    pub cross_task_edges: bool,
}

impl KnownNames {
    /// The diff choices before the user makes any, with the setting the proposal is read under.
    pub fn choices(&self) -> Choices {
        Choices {
            cross_task_edges: self.cross_task_edges,
            ..Choices::default()
        }
    }
}

/// `work.cross_task_edges` now; false while the work settings are not registered.
pub(crate) fn cross_task_edges(cx: &App) -> bool {
    WorkSettings::try_get(cx).is_some_and(|settings| settings.cross_task_edges)
}

/// The known workflow and check set names now.
pub(crate) fn known_names(cx: &App) -> KnownNames {
    KnownNames {
        workflows: workflow_names(cx),
        check_sets: cx
            .try_global::<CheckSetNames>()
            .and_then(|names| (names.0)(cx))
            .map(Arc::new),
        cross_task_edges: cross_task_edges(cx),
    }
}

/// The tasks of `tree` with an open chat or an active run.
pub(crate) fn collect(tree: &WorkTree, cx: &App) -> LiveSet {
    let mut live = LiveSet::default();
    for task in tree.tasks() {
        let Some(id) = task.id() else {
            continue;
        };
        let modes = LiveModesRegistry::live_modes(id, cx);
        if modes.open_chats > 0 {
            live.add_chat(id);
        }
        if modes.run.is_some() {
            live.add_run(id);
        }
    }
    live
}
