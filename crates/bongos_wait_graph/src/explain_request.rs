//! How a view asks for the explain buffer of the item at its point: it leaves the item's key
//! here and dispatches [`Explain`], and the workspace's handler (in the work crate) takes the key
//! instead of asking in the minibuffer.

use gpui::{App, Global, Window};

use crate::Explain;

/// The key a view left for the workspace handler.
#[derive(Default)]
struct Request(Option<String>);

impl Global for Request {}

/// True while a view's request waits for the workspace handler; a view lets [`Explain`] pass
/// then, so its own handler does not catch the action it dispatched.
pub fn explain_requested(cx: &App) -> bool {
    cx.try_global::<Request>()
        .is_some_and(|request| request.0.is_some())
}

/// Asks the workspace to open the explain buffer of the item `key` ([`crate::ItemRef::key`]).
pub fn request_explain(key: String, window: &mut Window, cx: &mut App) {
    cx.set_global(Request(Some(key)));
    window.dispatch_action(Box::new(Explain), cx);
}

/// Takes the key a view left, if any.
pub fn take_explain_request(cx: &mut App) -> Option<String> {
    cx.try_global::<Request>()?;
    cx.global_mut::<Request>().0.take()
}
