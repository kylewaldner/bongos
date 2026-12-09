//! What the commands of the other features do with a prefix argument, declared by action name so
//! this crate depends on none of them. A name nothing registers is never built, so a declaration
//! is harmless until its action exists; the app's tests build every name.

use gpui::App;

use crate::prefix_arg::{Meaning, declare};

/// Actions with a variant that takes the place of the plain one when an argument is given.
pub const REDIRECTS: [(&str, &str); 8] = [
    ("task::Advance", "task::AdvanceOverride"),
    ("chat::New", "chat::NewWithOptions"),
    ("chat::Open", "chat::OpenAny"),
    ("chat::ForkToTask", "chat::ForkToTaskAs"),
    ("task::New", "task::NewWithoutPlan"),
    ("prompts::Send", "prompts::SendWithoutMarking"),
    ("workflow::RetryStep", "workflow::RetryStepFresh"),
    ("review::ResolveThread", "review::UnresolveThread"),
];

/// Actions with a `count` field, each with the action a negative count swaps to.
pub const COUNT_FIELDS: [(&str, &str); 10] = [
    ("prompts::Previous", "prompts::Next"),
    ("prompts::Next", "prompts::Previous"),
    ("review::NextHunk", "review::PreviousHunk"),
    ("review::PreviousHunk", "review::NextHunk"),
    ("review::NextFile", "review::PreviousFile"),
    ("review::PreviousFile", "review::NextFile"),
    ("review::NextThread", "review::PreviousThread"),
    ("review::PreviousThread", "review::NextThread"),
    ("review::NextNote", "review::PreviousNote"),
    ("review::PreviousNote", "review::NextNote"),
];

/// Actions with a `count` field and no opposite: a negative count is not swapped.
pub const COUNT_ONLY: [&str; 1] = ["review::ExpandContext"];

/// Actions that have no use for an argument: it is cleared and they run once.
pub const IGNORED: [&str; 49] = [
    "emacs::ToggleMetaKey",
    "task::NewReview",
    "isearch::Forward",
    "isearch::Backward",
    "isearch::ForwardRegexp",
    "isearch::BackwardRegexp",
    "emacs::PopGlobalMark",
    "query_replace::QueryReplace",
    "query_replace::QueryReplaceRegexp",
    "query_replace::ReplaceString",
    "query_replace::ReplaceRegexp",
    "query_replace::Abort",
    "isearch::QueryReplace",
    "isearch::QueryReplaceRegexp",
    "review::Start",
    "review::Open",
    "review::Exit",
    "review::RunWorkflow",
    "review::RegenerateArtifact",
    "review::ShowArtifacts",
    "review::ToggleArtifactsStrip",
    "review::AskAgent",
    "review::SwitchPr",
    "review::DiffAgainstTrunk",
    "review::ToggleLayout",
    "review::ToggleViewed",
    "review::OpenInEditor",
    "review::ToggleDescription",
    "review::OpenInBrowser",
    "review::ShowThreads",
    "review::Reply",
    "review::UnresolveThread",
    "review::NewThread",
    "review::AddNote",
    "review::AddPrNote",
    "review::EditNote",
    "review::DeleteNote",
    "review::OpenNotesFile",
    "review::PostNote",
    "review::PruneNotes",
    "review::Submit",
    "review::SaveDraftBody",
    "review::CycleVerdict",
    "review::Refresh",
    "review::ToggleFileTree",
    "review::ToggleAllFiles",
    "review::DumpState",
    "review::SaveInput",
    "review::CancelInput",
];

/// Declares every meaning above.
pub(crate) fn declare_all(cx: &mut App) {
    for (name, target) in REDIRECTS {
        declare(cx, name, Meaning::Redirect(target));
    }
    for (name, opposite) in COUNT_FIELDS {
        declare(cx, name, Meaning::CountFieldSwap(opposite));
    }
    for name in COUNT_ONLY {
        declare(cx, name, Meaning::CountField);
    }
    for name in IGNORED {
        declare(cx, name, Meaning::Ignored);
    }
}
