//! The model of review mode: pull request references and the ref names that may reach a git
//! refspec ([`key`]), the pull request data read from GitHub ([`types`]) and the clock that
//! ages and timestamps read ([`clock`]), and the GitHub contract with the `gh` command lines
//! that carry it out ([`github`]), the readers of GitHub's answers ([`github_parse`]) and a
//! scripted GitHub for tests ([`fake`]), the review notes file format ([`notes`]) with the life
//! of a note ([`lifecycle`]), the reader of a `git diff` file list ([`diff_list`]) and the
//! snapshots written for chat sessions ([`snapshot`]). Pure data and functions; no UI, no
//! processes and no file access.

pub mod clock;
pub mod diff_list;
pub mod fake;
pub mod github;
pub mod github_parse;
pub mod key;
pub mod lifecycle;
pub mod notes;
pub mod snapshot;
pub mod types;

pub use clock::{Clock, FakeClock, SystemClock};
pub use diff_list::{DiffListError, parse_diff_list};
pub use fake::{FAKE_VIEWER, FakeGitHub, RecordedWrite};
pub use github::{
    GH_HOST, GhError, GhRequest, GhStatus, GitHub, NewThread, auth_status_request, classify,
    classify_spawn_error, fetch_pr_request, fetch_stack_requests, fetch_threads_request,
    new_thread_request, percent_encode_query_value, pr_comment_request, reply_request,
    set_resolved_request, submit_review_request,
};
pub use github_parse::{
    GHOST, Operation, ParseCause, ParseError, ResolvedThread, graphql_data, parse_pr, parse_reply,
    parse_set_resolved, parse_stack, parse_threads,
};
pub use key::{ACCEPTED_FORMS, PrKey, PrRefError, RefName, RefNameError, parse_pr_ref};
pub use lifecycle::{
    FoldedNotes, HUNK_ANCHOR_LINES, NoteStatus, OUTDATED_THREADS_ONLY, Relocation, ThreadAnchor,
    ThreadPlace, TransitionError, anchor_thread, anchor_threads, effective_status, fold_into_body,
    relocate,
};
pub use notes::{
    Author, DEFAULT_AUTHOR, LineEnding, NewNote, Note, NoteAnchor, NoteEdit, NoteEditError,
    NoteRef, NoteState, NoteVerdict, NotesDoc, SNIPPET_MAX_LINES, TITLE_PREFIX, body_hash,
    edit_notes_text, parse_side_word, side_word, title_line,
};
pub use types::{
    Checks, ChecksState, Comment, FileStatus, PrFile, PrState, PullRequest, Side, StackEntry,
    Thread, ThreadState, Verdict,
};

#[cfg(test)]
mod clock_tests;
#[cfg(test)]
mod diff_list_tests;
#[cfg(test)]
mod fake_tests;
#[cfg(test)]
mod github_parse_tests;
#[cfg(test)]
mod github_tests;
#[cfg(test)]
mod key_tests;
#[cfg(test)]
mod lifecycle_tests;
#[cfg(test)]
mod notes_tests;
#[cfg(test)]
mod snapshot_tests;
#[cfg(test)]
mod types_tests;
