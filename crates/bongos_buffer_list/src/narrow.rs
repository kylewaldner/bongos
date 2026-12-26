//! Narrowing the list by name (`/`): a prompt whose input is the name filter, so the list narrows
//! as the user types. RET keeps the filter and C-g puts back the one the prompt opened with.

use bongos_minibuffer::{Outcome, Session, Source};
use gpui::{Context, Window};
use workspace::Workspace;

use crate::actions::active_view;

/// The host of the narrowing prompt.
pub const FILTER_HOST: &str = "buffer_list_filter";

pub(crate) fn narrow(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let Some(view) = active_view(workspace, cx) else {
        return;
    };
    let before = view.read(cx).model().read(cx).state().name_filter.clone();
    let session = Session::completing_read(FILTER_HOST, "Narrow: ")
        .source(Source::Fixed(Vec::new()))
        .free_input(true)
        .initial_input(before.clone())
        .on_input({
            let view = view.clone();
            move |input, _, _, cx| {
                let input = input.to_string();
                view.update(cx, |view, cx| {
                    view.update_model(|model, cx| model.set_name_filter(input, cx), cx)
                });
            }
        })
        .on_confirm({
            let view = view.clone();
            move |outcome, _, cx| {
                // The list already shows the typed text; RET keeps it.
                let Outcome::Input(text) = outcome else {
                    return;
                };
                view.update(cx, |view, cx| {
                    view.update_model(|model, cx| model.set_name_filter(text, cx), cx)
                });
            }
        })
        .on_cancel(move |_, cx| {
            view.update(cx, |view, cx| {
                view.update_model(|model, cx| model.set_name_filter(before, cx), cx)
            });
        });
    bongos_minibuffer::open(workspace, session, window, cx);
}
