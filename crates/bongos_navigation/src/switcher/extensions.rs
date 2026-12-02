//! Extensions of the buffer switcher: another crate can annotate the rows of its own items, list
//! rows for things that are not open as pane items, and take over killing an item.
//!
//! With no extension registered the switcher behaves as it does without this seam.

use std::rc::Rc;

use gpui::{App, Context, Global, SharedString, Window};
use workspace::{ItemHandle, Workspace};

/// A row for something that is not a pane item, listed after the open items.
#[derive(Clone)]
pub struct HiddenRow {
    /// What the row shows and what typing filters on.
    pub label: SharedString,
    /// The row's kind column.
    pub kind: SharedString,
    /// Runs when the row is confirmed.
    pub open: Rc<dyn Fn(&mut Workspace, &mut Window, &mut Context<Workspace>)>,
}

pub trait SwitcherExtension {
    /// Text for the kind of the row of `item`, shown before the pane name.
    fn annotate(&self, item: &dyn ItemHandle, cx: &App) -> Option<SharedString>;

    /// Rows to list besides the open items of `workspace`.
    fn hidden_rows(&self, workspace: &Workspace, cx: &App) -> Vec<HiddenRow>;

    /// Kills `item` itself; true when it did, and then the switcher does nothing more.
    fn kill(&self, item: &dyn ItemHandle, window: &mut Window, cx: &mut App) -> bool;
}

#[derive(Default)]
struct Extensions(Vec<Rc<dyn SwitcherExtension>>);

impl Global for Extensions {}

/// Adds `extension` to the switcher.
pub fn register(extension: Rc<dyn SwitcherExtension>, cx: &mut App) {
    cx.default_global::<Extensions>().0.push(extension);
}

/// The registered extensions, in registration order.
pub(crate) fn all(cx: &App) -> Vec<Rc<dyn SwitcherExtension>> {
    cx.try_global::<Extensions>()
        .map(|extensions| extensions.0.clone())
        .unwrap_or_default()
}

/// The hidden rows of every extension, in registration order.
pub(crate) fn hidden_rows(workspace: &Workspace, cx: &App) -> Vec<HiddenRow> {
    all(cx)
        .iter()
        .flat_map(|extension| extension.hidden_rows(workspace, cx))
        .collect()
}
