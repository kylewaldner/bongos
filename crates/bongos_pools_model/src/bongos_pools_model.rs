//! Declaration model for pools, queues and triggers: the three declaration files parsed with line
//! numbers (an unknown key is an error), the grammar of a `needs` entry, schedule parsing, and the
//! per-folder validation that names file and line; the grant rule over a table of pools, the
//! holders of those pools with their liveness and enclosure, and the wait-for graph that refuses
//! a deadlocking request; queue items, the check of a push's fields, `pulls` entries and the
//! unattended choice of an item's run; the links between items and tasks, which items a pull may
//! pick and the check that refuses a deadlocking link; the judgment of which holds of hosted job
//! slots are dead because their slot has no live run.
//!
//! This crate is plain Rust: no gpui, no store, no file access. A missing file is the empty text.

pub mod attempt;
pub mod condition;
pub mod dead_holds;
pub mod decl;
pub mod dedupe;
pub mod grant;
pub mod holder;
pub mod item_scrub;
pub mod links;
pub mod needs;
pub mod queue;
pub mod retry;
pub mod schedule;
pub mod scope;
pub mod source;
pub mod validate;
pub mod wait_for;

pub use attempt::{
    AttemptFacts, AttemptKind, DIAGNOSIS_DEFINITIONS, DIAGNOSIS_ENGINE, LostClass, classify,
    diagnosis_target,
};
pub use condition::{ConditionView, Edge, Observation, TaskFacts, edge, evaluate, observe};
pub use dead_holds::{
    DeadHold, DeadReason, PoolHold, SLOT_ENGINE_PREFIX, SlotRuns, judge as judge_dead_holds,
};
pub use decl::{
    Action, AllDone, ExhaustedAction, FieldType, Guard, GuardCheck, ItemField, LaneFields, On,
    Parsed, PoolDecl, PoolKind, PoolScope, QueueDecl, RUN_SOURCES, RunResult, TriggerDecl,
    lane_fields, parse_pools, parse_queues, parse_triggers, parse_triggers_for_tests,
};
pub use dedupe::{STOPS_KEPT, fold, target};
pub use grant::{
    Admit, Blocked, Blockers, Grant, GrantedPool, GuardReading, GuardReadings, GuardState,
    GuardValue, Hold, PoolState, PoolTable, PoolWait, QueueError, Request, RequestId, Satisfied,
    Timestamp, WaitStatus, Waiter, admit_now, blocking_holds, check_own_hold, grant, try_now,
    wait_status,
};
pub use holder::{
    Holder, HolderLabel, HolderPath, HostRef, Level, OwnerKey, Probe, ProcRef, Pruned, alive,
    prune, waiter_alive,
};
pub use item_scrub::{ItemParts, ItemScrub, scrub_item_parts};
pub use links::{FixHold, FixPlan, FixWait, ItemStanding, check_links, plan};
pub use needs::{Need, NeedMode, parse_need};
pub use queue::{
    BaseFix, Claim, ClaimBy, Ended, Failure, Healing, Item, ItemRefusal, ItemState, Link, LinkKind,
    LinkNote, MAX_LINK_NOTES, NO_SECRET, Priority, PullsEntry, QUEUES_NAMESPACE, Stamp, StopEntry,
    TaskBranch, Unattended, UnattendedFrom, check_fields, item_inputs, item_key, item_prefix,
    oldest_takeable, parse_pulls, parse_pulls_entry, queue_unattended, secret_field, seq_key,
    unattended_choice,
};
pub use retry::{
    EnvironmentEnd, ExhaustReason, LOST_RUNNER, ReleaseVersion, Retried, Retry, Target, Under,
};
pub use schedule::{
    EffectiveSchedule, GuardFigure, ProfileSchedule, Schedule, ScheduleLayer, SlotDecision,
    TimeOfDay, Weekday, decide_slots, effective_schedule, missed_note, next_slot, parse_duration,
    parse_every, parse_time, parse_timer, parse_weekday, slot_key,
};
pub use source::{Diagnostic, Located, ParseError, SCHEMA_VERSION};
pub use validate::{Problem, validate_pools, validate_queues, validate_triggers};
pub use wait_for::{
    CycleLink, EdgeEnd, OwnerEdge, Refused, WaitEdge, judge, project_side_edges, would_cycle,
    would_cycle_through,
};

#[cfg(test)]
mod condition_tests;
#[cfg(test)]
mod dead_holds_tests;
#[cfg(test)]
mod decl_tests;
#[cfg(test)]
mod dedupe_tests;
#[cfg(test)]
mod grant_prop_tests;
#[cfg(test)]
mod grant_tests;
#[cfg(test)]
mod holder_tests;
#[cfg(test)]
mod item_scrub_redactor_tests;
#[cfg(test)]
mod item_scrub_tests;
#[cfg(test)]
mod links_prop_tests;
#[cfg(test)]
mod links_tests;
#[cfg(test)]
mod needs_tests;
#[cfg(test)]
mod queue_tests;
#[cfg(test)]
mod retry_tests;
#[cfg(test)]
mod schedule_prop_tests;
#[cfg(test)]
mod schedule_tests;
#[cfg(test)]
mod scope_tests;
#[cfg(test)]
mod slot_tests;
#[cfg(test)]
mod test_zone;
#[cfg(test)]
mod validate_tests;
#[cfg(test)]
mod wait_for_prop_tests;
#[cfg(test)]
mod wait_for_tests;
