//! Where bongos keeps its files on a machine: the names of a project's sockets and caches, and
//! `~` in a path a user typed.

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

/// `~` or `~/...` under `home`; any other path as written. The text is not trimmed.
pub fn expand_home(path: &str, home: &Path) -> PathBuf {
    if path == "~" {
        return home.to_path_buf();
    }
    match path.strip_prefix("~/") {
        Some(rest) => home.join(rest),
        None => PathBuf::from(path),
    }
}

/// The layout of a bongos data directory: the directory the caller got from `paths::data_dir()`
/// and the folders under it that migrated crates compute. It offers the same paths as the
/// free functions in this module.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BongosDirs {
    data_dir: PathBuf,
}

impl BongosDirs {
    pub fn new(data_dir: impl Into<PathBuf>) -> Self {
        Self {
            data_dir: data_dir.into(),
        }
    }

    /// The data directory itself.
    pub fn data_dir(&self) -> &Path {
        &self.data_dir
    }

    /// The folder that holds the caches of engines started from checkouts.
    pub fn engine_checkouts_dir(&self) -> PathBuf {
        self.data_dir.join(CHECKOUT_CACHES_DIR)
    }

    /// The cache directory of the engine of `checkout`, as [`checkout_cache_dir`].
    pub fn checkout_cache_dir(&self, checkout: &Path) -> PathBuf {
        checkout_cache_dir(&self.data_dir, checkout)
    }
}
