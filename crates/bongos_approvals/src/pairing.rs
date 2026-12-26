//! Approving by pairing, for a window whose machine has no approval key store.
//!
//! The machine without the key builds the statement with [`Method::Paired`] ([`PairingRequest`])
//! and shows its request line and code. On a machine that holds the person's key,
//! `project: confirm pairing` takes the line ([`read_request`]), shows what it approves
//! ([`ConfirmScreen`]) and, on yes, signs it ([`confirm_request`]), making the key when the
//! person has none, and shows the response line. Pasted back, the first machine checks that it
//! answers its request and verifies against its trusted approvers ([`PairingRequest::accept`]);
//! only then is the signed approval sent like any other, and it counts as weaker verification.
//!
//! Nothing is kept on disk while a pairing is under way: the request lives in the window that
//! made it, and a pairing left unfinished writes nothing.

use std::path::Path;

use bongos_approvals_model::{
    ApprovalStatement, Expected, Method, PairingError, RowState, SignedApproval, TrustedApprovers,
    pairing_code, parse_request, parse_response, request_line, response_line, sign_with,
};

use chrono::{DateTime, SubsecRound as _, Utc};

use crate::keys::{ApprovalKeyStore, KeyStoreError, load_or_create};

/// What the approve action asks when this machine cannot sign.
pub const PAIRING_OFFER: &str = "This machine has no approval key store. Approve by pairing with \
                                 a machine that has your key (weaker verification)?";

/// The prefix of a response line, as [`response_line`] writes it.
const RESPONSE_PREFIX: &str = "bar1.";

/// A pairing request made on the machine without the key.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PairingRequest {
    statement: ApprovalStatement,
    line: String,
    code: String,
}

impl PairingRequest {
    /// The request for `statement` (the one the approval would sign), asked from `requested_on`
    /// (this machine's name). The key is the signing machine's choice, so none is named.
    pub fn new(mut statement: ApprovalStatement, requested_on: &str) -> Result<Self, PairingError> {
        statement.method = Method::Paired {
            requested_on: requested_on.to_string(),
        };
        statement.key_id = String::new();
        let line = request_line(&statement)?;
        let code = pairing_code(&statement.signing_bytes());
        Ok(Self {
            statement,
            line,
            code,
        })
    }

    /// A new request for the same approval, dated `at`, with its own line and code: for when this
    /// one is too old for its signed approval to be taken (see `PresignedRefused::Expired`).
    pub fn renewed(&self, at: DateTime<Utc>) -> Result<Self, PairingError> {
        let mut statement = self.statement.clone();
        statement.at = at.trunc_subsecs(0);
        let requested_on = match &statement.method {
            Method::Paired { requested_on } => requested_on.clone(),
            _ => String::new(),
        };
        Self::new(statement, &requested_on)
    }

    pub fn statement(&self) -> &ApprovalStatement {
        &self.statement
    }

    /// The line to paste into `project: confirm pairing` on the machine with the key.
    pub fn line(&self) -> &str {
        &self.line
    }

    /// The six-digit code both machines show.
    pub fn code(&self) -> &str {
        &self.code
    }

    /// Reads the pasted `response` (surrounding whitespace ignored): refused unless it answers
    /// this request exactly, with any key named, and its signature verifies against `trusted` as
    /// the approver's. Returns the signed approval to send.
    pub fn accept(
        &self,
        response: &str,
        trusted: &dyn TrustedApprovers,
    ) -> Result<SignedApproval, AcceptError> {
        let response = response.trim();
        let Some(rest) = response.strip_prefix(RESPONSE_PREFIX) else {
            return Err(AcceptError::Malformed(PairingError::BadPrefix));
        };
        // The key the response names; everything else must be this request's.
        let named = SignedApproval::from_line(&format!("ba1.{rest}"))
            .map_err(|error| AcceptError::Malformed(PairingError::Statement(error)))?;
        let mut expected = self.statement.clone();
        expected.key_id = named.statement.key_id;
        let signed = parse_response(response, &expected).map_err(|error| match error {
            PairingError::OtherRequest => AcceptError::OtherRequest,
            other => AcceptError::Malformed(other),
        })?;
        let statement = &signed.statement;
        let about = Expected {
            project_id: statement.project_id.clone(),
            change_id: statement.change_id.clone(),
            author_patch_id: statement.author_patch_id.clone(),
            basis: statement.basis,
        };
        match bongos_approvals_model::verify(&signed, trusted, &about) {
            RowState::Unverified { reason, .. } => Err(AcceptError::Unverified(reason.text())),
            RowState::Verified { .. } | RowState::Weaker { .. } => Ok(signed),
        }
    }
}

/// Why a pasted response was not taken.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum AcceptError {
    #[error("not a pairing response line: {0}")]
    Malformed(PairingError),
    #[error("the response is for another pairing request")]
    OtherRequest,
    #[error("the response does not verify against the trusted approvers: {0}")]
    Unverified(&'static str),
}

/// Reads a pasted request line (surrounding whitespace ignored).
pub fn read_request(line: &str) -> Result<ApprovalStatement, String> {
    parse_request(line.trim()).map_err(|error| error.to_string())
}

/// What `project: confirm pairing` shows before it signs.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConfirmScreen {
    pub project_id: String,
    pub change_id: String,
    /// The change's name, when this machine knows the change.
    pub subject: Option<String>,
    pub approver: String,
    pub requested_on: String,
    pub code: String,
}

impl ConfirmScreen {
    /// The screen for `request`; `subject` is the change's name when this machine knows it.
    pub fn new(request: &ApprovalStatement, subject: Option<String>) -> Self {
        let requested_on = match &request.method {
            Method::Paired { requested_on } => requested_on.clone(),
            _ => String::new(),
        };
        Self {
            project_id: request.project_id.clone(),
            change_id: request.change_id.clone(),
            subject,
            approver: request.approver.clone(),
            requested_on,
            code: pairing_code(&request.signing_bytes()),
        }
    }

    /// The lines shown, one fact each.
    pub fn lines(&self) -> Vec<String> {
        let mut lines = vec![
            format!("Project: {}", self.project_id),
            format!("Change: {}", self.change_id),
        ];
        if let Some(subject) = &self.subject {
            lines.push(format!("Subject: {subject}"));
        }
        lines.push(format!("Approver: {}", self.approver));
        lines.push(format!("Requested on: {}", self.requested_on));
        lines.push(format!("Code: {}", self.code));
        lines
    }

    /// The question asked, on one line: every fact, then whether to sign.
    pub fn question(&self) -> String {
        format!(
            "{}. Sign this approval if the other machine shows the same code?",
            self.lines().join(", ")
        )
    }
}

/// Signs `request` on the machine with the key, in `store`, making `request`'s approver's key
/// when it has none, and returns the response line to paste back. The statement is signed as it
/// was requested, by pairing. As with an approval signed at a window, the key becomes the root
/// when the trusted approvers have none.
pub async fn confirm_request<S: ApprovalKeyStore + ?Sized>(
    store: &S,
    approvals_dir: &Path,
    request: ApprovalStatement,
) -> Result<String, ConfirmError> {
    if !matches!(request.method, Method::Paired { .. }) {
        return Err(ConfirmError::Sign(PairingError::NotPaired.to_string()));
    }
    let key = load_or_create(store, approvals_dir, &request.approver)
        .await
        .map_err(ConfirmError::KeyStore)?;
    crate::window::enroll_on_approve(approvals_dir, &key, &request.approver, request.at).await;
    let signed =
        sign_with(key.pkcs8(), request).map_err(|error| ConfirmError::Sign(error.to_string()))?;
    Ok(response_line(&signed))
}

/// Why a pairing request was not signed.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum ConfirmError {
    #[error("agent input is not a person at the keyboard, so it cannot sign an approval")]
    NotAPerson,
    #[error("this machine cannot reach its approval key store: {0}")]
    KeyStore(KeyStoreError),
    #[error("signing the approval failed: {0}")]
    Sign(String),
}

/// This machine's name, as a request names where it was made: the kernel's host name, else the
/// environment's, else a placeholder.
pub fn host_name() -> String {
    let from_file = |path: &str| {
        std::fs::read_to_string(path)
            .ok()
            .map(|name| name.trim().to_string())
    };
    [
        from_file("/proc/sys/kernel/hostname"),
        from_file("/etc/hostname"),
        std::env::var("HOSTNAME").ok(),
        std::env::var("COMPUTERNAME").ok(),
    ]
    .into_iter()
    .flatten()
    .find(|name| !name.is_empty())
    .unwrap_or_else(|| "another machine".to_string())
}
