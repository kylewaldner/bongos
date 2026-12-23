//! The proof of a person in a person's own command at a terminal (a protected change made by the
//! setup command): which way the proof is acquired, the line that says so, and the refusals.
//!
//! [`acquire`] runs in a process of kind [`crate::window::ProcessKind::PersonCommand`], which
//! registers no signer; it signs only the one statement it is given, and never makes a key.
//!
//! - First, [`job_context`]: a process that carries a run marker the engine gives its processes
//!   is refused before the key store is touched.
//! - The keyring signs only while agents are confined (mode verified), or when the project set
//!   `[approval] require_confined_agents = false` (a weaker mode, which `weaker = "refuse"`
//!   refuses). With agents unconfined and the shipped defaults the keyring is not touched at all.
//! - Otherwise, and when the key store is unavailable, the [`PairingFallback`] is asked: another
//!   machine that holds the person's key signs (a weaker mode, refused by `weaker = "refuse"`).
//!   [`NoPairing`] refuses.
//! - The signed line is checked with [`verify_person_proof`] under the project's policy before
//!   the mode line is printed, so a proof the project would refuse is refused here, naming why.
//!
//! Every input (the policy, the environment, the store, the fallback, the trusted approvers, the
//! time and where the mode line goes) is a parameter, so tests run it with fakes.

use std::collections::HashMap;
use std::fmt;

use bongos_approvals_model::{
    ProofMethod, ProofPolicy, ProofRefusal, ProtectedChangeStatement, SignedProtectedChange,
    TrustedApprovers, WeakerRule, sign_protected_change_with, verify_person_proof,
};
use bongos_project_repo::ApprovalPolicy;
use chrono::{DateTime, Utc};
use futures::future::BoxFuture;

use crate::keys::ApprovalKeyStore;

/// The run markers the engine gives its processes: agent steps (`BONGOS_RUN_ID`,
/// `BONGOS_RUN_NODE`, `BONGOS_TASK_ID`), lane programs (`BONGOS_LANE`, `BONGOS_LANE_KIND`), hooks
/// (`BONGOS_HOOK`, `BONGOS_JOB_RUN`, `BONGOS_TASK`) and chats (`BONGOS_CHAT_ID`,
/// `BONGOS_CHAT_AGENT`).
pub const RUN_MARKERS: [&str; 10] = [
    "BONGOS_RUN_ID",
    "BONGOS_RUN_NODE",
    "BONGOS_TASK_ID",
    "BONGOS_LANE",
    "BONGOS_LANE_KIND",
    "BONGOS_HOOK",
    "BONGOS_JOB_RUN",
    "BONGOS_TASK",
    "BONGOS_CHAT_ID",
    "BONGOS_CHAT_AGENT",
];

/// The markers whose value names the run, in the order they are preferred.
const RUN_ID_MARKERS: [&str; 3] = ["BONGOS_RUN_ID", "BONGOS_JOB_RUN", "BONGOS_CHAT_ID"];

/// How a proof was acquired, and so the line printed before anything is written.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum AcquiredMode {
    /// This machine's keyring signed while agents are confined.
    Verified,
    /// This machine's keyring signed while agents are unconfined, because the project set
    /// `require_confined_agents = false`.
    KeyringWeaker,
    /// Another machine signed after pairing.
    Paired,
}

impl AcquiredMode {
    /// The mode line: `proof: keyring key of <approver> (verified)`, or the weaker text.
    pub fn line(self, approver: &str) -> String {
        match self {
            AcquiredMode::Verified => format!("proof: keyring key of {approver} (verified)"),
            AcquiredMode::KeyringWeaker => "proof: weaker (unconfined agents can reach the key; \
                                            require_confined_agents = false)"
                .to_string(),
            AcquiredMode::Paired => "proof: weaker (paired from another machine)".to_string(),
        }
    }
}

/// A proof a person's command acquired for its own statement. Not cloneable: one command, one
/// proof. Whatever writes still checks [`Self::line`] itself with [`verify_person_proof`].
#[derive(Debug, PartialEq, Eq)]
pub struct SignedProof {
    signed: SignedProtectedChange,
    mode: AcquiredMode,
    approver: String,
}

impl SignedProof {
    /// The proof line to hand to what writes.
    pub fn line(&self) -> String {
        self.signed.to_line()
    }

    pub fn signed(&self) -> &SignedProtectedChange {
        &self.signed
    }

    /// The statement as signed (its `method` says how).
    pub fn statement(&self) -> &ProtectedChangeStatement {
        &self.signed.statement
    }

    pub fn mode(&self) -> AcquiredMode {
        self.mode
    }

    /// The approver the trusted approvers name for the signing key.
    pub fn approver(&self) -> &str {
        &self.approver
    }

    pub fn key_id(&self) -> &str {
        &self.signed.key_id
    }

    /// The line printed before anything is written.
    pub fn mode_line(&self) -> String {
        self.mode.line(&self.approver)
    }
}

/// Why pairing gave no signed proof.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PairingError {
    /// There is no interactive terminal to pair from.
    NoTerminal,
    /// Pairing was tried and did not give a usable response.
    Failed(String),
}

/// Asks another machine that holds the person's key to sign `statement` (its `method` is
/// [`ProofMethod::Paired`]). The terminal one prints the request and reads the response.
pub trait PairingFallback {
    fn pair(
        &self,
        statement: &ProtectedChangeStatement,
    ) -> BoxFuture<'static, Result<SignedProtectedChange, PairingError>>;
}

/// No way to pair (no terminal): every request is refused.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoPairing;

impl PairingFallback for NoPairing {
    fn pair(
        &self,
        _statement: &ProtectedChangeStatement,
    ) -> BoxFuture<'static, Result<SignedProtectedChange, PairingError>> {
        Box::pin(futures::future::ready(Err(PairingError::NoTerminal)))
    }
}

/// Why a person's command has no proof of a person.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PersonCommandRefusal {
    /// The process carries a run marker; `run` names the run.
    InsideJob { run: String },
    /// The keyring may not sign (agents unconfined, shipped defaults) and pairing is not possible.
    KeyringNotUnlocked,
    /// The key store is unavailable and pairing is not possible.
    NoKeyStoreNoTerminal,
    /// This machine's key store has no key of `approver`; a command never makes one.
    NoKey { approver: String },
    /// Agents are unconfined and the key is not in `[approval] paired_key_ids`.
    NotAPairedKey { key_id: String },
    /// The project's approvers do not trust the key.
    UntrustedKey { key_id: String },
    /// `[approval] weaker = "refuse"` and only a weaker proof is possible.
    WeakerRefused,
    /// Pairing was tried and failed.
    PairingFailed(String),
    /// The signed proof does not pass the project's check for another reason.
    Proof(ProofRefusal),
}

impl fmt::Display for PersonCommandRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PersonCommandRefusal::InsideJob { run } => write!(
                f,
                "Refused: this command runs inside a bongos job (run {run}); a job is never the person."
            ),
            PersonCommandRefusal::KeyringNotUnlocked => write!(
                f,
                "Refused: no proof of a person (keyring key not unlocked; terminal and socket access are not proof)."
            ),
            PersonCommandRefusal::NoKeyStoreNoTerminal => write!(
                f,
                "Refused: no proof of a person (no key store on this machine and no terminal to pair from)."
            ),
            PersonCommandRefusal::NoKey { approver } => write!(
                f,
                "Refused: no proof of a person (this machine has no approval key of {approver}; a command never makes one, so enroll a key in a window first)."
            ),
            PersonCommandRefusal::NotAPairedKey { key_id } => write!(
                f,
                "Refused: agents are unconfined and key {key_id} is not in this project's paired keys ([approval] paired_key_ids)."
            ),
            PersonCommandRefusal::UntrustedKey { key_id } => write!(
                f,
                "Refused: the key of {key_id} is not trusted by this project's approvers."
            ),
            PersonCommandRefusal::WeakerRefused => write!(
                f,
                "Refused: this project refuses weaker proofs ([approval] weaker = \"refuse\")."
            ),
            PersonCommandRefusal::PairingFailed(reason) => {
                write!(f, "Refused: pairing gave no proof of a person: {reason}.")
            }
            PersonCommandRefusal::Proof(refusal) => write!(f, "Refused: {refusal}."),
        }
    }
}

impl std::error::Error for PersonCommandRefusal {}

impl From<ProofRefusal> for PersonCommandRefusal {
    fn from(refusal: ProofRefusal) -> Self {
        match refusal {
            ProofRefusal::UntrustedKey { key_id } | ProofRefusal::RetiredKey { key_id, .. } => {
                PersonCommandRefusal::UntrustedKey { key_id }
            }
            ProofRefusal::NotAPairedKey { key_id } => {
                PersonCommandRefusal::NotAPairedKey { key_id }
            }
            ProofRefusal::WeakerRefused { .. } => PersonCommandRefusal::WeakerRefused,
            other => PersonCommandRefusal::Proof(other),
        }
    }
}

/// Refuses when `env` (the process environment) carries any of [`RUN_MARKERS`]. Defense in depth
/// only: an unconfined process can drop its variables.
pub fn job_context(env: &HashMap<String, String>) -> Result<(), PersonCommandRefusal> {
    let Some(marker) = RUN_MARKERS.iter().find(|name| env.contains_key(**name)) else {
        return Ok(());
    };
    let run = RUN_ID_MARKERS
        .iter()
        .chain(RUN_MARKERS.iter())
        .filter_map(|name| env.get(*name))
        .map(|value| value.trim())
        .find(|value| !value.is_empty())
        .map_or_else(|| marker.to_string(), str::to_string);
    Err(PersonCommandRefusal::InsideJob { run })
}

/// The proof policy of a project's `[approval]` settings with agents confined or not. The
/// project's reader already maps a missing `require_confined_agents` to `true`; only an explicit
/// `false` turns it off.
pub fn proof_policy(approval: &ApprovalPolicy, agents_confined: bool) -> ProofPolicy {
    ProofPolicy {
        weaker: match approval.weaker {
            bongos_project_repo_model::checks::WeakerRule::Count => WeakerRule::Count,
            bongos_project_repo_model::checks::WeakerRule::Refuse => WeakerRule::Refuse,
        },
        require_confined_agents: approval.require_confined_agents,
        paired_key_ids: approval.paired_key_ids.clone(),
        agents_confined,
    }
}

/// What [`acquire`] reads beside the statement, the store and the fallback.
pub struct AcquireSettings<'a> {
    /// The person whose keyring key signs (this machine's approver name).
    pub approver: &'a str,
    /// The project's `[approval]` rule and whether agents are confined now.
    pub policy: &'a ProofPolicy,
    /// The process environment, for [`job_context`].
    pub env: &'a HashMap<String, String>,
    /// The approvers chain the proof is checked against.
    pub trusted: &'a dyn TrustedApprovers,
    /// The project's pinned approvers root.
    pub pinned_root: Option<&'a str>,
    pub now: DateTime<Utc>,
}

/// Why the keyring did not sign.
enum NoKeyring {
    /// Agents are unconfined and confined agents are required: the keyring is not asked.
    Refused,
    /// The key store could not be used.
    Unavailable,
}

/// Acquires a proof of a person for `statement` in a person's command, prints its mode line to
/// `output` and returns it; nothing is written. See the module docs for the order of the checks.
/// The returned proof's statement is `statement` with `method` set to how it was signed.
pub async fn acquire<S, P>(
    statement: ProtectedChangeStatement,
    store: &S,
    pairing: &P,
    settings: &AcquireSettings<'_>,
    output: &mut (dyn FnMut(&str) + Send),
) -> Result<SignedProof, PersonCommandRefusal>
where
    S: ApprovalKeyStore + ?Sized,
    P: PairingFallback + ?Sized,
{
    job_context(settings.env)?;
    let policy = settings.policy;
    let keyring_allowed = policy.agents_confined || !policy.require_confined_agents;

    let no_keyring = if keyring_allowed {
        if !policy.agents_confined && policy.weaker == WeakerRule::Refuse {
            return Err(PersonCommandRefusal::WeakerRefused);
        }
        let keyring_statement = ProtectedChangeStatement {
            method: ProofMethod::Keyring,
            ..statement.clone()
        };
        let signed = match store.load(settings.approver).await {
            Ok(Some(key)) => sign_protected_change_with(key.pkcs8(), keyring_statement)
                .map_err(|error| error.to_string()),
            Ok(None) => {
                return Err(PersonCommandRefusal::NoKey {
                    approver: settings.approver.to_string(),
                });
            }
            Err(error) => Err(error.to_string()),
        };
        match signed {
            Ok(signed) => {
                let mode = if policy.agents_confined {
                    AcquiredMode::Verified
                } else {
                    AcquiredMode::KeyringWeaker
                };
                return checked(signed, mode, settings, output);
            }
            Err(error) => {
                log::info!("approvals: the key store cannot sign, asking to pair: {error}");
                NoKeyring::Unavailable
            }
        }
    } else {
        NoKeyring::Refused
    };

    if policy.weaker == WeakerRule::Refuse {
        return Err(PersonCommandRefusal::WeakerRefused);
    }
    let statement = ProtectedChangeStatement {
        method: ProofMethod::Paired,
        ..statement
    };
    match pairing.pair(&statement).await {
        Ok(signed) => {
            if signed.statement.signing_bytes() != statement.signing_bytes() {
                return Err(PersonCommandRefusal::PairingFailed(
                    "the response signs another statement".into(),
                ));
            }
            checked(signed, AcquiredMode::Paired, settings, output)
        }
        Err(PairingError::NoTerminal) => Err(match no_keyring {
            NoKeyring::Refused => PersonCommandRefusal::KeyringNotUnlocked,
            NoKeyring::Unavailable => PersonCommandRefusal::NoKeyStoreNoTerminal,
        }),
        Err(PairingError::Failed(reason)) => Err(PersonCommandRefusal::PairingFailed(reason)),
    }
}

/// Checks `signed` as whatever writes will, then prints the mode line.
fn checked(
    signed: SignedProtectedChange,
    mode: AcquiredMode,
    settings: &AcquireSettings<'_>,
    output: &mut (dyn FnMut(&str) + Send),
) -> Result<SignedProof, PersonCommandRefusal> {
    let verified = verify_person_proof(
        &signed.to_line(),
        &signed.statement,
        settings.trusted,
        settings.pinned_root,
        settings.policy,
        settings.now,
    )?;
    let proof = SignedProof {
        approver: verified.approver().to_string(),
        signed,
        mode,
    };
    output(&proof.mode_line());
    Ok(proof)
}
