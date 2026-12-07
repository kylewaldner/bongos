//! Scratch buffers in the buffer switcher: an open one is marked `scratch`, one that no pane of
//! the workspace shows is listed after the open items, and killing one asks nothing.

use std::{collections::HashSet, rc::Rc};

use bongos_navigation::switcher::extensions::{self, HiddenRow, SwitcherExtension};
use gpui::{App, Context, Entity, SharedString, Window};
use settings::Settings as _;
use workspace::{ItemHandle, Pane, Workspace};

use crate::ScratchBuffersSettings;
use crate::commands::{open_named_scratch, singleton_buffer};
use crate::registry::ScratchBuffers;

/// The kind column of a scratch row.
pub const KIND: &str = "scratch";

pub(crate) struct ScratchSwitcher;

/// Adds the scratch buffers to the switcher. The extension does nothing while
/// `scratch_buffers.enabled` is false.
pub(crate) fn init(cx: &mut App) {
    extensions::register(Rc::new(ScratchSwitcher), cx);
}

fn enabled(cx: &App) -> bool {
    ScratchBuffersSettings::get_global(cx).enabled
}

/// The name of the scratch buffer `item` shows.
fn scratch_name(item: &dyn ItemHandle, cx: &App) -> Option<String> {
    let buffer = singleton_buffer(item, cx)?;
    let registry = ScratchBuffers::global(cx)?;
    registry.read(cx).name_of(&buffer).map(str::to_string)
}

impl SwitcherExtension for ScratchSwitcher {
    fn annotate(&self, item: &dyn ItemHandle, cx: &App) -> Option<SharedString> {
        if !enabled(cx) {
            return None;
        }
        scratch_name(item, cx).map(|_| SharedString::new_static(KIND))
    }

    fn hidden_rows(&self, workspace: &Workspace, cx: &App) -> Vec<HiddenRow> {
        if !enabled(cx) {
            return Vec::new();
        }
        let Some(registry) = ScratchBuffers::global(cx) else {
            return Vec::new();
        };
        let shown: HashSet<_> = workspace
            .panes()
            .iter()
            .flat_map(|pane| pane.read(cx).items())
            .filter_map(|item| singleton_buffer(item.as_ref(), cx))
            .map(|buffer| buffer.entity_id())
            .collect();
        let project = workspace.project().entity_id();
        let registry = registry.read(cx);
        registry
            .names()
            .filter(|name| {
                registry.get(name).is_some_and(|entry| {
                    entry.project.entity_id() == project
                        && !shown.contains(&entry.buffer.entity_id())
                })
            })
            .map(|name| {
                let label = SharedString::from(name.to_string());
                let name = name.to_string();
                HiddenRow {
                    label,
                    kind: SharedString::new_static(KIND),
                    open: Rc::new(move |workspace, window, cx| {
                        let pane = workspace.active_pane().clone();
                        ScratchBuffers::reveal(&name, workspace, &pane, window, cx);
                    }),
                }
            })
            .collect()
    }

    fn create_buffer(
        &self,
        name: &str,
        pane: &Entity<Pane>,
        workspace: &mut Workspace,
        window: &mut Window,
        cx: &mut Context<Workspace>,
    ) -> bool {
        open_named_scratch(workspace, name, pane, window, cx);
        true
    }

    fn kill(&self, item: &dyn ItemHandle, _: &mut Window, cx: &mut App) -> bool {
        if !enabled(cx) {
            return false;
        }
        match scratch_name(item, cx) {
            Some(name) => ScratchBuffers::kill(&name, cx),
            None => false,
        }
    }
}
