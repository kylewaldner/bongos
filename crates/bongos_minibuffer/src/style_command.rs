//! `minibuffer: set style`: a small picker listing the two minibuffer styles, which writes the
//! one picked to `minibuffer.style` in the user settings file. A profile or project value for
//! the setting still wins over it, so the command only ever writes the user file.

use ::settings::{MinibufferStyleContent, update_settings_file};
use fs::Fs;
use gpui::{App, Context, Window};
use std::sync::Arc;
use workspace::{MinibufferStyle, Workspace};

use crate::session::{Candidate, Outcome, Session, Source, open};

/// The name of the session: listed in `minibuffer.enabled_for` to open it in the strip.
pub(crate) const HOST: &str = "set_style";

/// The styles, in the order the picker lists them.
const STYLES: [(&str, MinibufferStyle, MinibufferStyleContent); 2] = [
    (
        "modal",
        MinibufferStyle::Modal,
        MinibufferStyleContent::Modal,
    ),
    (
        "minibuffer",
        MinibufferStyle::Minibuffer,
        MinibufferStyleContent::Minibuffer,
    ),
];

/// Opens the style picker in `workspace`, with the style in effect marked and selected.
pub(crate) fn open_set_style(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let current = cx.global::<workspace::MinibufferRouting>().style();
    let candidates = STYLES
        .iter()
        .map(|(name, style, content)| {
            let candidate = Candidate::new(*name, *content);
            if *style == current {
                candidate.kind("current")
            } else {
                candidate
            }
        })
        .collect();
    let selected = STYLES
        .iter()
        .position(|(_, style, _)| *style == current)
        .unwrap_or(0);
    let fs = workspace.app_state().fs.clone();
    let session = Session::completing_read(HOST, "Minibuffer style: ")
        .source(Source::Fixed(candidates))
        .initial_selection(selected)
        .no_history()
        .on_confirm(move |outcome, _window, cx: &mut App| {
            let Outcome::Candidate(value) = outcome else {
                return;
            };
            let Some(style) = value.downcast_ref::<MinibufferStyleContent>().copied() else {
                return;
            };
            write_style(fs, style, cx);
        });
    open(workspace, session, window, cx);
}

/// Writes `minibuffer.style` to the user settings file, and nowhere else.
pub(crate) fn write_style(fs: Arc<dyn Fs>, style: MinibufferStyleContent, cx: &App) {
    update_settings_file(fs, cx, move |content, _| {
        content.minibuffer.get_or_insert_default().style = Some(style);
    });
}

/// The `SetStyle` action: opens the picker in the active window, and is `false` without one.
pub(crate) fn open_from_action(cx: &mut App) -> bool {
    let Some(window) = cx.active_window() else {
        return false;
    };
    window
        .update(cx, |_, window, cx| {
            let Some(workspace) = crate::strip::active_workspace(window, cx) else {
                return false;
            };
            workspace.update(cx, |workspace, cx| open_set_style(workspace, window, cx));
            true
        })
        .unwrap_or(false)
}
