//! Project repositories: a project's definitions kept in a git repository, the per-machine
//! record of where each one lives, the creation of a new one, and its live state store.

mod add_existing;
mod adoption;
mod amending;
mod approval;
mod approval_audit;
mod authority;
mod authority_settings;
mod backup;
mod builtin_checks;
mod changes;
mod check_run;
mod check_settings;
mod convert;
mod create;
mod declared_checks;
mod definition_files;
mod definition_rules;
mod diffs;
mod document_checks;
mod git;
mod github_lanes_settings;
mod grants;
mod history;
mod host_boundary;
mod integrity;
mod landing;
mod landing_checks;
mod landing_queue;
mod listing;
mod loader;
mod locations;
mod master;
mod move_coordinator;
mod moves;
mod outcome;
mod peer;
mod pins;
mod project_hooks;
mod project_values;
mod protected;
mod quick_edit;
mod record_checks;
mod registries;
mod release;
mod remove;
mod remove_checks;
mod remove_exec;
mod remove_paths;
mod repo_error;
mod restore;
pub mod router;
mod rules;
mod script_check;
mod settings;
mod sink;
mod snapshot;
mod state;
mod state_branch;
mod state_hooks;
mod state_ops;
#[cfg(feature = "test-support")]
pub mod test_signer;
mod tree_checks;
mod working_copies;

pub use add_existing::{AddExistingRequest, AddExistingSource, AddedProject};
pub use adoption::{ADOPTED_APPROVALS_NAMESPACE, AdoptionRow};
pub use amending::KEEPS_AMENDING;
pub use approval::{
    ApprovalHook, ApprovalHooks, ApprovalInput, ApprovalRow, ChatTaskLookup,
    MOVE_NEEDS_A_SIGNATURE, MOVE_ROLLBACK_NAMESPACE, OwnSubtreeHook, PresignedRefused,
};
pub use approval_audit::{
    ADOPTED_MERGE_DIFFERS, AUDIT_PROGRESS_EVERY, ApprovalAudit, AuditedLanding,
    COULD_NOT_READ_COMMIT, COULD_NOT_READ_MAIN, NO_LANDING_RECORD,
    ROOT_CHANGED_SINCE_FIRST_LANDING,
};
pub use authority::{
    AUTHORITY_NAMESPACE, AfterRefresh, AuthorityDropped, AuthorityFactory, AuthorityOpen,
    AuthoritySystem, AuthoritySystems, BackupMode, Decision, EngineEnvironment, FetchedMain, Fresh,
    HandoffBundle, HandoffSide, LOCAL_RECORD_PREFIX, LandingRoute, LedgerAppend, LedgerRead,
    LocalAuthority, MergedRequest, Missing, REMOTE_REFS_BACKUP_OFF, RecordWrite, RefreshReport,
    RemoteLanding, RemoteLock, RemoteLockGuard, RemoteMain, RemoteRestore, RequestToSend,
    RetryWaiter, SOURCE_FACTS_KEY, SentRequest, SharedLocks, SharedState, SharedWrites, StateError,
    SwapOutcome, Swapped, Versioned, WeakProjectRepo, fresh_read_provenance, local_record_key,
    swap_with_retry,
};
pub use authority_settings::{
    AuthoritySettings, DEFAULT_FRESH_SECONDS, DEFAULT_MAX_WRITES_PER_MINUTE,
    DEFAULT_REFRESH_INTERVAL_SECONDS,
};
pub use backup::{
    BACKUP_TICK, BACKUPS_HELD_NOTE, BackupOptions, BackupStatus, CopyResult, DEFAULT_STATE_BRANCH,
    DRIVE_FAILURE_SENTENCE, LAST_SNAPSHOT_KEY, NOT_BACKED_UP_NO_REMOTE, PUSH_TIMEOUT, PushResult,
    PushTimeout, RUN_RECORDS_LOCAL_SENTENCE, RunRecordCopyStatus, SnapshotOutcome, SnapshotReason,
    SnapshotRecord, retry_delay,
};
pub use bongos_project_repo_model::checks::{
    AmendOutcome, CheckOutcome, CheckPhase, HoldReason, LiveFacts, LiveSource, MoveHold, Stamp,
};
pub use bongos_project_repo_model::checks::{
    ApprovalBasis, ApprovalOpinion, ApprovalPolicy, ApprovalVerdict, AutomaticRule,
};
pub use bongos_project_repo_model::convert::{
    CONVERSION_COMMIT_MESSAGE, CONVERTING_PREFIX, ConversionSummary, DEFAULT_ONEOFFS_TITLE,
    Rejected,
};
pub use bongos_project_repo_model::moves::{
    DroppedEdge, MovePlan, MoveRefusal, MoveRequest, MovedTask, ProjectRef,
};
pub use builtin_checks::schema_check_files;
pub use changes::{AmendCommit, ChangeFilter, ChangeRow, ChangeState};
pub use check_run::CheckResult;
pub use check_settings::CheckSettings;
pub use convert::{
    ConversionPreview, ConvertError, ConvertOptions, ConvertedProject, OldFormatState,
    OldProjectClaim, OldSource, claim_old_project_start, clean_stale_conversions, convert,
    convert_all, is_converting, preview, preview_all, unconverted_sources,
};
pub use create::MAIN_BRANCH;
pub use create::{CreateError, CreateRequest, LayoutTemplates, ProjectRepo};
pub use declared_checks::{DeclaredCheck, entry_problems_in_files, entry_problems_in_tree};
pub use definition_files::definition_files_at;
pub use definition_rules::{DefinitionRuleSet, RuleSetSnapshot, run_hooks};
pub use diffs::{TaskAwareDiff, TaskMove};
pub use document_checks::{
    DOCUMENT_CHANGED, DOCUMENT_CONFINED_CHECK, DOCUMENT_UNCHANGED_CHECK, DOCUMENT_WRITES_NAMESPACE,
    DocumentWrite,
};
pub use git::{
    CommitId, DEFAULT_IDENTITY_EMAIL, DEFAULT_IDENTITY_NAME, Git, GitError, Identity, ListedCommit,
    PushFailure, RebaseOutcome, RefSwap, TreeEntry, TreeId, TreeRef, classify_push_failure,
    is_valid_branch_name,
};
pub use github_lanes_settings::{
    DEFAULT_PR_POLL_SECONDS, DEFAULT_SETUP_HANDOFF_STATEMENT_SECONDS,
    DEFAULT_STATUS_REFRESH_SECONDS, GithubLanesSettings,
};
pub use grants::APPROVAL_GRANTS_NAMESPACE;
pub use history::{AuthorFilter, EndedState, HistoryEntry, HistoryFilter, MAX_HISTORY_DAYS};
pub use host_boundary::HostBoundary;
pub use integrity::NeedsSignature;
pub use landing::{
    COMPATIBILITY_SAFE_LINE, COMPATIBILITY_STOP_LINE, DEFAULT_SECRET_PATTERNS, LANDED_ON_REMOTE,
    LANDING_ABANDONED, LANDING_LOCK_HELD_BY, LandMode, LandOptions, LandRequest, LandingEvent,
    LandingResult, MAIN_DIVERGED, MAIN_REF, MASTER_IS_SPLIT, RepoEvent, SENT_AS_PULL_REQUEST,
    UNSAVED_EDITS, WAITING_MASTER_SPLIT, parse_compatibility_line, take_compatibility_line,
};
pub use landing_checks::{
    AmendingCheck, CheckInput, CheckKindParser, CheckRegistry, FolderValidator, FolderValidatorFn,
    LandingCheck, LandingChecks, LivePrefetch, LiveSources, WorkflowResolver, registered_checks,
};
pub use listing::{AmendedBy, ChangeListing, ListedChange};
pub use loader::{LoadedProject, StateHandle, load_definition_tree};
pub use locations::{LOCATIONS_FILE, Location, LocationError, RepositoryLocations};
pub use master::{
    Adoption, HistoryKind, HistoryRow, MasterStatus, NOT_A_LANDING, OutsideChange, Recovery,
    Resolved, SplitMaster, SplitResolution, UNAPPROVED_OUTSIDE_CHANGE,
    UNCONFIRMED_AUTHORITY_CHANGE, landed_ref, outside_ref,
};
pub use move_coordinator::{MoveCoordinator, MoveOutcome};
pub use moves::{MOVE_CLAIMS_NAMESPACE, MOVES_NAMESPACE, MovePhase, MoveRecord, MoveRole};
pub use outcome::{CheckFailure, LandingEnd, LandingRefusal, LandingWait, MASTER_MOVED_PREFIX};
pub use peer::{ClientKind, PeerIdentity, peer_identity};
pub use pins::PinGuard;
pub use project_hooks::{
    ProjectHooks, extend_unique, project_hooks, project_hooks_or_install, set_project_hooks,
};
pub use project_values::{
    OVERRIDABLE_PROJECT_KEYS, ProjectValue, ProjectValueOverride, ProjectValueOverrides,
    SNAPSHOT_INTERVAL_KEY, STATE_RETRY_BASE_DELAY_KEY, STATE_RETRY_MAX_DELAY_KEY,
    STATE_RETRY_MAX_KEY, ValueSource,
};
pub use protected::hosted_settings_refusal;
pub use quick_edit::{
    LANDING_MARK, NOT_LANDED_MARK, QUICK_EDIT_APPROVAL_GONE, QUICK_EDIT_APPROVAL_WAIT,
    QUICK_EDIT_NEEDS_A_SIGNATURE, QUICK_EDITS_NAMESPACE, QuickEdit, QuickEditStarted, check_fresh,
    written_tasks,
};
pub use record_checks::{
    RECORD_APPENDS_NAMESPACE, RECORD_CHANGED, RECORD_CONFINED_CHECK, RECORD_UNCHANGED_CHECK,
    RECORDS_BY_APPEND_CHECK, RecordAppend,
};
pub use registries::{ActivitySource, MachineRecordSource, StateExporter, remove_files};
pub use remove::{
    LostItem, LostKind, Part, PartAction, PartKind, Refusal, RemovalInProgress, RemovePlan,
    RemoveReport, RemoveRequest, fingerprint, human_size, render_listing, render_report,
};
pub use remove_checks::{LiveWriter, PlanError, RemoveFacts, plan_removal};
pub use remove_exec::{CHANGED_SINCE_LISTING, execute_removal};
pub use remove_paths::{is_within, resolve as resolve_path};
pub use repo_error::RepoError;
pub use restore::{
    FORMAT_KIND, FORMAT_VERSION, MissingRunRecord, MissingWorktree, NamespaceChange,
    REMOTE_STATE_REF, REPLACED_DIR, RUN_RECORD_MISSING, RestoreCandidate, RestoreCandidates,
    RestoreOutcome, RestorePreview, RestoreSource, SourceKind, WORKTREE_MISSING, WithheldNote,
};
pub use rules::{
    Contributor, InstalledRules, OpenProject, OpenProjects, RuleContext, install_contributor,
    installed_rules, set_open_projects, set_workflow_kind, set_workflow_layers,
};
pub use script_check::ScriptCheck;
pub use settings::ProjectRepositorySettings;
pub use sink::{LocalSink, PersonClaim, RefusingSink, RepoCommand, RepoReply, StateSink};
pub use snapshot::{
    FORMAT_FILE, FORMAT_LINE, RESERVED_NAMES, RUNS_FILE, RUNS_NAMESPACE, Secrets, Snapshot,
    TASKS_DIR, WITHHELD_FILE, WITHHELD_SECRET, Withheld, WithheldReason,
};
pub use state::{
    ImportReason, KvRead, KvTx, OpenError, RELEASED_MESSAGE, STATE_DB_SCHEMA, StateEvent,
    StateRead, StateReader, StateStore, StateTx, StateWriter, VERIFIED_COMMIT_KEY,
};
pub use state_branch::{SNAPSHOT_INDEX_FILE, state_ref};
pub use state_hooks::{
    StateApplyChange, StateApplyHook, StateApplyHooks, StateApplyHooksExt, TaskTouch,
};
pub use state_ops::{SETTABLE_FIELDS, StateOp};
pub use tree_checks::{
    OwnedTreeFiles, RULES as BUILTIN_RULES, TreeCheck, TreeCheckFn, TreeFiles, contribute_builtins,
    outcome_diagnostics, refusal_diagnostics,
};
pub use working_copies::{
    AbandonRefused, WorkingCopy, clean_name, fresh_name, generated_name, protect_files,
};

/// Registers the settings of project repositories, and rebuilds the installed definition rules
/// whenever the settings they read change.
pub fn init(cx: &mut gpui::App) {
    use ::settings::Settings as _;
    ProjectRepositorySettings::register(cx);
    AuthoritySettings::register(cx);
    GithubLanesSettings::register(cx);
    rules::refresh_settings(cx);
    install_contributor(BUILTIN_RULES, cx);
    cx.observe_global::<::settings::SettingsStore>(rules::refresh_settings)
        .detach();
}

#[cfg(test)]
mod add_existing_tests;
#[cfg(test)]
mod adoption_tests;
#[cfg(test)]
mod amending_tests;
#[cfg(test)]
mod approval_audit_tests;
#[cfg(test)]
mod approval_tests;
#[cfg(test)]
mod approver_states_tests;
#[cfg(test)]
mod authority_tests;
#[cfg(test)]
mod backup_tests;
#[cfg(test)]
mod check_fakes;
#[cfg(test)]
mod convert_tests;
#[cfg(test)]
mod create_tests;
#[cfg(test)]
mod document_checks_tests;
#[cfg(test)]
mod evidence_tests;
#[cfg(test)]
mod fake_authority_tests;
#[cfg(test)]
mod git_tests;
#[cfg(test)]
mod grants_tests;
#[cfg(test)]
mod history_tests;
#[cfg(test)]
mod installed_rules_tests;
#[cfg(test)]
mod integrity_tests;
#[cfg(test)]
mod landing_checks_tests;
#[cfg(test)]
mod landing_race_tests;
#[cfg(test)]
mod landing_tests;
#[cfg(test)]
mod loader_tests;
#[cfg(test)]
mod locations_tests;
#[cfg(test)]
mod master_tests;
#[cfg(test)]
mod moves_tests;
#[cfg(test)]
mod outcome_tests;
#[cfg(test)]
mod peer_tests;
#[cfg(test)]
mod project_hooks_tests;
#[cfg(test)]
mod project_values_tests;
#[cfg(test)]
mod protected_hosted_tests;
#[cfg(test)]
mod protected_tests;
#[cfg(test)]
mod quick_edit_approval_tests;
#[cfg(test)]
mod quick_edit_tests;
#[cfg(test)]
mod record_checks_tests;
#[cfg(test)]
mod redact_table_tests;
#[cfg(test)]
mod release_tests;
#[cfg(test)]
mod remove_checks_tests;
#[cfg(test)]
mod remove_exec_tests;
#[cfg(test)]
mod remove_paths_tests;
#[cfg(test)]
mod remove_tests;
#[cfg(test)]
mod restore_tests;
#[cfg(test)]
mod router_tests;
#[cfg(test)]
mod rules_tests;
#[cfg(test)]
mod signed_socket_tests;
#[cfg(test)]
mod sink_tests;
#[cfg(test)]
mod snapshot_tests;
#[cfg(test)]
mod split_tests;
#[cfg(test)]
mod state_hooks_tests;
#[cfg(test)]
mod state_ops_tests;
#[cfg(test)]
mod state_tests;
#[cfg(any(test, feature = "test-support"))]
pub mod test_support;
#[cfg(test)]
mod tree_checks_tests;
#[cfg(test)]
mod working_copies_tests;
