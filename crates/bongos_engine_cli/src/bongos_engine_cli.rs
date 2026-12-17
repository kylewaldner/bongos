//! The command line of the engine, shared by `bongos` and `bongos-headless`: the lanes' words
//! ([`lanes_cli`]) and what names a project's files on a machine. It names no UI crate, and no
//! crate that names `bongos_engine_host`: the host re-exports [`project_hex`],
//! [`CHECKOUT_CACHES_DIR`] and [`checkout_cache_dir`] from here, so the command line and the host
//! agree on one definition.

pub mod git_credential;
pub mod lanes_cli;

use std::path::{Path, PathBuf};

use sha2::{Digest as _, Sha256};

/// The folder of the state directory that holds the caches of engines started from checkouts.
pub const CHECKOUT_CACHES_DIR: &str = "engine-checkouts";

/// The first 12 hex digits of the SHA-256 of `project_id`, which name its socket and its engine
/// host's log.
pub fn project_hex(project_id: &str) -> String {
    let digest = Sha256::digest(project_id.as_bytes());
    let hex: String = digest.iter().map(|byte| format!("{byte:02x}")).collect();
    hex[..12].to_string()
}

/// The cache directory of the engine of `checkout`:
/// `<state_dir>/engine-checkouts/<12 hex of the checkout's path>`. Every engine started from the
/// same checkout shares it, and with it the state's `host.lock`.
pub fn checkout_cache_dir(state_dir: &Path, checkout: &Path) -> PathBuf {
    state_dir
        .join(CHECKOUT_CACHES_DIR)
        .join(project_hex(&checkout.to_string_lossy()))
}
