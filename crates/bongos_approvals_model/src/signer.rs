use futures::future::BoxFuture;

use crate::{ApprovalGrant, ApprovalStatement, SignedApproval, SignedGrant};

/// Signs approval statements with a person's key. Only a window registers one; a headless host has
/// none, so the engine never signs.
pub trait ApprovalSigner: Send + Sync {
    fn sign(
        &self,
        statement: ApprovalStatement,
    ) -> BoxFuture<'static, Result<SignedApproval, SignError>>;

    /// Signs `grant` with the key of its approver, for an action a person took at a window (a
    /// confirmed move). An empty `key_id` is filled in from the key. A signer that cannot sign
    /// grants answers [`SignError::NoKeyStore`].
    fn sign_grant(
        &self,
        grant: ApprovalGrant,
    ) -> BoxFuture<'static, Result<SignedGrant, SignError>> {
        drop(grant);
        Box::pin(futures::future::ready(Err(SignError::NoKeyStore(
            "this approval signer does not sign grants".to_string(),
        ))))
    }
}

/// Why a statement could not be signed.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SignError {
    /// This machine has no usable approval key store.
    #[error("no approval key store: {0}")]
    NoKeyStore(String),
    /// The key store was there but signing failed.
    #[error("signing the approval failed: {0}")]
    Failed(String),
}
