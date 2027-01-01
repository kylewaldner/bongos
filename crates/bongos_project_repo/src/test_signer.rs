//! A fake approval signer and matching trusted approvers, for the tests of crates that land
//! changes as the person at the keyboard. It never touches a keyring.

pub use crate::test_support::{FakeSigner, with_test_signer};
