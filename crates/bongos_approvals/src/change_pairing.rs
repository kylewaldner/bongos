//! Pairing for a protected change made by a person's command at a terminal, when this machine's
//! keyring may not sign it (see [`crate::person_command`]).
//!
//! The terminal prints a request line ([`ChangePairingRequest`], tag `bongos-pair-change/1`)
//! carrying the [`ProtectedChangeStatement`], the plan entries it was made from
//! ([`PlanEntries`]) and a six-digit code. On a machine that holds the person's key,
//! `project: confirm pairing` reads it ([`read_any_request`]), checks the entries hash to the
//! statement's `plan_digest` and shows what is signed ([`ChangeConfirmScreen`]); on yes it signs
//! with the key already there ([`confirm_change_request`], which never makes one) and shows the
//! response line. Pasted back at the terminal, [`TerminalPairing`] takes it only when its
//! signature is the named trusted key's over this request's statement.
//!
//! Nothing is written by either side while a pairing is under way, and a pairing left
//! unfinished writes nothing.

use std::io::IsTerminal as _;
use std::sync::Arc;

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use bongos_approvals_model::{
    ApprovalStatement, KeyLookup, ProofMethod, ProtectedChangeStatement, SignedProtectedChange,
    TrustedApprovers, key_id, pairing_code, plan_files_digest, plan_handoff_digest,
    plan_switch_digest, sign_protected_change_with,
};
use bongos_work_model::PersonAtKeyboard;
use chrono::{DateTime, Utc};
use futures::FutureExt as _;
use futures::future::BoxFuture;
use gpui::{App, AppContext as _, Task};
use ring::signature::{ED25519, UnparsedPublicKey};

use crate::keys::{ApprovalKeyStore, KeyStoreError};
use crate::person_command::{PairingError, PairingFallback};

/// The tag a protected-change pairing request line starts with.
pub const REQUEST_TAG: &str = "bongos-pair-change/1";

/// The tag a protected-change pairing response line starts with.
pub const RESPONSE_TAG: &str = "bongos-pair-change-response/1";

/// What the terminal asks the person to do with the request line.
pub const CONFIRM_HINT: &str =
    "run `project: confirm pairing` in a bongos window on a machine that holds your key";

/// How many pasted responses the terminal reads before it gives up.
pub const MAX_ATTEMPTS: usize = 3;

/// The length of an Ed25519 signature.
const SIGNATURE_LEN: usize = 64;

/// The tail a statement's signing bytes take in a signed proof with no key named yet, so the
/// model's canonical parser reads a request's statement.
const NO_KEY_TAIL: &[u8] = b"key_id=\n";

/// Whether a planned file is new or replaces one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum FileChange {
    New,
    Changed,
}

impl FileChange {
    fn as_word(self) -> &'static str {
        match self {
            FileChange::New => "new",
            FileChange::Changed => "changed",
        }
    }

    fn parse(text: &str) -> Option<Self> {
        match text {
            "new" => Some(FileChange::New),
            "changed" => Some(FileChange::Changed),
            _ => None,
        }
    }
}

/// One file a plan writes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanFile {
    pub target: String,
    pub path: String,
    /// The hex SHA-256 of the planned content (see `content_digest`).
    pub content_digest: String,
    /// Shown only: whether the file is new is in the statement's `before_digest`, which the
    /// confirming machine cannot check.
    pub change: FileChange,
}

/// The canonical plan entries a statement's `plan_digest` is computed from.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PlanEntries {
    Files(Vec<PlanFile>),
    Switch {
        key: String,
        on: bool,
    },
    Handoff {
        direction: String,
        next_handoff: u64,
        remote: String,
    },
}

impl PlanEntries {
    /// The plan digest of these entries, as the statement carries it.
    pub fn digest(&self) -> String {
        match self {
            PlanEntries::Files(files) => {
                let parts: Vec<(&str, &str, &str)> = files
                    .iter()
                    .map(|file| {
                        (
                            file.target.as_str(),
                            file.path.as_str(),
                            file.content_digest.as_str(),
                        )
                    })
                    .collect();
                plan_files_digest(&parts)
            }
            PlanEntries::Switch { key, on } => plan_switch_digest(key, *on),
            PlanEntries::Handoff {
                direction,
                next_handoff,
                remote,
            } => plan_handoff_digest(direction, *next_handoff, remote),
        }
    }

    /// The lines a confirm screen shows, one per file, switch or handoff.
    pub fn lines(&self) -> Vec<String> {
        match self {
            PlanEntries::Files(files) if files.is_empty() => vec!["Files: none".to_string()],
            PlanEntries::Files(files) => files
                .iter()
                .map(|file| {
                    let change = match file.change {
                        FileChange::New => "New",
                        FileChange::Changed => "Changed",
                    };
                    format!("{change} file: {} in {}", file.path, file.target)
                })
                .collect(),
            PlanEntries::Switch { key, on } => {
                vec![format!(
                    "Switch: {key} = {}",
                    if *on { "on" } else { "off" }
                )]
            }
            PlanEntries::Handoff {
                direction,
                next_handoff,
                remote,
            } => vec![format!(
                "Handoff: {direction} with {remote}, making handoff {next_handoff} (N+1)"
            )],
        }
    }

    /// The canonical text form: one line per entry, fields separated by single spaces and
    /// escaped with [`escape`].
    fn to_text(&self) -> String {
        let mut out = String::new();
        let mut line = |fields: &[&str]| {
            let escaped: Vec<String> = fields.iter().map(|field| escape(field)).collect();
            out.push_str(&escaped.join(" "));
            out.push('\n');
        };
        match self {
            PlanEntries::Files(files) => {
                line(&["files"]);
                for file in files {
                    line(&[
                        "file",
                        file.change.as_word(),
                        &file.target,
                        &file.path,
                        &file.content_digest,
                    ]);
                }
            }
            PlanEntries::Switch { key, on } => {
                line(&["switch", key, if *on { "on" } else { "off" }]);
            }
            PlanEntries::Handoff {
                direction,
                next_handoff,
                remote,
            } => line(&["handoff", direction, &next_handoff.to_string(), remote]),
        }
        out
    }

    /// Reads [`Self::to_text`]'s form; only the canonical form is taken.
    fn from_text(text: &str) -> Result<Self, ChangePairingError> {
        let bad = || ChangePairingError::Malformed("the plan entries are not well formed".into());
        let body = text.strip_suffix('\n').ok_or_else(bad)?;
        let mut rows = Vec::new();
        for line in body.split('\n') {
            let fields = line
                .split(' ')
                .map(unescape)
                .collect::<Option<Vec<String>>>()
                .ok_or_else(bad)?;
            rows.push(fields);
        }
        let (head, rest) = rows.split_first().ok_or_else(bad)?;
        let head: Vec<&str> = head.iter().map(String::as_str).collect();
        let entries = match head.as_slice() {
            ["files"] => {
                let mut files = Vec::with_capacity(rest.len());
                for row in rest {
                    let [kind, change, target, path, content_digest] = row.as_slice() else {
                        return Err(bad());
                    };
                    if kind != "file" {
                        return Err(bad());
                    }
                    files.push(PlanFile {
                        target: target.clone(),
                        path: path.clone(),
                        content_digest: content_digest.clone(),
                        change: FileChange::parse(change).ok_or_else(bad)?,
                    });
                }
                PlanEntries::Files(files)
            }
            ["switch", key, on] if rest.is_empty() => PlanEntries::Switch {
                key: key.to_string(),
                on: match *on {
                    "on" => true,
                    "off" => false,
                    _ => return Err(bad()),
                },
            },
            ["handoff", direction, next, remote] if rest.is_empty() => PlanEntries::Handoff {
                direction: direction.to_string(),
                next_handoff: next.parse().map_err(|_| bad())?,
                remote: remote.to_string(),
            },
            _ => return Err(bad()),
        };
        if entries.to_text() != text {
            return Err(bad());
        }
        Ok(entries)
    }
}

fn must_escape(ch: char) -> bool {
    matches!(ch, '%' | ' ') || ch.is_control()
}

/// Percent-encodes `%`, spaces and control characters as `%XX`.
fn escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        if ch.is_ascii() && must_escape(ch) {
            out.push_str(&format!("%{:02X}", ch as u8));
        } else {
            out.push(ch);
        }
    }
    out
}

/// Reverses [`escape`]; `None` for a bad escape or a character that should have been escaped.
fn unescape(value: &str) -> Option<String> {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        let byte = bytes[index];
        if byte == b'%' {
            let hex = std::str::from_utf8(bytes.get(index + 1..index + 3)?).ok()?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            index += 3;
        } else if byte.is_ascii() && must_escape(byte as char) {
            return None;
        } else {
            out.push(byte);
            index += 1;
        }
    }
    String::from_utf8(out).ok()
}

/// Why a protected-change pairing line was not made, read or taken.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ChangePairingError {
    #[error("not a protected-change pairing line: {0}")]
    Malformed(String),
    #[error("a pairing request is for a statement signed by pairing")]
    NotPaired,
    #[error("the plan entries do not hash to the statement's plan digest; nothing is signed")]
    PlanDiffers,
    #[error("the handoff in the plan entries is not the statement's handoff; nothing is signed")]
    HandoffDiffers,
    #[error("the key {0} is not a trusted approver key")]
    UnknownKey(String),
    #[error("the response is not a signature over this request's statement")]
    OtherStatement,
}

fn malformed(text: &str) -> ChangePairingError {
    ChangePairingError::Malformed(text.to_string())
}

/// Checks `entries` are the plan `statement` signs.
fn check_plan(
    statement: &ProtectedChangeStatement,
    entries: &PlanEntries,
) -> Result<(), ChangePairingError> {
    if entries.digest() != statement.plan_digest {
        return Err(ChangePairingError::PlanDiffers);
    }
    if let PlanEntries::Handoff { next_handoff, .. } = entries
        && statement.handoff != Some(*next_handoff)
    {
        return Err(ChangePairingError::HandoffDiffers);
    }
    Ok(())
}

/// A request to sign a protected change on another machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangePairingRequest {
    statement: ProtectedChangeStatement,
    entries: PlanEntries,
    code: String,
}

impl ChangePairingRequest {
    /// The request for `statement` (signed by pairing, so its method becomes
    /// [`ProofMethod::Paired`]) and the entries of its plan, which must hash to its
    /// `plan_digest`.
    pub fn new(
        mut statement: ProtectedChangeStatement,
        entries: PlanEntries,
    ) -> Result<Self, ChangePairingError> {
        statement.method = ProofMethod::Paired;
        check_plan(&statement, &entries)?;
        let code = pairing_code(&statement.signing_bytes());
        Ok(Self {
            statement,
            entries,
            code,
        })
    }

    pub fn statement(&self) -> &ProtectedChangeStatement {
        &self.statement
    }

    pub fn entries(&self) -> &PlanEntries {
        &self.entries
    }

    /// The six-digit code both machines show.
    pub fn code(&self) -> &str {
        &self.code
    }

    /// The line to paste into `project: confirm pairing`:
    /// `bongos-pair-change/1.<base64url(statement signing bytes)>.<base64url(plan entries)>.<code>`,
    /// unpadded.
    pub fn line(&self) -> String {
        format!(
            "{REQUEST_TAG}.{}.{}.{}",
            URL_SAFE_NO_PAD.encode(self.statement.signing_bytes()),
            URL_SAFE_NO_PAD.encode(self.entries.to_text()),
            self.code
        )
    }

    /// Reads [`Self::line`]'s form (surrounding whitespace ignored). It checks the format and the
    /// code; [`ChangeConfirmScreen::new`] checks the entries against the plan digest.
    pub fn parse(line: &str) -> Result<Self, ChangePairingError> {
        let parts: Vec<&str> = line.trim().split('.').collect();
        let [tag, statement, entries, code] = parts.as_slice() else {
            return Err(malformed("it does not have four parts (was it cut off?)"));
        };
        if *tag != REQUEST_TAG {
            return Err(malformed("it does not start with bongos-pair-change/1"));
        }
        let statement_bytes = URL_SAFE_NO_PAD
            .decode(statement)
            .map_err(|_| malformed("its statement is not unpadded base64url"))?;
        let entries = URL_SAFE_NO_PAD
            .decode(entries)
            .map_err(|_| malformed("its plan entries are not unpadded base64url"))?;
        let statement = statement_from_signing_bytes(&statement_bytes)?;
        if statement.method != ProofMethod::Paired {
            return Err(ChangePairingError::NotPaired);
        }
        let entries = String::from_utf8(entries)
            .map_err(|_| malformed("its plan entries are not UTF-8"))
            .and_then(|text| PlanEntries::from_text(&text))?;
        let expected = pairing_code(&statement_bytes);
        if *code != expected {
            return Err(malformed(
                "its code is not the statement's (was it cut off?)",
            ));
        }
        Ok(Self {
            statement,
            entries,
            code: expected,
        })
    }

    /// Reads a pasted response (surrounding whitespace ignored) and takes it only when the key it
    /// names is in `trusted` at `now` and its signature is that key's over this request's
    /// statement. The policy check is left to whatever writes.
    pub fn accept(
        &self,
        response: &str,
        trusted: &dyn TrustedApprovers,
        now: DateTime<Utc>,
    ) -> Result<SignedProtectedChange, ChangePairingError> {
        let response = ChangePairingResponse::parse(response)?;
        let public_key = match trusted.lookup(&response.key_id, now) {
            KeyLookup::Trusted { public_key, .. } | KeyLookup::Retired { public_key, .. } => {
                public_key
            }
            KeyLookup::NoValidChain | KeyLookup::RootChanged | KeyLookup::Unknown => {
                return Err(ChangePairingError::UnknownKey(response.key_id));
            }
        };
        if key_id(&public_key) != response.key_id {
            return Err(ChangePairingError::UnknownKey(response.key_id));
        }
        let signed = SignedProtectedChange {
            statement: self.statement.clone(),
            key_id: response.key_id,
            signature: response.signature,
        };
        UnparsedPublicKey::new(&ED25519, &public_key)
            .verify(&signed.signed_bytes(), &signed.signature)
            .map_err(|_| ChangePairingError::OtherStatement)?;
        Ok(signed)
    }
}

/// The statement of a request's signing bytes, read by the model's canonical proof parser.
fn statement_from_signing_bytes(
    bytes: &[u8],
) -> Result<ProtectedChangeStatement, ChangePairingError> {
    let mut signed = bytes.to_vec();
    signed.extend_from_slice(NO_KEY_TAIL);
    let line = format!("bpc1.{}.", URL_SAFE_NO_PAD.encode(&signed));
    let parsed = SignedProtectedChange::from_line(&line)
        .map_err(|_| malformed("its statement is not a protected-change statement"))?;
    if parsed.statement.signing_bytes() != bytes {
        return Err(malformed("its statement is not in its canonical form"));
    }
    Ok(parsed.statement)
}

/// The answer to a [`ChangePairingRequest`]: the signing key's id and its signature over the
/// statement's signing bytes followed by that key id (see `SignedProtectedChange::signed_bytes`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangePairingResponse {
    pub key_id: String,
    pub signature: Vec<u8>,
}

impl ChangePairingResponse {
    /// `bongos-pair-change-response/1.<key id>.<base64url(signature)>`, unpadded.
    pub fn line(&self) -> String {
        format!(
            "{RESPONSE_TAG}.{}.{}",
            self.key_id,
            URL_SAFE_NO_PAD.encode(&self.signature)
        )
    }

    /// Reads [`Self::line`]'s form (surrounding whitespace ignored).
    pub fn parse(line: &str) -> Result<Self, ChangePairingError> {
        let parts: Vec<&str> = line.trim().split('.').collect();
        let [tag, key_id, signature] = parts.as_slice() else {
            return Err(malformed("it does not have three parts (was it cut off?)"));
        };
        if *tag != RESPONSE_TAG {
            return Err(malformed(
                "it does not start with bongos-pair-change-response/1",
            ));
        }
        if key_id.is_empty() || !key_id.bytes().all(|byte| byte.is_ascii_alphanumeric()) {
            return Err(malformed("its key id is not a key id"));
        }
        let signature = URL_SAFE_NO_PAD
            .decode(signature)
            .map_err(|_| malformed("its signature is not unpadded base64url"))?;
        if signature.len() != SIGNATURE_LEN {
            return Err(malformed(
                "its signature has the wrong length (was it cut off?)",
            ));
        }
        Ok(Self {
            key_id: key_id.to_string(),
            signature,
        })
    }
}

/// A pasted pairing request line of either kind.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AnyPairingRequest {
    /// An approval's request (`bap1.`), confirmed on [`crate::pairing::ConfirmScreen`].
    Approval(ApprovalStatement),
    /// A protected change's request, confirmed on [`ChangeConfirmScreen`].
    Change(ChangePairingRequest),
}

/// Reads a pasted request line: a `bongos-pair-change/1` line is a protected change's, anything
/// else is read as an approval's.
pub fn read_any_request(line: &str) -> Result<AnyPairingRequest, String> {
    let line = line.trim();
    if line.starts_with(REQUEST_TAG) {
        ChangePairingRequest::parse(line)
            .map(AnyPairingRequest::Change)
            .map_err(|error| error.to_string())
    } else {
        crate::pairing::read_request(line).map(AnyPairingRequest::Approval)
    }
}

/// The plan lines of `request`, once its entries are checked against the statement's plan
/// digest.
pub fn plan_lines(request: &ChangePairingRequest) -> Result<Vec<String>, ChangePairingError> {
    check_plan(&request.statement, &request.entries)?;
    Ok(request.entries.lines())
}

/// What `project: confirm pairing` shows before it signs a protected change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangeConfirmScreen {
    pub verb: String,
    pub project_id: String,
    pub plan: Vec<String>,
    pub code: String,
    /// The id of the key that would sign, this machine's key of the person.
    pub key_id: String,
    /// Whether the key is in the project's `[approval] paired_key_ids`; `None` when this machine
    /// cannot read the project's settings.
    pub key_listed: Option<bool>,
}

impl ChangeConfirmScreen {
    /// The screen for `request`, signed by `key_id`, with the project's `paired_key_ids` when
    /// this machine has them. Refused when the entries do not hash to the plan digest.
    pub fn new(
        request: &ChangePairingRequest,
        key_id: &str,
        paired_key_ids: Option<&[String]>,
    ) -> Result<Self, ChangePairingError> {
        let plan = plan_lines(request)?;
        Ok(Self {
            verb: request.statement.verb.as_word().to_string(),
            project_id: request.statement.project_id.clone(),
            plan,
            code: request.code.clone(),
            key_id: key_id.to_string(),
            key_listed: paired_key_ids.map(|ids| ids.iter().any(|id| id == key_id)),
        })
    }

    /// The lines shown, one fact each.
    pub fn lines(&self) -> Vec<String> {
        let mut lines = vec![
            format!("Change: {}", self.verb),
            format!("Project: {}", self.project_id),
        ];
        lines.extend(self.plan.iter().cloned());
        lines.push(format!("Code: {}", self.code));
        lines.push(format!("Signing key: {}", self.key_id));
        lines.push(match self.key_listed {
            Some(true) => "The key is in this project's [approval] paired_key_ids".to_string(),
            Some(false) => "The key is not in this project's [approval] paired_key_ids; a person \
                            must add it to [approval] paired_key_ids in a window first"
                .to_string(),
            None => "This machine cannot read the project's [approval] paired_key_ids; if the key \
                     is not listed, a person must add it to [approval] paired_key_ids in a window \
                     first"
                .to_string(),
        });
        lines
    }

    /// The question asked, on one line: every fact, then whether to sign.
    pub fn question(&self) -> String {
        format!(
            "{}. Sign this protected change if the other machine shows the same code?",
            self.lines().join(", ")
        )
    }
}

/// Why a protected change's pairing request was not signed.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ChangeConfirmError {
    #[error("agent input is not a person at the keyboard, so it cannot sign a protected change")]
    NotAPerson,
    #[error(
        "this machine has no approval key of {approver}; nothing was signed (pair from a machine that holds the key)"
    )]
    NoKey { approver: String },
    #[error("this machine cannot reach its approval key store: {0}")]
    KeyStore(KeyStoreError),
    #[error("this machine's approval key changed since the request was shown; nothing was signed")]
    KeyChanged,
    #[error("{0}")]
    Request(ChangePairingError),
    #[error("signing the protected change failed: {0}")]
    Sign(String),
}

/// The id of `approver`'s key in `store`, `None` when it has none. Never makes a key.
pub async fn signing_key_id<S: ApprovalKeyStore + ?Sized>(
    store: &S,
    approver: &str,
) -> Result<Option<String>, ChangeConfirmError> {
    let key = store
        .load(approver)
        .await
        .map_err(ChangeConfirmError::KeyStore)?;
    Ok(key.map(|key| key.key_id().to_string()))
}

/// Signs `request` with `approver`'s key in `store`, which must be the key `shown_key_id` the
/// person saw, and returns the response line to paste back. Never makes a key, and writes
/// nothing.
pub async fn confirm_change_request<S: ApprovalKeyStore + ?Sized>(
    store: &S,
    approver: &str,
    request: &ChangePairingRequest,
    shown_key_id: &str,
) -> Result<String, ChangeConfirmError> {
    check_plan(&request.statement, &request.entries).map_err(ChangeConfirmError::Request)?;
    if request.statement.method != ProofMethod::Paired {
        return Err(ChangeConfirmError::Request(ChangePairingError::NotPaired));
    }
    let key = store
        .load(approver)
        .await
        .map_err(ChangeConfirmError::KeyStore)?
        .ok_or_else(|| ChangeConfirmError::NoKey {
            approver: approver.to_string(),
        })?;
    if key.key_id() != shown_key_id {
        return Err(ChangeConfirmError::KeyChanged);
    }
    let signed = sign_protected_change_with(key.pkcs8(), request.statement.clone())
        .map_err(|error| ChangeConfirmError::Sign(error.to_string()))?;
    Ok(ChangePairingResponse {
        key_id: signed.key_id,
        signature: signed.signature,
    }
    .line())
}

fn no_store() -> ChangeConfirmError {
    ChangeConfirmError::KeyStore(KeyStoreError::Unavailable(
        "this process has no approval key store".into(),
    ))
}

/// [`signing_key_id`] in this window's key store.
pub fn window_signing_key_id(
    approver: String,
    cx: &App,
) -> Task<Result<Option<String>, ChangeConfirmError>> {
    let Ok((store, _)) = crate::window::window_keys(cx) else {
        return Task::ready(Err(no_store()));
    };
    cx.background_spawn(async move { signing_key_id(&*store, &approver).await })
}

/// [`confirm_change_request`] in this window's key store, by the person at the keyboard. A
/// refused `person` signs nothing: the "Yes" of the modal before it is a keystroke agent input can
/// send too.
pub fn window_confirm_change(
    person: &PersonAtKeyboard,
    request: ChangePairingRequest,
    approver: String,
    shown_key_id: String,
    cx: &App,
) -> Task<Result<String, ChangeConfirmError>> {
    if person.is_refused() {
        return Task::ready(Err(ChangeConfirmError::NotAPerson));
    }
    let Ok((store, _)) = crate::window::window_keys(cx) else {
        return Task::ready(Err(no_store()));
    };
    cx.background_spawn(async move {
        confirm_change_request(&*store, &approver, &request, &shown_key_id).await
    })
}

/// The terminal a person's command pairs through.
pub trait PairingTerminal: Send + Sync + 'static {
    /// Whether a person can read and type here.
    fn is_interactive(&self) -> bool;
    /// Shows one line to the person.
    fn print(&self, line: &str);
    /// The next line the person types or pastes, `None` once input is closed.
    fn read_line(&self) -> BoxFuture<'static, Option<String>>;
}

/// The process's standard input and error.
#[derive(Clone, Copy, Debug, Default)]
pub struct StdioTerminal;

impl PairingTerminal for StdioTerminal {
    fn is_interactive(&self) -> bool {
        std::io::stdin().is_terminal() && std::io::stderr().is_terminal()
    }

    fn print(&self, line: &str) {
        eprintln!("{line}");
    }

    fn read_line(&self) -> BoxFuture<'static, Option<String>> {
        smol::unblock(|| {
            let mut line = String::new();
            match std::io::stdin().read_line(&mut line) {
                Ok(0) | Err(_) => None,
                Ok(_) => Some(line),
            }
        })
        .boxed()
    }
}

/// Pairing at a terminal: prints the request for the statement it is asked to sign and reads the
/// response pasted back. It is made for one plan, whose entries every request carries.
pub struct TerminalPairing<T: PairingTerminal> {
    terminal: Arc<T>,
    entries: PlanEntries,
    trusted: Arc<dyn TrustedApprovers>,
    now: DateTime<Utc>,
}

impl<T: PairingTerminal> TerminalPairing<T> {
    /// Pairs through `terminal` for statements of the plan `entries`; a response is taken when
    /// its key is in `trusted` at `now`.
    pub fn new(
        terminal: Arc<T>,
        entries: PlanEntries,
        trusted: Arc<dyn TrustedApprovers>,
        now: DateTime<Utc>,
    ) -> Self {
        Self {
            terminal,
            entries,
            trusted,
            now,
        }
    }
}

impl<T: PairingTerminal> PairingFallback for TerminalPairing<T> {
    fn pair(
        &self,
        statement: &ProtectedChangeStatement,
    ) -> BoxFuture<'static, Result<SignedProtectedChange, PairingError>> {
        if !self.terminal.is_interactive() {
            return futures::future::ready(Err(PairingError::NoTerminal)).boxed();
        }
        let request = match ChangePairingRequest::new(statement.clone(), self.entries.clone()) {
            Ok(request) => request,
            Err(error) => {
                return futures::future::ready(Err(PairingError::Failed(error.to_string())))
                    .boxed();
            }
        };
        let terminal = self.terminal.clone();
        let trusted = self.trusted.clone();
        let now = self.now;
        async move {
            terminal.print(&format!("Pairing request: {}", request.line()));
            terminal.print(&format!("Code: {}", request.code()));
            terminal.print(&format!(
                "To sign it, {CONFIRM_HINT}, paste the request line, check it shows the code {}, \
                 and paste the response line here.",
                request.code()
            ));
            for attempt in 1..=MAX_ATTEMPTS {
                terminal.print("Response line:");
                let Some(pasted) = terminal.read_line().await else {
                    return Err(PairingError::Failed("no response was pasted".into()));
                };
                match request.accept(&pasted, &*trusted, now) {
                    Ok(signed) => return Ok(signed),
                    Err(error) if attempt < MAX_ATTEMPTS => {
                        terminal
                            .print(&format!("Refused: {error}. Paste the response line again."));
                    }
                    Err(error) => terminal.print(&format!("Refused: {error}.")),
                }
            }
            Err(PairingError::Failed(format!(
                "no usable response after {MAX_ATTEMPTS} attempts"
            )))
        }
        .boxed()
    }
}
