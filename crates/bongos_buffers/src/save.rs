//! Saving a scratch buffer to a file. Every workspace asks for the path of a discardable buffer
//! in the minibuffer instead of the file dialog; a file buffer keeps the dialog. The answer goes
//! back to the pane, which writes the file; the registry turns the buffer into a file buffer once
//! it has one.

use std::{
    cell::RefCell,
    path::{Path, PathBuf},
    rc::Rc,
};

use bongos_minibuffer::{Outcome, Session, strict_yes_or_no};
use editor::Editor;
use futures::channel::oneshot;
use gpui::{App, Context, Entity, Global, Window};
use language::Buffer;
use settings::Settings as _;
use workspace::{ItemHandle, MinibufferMessageKind, MinibufferRouting, Workspace};

use crate::registry::ScratchBuffers;
use crate::settings::ScratchBuffersSettings;

/// The name the file prompt is routed under (`minibuffer.enabled_for`).
pub const WRITE_FILE_HOST: &str = "scratch_write_file";

/// The name the overwrite question is routed under (`minibuffer.enabled_for`).
pub const OVERWRITE_HOST: &str = "scratch_overwrite";

/// What the echo area says when a buffer is saved from a window of another project.
pub const OTHER_PROJECT_MESSAGE: &str = "Save this buffer from the window it was created in";

/// The prompt of the file name.
pub const WRITE_FILE_PROMPT: &str = "Write file: ";

/// What the echo area says when the directory of the typed path does not exist.
pub fn missing_directory_message(directory: &Path) -> String {
    format!("No such directory: {}", directory.display())
}

/// The question asked before an existing file is overwritten.
pub fn overwrite_question(path: &Path) -> String {
    format!("File {} exists; overwrite? (yes or no) ", path.display())
}

/// What the pane is answered: the paths to save to, or `None` for nothing to write.
pub type Answer = Option<Vec<PathBuf>>;

/// The sender of the answer, shared by every way the prompt can end; the first answer wins.
#[derive(Clone)]
pub struct Reply(Rc<RefCell<Option<oneshot::Sender<Answer>>>>);

impl Reply {
    /// Answers the pane, unless it was answered already.
    pub fn send(&self, answer: Answer) {
        if let Some(sender) = self.0.borrow_mut().take() {
            sender.send(answer).ok();
        }
    }
}

/// What a save of a scratch buffer asks of the save handler.
pub struct ScratchSaveRequest {
    /// The editor that was saved.
    pub editor: Entity<Editor>,
    /// Its buffer, a discardable one of this window's project.
    pub buffer: Entity<Buffer>,
    /// The name the registry knows the buffer by.
    pub name: String,
    /// The answer the pane waits for. A note destination answers `None` (the pane does nothing)
    /// and writes the note itself; a file destination goes through [`ask_file_path`].
    pub reply: Reply,
}

/// What the save of a scratch buffer is handed to while `scratch_buffers.save_flow` is on.
pub type ScratchSaveHandler = Rc<dyn Fn(ScratchSaveRequest, &mut Window, &mut Context<Workspace>)>;

#[derive(Default)]
struct ScratchSaveHandlerSlot(Option<ScratchSaveHandler>);

impl Global for ScratchSaveHandlerSlot {}

/// Sets the handler that saves scratch buffers while `scratch_buffers.save_flow` is on; the file
/// prompt asks otherwise. Replaces an earlier handler.
pub fn set_scratch_save_handler(handler: ScratchSaveHandler, cx: &mut App) {
    cx.set_global(ScratchSaveHandlerSlot(Some(handler)));
}

/// Installs the file prompt of scratch buffers on every workspace.
pub(crate) fn init(cx: &mut App) {
    cx.observe_new(|workspace: &mut Workspace, _, _| {
        workspace.set_new_path_prompt_override(Box::new(prompt_for_path));
    })
    .detach();
}

/// Asks for the file to save `item` to when it is a discardable buffer's editor; returns `None`
/// for anything else (or no item), so the usual prompt asks.
pub fn prompt_for_path(
    workspace: &mut Workspace,
    item: Option<&dyn ItemHandle>,
    suggested_name: Option<String>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Option<oneshot::Receiver<Answer>> {
    let editor = item?.downcast::<Editor>()?;
    let buffer = editor.read(cx).buffer().read(cx).as_singleton()?;
    if !buffer.read(cx).is_discardable() {
        return None;
    }
    let (sender, receiver) = oneshot::channel();
    let reply = Reply(Rc::new(RefCell::new(Some(sender))));
    let same_project = editor
        .read(cx)
        .project()
        .is_some_and(|project| project == workspace.project());
    if !same_project {
        echo(
            window,
            cx,
            OTHER_PROJECT_MESSAGE,
            MinibufferMessageKind::Error,
        );
        reply.send(None);
        return Some(receiver);
    }
    let registered = ScratchBuffers::global(cx)
        .and_then(|registry| registry.read(cx).name_of(&buffer).map(str::to_string));
    let handler = cx
        .try_global::<ScratchSaveHandlerSlot>()
        .and_then(|slot| slot.0.clone())
        .filter(|_| ScratchBuffersSettings::get_global(cx).save_flow);
    if let (Some(handler), Some(name)) = (handler, registered.clone()) {
        let request = ScratchSaveRequest {
            editor,
            buffer,
            name,
            reply,
        };
        handler(request, window, cx);
        return Some(receiver);
    }
    let name = registered.or(suggested_name).unwrap_or_default();
    ask_file_path(reply, &name, workspace, window, cx);
    Some(receiver)
}

/// Asks in the minibuffer for the file to save a scratch buffer named `name` to, and answers
/// `reply` with the path (after the checks of a missing directory and an existing file), or
/// `None` when it is canceled or refused.
pub fn ask_file_path(
    reply: Reply,
    name: &str,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let directory = default_directory(workspace, cx);
    let default = directory.join(file_name(name));
    let fs = workspace.project().read(cx).fs().clone();
    let weak_workspace = cx.weak_entity();
    let cancelled = reply.clone();
    let session = Session::string(WRITE_FILE_HOST, WRITE_FILE_PROMPT)
        .default(default.to_string_lossy().into_owned())
        .on_confirm(move |outcome, window, cx| {
            let Outcome::Input(input) = outcome else {
                reply.send(None);
                return;
            };
            let path = resolve(&directory, &input);
            window
                .spawn(cx, async move |cx| {
                    let parent = path.parent().map(Path::to_path_buf).unwrap_or_default();
                    let parent_is_dir = fs
                        .metadata(&parent)
                        .await
                        .ok()
                        .flatten()
                        .is_some_and(|metadata| metadata.is_dir);
                    if !parent_is_dir {
                        cx.update(|window, cx| {
                            let text = missing_directory_message(&parent);
                            echo(window, cx, &text, MinibufferMessageKind::Error);
                        })
                        .ok();
                        reply.send(None);
                        return;
                    }
                    let file_exists = fs
                        .metadata(&path)
                        .await
                        .ok()
                        .flatten()
                        .is_some_and(|metadata| !metadata.is_dir);
                    if !file_exists {
                        reply.send(Some(vec![path]));
                        return;
                    }
                    let question = overwrite_question(&path);
                    let answered = reply.clone();
                    let asked = cx
                        .update(|window, cx| {
                            weak_workspace.update(cx, |workspace, cx| {
                                strict_yes_or_no(
                                    workspace,
                                    OVERWRITE_HOST,
                                    question,
                                    move |answer, _, _| {
                                        answered.send((answer == Some(true)).then(|| vec![path]));
                                    },
                                    window,
                                    cx,
                                );
                            })
                        })
                        .is_ok_and(|asked| asked.is_ok());
                    // Without a workspace to ask in, nothing is saved.
                    if !asked {
                        reply.send(None);
                    }
                })
                .detach();
        })
        .on_cancel(move |_, _| cancelled.send(None));
    bongos_minibuffer::open(workspace, session, window, cx);
}

fn echo(window: &mut Window, cx: &mut App, text: &str, kind: MinibufferMessageKind) {
    MinibufferRouting::message(window, cx, text, kind);
}

/// The directory of the most recent file, else the first worktree, else the home directory.
fn default_directory(workspace: &Workspace, cx: &App) -> PathBuf {
    workspace
        .most_recent_active_path(cx)
        .and_then(|path| path.parent().map(Path::to_path_buf))
        .or_else(|| {
            workspace
                .project()
                .read(cx)
                .visible_worktrees(cx)
                .find_map(|worktree| Some(worktree.read(cx).as_local()?.abs_path().to_path_buf()))
        })
        .unwrap_or_else(|| util::paths::home_dir().clone())
}

/// The file name a scratch buffer's name suggests: the name without its surrounding asterisks.
fn file_name(name: &str) -> &str {
    name.strip_prefix('*')
        .and_then(|name| name.strip_suffix('*'))
        .filter(|name| !name.is_empty())
        .unwrap_or(name)
}

/// The typed path, with `~` expanded and a relative path taken from `directory`.
fn resolve(directory: &Path, input: &str) -> PathBuf {
    let input = input.trim();
    let path = if input == "~" {
        util::paths::home_dir().clone()
    } else if let Some(rest) = input.strip_prefix("~/") {
        util::paths::home_dir().join(rest)
    } else {
        PathBuf::from(input)
    };
    if path.is_absolute() {
        path
    } else {
        directory.join(path)
    }
}

#[cfg(test)]
#[path = "save_tests.rs"]
mod tests;
