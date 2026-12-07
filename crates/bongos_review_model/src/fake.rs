//! [`FakeGitHub`], a [`GitHub`] for tests: reads answer what was scripted, writes are recorded in
//! call order, and any call can be made to fail with a chosen [`GhError`].

use std::collections::{HashMap, VecDeque};
use std::sync::{Mutex, MutexGuard};

use futures::FutureExt;
use futures::future::BoxFuture;

use crate::github::{GhError, GitHub, NewThread};
use crate::github_parse::Operation;
use crate::key::{PrKey, RefName};
use crate::types::{PullRequest, StackEntry, Thread, Verdict};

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

#[derive(Default)]
struct State {
    auth: Option<GhError>,
    prs: HashMap<PrKey, PullRequest>,
    threads: HashMap<PrKey, Vec<Thread>>,
    stacks: HashMap<PrKey, Vec<StackEntry>>,
    failures: HashMap<Operation, VecDeque<GhError>>,
    writes: Vec<RecordedWrite>,
}

/// A [`GitHub`] that answers from scripted data.
///
/// - `auth_status` succeeds unless [`FakeGitHub::set_auth_error`] set an error.
/// - `fetch_pr`, `fetch_threads` and `fetch_stack` answer what was set for the key, and
///   [`GhError::NotFound`] when nothing was. `fetch_stack` ignores its refs.
/// - Every write succeeds and is appended to [`FakeGitHub::writes`].
/// - [`FakeGitHub::fail_next`] queues an error for an operation; the next call of that operation
///   takes it and fails with it. A failed write is not recorded, since it was not applied.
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
        let mut state = self.state();
        let result = match take_failure(&mut state, write.operation()) {
            Some(error) => Err(error),
            None => {
                state.writes.push(write);
                Ok(())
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

    fn reply(&self, thread_id: String, body: String) -> BoxFuture<'static, Result<(), GhError>> {
        self.write(RecordedWrite::Reply { thread_id, body })
    }

    fn set_resolved(
        &self,
        thread_id: String,
        resolved: bool,
    ) -> BoxFuture<'static, Result<(), GhError>> {
        self.write(RecordedWrite::SetResolved {
            thread_id,
            resolved,
        })
    }

    fn new_thread(&self, key: PrKey, thread: NewThread) -> BoxFuture<'static, Result<(), GhError>> {
        self.write(RecordedWrite::NewThread { key, thread })
    }

    fn pr_comment(&self, key: PrKey, body: String) -> BoxFuture<'static, Result<(), GhError>> {
        self.write(RecordedWrite::PrComment { key, body })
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
