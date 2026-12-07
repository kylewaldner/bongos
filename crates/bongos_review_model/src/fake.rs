//! [`FakeGitHub`], a [`GitHub`] for tests: reads answer what was scripted, writes are recorded in
//! call order, and any call can be made to fail with a chosen [`GhError`].

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, MutexGuard};

use futures::FutureExt;
use futures::future::BoxFuture;

use crate::github::{GhError, GitHub, NewThread};
use crate::github_parse::Operation;
use crate::key::{PrKey, RefName};
use crate::types::{Comment, PullRequest, StackEntry, Thread, ThreadState, Verdict};

/// A write [`FakeGitHub`] applied, with its arguments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RecordedWrite {
    Reply {
        thread_id: String,
        body: String,
    },
    SetResolved {
        thread_id: String,
        resolved: bool,
    },
    NewThread {
        key: PrKey,
        thread: NewThread,
    },
    PrComment {
        key: PrKey,
        body: String,
    },
    SubmitReview {
        key: PrKey,
        commit: String,
        verdict: Verdict,
        body: String,
    },
}

impl RecordedWrite {
    pub fn operation(&self) -> Operation {
        match self {
            RecordedWrite::Reply { .. } => Operation::Reply,
            RecordedWrite::SetResolved { .. } => Operation::SetResolved,
            RecordedWrite::NewThread { .. } => Operation::NewThread,
            RecordedWrite::PrComment { .. } => Operation::PrComment,
            RecordedWrite::SubmitReview { .. } => Operation::SubmitReview,
        }
    }
}

/// The login the fake answers as, until [`FakeGitHub::set_viewer`] changes it.
pub const FAKE_VIEWER: &str = "viewer";

#[derive(Default)]
struct State {
    auth: Option<GhError>,
    prs: HashMap<PrKey, PullRequest>,
    threads: HashMap<PrKey, Vec<Thread>>,
    stacks: HashMap<PrKey, Vec<StackEntry>>,
    failures: HashMap<Operation, VecDeque<GhError>>,
    /// Errors given after the write was applied, as when the answer is lost on the way back.
    late_failures: HashMap<Operation, VecDeque<GhError>>,
    writes: Vec<RecordedWrite>,
    viewer: Option<String>,
}

/// A [`GitHub`] that answers from scripted data.
///
/// - `auth_status` succeeds unless [`FakeGitHub::set_auth_error`] set an error.
/// - `fetch_pr`, `fetch_threads` and `fetch_stack` answer what was set for the key, and
///   [`GhError::NotFound`] when nothing was. `fetch_stack` ignores its refs.
/// - Every write succeeds and is appended to [`FakeGitHub::writes`]. A reply also adds its
<<<<<<< HEAD
///   comment, by the viewer, to the thread it answers when a set thread list holds it, so a later
///   `fetch_threads` sees it. A resolve or unresolve sets the state of that thread the same way,
///   and a new thread is added, with its comment by the viewer, to the list set for its key.
=======
///   comment, by the viewer, to the thread it answers when a set thread list holds it, and a new
///   thread is added to the thread list set for its key, so a later `fetch_threads` sees them. A
///   new thread and a pull request comment answer a made-up address.
>>>>>>> origin/topic/19-review-surface
/// - [`FakeGitHub::fail_next`] queues an error for an operation; the next call of that operation
///   takes it and fails with it. A failed write is not recorded, since it was not applied.
/// - [`FakeGitHub::fail_next_after_applying`] queues an error that the next write of that
///   operation gives after it was applied and recorded: the request reached GitHub but its answer
///   was lost.
///
/// The state sits behind one mutex, so calls from several threads are recorded in the order
/// they took it. A poisoned mutex is recovered, so the fake never panics.
#[derive(Default)]
pub struct FakeGitHub {
    state: Mutex<State>,
}

impl FakeGitHub {
    pub fn new() -> Self {
        Self::default()
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Makes `auth_status` fail with `error` (until cleared with `None`).
    pub fn set_auth_error(&self, error: Option<GhError>) {
        self.state().auth = error;
    }

    /// The answer to `fetch_pr` for `pr.key`.
    pub fn set_pr(&self, pr: PullRequest) {
        self.state().prs.insert(pr.key.clone(), pr);
    }

    /// The answer to `fetch_threads` for `key`.
    pub fn set_threads(&self, key: PrKey, threads: Vec<Thread>) {
        self.state().threads.insert(key, threads);
    }

    /// The answer to `fetch_stack` for `key`, whatever the refs.
    pub fn set_stack(&self, key: PrKey, stack: Vec<StackEntry>) {
        self.state().stacks.insert(key, stack);
    }

    /// Queues `error` for the next call of `operation`.
    pub fn fail_next(&self, operation: Operation, error: GhError) {
        self.state()
            .failures
            .entry(operation)
            .or_default()
            .push_back(error);
    }

    /// Queues `error` for the next write of `operation`, given after the write was applied.
    pub fn fail_next_after_applying(&self, operation: Operation, error: GhError) {
        self.state()
            .late_failures
            .entry(operation)
            .or_default()
            .push_back(error);
    }

    /// The login of the user the fake answers as; [`FAKE_VIEWER`] until set.
    pub fn set_viewer(&self, login: impl Into<String>) {
        self.state().viewer = Some(login.into());
    }

    /// The writes applied so far, in call order.
    pub fn writes(&self) -> Vec<RecordedWrite> {
        self.state().writes.clone()
    }

    /// Panics while holding the state lock, so a test can check the fake recovers.
    #[cfg(test)]
    pub(crate) fn poison(&self) {
        let _state = self.state();
        panic!("poisoning the fake's lock on purpose");
    }

    fn read<T: Clone + Send + 'static>(
        &self,
        operation: Operation,
        answer: impl FnOnce(&State) -> Option<T>,
    ) -> BoxFuture<'static, Result<T, GhError>> {
        let mut state = self.state();
        let result = match take_failure(&mut state, operation) {
            Some(error) => Err(error),
            None => answer(&state).ok_or(GhError::NotFound),
        };
        futures::future::ready(result).boxed()
    }

    fn write(&self, write: RecordedWrite) -> BoxFuture<'static, Result<(), GhError>> {
        self.write_with(write, |_| ())
    }

    /// Records `write` unless a failure was queued, applies `apply` to the state and answers its
    /// value, or the late failure queued for the operation.
    fn write_with<T: Send + 'static>(
        &self,
        write: RecordedWrite,
        apply: impl FnOnce(&mut State) -> T,
    ) -> BoxFuture<'static, Result<T, GhError>> {
        let mut state = self.state();
        let operation = write.operation();
        let result = match take_failure(&mut state, operation) {
            Some(error) => Err(error),
            None => {
                state.writes.push(write);
                let value = apply(&mut state);
                match take_late_failure(&mut state, operation) {
                    Some(error) => Err(error),
                    None => Ok(value),
                }
            }
        };
        futures::future::ready(result).boxed()
    }
}

fn take_failure(state: &mut State, operation: Operation) -> Option<GhError> {
    state
        .failures
        .get_mut(&operation)
        .and_then(VecDeque::pop_front)
}

fn take_late_failure(state: &mut State, operation: Operation) -> Option<GhError> {
    state
        .late_failures
        .get_mut(&operation)
        .and_then(VecDeque::pop_front)
}

/// Adds a comment by the viewer to the thread `thread_id`, wherever a set thread list holds it,
/// and returns the comment.
fn add_reply(state: &mut State, thread_id: &str, body: String) -> Comment {
    let number = state.writes.len();
    let comment = Comment {
        id: format!("fake-reply-{number}"),
        author: state
            .viewer
            .clone()
            .unwrap_or_else(|| FAKE_VIEWER.to_string()),
        body,
        created_at: String::new(),
        url: String::new(),
        by_viewer: true,
    };
    for threads in state.threads.values_mut() {
        if let Some(thread) = threads.iter_mut().find(|thread| thread.id == thread_id) {
            thread.comments.push(comment.clone());
        }
    }
    comment
}

<<<<<<< HEAD
/// Sets the state of the thread `thread_id`, wherever a set thread list holds it.
fn set_thread_state(state: &mut State, thread_id: &str, resolved: bool) {
    let wanted = if resolved {
        ThreadState::Resolved
    } else {
        ThreadState::Open
    };
    for threads in state.threads.values_mut() {
        if let Some(thread) = threads.iter_mut().find(|thread| thread.id == thread_id) {
            thread.state = wanted;
        }
    }
}

/// Adds the thread `new`, with its one comment by the viewer, to the thread list set for `key`.
fn add_thread(state: &mut State, key: &PrKey, new: &NewThread) {
    let number = state.writes.len();
=======
/// Adds a thread with one comment by the viewer for `new` to the thread list set for `key`, when
/// one is set, and returns the comment's address.
fn add_thread(state: &mut State, key: &PrKey, new: NewThread) -> String {
    let number = state.writes.len();
    let url = format!("{}#discussion_fake-{number}", key.url());
>>>>>>> origin/topic/19-review-surface
    let comment = Comment {
        id: format!("fake-comment-{number}"),
        author: state
            .viewer
            .clone()
            .unwrap_or_else(|| FAKE_VIEWER.to_string()),
<<<<<<< HEAD
        body: new.body.clone(),
        created_at: String::new(),
        url: String::new(),
=======
        body: new.body,
        created_at: String::new(),
        url: url.clone(),
>>>>>>> origin/topic/19-review-surface
        by_viewer: true,
    };
    if let Some(threads) = state.threads.get_mut(key) {
        threads.push(Thread {
            id: format!("fake-thread-{number}"),
<<<<<<< HEAD
            path: new.path.clone(),
=======
            path: new.path,
>>>>>>> origin/topic/19-review-surface
            line: Some(new.line),
            start_line: new.start_line,
            original_line: Some(new.line),
            side: new.side,
            state: ThreadState::Open,
            outdated: false,
            diff_hunk: String::new(),
            comments: vec![comment],
        });
    }
<<<<<<< HEAD
=======
    url
>>>>>>> origin/topic/19-review-surface
}

impl GitHub for FakeGitHub {
    fn auth_status(&self) -> BoxFuture<'static, Result<(), GhError>> {
        let mut state = self.state();
        let result = match take_failure(&mut state, Operation::AuthStatus) {
            Some(error) => Err(error),
            None => match &state.auth {
                Some(error) => Err(error.clone()),
                None => Ok(()),
            },
        };
        futures::future::ready(result).boxed()
    }

    fn fetch_pr(&self, key: PrKey) -> BoxFuture<'static, Result<PullRequest, GhError>> {
        self.read(Operation::FetchPr, |state| state.prs.get(&key).cloned())
    }

    fn fetch_threads(&self, key: PrKey) -> BoxFuture<'static, Result<Vec<Thread>, GhError>> {
        self.read(Operation::FetchThreads, |state| {
            state.threads.get(&key).cloned()
        })
    }

    fn fetch_stack(
        &self,
        key: PrKey,
        _base_ref: RefName,
        _head_ref: RefName,
    ) -> BoxFuture<'static, Result<Vec<StackEntry>, GhError>> {
        self.read(Operation::FetchStack, |state| {
            state.stacks.get(&key).cloned()
        })
    }

    fn reply(
        &self,
        thread_id: String,
        body: String,
    ) -> BoxFuture<'static, Result<Comment, GhError>> {
        let write = RecordedWrite::Reply {
            thread_id: thread_id.clone(),
            body: body.clone(),
        };
        self.write_with(write, move |state| add_reply(state, &thread_id, body))
    }

    fn set_resolved(
        &self,
        thread_id: String,
        resolved: bool,
    ) -> BoxFuture<'static, Result<(), GhError>> {
        let write = RecordedWrite::SetResolved {
            thread_id: thread_id.clone(),
            resolved,
        };
        self.write_with(write, move |state| {
            set_thread_state(state, &thread_id, resolved)
        })
    }

<<<<<<< HEAD
    fn new_thread(&self, key: PrKey, thread: NewThread) -> BoxFuture<'static, Result<(), GhError>> {
=======
    fn new_thread(
        &self,
        key: PrKey,
        thread: NewThread,
    ) -> BoxFuture<'static, Result<String, GhError>> {
>>>>>>> origin/topic/19-review-surface
        let write = RecordedWrite::NewThread {
            key: key.clone(),
            thread: thread.clone(),
        };
<<<<<<< HEAD
        self.write_with(write, move |state| add_thread(state, &key, &thread))
=======
        self.write_with(write, move |state| add_thread(state, &key, thread))
>>>>>>> origin/topic/19-review-surface
    }

    fn pr_comment(&self, key: PrKey, body: String) -> BoxFuture<'static, Result<String, GhError>> {
        let url_key = key.clone();
        self.write_with(RecordedWrite::PrComment { key, body }, move |state| {
            format!("{}#issuecomment-fake-{}", url_key.url(), state.writes.len())
        })
    }

    fn submit_review(
        &self,
        key: PrKey,
        commit: String,
        verdict: Verdict,
        body: String,
    ) -> BoxFuture<'static, Result<(), GhError>> {
        self.write(RecordedWrite::SubmitReview {
            key,
            commit,
            verdict,
            body,
        })
    }
}
