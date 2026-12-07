//! Writes to GitHub: every reply, resolve, new thread, posted note and submitted review goes
//! through [`post_with_confirm`], which asks first and sends at most once.
//!
//! The flow of one write:
//!
//! 1. It is refused, before any question, when the GitHub CLI is known not to be ready (the
//!    message says how to fix it), or when another write to the same [`WriteTarget`] is still in
//!    flight. One write per target is in flight at a time, across every window of the app.
//! 2. A yes/no question names the target and the first line of the text. Only `y` posts; RET and
//!    C-g answer no.
//! 3. The client is called exactly once. Nothing is retried.
//! 4. Success hands the new value back for the caller to update the thread or note in place. A
//!    failure gives its message; the caller keeps the typed text. When the outcome is unknown (the
//!    call timed out or the connection dropped after the request may have left), the thread list
//!    is read again through [`Write::verify`]: what it finds counts as posted, and otherwise the
//!    write may not have been posted and the user is told to check GitHub.
//!
//! A crash after the request left and before the local update needs no repair: the next refresh
//! reads the comment from GitHub. Only a command run by the user from a window reaches this
//! module, since the question needs a workspace and a window; no agent tool or workflow can post.

use std::sync::Arc;

use bongos_review_model::{
    Comment, GhError, GhStatus, GitHub, NewThread, PrKey, Thread, ThreadState, side_word,
};
use collections::HashSet;
use futures::FutureExt as _;
use futures::channel::oneshot;
use futures::future::BoxFuture;
use gpui::{App, Context, Global, Task, Window};
use workspace::Workspace;

use crate::gh::{GhStatusModel, gh_client, track};
use crate::note_blocks::heading_of;

/// The minibuffer host of the questions of review mode.
pub const PROMPT_HOST: &str = "review";

/// What a write whose outcome is unknown, and could not be found on GitHub, says.
pub const MAY_NOT_BE_POSTED: &str = "The write did not finish and GitHub could not confirm it: this may not have been posted; check GitHub. Your text is kept.";

/// What one write changes on GitHub: a thread, a note, or the review of a pull request.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct WriteTarget {
    pub key: PrKey,
    /// What in the pull request: `thread:<id>` for a thread, `new-thread:<place>` for a new
    /// thread on a line or a range.
    pub object: String,
}

impl WriteTarget {
    /// The thread `thread_id` of the pull request `key`.
    pub fn thread(key: PrKey, thread_id: &str) -> Self {
        Self {
            key,
            object: format!("thread:{thread_id}"),
        }
    }
}

impl WriteTarget {
    /// The new thread `new` of the pull request `key`: one per place, side and range.
    pub fn new_thread(key: PrKey, new: &NewThread) -> Self {
        let start = new.start_line.unwrap_or(new.line);
        Self {
            key,
            object: format!(
                "new-thread:{}:{}:{start}-{}",
                new.path,
                side_word(new.side),
                new.line
            ),
        }
    }
}

/// The targets with a write in flight, in the whole app.
#[derive(Default)]
struct InFlight(HashSet<WriteTarget>);

impl Global for InFlight {}

/// Whether a write to `target` is in flight.
pub fn is_in_flight(target: &WriteTarget, cx: &App) -> bool {
    cx.try_global::<InFlight>()
        .is_some_and(|in_flight| in_flight.0.contains(target))
}

/// Makes the call of a write, given the app's client.
pub type WriteCall<T> = Box<dyn FnOnce(Arc<dyn GitHub>) -> BoxFuture<'static, Result<T, GhError>>>;

/// One write to GitHub.
pub struct Write<T> {
    pub target: WriteTarget,
    /// The question, naming the target and the first line of the text.
    pub prompt: String,
    /// The one call that writes.
    pub call: WriteCall<T>,
    /// Reads GitHub again after an unknown outcome: the value when the write is found there.
    pub verify: WriteCall<Option<T>>,
}

/// How a write ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WriteOutcome<T> {
    /// Refused before the question, with the reason (and the fix, when there is one).
    Refused(String),
    /// Answered no (`n`, RET or C-g), or the question was closed.
    Declined,
    /// Posted; the value to update the thread or note with.
    Posted(T),
    /// The call failed and nothing was posted.
    Failed(String),
    /// The call's outcome is unknown and the write was not found on GitHub.
    Unknown(String),
}

/// Why a write to `target` is refused now, if it is: the CLI is known not to be ready, or a write
/// to the same target is in flight. A CLI whose state is not known yet is not refused; the call
/// itself says what is wrong.
pub fn refusal(target: &WriteTarget, cx: &mut App) -> Option<String> {
    let status = GhStatusModel::global(cx).read(cx).status();
    if let Some(reason) = status.and_then(not_ready_reason) {
        return Some(reason);
    }
    is_in_flight(target, cx).then(|| {
        "Already posting to this thread; wait for it to finish. Your text is kept.".to_string()
    })
}

/// What a write says when the CLI is in `status`, with the fix; `None` when it is ready.
pub fn not_ready_reason(status: GhStatus) -> Option<String> {
    let error = match status {
        GhStatus::Ready => return None,
        GhStatus::Missing => GhError::Missing.to_string(),
        GhStatus::LoggedOut => GhError::LoggedOut.to_string(),
        GhStatus::Offline => {
            "GitHub is unreachable. Try again once you are back online".to_string()
        }
    };
    Some(format!(
        "Nothing was posted: {error}. Once that is fixed, run `review: refresh` first, then try again. Your text is kept."
    ))
}

/// Runs `write`: refuses it, or asks, and on `y` calls the client once. The task ends with the
/// outcome; it never retries. The caller updates the thread or note in place on
/// [`WriteOutcome::Posted`] and keeps the typed text otherwise.
pub fn post_with_confirm<T: Send + 'static>(
    write: Write<T>,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Task<WriteOutcome<T>> {
    let Write {
        target,
        prompt,
        call,
        verify,
    } = write;
    if let Some(reason) = refusal(&target, cx) {
        return Task::ready(WriteOutcome::Refused(reason));
    }
    let (sender, receiver) = oneshot::channel();
    bongos_minibuffer::yes_or_no(
        workspace,
        PROMPT_HOST,
        prompt,
        false,
        move |yes, _window, cx| {
            if !yes {
                sender.send(WriteOutcome::Declined).ok();
                return;
            }
            // Another window may have started a write to the target while the question was open.
            if let Some(reason) = refusal(&target, cx) {
                sender.send(WriteOutcome::Refused(reason)).ok();
                return;
            }
            send(target, call, verify, sender, cx);
        },
        window,
        cx,
    );
    cx.spawn(async move |_, _| receiver.await.unwrap_or(WriteOutcome::Declined))
}

/// Marks `target` in flight, makes the one call and, after an unknown outcome, the check.
fn send<T: Send + 'static>(
    target: WriteTarget,
    call: WriteCall<T>,
    verify: WriteCall<Option<T>>,
    sender: oneshot::Sender<WriteOutcome<T>>,
    cx: &mut App,
) {
    cx.default_global::<InFlight>().0.insert(target.clone());
    let client = gh_client(cx);
    let sent = track(call(client.clone()), cx);
    cx.spawn(async move |cx| {
        let outcome = match sent.await {
            Ok(value) => WriteOutcome::Posted(value),
            // The CLI is not ready or the target is gone: the request was never accepted.
            Err(error @ (GhError::Missing | GhError::LoggedOut | GhError::NotFound)) => {
                WriteOutcome::Failed(format!("Nothing was posted: {error}. Your text is kept."))
            }
            // Anything else (a timeout, a 5xx, a reply the CLI could not parse, a killed CLI)
            // may have reached GitHub, so look there before saying anything.
            Err(_) => {
                let check = cx.update(|cx| track(verify(client), cx));
                match check.await {
                    Ok(Some(value)) => WriteOutcome::Posted(value),
                    Ok(None) | Err(_) => WriteOutcome::Unknown(MAY_NOT_BE_POSTED.to_string()),
                }
            }
        };
        cx.update(|cx| {
            cx.default_global::<InFlight>().0.remove(&target);
        });
        sender.send(outcome).ok();
    })
    .detach();
}

/// The first comment's author and the place of `thread`: `alice on src/money.rs:42`.
fn thread_place(thread: &Thread) -> String {
    let author = thread
        .comments
        .first()
        .map_or("the thread", |comment| comment.author.as_str());
    match thread.line.or(thread.original_line) {
        Some(line) => format!("{author} on {}:{line}", thread.path),
        None => format!("{author} on {}", thread.path),
    }
}

/// The question of a reply: `Post a reply to alice on src/money.rs:42? “First line”`.
pub fn reply_prompt(thread: &Thread, text: &str) -> String {
    format!(
        "Post a reply to {}? “{}” ",
        thread_place(thread),
        heading_of(text)
    )
}

/// The title of the editor block a reply is typed in.
pub fn reply_title(thread: &Thread) -> String {
    format!("reply to {}", thread_place(thread))
}

/// Whether `comment` is the viewer's comment with `body`, line endings and surrounding blank
/// space aside.
fn is_viewers_comment_with(comment: &Comment, body: &str) -> bool {
    let normalize = |text: &str| text.replace("\r\n", "\n").trim().to_string();
    comment.by_viewer && normalize(&comment.body) == normalize(body)
}

/// The write of a reply with `body` to `thread`, of the pull request `key`. It gives the thread
/// with the new comment added, to put in place of the old one.
pub fn reply_write(key: PrKey, thread: Thread, body: String) -> Write<Thread> {
    let target = WriteTarget::thread(key.clone(), &thread.id);
    let prompt = reply_prompt(&thread, &body);
    let thread_id = thread.id.clone();
    let call_body = body.clone();
    let call: WriteCall<Thread> = Box::new(move |client| {
        let mut thread = thread;
        client
            .reply(thread.id.clone(), call_body)
            .map(move |result| {
                result.map(|comment| {
                    thread.comments.push(comment);
                    thread
                })
            })
            .boxed()
    });
    let verify: WriteCall<Option<Thread>> = Box::new(move |client| {
        client
            .fetch_threads(key)
            .map(move |result| {
                result.map(|threads| {
                    threads.into_iter().find(|thread| {
                        thread.id == thread_id
                            && thread
                                .comments
                                .iter()
                                .any(|comment| is_viewers_comment_with(comment, &body))
                    })
                })
            })
            .boxed()
    });
    Write {
        target,
        prompt,
        call,
        verify,
    }
}

/// The question of a resolve or an unresolve: `Resolve the thread by alice on src/money.rs:42? `.
pub fn resolve_prompt(thread: &Thread, resolved: bool) -> String {
    let verb = if resolved { "Resolve" } else { "Unresolve" };
    format!("{verb} the thread by {}? ", thread_place(thread))
}

/// The write that resolves (`resolved` true) or reopens `thread` of the pull request `key`. It
/// gives the thread with its new state, to put in place of the old one. After an unknown outcome
/// the refetch counts as done when the thread has the wanted state.
pub fn resolve_write(key: PrKey, thread: Thread, resolved: bool) -> Write<Thread> {
    let target = WriteTarget::thread(key.clone(), &thread.id);
    let prompt = resolve_prompt(&thread, resolved);
    let wanted = if resolved {
        ThreadState::Resolved
    } else {
        ThreadState::Open
    };
    let thread_id = thread.id.clone();
    let call: WriteCall<Thread> = Box::new(move |client| {
        let mut thread = thread;
        client
            .set_resolved(thread.id.clone(), resolved)
            .map(move |result| {
                result.map(|()| {
                    thread.state = wanted;
                    thread
                })
            })
            .boxed()
    });
    let verify: WriteCall<Option<Thread>> = Box::new(move |client| {
        client
            .fetch_threads(key)
            .map(move |result| {
                result.map(|threads| {
                    threads
                        .into_iter()
                        .find(|thread| thread.id == thread_id && thread.state == wanted)
                })
            })
            .boxed()
    });
    Write {
        target,
        prompt,
        call,
        verify,
    }
}

/// The question of a new thread: `Start a new thread on src/money.rs:42 (new side)? “First line”`.
pub fn new_thread_prompt(new: &NewThread) -> String {
    let range = match new.start_line {
        Some(start) => format!("{start}-{}", new.line),
        None => new.line.to_string(),
    };
    format!(
        "Start a new thread on {}:{range} ({} side)? “{}” ",
        new.path,
        side_word(new.side),
        heading_of(&new.body)
    )
}

/// The thread of `threads` that is new (not one of `known`) and starts with the viewer's comment
/// with the body of `new`, on its file.
fn find_new_thread(threads: Vec<Thread>, new: &NewThread, known: &[String]) -> Option<Thread> {
    threads.into_iter().find(|thread| {
        thread.path == new.path
            && !known.contains(&thread.id)
            && thread
                .comments
                .first()
                .is_some_and(|comment| is_viewers_comment_with(comment, &new.body))
    })
}

/// The write of a new thread `new` on the pull request `key`, whose threads so far are `known`.
/// The call sends it once, then reads the threads to give the new thread; it gives `None` when
/// the thread was sent but the read could not show it, which the next refresh repairs. After an
/// unknown outcome the refetch counts as done when a new thread by the viewer with the same body
/// is there.
pub fn new_thread_write(key: PrKey, new: NewThread, known: Vec<String>) -> Write<Option<Thread>> {
    let target = WriteTarget::new_thread(key.clone(), &new);
    let prompt = new_thread_prompt(&new);
    let (call_key, call_new, call_known) = (key.clone(), new.clone(), known.clone());
    let call: WriteCall<Option<Thread>> = Box::new(move |client| {
        async move {
            client
                .new_thread(call_key.clone(), call_new.clone())
                .await?;
            let threads = client.fetch_threads(call_key).await.ok();
            Ok(threads.and_then(|threads| find_new_thread(threads, &call_new, &call_known)))
        }
        .boxed()
    });
    let verify: WriteCall<Option<Option<Thread>>> = Box::new(move |client| {
        client
            .fetch_threads(key)
            .map(move |result| {
                result.map(|threads| find_new_thread(threads, &new, &known).map(Some))
            })
            .boxed()
    });
    Write {
        target,
        prompt,
        call,
        verify,
    }
}
