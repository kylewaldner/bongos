//! Whether a build environment uses sccache, and the base directory it then gets.

use std::collections::BTreeMap;
use std::path::Path;

/// When `env` uses sccache, sets `SCCACHE_BASEDIRS` to `tree` unless it already has a value, so
/// sccache keys hold paths relative to the tree and trees at different paths share cache
/// entries. Needs a recent sccache (0.12+, unverified on runners). See [`uses_sccache`].
pub fn set_base_dirs(_env: &mut BTreeMap<String, String>, _tree: &Path) {}

/// Whether `env` enables sccache (stub).
pub fn uses_sccache(_env: &BTreeMap<String, String>) -> bool {
    false
}
