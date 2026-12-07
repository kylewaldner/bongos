//! A fake approval signer and matching trusted approvers, for the tests of crates that land
//! changes as the person at the keyboard. It never touches a keyring.

use std::sync::{Arc, OnceLock};

use bongos_approvals_model::{
    ApprovalGrant, ApprovalSigner, ApprovalStatement, FixedApprovers, FixedKey, Method, SignError,
    SignedApproval, SignedGrant, generate_pkcs8, public_key, sign_grant_with, sign_with,
};
use bongos_work_model::PersonAtKeyboard;
use bongos_work_model::commands::Context;
use futures::future::BoxFuture;

use crate::ProjectRepo;

fn key() -> &'static [u8] {
    static KEY: OnceLock<Vec<u8>> = OnceLock::new();
    KEY.get_or_init(|| generate_pkcs8().unwrap())
}

struct FakeSigner;

impl ApprovalSigner for FakeSigner {
    fn sign(
        &self,
        mut statement: ApprovalStatement,
    ) -> BoxFuture<'static, Result<SignedApproval, SignError>> {
        statement.method = Method::Keyring;
        Box::pin(futures::future::ready(sign_with(key(), statement)))
    }

    fn sign_grant(
        &self,
        grant: ApprovalGrant,
    ) -> BoxFuture<'static, Result<SignedGrant, SignError>> {
        Box::pin(futures::future::ready(sign_grant_with(key(), grant)))
    }
}

/// `repo` signing person approvals with a fake key that it trusts for the person at the keyboard
/// in tests.
pub fn with_test_signer(repo: ProjectRepo) -> ProjectRepo {
    repo.set_approval_verifiers(Arc::new(FixedApprovers::new(vec![FixedKey::trusted(
        Context::at_keyboard(PersonAtKeyboard::for_test())
            .author
            .name,
        public_key(key()).unwrap(),
    )])));
    repo.set_approval_signer(Some(Arc::new(FakeSigner)));
    repo
}
