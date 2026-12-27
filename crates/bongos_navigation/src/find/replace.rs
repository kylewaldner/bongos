//! Replace mode of find in files. `M-%` marks the picker's prompt `[replace]`; RET on any row
//! then asks for the replacement, exports every match to a project search item and, once its
//! search has ended, starts a query replace over the whole results multibuffer, asking at each
//! match. `C-c C-r` asks for the replacement and then how many matches in how many files it is
//! about to replace, and replaces them all on `y`. The matches are found again on the results
//! as they are when the replace starts, so a file edited meanwhile is replaced as it is now. The
//! edits are the query replace's own: one undo step per buffer, buffers left modified and
//! unsaved. An export whose item is closed before its search ends starts no replace.

use bongos_minibuffer::{Outcome, Session};
use bongos_query_replace::prompts::to_history;
use gpui::{Context, Window};
use workspace::Workspace;

use crate::find::engine::FindRequest;
use crate::find::export;
use crate::find::picker::{self, FindPicker};
use crate::quick::replace::{Job, NOTHING_TO_REPLACE, ended, replacement_prompt};
use crate::registry;

/// Switches replace mode of the open find picker.
pub fn toggle(_: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    registry::in_session(window, cx, |session, window, cx| {
        if let Some(picker) = session.as_any().downcast_ref::<FindPicker>() {
            picker.set_replace_mode(!picker.replace_mode(), window, cx);
        }
    })
}

/// Asks for a replacement and how many matches it replaces, then replaces every match.
pub fn replace_all(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    registry::in_session(window, cx, |session, window, cx| {
        if let Some(picker) = session.as_any().downcast_ref::<FindPicker>() {
            ask(picker, true, workspace, window, cx);
        }
    })
}

/// Closes the picker and asks for the replacement of its query; `all` replaces every match after
/// a confirmation, else the decision view asks at each one. A picker whose search has ended
/// without a row replaces nothing and asks nothing; while its search runs, the replacement is
/// asked and the export's own search decides.
pub(crate) fn ask(
    picker: &FindPicker,
    all: bool,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let request = picker.request();
    if let Some(handle) = picker.handle() {
        if all && picker.settled() && handle.selected(cx).is_none() {
            bongos_minibuffer::message(window, cx, NOTHING_TO_REPLACE);
            return;
        }
        handle.close(window, cx);
    }
    if request.text.is_empty() {
        bongos_minibuffer::message(window, cx, NOTHING_TO_REPLACE);
        return;
    }
    let weak = cx.entity().downgrade();
    let session = Session::string(picker::HOST, replacement_prompt(&request.text))
        .history(to_history(request.flags.regex))
        .on_confirm(move |outcome, window, cx| {
            let Outcome::Input(to) = outcome else {
                return;
            };
            if let Some(workspace) = weak.upgrade() {
                workspace.update(cx, |workspace, cx| {
                    export_and_replace(request, to, all, workspace, window, cx)
                });
            }
        });
    bongos_minibuffer::open(workspace, session, window, cx);
}

/// Exports `request` and, once its search has ended, replaces in its results.
fn export_and_replace(
    request: FindRequest,
    to: String,
    all: bool,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let Some(search) = export::search(&request, workspace, window, cx) else {
        bongos_minibuffer::message(window, cx, NOTHING_TO_REPLACE);
        return;
    };
    cx.spawn_in(window, async move |workspace, cx| {
        // `None`: the item was closed before its search ended, so nothing is replaced.
        let Some(search) = search.await else {
            return;
        };
        cx.update(|window, cx| {
            if let Some(workspace) = workspace.upgrade() {
                let job = Job {
                    from: request.text.clone(),
                    regexp: request.flags.regex,
                    case_sensitive: request.flags.case_sensitive(&request.text),
                    whole_word: request.flags.whole_word,
                    to,
                    host: picker::HOST,
                };
                ended(&workspace, &search, job, all, window, cx);
            }
        })
        .ok();
    })
    .detach();
}

#[cfg(test)]
#[path = "replace_tests.rs"]
mod tests;
