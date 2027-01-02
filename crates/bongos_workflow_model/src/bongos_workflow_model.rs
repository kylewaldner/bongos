//! Workflow model for bongos: the definition format and its parser with line numbers, the layers a
//! definition resolves through, and prompt templates.
//!
//! This crate is plain Rust. [`validate()`] checks a parsed definition before anything starts, and
//! [`schema`] types node results. [`record`] is the run record (`run.toml` and the checkpoint log,
//! replayed into the run state), [`failure`] the closed list of failure reasons, [`inputs`] resolves
//! a definition's inputs against a task, and [`state_doc`] builds what a program node reads.
//! [`unsandboxed`] decides how a program starts when no OS sandbox is available. [`hold`] lists
//! what holds a run, and folds the run's status and waits from that list.
//! [`scheduler`] decides what a run does next from its definition and replayed state; `fake` (feature
//! `test-support`) drives it with scripted results, `record_fixtures` (same gate) holds shared
//! event-log builders, and `hold_reference` (same gate) frozen copies of the hold predicates.

pub mod branch_files;
pub mod branch_jobs;
pub mod definition;
pub mod env;
pub mod failing_tests;
pub mod failure;
#[cfg(any(test, feature = "test-support"))]
pub mod fake;
pub mod fan_width;
pub mod hold;
#[cfg(any(test, feature = "test-support"))]
pub mod hold_reference;
pub mod inputs;
pub mod layers;
pub mod layout;
pub mod prereq;
pub mod record;
#[cfg(any(test, feature = "test-support"))]
pub mod record_fixtures;
pub mod result;
pub mod scheduler;
pub mod schema;
pub mod source;
pub mod state_doc;
pub mod template;
pub mod unsandboxed;
pub mod validate;

pub use definition::{
    Definition, McpScope, OutcomeChannel, OverLimit, ParseError, ResultMode, Risk, StepKind,
    Warning, parse,
};
pub use env::{EnvEdit, SecretEnvValue};
pub use failure::{Failure, FailureClass, FailureReason, FailureWait, same_failure_key};
pub use fan_width::{Budget, Work, fan_width};
pub use inputs::{InputValue, resolve, resolve_declared};
pub use layers::{Layer, LayerDirs, Resolution, Resolved};
pub use layout::{GraphLayout, LayoutArc, LayoutEdge, LayoutNode, layout};
pub use prereq::{CannotArrive, PrereqCleared, PrereqPoint, PrereqReport, PrereqWait};
pub use record::{
    Attention, ClearedBy, ConsentAnswer, ConsentPending, DecisionEntry, DeferredStart, EnvWait,
    Event, JudgeVerdict, Judgment, LaneRef, NodeKey, NodeTier, ParsedLog, PassLimit, PolicyCounts,
    Question, RecordedDecision, Reply, ResumeWhy, Route, RoutedTry, RunOrigin, RunState,
    RunSubject, RunToml, RunTreeRecord, StopItem, StopOptions, TestModeRefusal, Tokens,
    UnattendedChoice, UnattendedSource, UsageLimitStop, VERIFY_PRE_NODE, VerifyOutcome,
    VerifyPhase, WaitAction, WaitKey, append, decision_resume_text, parse_log, repair, replay,
    seconds_between,
};
pub use scheduler::{
    Command, FreshRetryRefusal, Limits, Plan, check_fresh_retry, plan, resume_set, retry_set, step,
};
pub use schema::{
    OutputSchema, TypedField, TypedResult, TypedValue, check, document, document_from, json_schema,
};
pub use source::{
    DefinitionSource, FsSource, NeedsValidator, ValidationHook, WORKFLOWS_FOLDER, hook_folder,
};
pub use state_doc::StateDoc;
pub use template::{Scope, TemplateError};
pub use validate::{
    Ceilings, DefinitionsContext, Diagnostic, MachineContext, RETIRED_AGENT_TEXT, Severity,
    SpreadLimit, ValidationContext, has_errors, project_subject_problems, validate,
};

#[cfg(test)]
mod branch_files_tests;
#[cfg(test)]
mod definition_tests;
#[cfg(test)]
mod env_wait_tests;
#[cfg(test)]
mod failing_tests_tests;
#[cfg(test)]
mod failure_tests;
#[cfg(test)]
mod hold_tests;
#[cfg(test)]
mod inputs_tests;
#[cfg(test)]
mod layers_tests;
#[cfg(test)]
mod layout_tests;
#[cfg(test)]
mod policy_record_tests;
#[cfg(test)]
mod prereq_tests;
#[cfg(test)]
mod questions_tests;
#[cfg(test)]
mod record_tests;
#[cfg(test)]
mod result_tests;
#[cfg(test)]
mod routing_record_tests;
#[cfg(test)]
mod scheduler_tests;
#[cfg(test)]
mod schema_tests;
#[cfg(test)]
mod state_doc_tests;
#[cfg(test)]
mod template_tests;
#[cfg(test)]
mod unsandboxed_tests;
#[cfg(test)]
mod usage_record_tests;
#[cfg(test)]
mod validate_tests;
#[cfg(test)]
mod verify_record_tests;
