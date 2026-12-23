//! Signed person approvals: the statement a person signs, its line form, the keys that sign it,
//! verification against a set of trusted approvers, and the words every surface shows for an
//! approval's state. Also signed grants and what they cover, pairing lines and codes, the
//! evidence trailers a landing records, and the audit of a landed commit.
//!
//! This crate is pure: it does no I/O and reads no clock. Callers pass every time in.

mod audit;
mod chain;
mod grant;
mod keys;
mod landed;
mod pairing;
mod person_proof;
mod promise;
mod run_markers;
mod signer;
mod statement;
mod verify;
mod words;

pub use audit::{
    AuditInput, DIFFERENT_VERSION, EVIDENCE_DIFFERS, GRANT_NOT_COVERING, LandingState,
    OUTSIDE_VERIFIED_PATH, UNATTENDED_WITHOUT_SETTING, claimed, classify,
};
pub use chain::{
    ApproverEntry, Chain, ChainedKey, RootPin, fingerprint_entries, sign_entry, verify_chain,
};
pub use grant::{
    ApprovalGrant, AuthorKind, ChangeFacts, GrantScope, NotCovered, SignedGrant, covers,
    first_covering, sign_grant_with, verify_grant,
};
pub use keys::{
    FixedApprovers, FixedKey, KeyLookup, TrustedApprovers, generate_pkcs8, key_id, public_key,
    sign_with,
};
pub use landed::{
    FORMAT_KEY, FORMAT_VERSION, LandedApproval, LandedEvidence, TrailerError, fingerprint_of,
    from_trailer, has_format_trailer, parse_trailer_text, to_trailer, trailer_text,
};
pub use pairing::{
    PairingError, pairing_code, parse_request, parse_response, request_line, response_line,
};
pub use person_proof::{
    ProofMethod, ProofMode, ProofPolicy, ProofRefusal, ProofVerb, ProtectedChangeStatement,
    SignedProtectedChange, VerifiedPersonProof, WeakerRule, before_files_digest,
    before_switch_digest, content_digest, plan_files_digest, plan_handoff_digest,
    plan_switch_digest, sign_protected_change_with, verify_person_proof,
};
pub use promise::{Platform, promise};
pub use run_markers::{RUN_MARKERS, inside_job_text, job_run};
pub use signer::{ApprovalSigner, SignError};
pub use statement::{ApprovalStatement, Basis, LineError, Method, SignedApproval};
pub use verify::{Expected, RowState, UnverifiedReason, WeakerReason, verify, verify_line};
pub use words::{ApprovalView, ApproverState, Tone, caveat, words, words_with_caveat};

#[cfg(test)]
mod tests;
