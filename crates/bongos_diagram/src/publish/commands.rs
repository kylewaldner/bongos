//! The handlers the publish actions route to while `diagram.publish` is true. Publishing is not
//! built yet, so each only says so; a later step makes them publish, open and take down the page.

use std::any::Any;

use gpui::Context;
use workspace::Workspace;

use crate::actions::publish::{OpenPublished, Publish, Unpublish};
use crate::actions::show_toast;

/// What every publish command says until publishing is built.
pub const NOT_AVAILABLE_MESSAGE: &str = "Diagram publishing is not available yet";

/// Runs the handler of the publish action `action`; other actions are left alone.
pub(crate) fn handle(workspace: &mut Workspace, action: &dyn Any, cx: &mut Context<Workspace>) {
    if action.is::<Publish>() {
        publish(workspace, cx);
    } else if action.is::<OpenPublished>() {
        open_published(workspace, cx);
    } else if action.is::<Unpublish>() {
        unpublish(workspace, cx);
    }
}

/// `diagram: publish`: not built yet.
pub fn publish(workspace: &mut Workspace, cx: &mut Context<Workspace>) {
    show_toast(workspace, NOT_AVAILABLE_MESSAGE.to_string(), cx);
}

/// `diagram: open published`: not built yet.
pub fn open_published(workspace: &mut Workspace, cx: &mut Context<Workspace>) {
    show_toast(workspace, NOT_AVAILABLE_MESSAGE.to_string(), cx);
}

/// `diagram: unpublish`: not built yet.
pub fn unpublish(workspace: &mut Workspace, cx: &mut Context<Workspace>) {
    show_toast(workspace, NOT_AVAILABLE_MESSAGE.to_string(), cx);
}
