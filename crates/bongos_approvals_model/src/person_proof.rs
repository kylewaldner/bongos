//! A person's signed proof for a protected change made by the setup command: the statement that
//! names the change, its line form, the canonical digests the statement carries, and the first
//! checks of a proof line against the project's pinned approvers root and the approvers chain.

use std::fmt;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::{DateTime, SecondsFormat, Utc};
use ring::digest::{Context, SHA256, digest};
use ring::signature::{ED25519, KeyPair as _, UnparsedPublicKey};

use crate::keys::{hex, key_pair};
use crate::statement::{decode, encode, split_signed_line, split_signing_bytes};
use crate::{KeyLookup, SignError, TrustedApprovers};

/// The domain tag every proof's signed bytes start with. No approval, grant, approver entry or
/// root pin starts with it, so none of them can be replayed as a proof and no proof as one of
/// them.
const HEADER: &str = "bongos-protected-change/1";

/// The fields of a statement's signing bytes, in their fixed order.
const STATEMENT_FIELDS: [&str; 8] = [
    "project_id",
    "verb",
    "definitions_commit",
    "plan_digest",
    "before_digest",
    "handoff",
    "nonce",
    "method",
];

/// The fields of a signed proof's bytes: the statement's, then the signing key's id.
const SIGNED_FIELDS: [&str; 9] = [
    "project_id",
    "verb",
    "definitions_commit",
    "plan_digest",
    "before_digest",
    "handoff",
    "nonce",
    "method",
    "key_id",
];

/// The prefix of a signed proof's line form.
const LINE_PREFIX: &str = "bpc1";

/// The protected change a proof is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ProofVerb {
    /// `github: set up`, the headless set up of the hosted workflows.
    SetUp,
    Enable,
    Disable,
    Regenerate,
    /// A handoff of the project's authority, run by the engine host.
    HandOver,
    /// `github: switch`, one key of `[switches]` turned on or off.
    Switch,
}

impl ProofVerb {
    pub fn as_word(self) -> &'static str {
        match self {
            ProofVerb::SetUp => "set-up",
            ProofVerb::Enable => "enable",
            ProofVerb::Disable => "disable",
            ProofVerb::Regenerate => "regenerate",
            ProofVerb::HandOver => "hand-over",
            ProofVerb::Switch => "switch",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "set-up" => ProofVerb::SetUp,
            "enable" => ProofVerb::Enable,
            "disable" => ProofVerb::Disable,
            "regenerate" => ProofVerb::Regenerate,
            "hand-over" => ProofVerb::HandOver,
            "switch" => ProofVerb::Switch,
            _ => return None,
        })
    }
}

/// How the proof was signed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ProofMethod {
    /// On this machine, with the key in the system keyring.
    Keyring,
    /// On another machine that holds the key, after a pairing request.
    Paired,
}

impl ProofMethod {
    pub fn as_word(self) -> &'static str {
        match self {
            ProofMethod::Keyring => "keyring",
            ProofMethod::Paired => "paired",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        Some(match text {
            "keyring" => ProofMethod::Keyring,
            "paired" => ProofMethod::Paired,
            _ => return None,
        })
    }
}

/// What a person proves they want changed. Its only signed form is
/// [`SignedProtectedChange::signed_bytes`], which starts with [`Self::signing_bytes`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProtectedChangeStatement {
    pub project_id: String,
    pub verb: ProofVerb,
    /// The commit of the definitions the plan was made from.
    pub definitions_commit: String,
    /// The digest of the canonical plan (see [`plan_files_digest`], [`plan_switch_digest`] and
    /// [`plan_handoff_digest`]).
    pub plan_digest: String,
    /// The digest of what the plan replaces (see [`before_files_digest`] and
    /// [`before_switch_digest`]).
    pub before_digest: String,
    /// For a handoff: the handoff number the change makes.
    pub handoff: Option<u64>,
    pub nonce: String,
    pub method: ProofMethod,
}

impl ProtectedChangeStatement {
    /// The statement's canonical bytes: `bongos-protected-change/1\n`, then one `key=value\n` line
    /// per field in a fixed order, values percent-encoded as in
    /// [`crate::ApprovalStatement::signing_bytes`]. `handoff` is `-` when absent and `+<n>` when
    /// present.
    pub fn signing_bytes(&self) -> Vec<u8> {
        let mut out = String::new();
        out.push_str(HEADER);
        out.push('\n');
        for (key, value) in STATEMENT_FIELDS.iter().zip(self.values()) {
            push_field(&mut out, key, &value);
        }
        out.into_bytes()
    }

    fn values(&self) -> [String; 8] {
        let handoff = match self.handoff {
            None => "-".to_string(),
            Some(handoff) => format!("+{handoff}"),
        };
        [
            encode(&self.project_id),
            self.verb.as_word().to_string(),
            encode(&self.definitions_commit),
            encode(&self.plan_digest),
            encode(&self.before_digest),
            handoff,
            encode(&self.nonce),
            self.method.as_word().to_string(),
        ]
    }
}

fn push_field(out: &mut String, key: &str, value: &str) {
    out.push_str(key);
    out.push('=');
    out.push_str(value);
    out.push('\n');
}

/// A statement signed by the key `key_id`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SignedProtectedChange {
    pub statement: ProtectedChangeStatement,
    pub key_id: String,
    pub signature: Vec<u8>,
}

impl SignedProtectedChange {
    /// The bytes the signature is over: [`ProtectedChangeStatement::signing_bytes`] followed by
    /// `key_id=<id>\n`.
    pub fn signed_bytes(&self) -> Vec<u8> {
        signed_bytes(&self.statement, &self.key_id)
    }

    /// The line form: `bpc1.<base64url(signed bytes)>.<base64url(signature)>`, unpadded.
    pub fn to_line(&self) -> String {
        format!(
            "{LINE_PREFIX}.{}.{}",
            URL_SAFE_NO_PAD.encode(self.signed_bytes()),
            URL_SAFE_NO_PAD.encode(&self.signature)
        )
    }

    /// Parses [`Self::to_line`]'s form. It checks the format only; [`verify_person_proof`]
    /// checks the signature. Only the canonical form is accepted.
    pub fn from_line(line: &str) -> Result<Self, ProofRefusal> {
        let (bytes, signature) =
            split_signed_line(line, LINE_PREFIX).map_err(|_| ProofRefusal::NotAProof)?;
        let values = split_signing_bytes(&bytes, HEADER, &SIGNED_FIELDS)
            .map_err(|_| ProofRefusal::NotAProof)?;
        let field = |index: usize| {
            decode(values[index], SIGNED_FIELDS[index]).map_err(|_| ProofRefusal::NotAProof)
        };
        let verb = ProofVerb::parse(values[1]).ok_or(ProofRefusal::NotAProof)?;
        let handoff = match values[5] {
            "-" => None,
            other => {
                let digits = other.strip_prefix('+').ok_or(ProofRefusal::NotAProof)?;
                Some(digits.parse().map_err(|_| ProofRefusal::NotAProof)?)
            }
        };
        let method = ProofMethod::parse(values[7]).ok_or(ProofRefusal::NotAProof)?;
        let signed = SignedProtectedChange {
            statement: ProtectedChangeStatement {
                project_id: field(0)?,
                verb,
                definitions_commit: field(2)?,
                plan_digest: field(3)?,
                before_digest: field(4)?,
                handoff,
                nonce: field(6)?,
                method,
            },
            key_id: field(8)?,
            signature,
        };
        if signed.signed_bytes() != bytes {
            return Err(ProofRefusal::NotAProof);
        }
        Ok(signed)
    }
}

fn signed_bytes(statement: &ProtectedChangeStatement, key_id: &str) -> Vec<u8> {
    let mut out = statement.signing_bytes();
    let mut tail = String::new();
    push_field(&mut tail, "key_id", &encode(key_id));
    out.extend_from_slice(tail.as_bytes());
    out
}

/// Signs `statement` with a PKCS#8 Ed25519 key pair.
pub fn sign_protected_change_with(
    pkcs8: &[u8],
    statement: ProtectedChangeStatement,
) -> Result<SignedProtectedChange, SignError> {
    let pair = key_pair(pkcs8)?;
    let key_id = crate::key_id(pair.public_key().as_ref());
    let signature = pair
        .sign(&signed_bytes(&statement, &key_id))
        .as_ref()
        .to_vec();
    Ok(SignedProtectedChange {
        statement,
        key_id,
        signature,
    })
}

/// Why a proof line was refused.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ProofRefusal {
    /// The project has not pinned an approvers root yet.
    NoProjectPin,
    /// There is no approvers chain to check the proof against.
    NoApproversChain,
    /// The approvers chain's root is not the root the project pinned.
    PinMismatch { pinned: String, chain_root: String },
    /// The line is not a protected-change proof (an approval or a grant line is not one).
    NotAProof,
    /// The signed statement is not the one this command would make now.
    StatementDiffers,
    /// The signing key is not trusted by the approvers chain.
    UntrustedKey { key_id: String },
    /// The signing key was retired.
    RetiredKey {
        key_id: String,
        retired_at: DateTime<Utc>,
    },
    /// The signature is not the key's over the proof.
    BadSignature,
    /// Agents are unconfined, the definitions require confined agents, and the signing key is
    /// not one of the project's paired keys.
    NotAPairedKey { key_id: String },
    /// Agents are unconfined and `weaker = "refuse"`: neither a paired nor a weaker proof
    /// counts.
    WeakerRefused { key_id: String },
}

impl fmt::Display for ProofRefusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ProofRefusal::NoProjectPin => {
                write!(
                    f,
                    "this project has no pinned approvers root; approve once in a window"
                )
            }
            ProofRefusal::NoApproversChain => write!(
                f,
                "there is no approvers chain to check the proof against; enroll an approver key in a window"
            ),
            ProofRefusal::PinMismatch { pinned, chain_root } => write!(
                f,
                "the approvers chain's root {chain_root} is not the root {pinned} this project pinned"
            ),
            ProofRefusal::NotAProof => write!(
                f,
                "the line is not a protected-change proof; an approval or grant line is not one"
            ),
            ProofRefusal::StatementDiffers => write!(
                f,
                "the signed statement differs from this change: the plan changed; run the command again"
            ),
            ProofRefusal::UntrustedKey { key_id } => {
                write!(f, "the key {key_id} is not a trusted approver key")
            }
            ProofRefusal::RetiredKey { key_id, retired_at } => write!(
                f,
                "the key {key_id} was retired at {}",
                retired_at.to_rfc3339_opts(SecondsFormat::Secs, true)
            ),
            ProofRefusal::BadSignature => {
                write!(f, "the proof's signature does not verify")
            }
            ProofRefusal::NotAPairedKey { key_id } => write!(
                f,
                "Refused: agents are unconfined and key {key_id} is not in this project's paired keys ([approval] paired_key_ids)."
            ),
            ProofRefusal::WeakerRefused { key_id } => write!(
                f,
                "Refused: agents are unconfined and this project refuses paired and weaker proofs ([approval] weaker = \"refuse\"), so key {key_id} cannot prove a person while agents are unconfined."
            ),
        }
    }
}

impl std::error::Error for ProofRefusal {}

/// Whether a paired or weaker proof counts while agents are unconfined: the `[approval]`
/// `weaker` setting of the definitions.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WeakerRule {
    /// `weaker = "count"`, the default.
    #[default]
    Count,
    /// `weaker = "refuse"`: while agents are unconfined no proof counts, paired or weaker.
    Refuse,
}

/// The rule a proof is held to, beyond its signature. `weaker`, `require_confined_agents` and
/// `paired_key_ids` are the `[approval]` settings of the definitions at the statement's
/// definitions commit; `agents_confined` is whether this machine's agents are confined now. The
/// caller reads all four; this crate reads nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProofPolicy {
    pub weaker: WeakerRule,
    /// `require_confined_agents`; anything but `false` requires them.
    pub require_confined_agents: bool,
    /// `paired_key_ids`: the public key ids that may prove a person while agents are
    /// unconfined.
    pub paired_key_ids: Vec<String>,
    pub agents_confined: bool,
}

/// How a proof was accepted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ProofMode {
    /// Signed by a chained key while agents are confined.
    Verified,
    /// Agents are unconfined, and the key is one of the project's paired keys.
    Paired,
    /// Agents are unconfined, the key is a chained key not among the paired keys, and the
    /// definitions set `require_confined_agents = false`.
    Weaker,
}

/// A proof line that passed [`verify_person_proof`]: who signed it, with which key, and how it
/// was accepted. Only [`verify_person_proof`] makes one, and it cannot be cloned, so one proof
/// makes one person.
#[derive(Debug, PartialEq, Eq)]
pub struct VerifiedPersonProof {
    mode: ProofMode,
    approver: String,
    key_id: String,
}

impl VerifiedPersonProof {
    pub fn mode(&self) -> ProofMode {
        self.mode
    }

    pub fn approver(&self) -> &str {
        &self.approver
    }

    pub fn key_id(&self) -> &str {
        &self.key_id
    }
}

/// The mode `policy` accepts a proof by the chained key `key_id` in, from the public key id
/// alone; the statement's `method` never counts.
///
/// - Agents confined: [`ProofMode::Verified`], whatever `weaker` says.
/// - Agents unconfined, the key not in `paired_key_ids` and `require_confined_agents` not
///   `false`: refused as [`ProofRefusal::NotAPairedKey`] (so with no paired keys every line is).
/// - Otherwise, agents unconfined: refused as [`ProofRefusal::WeakerRefused`] when
///   `weaker = "refuse"`; else [`ProofMode::Paired`] for a listed key and [`ProofMode::Weaker`]
///   for an unlisted one.
fn proof_mode(policy: &ProofPolicy, key_id: &str) -> Result<ProofMode, ProofRefusal> {
    if policy.agents_confined {
        return Ok(ProofMode::Verified);
    }
    let listed = policy.paired_key_ids.iter().any(|id| id == key_id);
    if !listed && policy.require_confined_agents {
        return Err(ProofRefusal::NotAPairedKey {
            key_id: key_id.to_string(),
        });
    }
    if policy.weaker == WeakerRule::Refuse {
        return Err(ProofRefusal::WeakerRefused {
            key_id: key_id.to_string(),
        });
    }
    Ok(if listed {
        ProofMode::Paired
    } else {
        ProofMode::Weaker
    })
}

/// Checks a proof line for `expected`, the statement this command makes now, under `policy`.
///
/// In order: the project has a pinned approvers root, there is an approvers chain, and its root
/// is the pinned one (so every line is refused, naming which, when either is missing); the line
/// parses as a proof; its statement is byte for byte `expected`; its key is trusted by the chain
/// at `now`; its signature is the key's; the key was not retired by `now`; and `policy` accepts
/// the key (see [`ProofMode`]).
pub fn verify_person_proof(
    line: &str,
    expected: &ProtectedChangeStatement,
    trusted: &dyn TrustedApprovers,
    pinned_root: Option<&str>,
    policy: &ProofPolicy,
    now: DateTime<Utc>,
) -> Result<VerifiedPersonProof, ProofRefusal> {
    let pinned = pinned_root.ok_or(ProofRefusal::NoProjectPin)?;
    let chain_root = trusted
        .root_key_id()
        .ok_or(ProofRefusal::NoApproversChain)?;
    if chain_root != pinned {
        return Err(ProofRefusal::PinMismatch {
            pinned: pinned.to_string(),
            chain_root,
        });
    }

    let signed = SignedProtectedChange::from_line(line)?;
    if signed.statement.signing_bytes() != expected.signing_bytes() {
        return Err(ProofRefusal::StatementDiffers);
    }

    let untrusted = || ProofRefusal::UntrustedKey {
        key_id: signed.key_id.clone(),
    };
    let (approver, public_key, retired_at) = match trusted.lookup(&signed.key_id, now) {
        KeyLookup::Trusted {
            approver,
            public_key,
        } => (approver, public_key, None),
        KeyLookup::Retired {
            approver,
            public_key,
            retired_at,
        } => (approver, public_key, Some(retired_at)),
        KeyLookup::NoValidChain | KeyLookup::RootChanged | KeyLookup::Unknown => {
            return Err(untrusted());
        }
    };
    if crate::key_id(&public_key) != signed.key_id {
        return Err(untrusted());
    }
    if UnparsedPublicKey::new(&ED25519, &public_key)
        .verify(&signed.signed_bytes(), &signed.signature)
        .is_err()
    {
        return Err(ProofRefusal::BadSignature);
    }
    if let Some(retired_at) = retired_at.filter(|retired_at| *retired_at <= now) {
        return Err(ProofRefusal::RetiredKey {
            key_id: signed.key_id,
            retired_at,
        });
    }
    let mode = proof_mode(policy, &signed.key_id)?;
    Ok(VerifiedPersonProof {
        mode,
        approver,
        key_id: signed.key_id,
    })
}

/// The hex SHA-256 of `content`: the content digest of a planned file.
pub fn content_digest(content: &[u8]) -> String {
    hex(digest(&SHA256, content).as_ref())
}

/// A SHA-256 over a kind tag and length-prefixed parts, so no two different inputs (of any kind)
/// encode to the same bytes.
struct CanonicalDigest(Context);

impl CanonicalDigest {
    fn new(kind: &str) -> Self {
        let mut digest = CanonicalDigest(Context::new(&SHA256));
        digest.part(kind.as_bytes());
        digest
    }

    fn part(&mut self, bytes: &[u8]) {
        self.0.update(&(bytes.len() as u64).to_be_bytes());
        self.0.update(bytes);
    }

    fn count(&mut self, count: usize) {
        self.0.update(&(count as u64).to_be_bytes());
    }

    fn finish(self) -> String {
        hex(self.0.finish().as_ref())
    }
}

/// The plan digest of a set of file writes: each `(target, path, content digest)`, sorted.
pub fn plan_files_digest(files: &[(&str, &str, &str)]) -> String {
    let mut files = files.to_vec();
    files.sort();
    let mut digest = CanonicalDigest::new("bongos-plan-files/1");
    digest.count(files.len());
    for (target, path, content) in files {
        digest.part(target.as_bytes());
        digest.part(path.as_bytes());
        digest.part(content.as_bytes());
    }
    digest.finish()
}

/// The plan digest of a switch: its key and whether it is turned on.
pub fn plan_switch_digest(key: &str, on: bool) -> String {
    let mut digest = CanonicalDigest::new("bongos-plan-switch/1");
    digest.part(key.as_bytes());
    digest.part(if on { b"on" } else { b"off" });
    digest.finish()
}

/// The plan digest of a handoff: its direction, the handoff number it makes, and the remote.
pub fn plan_handoff_digest(direction: &str, next_handoff: u64, remote: &str) -> String {
    let mut digest = CanonicalDigest::new("bongos-plan-handoff/1");
    digest.part(direction.as_bytes());
    digest.part(&next_handoff.to_be_bytes());
    digest.part(remote.as_bytes());
    digest.finish()
}

/// The before digest of a set of files: each `(path, current text)`, sorted by path, with `None`
/// for a file that is not found.
pub fn before_files_digest(files: &[(&str, Option<&str>)]) -> String {
    let mut files = files.to_vec();
    files.sort();
    let mut digest = CanonicalDigest::new("bongos-before-files/1");
    digest.count(files.len());
    for (path, text) in files {
        digest.part(path.as_bytes());
        before_text(&mut digest, text);
    }
    digest.finish()
}

/// The before digest of a switch: the switch file's current text, `None` when it is not found.
pub fn before_switch_digest(text: Option<&str>) -> String {
    let mut digest = CanonicalDigest::new("bongos-before-switch/1");
    before_text(&mut digest, text);
    digest.finish()
}

fn before_text(digest: &mut CanonicalDigest, text: Option<&str>) {
    match text {
        None => digest.part(b"not-found"),
        Some(text) => {
            digest.part(b"text");
            digest.part(text.as_bytes());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ApprovalGrant, ApprovalStatement, Basis, FixedApprovers, FixedKey, GrantScope, Method,
        SignedApproval, generate_pkcs8, key_id, public_key, sign_grant_with, sign_with,
    };
    use chrono::Duration;

    fn now() -> DateTime<Utc> {
        DateTime::from_timestamp(1_800_000_000, 0).expect("a valid timestamp")
    }

    struct Key {
        pkcs8: Vec<u8>,
        public: Vec<u8>,
    }

    impl Key {
        fn new() -> Self {
            let pkcs8 = generate_pkcs8().expect("generate a key");
            let public = public_key(&pkcs8).expect("read the public key");
            Key { pkcs8, public }
        }

        fn id(&self) -> String {
            key_id(&self.public)
        }
    }

    /// A chain whose root is `root` and which also trusts `person`.
    fn chain(root: &Key, person: &Key) -> FixedApprovers {
        FixedApprovers::new(vec![
            FixedKey::trusted("root", root.public.clone()),
            FixedKey::trusted("alice", person.public.clone()),
        ])
    }

    fn statement() -> ProtectedChangeStatement {
        ProtectedChangeStatement {
            project_id: "project-1".into(),
            verb: ProofVerb::Enable,
            definitions_commit: "c0ffee".into(),
            plan_digest: plan_files_digest(&[
                ("repo", "b.toml", &content_digest(b"b")),
                ("repo", "a.toml", &content_digest(b"a")),
            ]),
            before_digest: before_files_digest(&[("a.toml", None), ("b.toml", Some("old"))]),
            handoff: None,
            nonce: "nonce-1".into(),
            method: ProofMethod::Keyring,
        }
    }

    fn line(key: &Key, statement: ProtectedChangeStatement) -> String {
        sign_protected_change_with(&key.pkcs8, statement)
            .expect("sign the proof")
            .to_line()
    }

    /// The default definitions, with agents confined.
    fn confined() -> ProofPolicy {
        ProofPolicy {
            weaker: WeakerRule::Count,
            require_confined_agents: true,
            paired_key_ids: Vec::new(),
            agents_confined: true,
        }
    }

    /// The default definitions with `paired` listed, with agents unconfined.
    fn unconfined(paired: &[&Key]) -> ProofPolicy {
        ProofPolicy {
            paired_key_ids: paired.iter().map(|key| key.id()).collect(),
            agents_confined: false,
            ..confined()
        }
    }

    fn statement_by(method: ProofMethod) -> ProtectedChangeStatement {
        ProtectedChangeStatement {
            method,
            ..statement()
        }
    }

    const METHODS: [ProofMethod; 2] = [ProofMethod::Keyring, ProofMethod::Paired];

    #[test]
    fn agents_confined_a_chained_key_verifies_as_verified() {
        let (root, person) = (Key::new(), Key::new());
        let trusted = chain(&root, &person);
        for method in METHODS {
            let proof = verify_person_proof(
                &line(&person, statement_by(method)),
                &statement_by(method),
                &trusted,
                Some(&root.id()),
                &confined(),
                now(),
            )
            .unwrap();
            assert_eq!(proof.mode(), ProofMode::Verified);
            assert_eq!(proof.approver(), "alice");
            assert_eq!(proof.key_id(), person.id());
        }
        // `weaker = "refuse"` does not touch a confined proof.
        let refuse = ProofPolicy {
            weaker: WeakerRule::Refuse,
            ..confined()
        };
        let proof = verify_person_proof(
            &line(&person, statement()),
            &statement(),
            &trusted,
            Some(&root.id()),
            &refuse,
            now(),
        )
        .unwrap();
        assert_eq!(proof.mode(), ProofMode::Verified);
    }

    #[test]
    fn agents_unconfined_an_unlisted_chained_key_refuses_whatever_its_method() {
        let (root, person, other) = (Key::new(), Key::new(), Key::new());
        let trusted = chain(&root, &person);
        // No paired keys (as by default), or only another key: every line refuses.
        for policy in [unconfined(&[]), unconfined(&[&other])] {
            for method in METHODS {
                let refusal = verify_person_proof(
                    &line(&person, statement_by(method)),
                    &statement_by(method),
                    &trusted,
                    Some(&root.id()),
                    &policy,
                    now(),
                )
                .unwrap_err();
                assert_eq!(
                    refusal,
                    ProofRefusal::NotAPairedKey {
                        key_id: person.id()
                    }
                );
                assert_eq!(
                    refusal.to_string(),
                    format!(
                        "Refused: agents are unconfined and key {} is not in this project's \
                         paired keys ([approval] paired_key_ids).",
                        person.id()
                    )
                );
            }
        }
    }

    #[test]
    fn a_key_minted_into_the_chain_by_a_chained_key_refuses_while_unconfined() {
        // `alice` signs a new key into the chain; the root stays the pinned one, so the chain
        // trusts the new key, but it is not a paired key.
        let (root, person, minted) = (Key::new(), Key::new(), Key::new());
        let trusted = FixedApprovers::new(vec![
            FixedKey::trusted("root", root.public.clone()),
            FixedKey::trusted("alice", person.public.clone()),
            FixedKey::trusted("mallory", minted.public.clone()),
        ]);
        assert_eq!(trusted.root_key_id(), Some(root.id()));
        for method in METHODS {
            assert_eq!(
                verify_person_proof(
                    &line(&minted, statement_by(method)),
                    &statement_by(method),
                    &trusted,
                    Some(&root.id()),
                    &unconfined(&[&person]),
                    now(),
                )
                .unwrap_err(),
                ProofRefusal::NotAPairedKey {
                    key_id: minted.id()
                }
            );
        }
    }

    #[test]
    fn agents_unconfined_a_listed_key_verifies_as_paired() {
        let (root, person) = (Key::new(), Key::new());
        let trusted = chain(&root, &person);
        for method in METHODS {
            let proof = verify_person_proof(
                &line(&person, statement_by(method)),
                &statement_by(method),
                &trusted,
                Some(&root.id()),
                &unconfined(&[&person]),
                now(),
            )
            .unwrap();
            assert_eq!(proof.mode(), ProofMode::Paired);
            assert_eq!(proof.approver(), "alice");
            assert_eq!(proof.key_id(), person.id());
        }
    }

    #[test]
    fn an_unlisted_key_passes_as_weaker_once_confined_agents_are_not_required() {
        let (root, person, other) = (Key::new(), Key::new(), Key::new());
        let trusted = chain(&root, &person);
        let not_required = |paired: &[&Key]| ProofPolicy {
            require_confined_agents: false,
            ..unconfined(paired)
        };
        let verify = |policy: &ProofPolicy| {
            verify_person_proof(
                &line(&person, statement()),
                &statement(),
                &trusted,
                Some(&root.id()),
                policy,
                now(),
            )
        };
        assert_eq!(
            verify(&not_required(&[&other])).unwrap().mode(),
            ProofMode::Weaker
        );
        assert_eq!(
            verify(&not_required(&[])).unwrap().mode(),
            ProofMode::Weaker
        );
        assert_eq!(
            verify(&not_required(&[&person])).unwrap().mode(),
            ProofMode::Paired
        );
    }

    #[test]
    fn weaker_refuse_refuses_paired_mode() {
        let (root, person, other) = (Key::new(), Key::new(), Key::new());
        let trusted = chain(&root, &person);
        let refuse = |policy: ProofPolicy| ProofPolicy {
            weaker: WeakerRule::Refuse,
            ..policy
        };
        let verify = |policy: &ProofPolicy| {
            verify_person_proof(
                &line(&person, statement()),
                &statement(),
                &trusted,
                Some(&root.id()),
                policy,
                now(),
            )
        };
        let weaker_refused = ProofRefusal::WeakerRefused {
            key_id: person.id(),
        };
        // A listed key, which would be paired.
        assert_eq!(
            verify(&unconfined(&[&person])).unwrap().mode(),
            ProofMode::Paired
        );
        let refusal = verify(&refuse(unconfined(&[&person]))).unwrap_err();
        assert_eq!(refusal, weaker_refused);
        assert!(refusal.to_string().contains("weaker = \"refuse\""));
        // An unlisted key with confined agents not required, which would be weaker.
        let not_required = ProofPolicy {
            require_confined_agents: false,
            ..unconfined(&[&other])
        };
        assert_eq!(verify(&refuse(not_required)).unwrap_err(), weaker_refused);
    }

    #[test]
    fn a_good_proof_line_verifies() {
        let (root, person) = (Key::new(), Key::new());
        let trusted = chain(&root, &person);
        let line = line(&person, statement());
        let checked = verify_person_proof(
            &line,
            &statement(),
            &trusted,
            Some(&root.id()),
            &confined(),
            now(),
        )
        .unwrap();
        assert_eq!(checked.key_id(), person.id());
        assert_eq!(checked.approver(), "alice");
        assert_eq!(checked.mode(), ProofMode::Verified);
        assert!(
            SignedProtectedChange::from_line(&line)
                .unwrap()
                .signed_bytes()
                .starts_with(b"bongos-protected-change/1\n")
        );
    }

    #[test]
    fn a_changed_plan_before_state_project_or_handoff_refuses() {
        let (root, person) = (Key::new(), Key::new());
        let trusted = chain(&root, &person);
        let line = line(&person, statement());
        let changes: [fn(&mut ProtectedChangeStatement); 4] = [
            |s| s.plan_digest = plan_files_digest(&[("repo", "a.toml", &content_digest(b"x"))]),
            |s| {
                s.before_digest =
                    before_files_digest(&[("a.toml", Some("")), ("b.toml", Some("old"))])
            },
            |s| s.project_id = "project-2".into(),
            |s| s.handoff = Some(1),
        ];
        for change in changes {
            let mut expected = statement();
            change(&mut expected);
            let refusal = verify_person_proof(
                &line,
                &expected,
                &trusted,
                Some(&root.id()),
                &confined(),
                now(),
            )
            .unwrap_err();
            assert_eq!(refusal, ProofRefusal::StatementDiffers);
            assert!(
                refusal
                    .to_string()
                    .contains("the plan changed; run the command again")
            );
        }
    }

    #[test]
    fn approval_and_grant_lines_are_not_proofs() {
        let (root, person) = (Key::new(), Key::new());
        let trusted = chain(&root, &person);
        let approval = sign_with(
            &person.pkcs8,
            ApprovalStatement {
                project_id: "project-1".into(),
                change_id: "change-1".into(),
                author_patch_id: "author".into(),
                amend_patch_id: "amend".into(),
                commit: "c0ffee".into(),
                base: None,
                adopted: Vec::new(),
                basis: Basis::Land,
                approver: "alice".into(),
                key_id: String::new(),
                method: Method::Keyring,
                at: now(),
            },
        )
        .unwrap();
        let grant = sign_grant_with(
            &person.pkcs8,
            ApprovalGrant {
                grant_id: "grant-1".into(),
                project_id: "project-1".into(),
                approver: "alice".into(),
                key_id: String::new(),
                scope: GrantScope::Changes(vec!["change-1".into()]),
                created_at: now(),
                expires_at: now() + Duration::days(1),
            },
        )
        .unwrap();
        // The approval's and grant's signed bytes under the proof prefix: the domain tag differs.
        let rewrapped = |bytes: Vec<u8>, signature: &[u8]| {
            format!(
                "{LINE_PREFIX}.{}.{}",
                URL_SAFE_NO_PAD.encode(bytes),
                URL_SAFE_NO_PAD.encode(signature)
            )
        };
        let lines = [
            approval.to_line(),
            grant.to_line(),
            rewrapped(approval.statement.signing_bytes(), &approval.signature),
            rewrapped(grant.grant.signing_bytes(), &grant.signature),
        ];
        for line in lines {
            assert_eq!(
                verify_person_proof(
                    &line,
                    &statement(),
                    &trusted,
                    Some(&root.id()),
                    &confined(),
                    now()
                ),
                Err(ProofRefusal::NotAProof)
            );
        }
        // Nor is a proof an approval or a grant.
        let proof = line(&person, statement());
        assert!(SignedApproval::from_line(&proof).is_err());
        assert!(crate::SignedGrant::from_line(&proof).is_err());
    }

    #[test]
    fn an_untrusted_key_refuses_naming_it() {
        let (root, person, stranger) = (Key::new(), Key::new(), Key::new());
        let trusted = chain(&root, &person);
        let line = line(&stranger, statement());
        let refusal = verify_person_proof(
            &line,
            &statement(),
            &trusted,
            Some(&root.id()),
            &confined(),
            now(),
        )
        .unwrap_err();
        assert_eq!(
            refusal,
            ProofRefusal::UntrustedKey {
                key_id: stranger.id()
            }
        );
        assert!(refusal.to_string().contains(&stranger.id()));
    }

    #[test]
    fn a_chain_whose_root_is_not_the_project_pin_refuses() {
        // The chain was rewritten under another root, and enrolls the signer; a per-user pin of
        // the rewritten chain would match it, but the project's pin does not.
        let (pinned_root, other_root, person) = (Key::new(), Key::new(), Key::new());
        let rewritten = chain(&other_root, &person);
        let line = line(&person, statement());
        let refusal = verify_person_proof(
            &line,
            &statement(),
            &rewritten,
            Some(&pinned_root.id()),
            &confined(),
            now(),
        )
        .unwrap_err();
        assert_eq!(
            refusal,
            ProofRefusal::PinMismatch {
                pinned: pinned_root.id(),
                chain_root: other_root.id(),
            }
        );
        let text = refusal.to_string();
        assert!(text.contains(&pinned_root.id()) && text.contains(&other_root.id()));
    }

    #[test]
    fn no_project_pin_or_no_chain_refuses_every_line_naming_which() {
        let (root, person) = (Key::new(), Key::new());
        let trusted = chain(&root, &person);
        for line in [line(&person, statement()), "not a line".to_string()] {
            let refusal =
                verify_person_proof(&line, &statement(), &trusted, None, &confined(), now())
                    .unwrap_err();
            assert_eq!(refusal, ProofRefusal::NoProjectPin);
            assert_eq!(
                refusal.to_string(),
                "this project has no pinned approvers root; approve once in a window"
            );
            assert_eq!(
                verify_person_proof(
                    &line,
                    &statement(),
                    &FixedApprovers::default(),
                    Some(&root.id()),
                    &confined(),
                    now()
                ),
                Err(ProofRefusal::NoApproversChain)
            );
        }
    }

    #[test]
    fn a_bad_signature_refuses() {
        let (root, person) = (Key::new(), Key::new());
        let trusted = chain(&root, &person);
        let mut signed = sign_protected_change_with(&person.pkcs8, statement()).unwrap();
        signed.signature[0] ^= 1;
        assert_eq!(
            verify_person_proof(
                &signed.to_line(),
                &statement(),
                &trusted,
                Some(&root.id()),
                &confined(),
                now()
            ),
            Err(ProofRefusal::BadSignature)
        );
    }

    #[test]
    fn a_retired_key_refuses() {
        let (root, person) = (Key::new(), Key::new());
        let retired_at = now() - Duration::hours(1);
        let trusted = FixedApprovers::new(vec![
            FixedKey::trusted("root", root.public.clone()),
            FixedKey {
                retired_at: Some(retired_at),
                ..FixedKey::trusted("alice", person.public.clone())
            },
        ]);
        let line = line(&person, statement());
        assert_eq!(
            verify_person_proof(
                &line,
                &statement(),
                &trusted,
                Some(&root.id()),
                &confined(),
                now()
            ),
            Err(ProofRefusal::RetiredKey {
                key_id: person.id(),
                retired_at,
            })
        );
        // Retired only later than now: still trusted.
        assert!(
            verify_person_proof(
                &line,
                &statement(),
                &trusted,
                Some(&root.id()),
                &confined(),
                retired_at - Duration::minutes(1)
            )
            .is_ok()
        );
    }

    #[test]
    fn canonical_digests_are_order_free_and_unambiguous() {
        assert_eq!(
            plan_files_digest(&[("t", "a", "1"), ("t", "b", "2")]),
            plan_files_digest(&[("t", "b", "2"), ("t", "a", "1")])
        );
        assert_ne!(
            plan_files_digest(&[("t", "ab", "c")]),
            plan_files_digest(&[("t", "a", "bc")])
        );
        assert_ne!(before_switch_digest(None), before_switch_digest(Some("")));
        assert_ne!(
            plan_switch_digest("k", true),
            plan_switch_digest("k", false)
        );
        assert_ne!(
            plan_handoff_digest("push", 2, "origin"),
            plan_handoff_digest("push", 3, "origin")
        );
    }
}
