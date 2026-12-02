//! The interface other features and callers use to put output in a named scratch buffer: open
//! one, append text to it over time, show it and ask whether it exists.
//!
//! It works whether or not `scratch_buffers.enabled` is on; that setting only decides whether
//! new-file actions make scratch buffers. Every function takes a scratch buffer name such as
//! `*output*`. Appending to a buffer that has a file (an open file buffer) is out of scope: a
//! name always means a scratch buffer, and a scratch buffer that is saved to a file stops being
//! one, so a later append to its old name makes a new scratch buffer.
//!
//! Buffers made here are made by the interface ([`Origin::Interface`]): they are trimmed from
//! the top when appends take them past `scratch_buffers.append_limit_mb` (see
//! [`crate::append`]). A scratch buffer the user made keeps all its text.

use editor::Editor;
use gpui::{App, Context, Entity, Task, Window};
use language::{Buffer, Capability};
use workspace::Workspace;

pub use crate::append::{AppendError, TRIM_MARKER};
use crate::registry::{Origin, ScratchBuffers};

/// How [`open`] opens a scratch buffer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct OpenOptions {
    /// Whether the user can edit the buffer. Appends land either way.
    pub read_only: bool,
}

/// Returns the scratch buffer `name`, making it in `workspace`'s project when missing (an
/// empty plain text buffer whose held editor is built in `window`), and makes it read-only or
/// editable as `options` says. Shows nothing. Returns `None` without the registry or on a
/// remote project.
pub fn open(
    workspace: &Workspace,
    name: &str,
    options: OpenOptions,
    window: &mut Window,
    cx: &mut App,
) -> Option<Entity<Buffer>> {
    let buffer = match ScratchBuffers::global(cx)?.read(cx).get(name) {
        Some(entry) => entry.buffer.clone(),
        None => {
            let editor = ScratchBuffers::create(workspace, name, Origin::Interface, window, cx)?;
            editor.read(cx).buffer().read(cx).as_singleton()?
        }
    };
    let capability = if options.read_only {
        Capability::ReadOnly
    } else {
        Capability::ReadWrite
    };
    buffer.update(cx, |buffer, cx| buffer.set_capability(capability, cx));
    Some(buffer)
}

/// Appends `text` to the end of the scratch buffer `name`.
///
/// Calls for one name land in call order and the text of one call is never split by another's.
/// A large call goes in a mebibyte per turn of the main thread, so typing and drawing go on
/// meanwhile, and the whole call is one undo step that later typing never joins. In every
/// editor of the buffer, a cursor at the end with nothing selected follows the end and keeps it
/// in view; other cursors stay. A missing name (never made, or killed) is made in `workspace`'s
/// project. A read-only buffer still takes the text.
///
/// The task resolves once the text is in. It fails with [`AppendError::Killed`] when the buffer
/// is killed first, and with [`AppendError::NoProject`] when the project is gone. Dropping the
/// task does not cancel the append.
pub fn append(
    workspace: &Entity<Workspace>,
    name: &str,
    text: impl Into<String>,
    cx: &mut App,
) -> Task<Result<(), AppendError>> {
    crate::append::enqueue(workspace.downgrade(), name.to_string(), text.into(), cx)
}

/// Shows the scratch buffer `name` in the active pane of `workspace` and returns its editor
/// there. Returns `None` when no such buffer exists or its project is gone.
pub fn reveal(
    workspace: &mut Workspace,
    name: &str,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Option<Entity<Editor>> {
    let pane = workspace.active_pane().clone();
    ScratchBuffers::reveal(name, workspace, &pane, window, cx)
}

/// Whether a scratch buffer named `name` exists.
pub fn exists(name: &str, cx: &App) -> bool {
    ScratchBuffers::global(cx).is_some_and(|registry| registry.read(cx).get(name).is_some())
}
