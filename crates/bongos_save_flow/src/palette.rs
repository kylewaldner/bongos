//! The command palette while `scratch_buffers.save_flow` is off: the commands of the save flow
//! are hidden from it, and shown again when the setting turns on.

use std::any::TypeId;

use bongos_buffers::ScratchBuffersSettings;
use command_palette_hooks::CommandPaletteFilter;
use gpui::{App, Global};
use settings::{Settings as _, SettingsStore};

/// The actions hidden from the command palette while `scratch_buffers.save_flow` is off.
#[derive(Default)]
struct Gated(Vec<TypeId>);

impl Global for Gated {}

/// Hides `types` from the command palette while `scratch_buffers.save_flow` is off, and shows
/// them while it is on. For the actions the save flow adds (`notes: copy to other project`,
/// `notes: move to other project`): call it once for them at startup, after [`init`].
pub fn hide_while_save_flow_off(types: &[TypeId], cx: &mut App) {
    let gated = cx.default_global::<Gated>();
    for action_type in types {
        if !gated.0.contains(action_type) {
            gated.0.push(*action_type);
        }
    }
    sync(cx);
}

/// The actions hidden while the setting is off, as `hide_while_save_flow_off` was given them.
pub fn gated_action_types(cx: &App) -> Vec<TypeId> {
    cx.try_global::<Gated>()
        .map(|gated| gated.0.clone())
        .unwrap_or_default()
}

/// Gates `project: set up` and follows the setting. The work crate shows its actions on every
/// settings change too, so each change is synced again once the other observers have run.
pub(crate) fn init(cx: &mut App) {
    hide_while_save_flow_off(&[TypeId::of::<bongos_work::project::SetUp>()], cx);
    cx.observe_global::<SettingsStore>(|cx| {
        sync(cx);
        cx.defer(sync);
    })
    .detach();
}

fn sync(cx: &mut App) {
    let on = ScratchBuffersSettings::get_global(cx).save_flow;
    let types = gated_action_types(cx);
    CommandPaletteFilter::update_global(cx, |filter, _| {
        if on {
            filter.show_action_types(&types);
        } else {
            filter.hide_action_types(&types);
        }
    });
}
