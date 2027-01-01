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
//! 3. What must be on disk before the request leaves is written ([`Write::prepare`]: a note is
//!    marked `posting <time>`, so a crash during the call is found again); when that fails nothing
//!    is sent. Then the client is called exactly once. Nothing is retried.
//! 4. Success hands the new value back for the caller to update the thread or note in place. A
//!    failure gives its message; the caller keeps the typed text. When the outcome is unknown (the
//!    call timed out or the connection dropped after the request may have left), the thread list
//!    is read again through [`Write::verify`]: what it finds counts as posted, and otherwise the
//!    write may not have been posted and the user is told to check GitHub.
//!
//! A crash after the request left and before the local update needs no repair: the next refresh
//! reads the comment from GitHub, and settles a note left `posting` against it. Only a command run by the user from a window reaches this
//! module, since the question needs a workspace and a window; no agent tool or workflow can post.

use std::sync::Arc;
use std::time::SystemTime;

use bongos_review_model::{
    Comment, GhError, GhStatus, GitHub, NewThread, NoteAnchor, PrKey, Thread, ThreadState,
    side_word,
};
use collections::HashSet;
use futures::FutureExt as _;
use futures::channel::oneshot;
use futures::future::BoxFuture;
use gpui::{App, Context, Global, Task, Window};
use workspace::Workspace;

use crate::note_blocks::heading_of;
use bongos_review::gh::{GhStatusModel, gh_client, track};
use bongos_review::notes_file::posted_url;

/// The minibuffer host of the questions of review mode.
pub const PROMPT_HOST: &str = "review";

/// What a write whose outcome is unknown, and could not be found on GitHub, says.
pub const MAY_NOT_BE_POSTED: &str = "The write did not finish and GitHub could not confirm it: this may not have been posted; check GitHub. Your text is kept.";

/// What one write changes on GitHub: a thread, a note, or the review of a pull request.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct WriteTarget {
    pub key: PrKey,
    /// What in the pull request: `thread:<id>` for a thread, `new-thread:<place>` for a new
    /// thread on a line or a range, `note:<name>` for a note.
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

    /// The note `name` (its id, or its place and heading when it has none) of the pull request
    /// `key`.
    pub fn note(key: PrKey, name: &str) -> Self {
        Self {
            key,
            object: format!("note:{name}"),
        }
    }

    /// The review of the pull request `key`, which `review: submit` writes.
    pub fn review(key: PrKey) -> Self {
        Self {
            key,
            object: REVIEW_OBJECT.to_string(),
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

/// The [`WriteTarget::object`] of the review of a pull request.
const REVIEW_OBJECT: &str = "review";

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

/// Writes what must be on disk before a call leaves; an error (the message to show) means
/// nothing is sent.
pub type WritePrepare = Box<dyn FnOnce(&mut App) -> Task<Result<(), String>>>;

/// One write to GitHub.
pub struct Write<T> {
    pub target: WriteTarget,
    /// The question, naming the target and the first line of the text.
    pub prompt: String,
    /// Runs after `y` and before the call, while the target is in flight.
    pub prepare: Option<WritePrepare>,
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
        if target.object.starts_with("note:") {
            "Already posting this note; wait for it to finish. Your note is kept.".to_string()
        } else if target.object == REVIEW_OBJECT {
            "Already submitting this review; wait for it to finish. Your summary is kept."
                .to_string()
        } else {
            "Already posting to this thread; wait for it to finish. Your text is kept.".to_string()
        }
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
        prepare,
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
            send(target, prepare, call, verify, sender, cx);
        },
        window,
        cx,
    );
    cx.spawn(async move |_, _| receiver.await.unwrap_or(WriteOutcome::Declined))
}

/// Marks `target` in flight, prepares, makes the one call and, after an unknown outcome, the
/// check.
fn send<T: Send + 'static>(
    target: WriteTarget,
    prepare: Option<WritePrepare>,
    call: WriteCall<T>,
    verify: WriteCall<Option<T>>,
    sender: oneshot::Sender<WriteOutcome<T>>,
    cx: &mut App,
) {
    cx.default_global::<InFlight>().0.insert(target.clone());
    let client = gh_client(cx);
    let prepared = prepare.map(|prepare| prepare(cx));
    cx.spawn(async move |cx| {
        if let Some(prepared) = prepared
            && let Err(message) = prepared.await
        {
            cx.update(|cx| {
                cx.default_global::<InFlight>().0.remove(&target);
            });
            sender.send(WriteOutcome::Failed(message)).ok();
            return;
        }
        let sent = cx.update(|cx| track(call(client.clone()), cx));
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
        prepare: None,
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
        prepare: None,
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
/// with the body of `new`, on its file, side and lines. A first line equal to the last is no
/// range, as GitHub may write it either way.
pub(crate) fn find_new_thread(
    threads: Vec<Thread>,
    new: &NewThread,
    known: &[String],
) -> Option<Thread> {
    let range_start = |start: Option<u32>, line: u32| start.filter(|start| *start != line);
    threads.into_iter().find(|thread| {
        thread.path == new.path
            && thread.side == new.side
            && thread.line == Some(new.line)
            && range_start(thread.start_line, new.line) == range_start(new.start_line, new.line)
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
        prepare: None,
        call,
        verify,
    }
}

/// Where a note goes on GitHub, for its question: `a new thread on src/money.rs:42 (new)` or `a
/// comment on the pull request`.
fn note_place(anchor: &NoteAnchor) -> String {
    match anchor {
        NoteAnchor::Pr => "a comment on the pull request".to_string(),
        NoteAnchor::Line {
            path,
            line,
            end_line,
            side,
            ..
        } => {
            let range = match end_line {
                Some(end) => format!("{line}-{end}"),
                None => line.to_string(),
            };
            format!("a new thread on {path}:{range} ({})", side_word(*side))
        }
    }
}

/// The question of a note's post: `Post this note as a new thread on a.rs:2 (new)? “First line”`.
pub fn note_prompt(anchor: &NoteAnchor, body: &str) -> String {
    format!(
        "Post this note as {}? “{}” ",
        note_place(anchor),
        heading_of(body)
    )
}

/// The write that posts a note with `body` on `anchor`, of the pull request `key`: a new thread on
/// its lines at `commit` (the head the view shows), or a comment on the pull request. It gives the
/// address of the new comment. `prepare` marks the note `posting` before the call. The body is
/// sent unchanged, so the thread the call makes is the one a later refresh recognizes as this
/// note's (its first comment, by the viewer, with the note's body; see
/// [`bongos_review::notes_file::posted_url`]).
pub fn note_write(
    target: WriteTarget,
    anchor: NoteAnchor,
    commit: String,
    body: String,
    prepare: WritePrepare,
) -> Write<String> {
    let prompt = note_prompt(&anchor, &body);
    let call_body = body.clone();
    let call_anchor = anchor.clone();
    let key = target.key.clone();
    let call_key = key.clone();
    let call: WriteCall<String> = Box::new(move |client| match call_anchor {
        NoteAnchor::Pr => client.pr_comment(call_key, call_body),
        NoteAnchor::Line {
            path,
            line,
            end_line,
            side,
            ..
        } => client.new_thread(
            call_key,
            NewThread {
                commit,
                path,
                line: end_line.unwrap_or(line),
                side,
                start_line: end_line.map(|_| line),
                body: call_body,
            },
        ),
    });
    let verify: WriteCall<Option<String>> = Box::new(move |client| match anchor {
        // Pull request comments are not read back, so a lost answer cannot be confirmed: the
        // note returns to draft with the "check GitHub" notice, and posting it again may post it
        // twice. That risk is accepted over reading the whole conversation after every timeout.
        NoteAnchor::Pr => futures::future::ready(Ok(None)).boxed(),
        anchor @ NoteAnchor::Line { .. } => client
            .fetch_threads(key)
            .map(move |result| result.map(|threads| posted_url(&anchor, &body, &threads)))
            .boxed(),
    });
    Write {
        target,
        prompt,
        prepare: Some(prepare),
        call,
        verify,
    }
}

/// The time a `posting` marker records: UTC, to the second, as `2026-01-01T10:00:00Z`. A time
/// before the Unix epoch is written as the epoch.
pub fn posting_time(time: SystemTime) -> String {
    let seconds = time
        .duration_since(SystemTime::UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    let days = seconds / 86_400;
    let rest = seconds % 86_400;
    let (year, month, day) = civil_from_days(days);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}Z",
        rest / 3600,
        rest % 3600 / 60,
        rest % 60
    )
}

/// The calendar date `days` after 1970-01-01 (Howard Hinnant's `civil_from_days`).
fn civil_from_days(days: u64) -> (u64, u64, u64) {
    let z = days + 719_468;
    let era = z / 146_097;
    let day_of_era = z % 146_097;
    let year_of_era =
        (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
    let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
    let shifted_month = (5 * day_of_year + 2) / 153;
    let day = day_of_year - (153 * shifted_month + 2) / 5 + 1;
    let month = if shifted_month < 10 {
        shifted_month + 3
    } else {
        shifted_month - 9
    };
    let year = year_of_era + era * 400 + u64::from(month <= 2);
    (year, month, day)
}
