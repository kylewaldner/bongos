//! Whether a build environment uses sccache, and the base directory it then gets.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// When `env` uses sccache, sets `SCCACHE_BASEDIRS` to `tree` unless it already has a value, so
/// sccache keys hold paths relative to the tree and trees at different paths share cache
/// entries. Needs a recent sccache (0.12+, unverified on runners). See [`uses_sccache`].
pub fn set_base_dirs(env: &mut BTreeMap<String, String>, tree: &Path) {
    if uses_sccache(env) {
        env.entry("SCCACHE_BASEDIRS".to_string())
            .or_insert_with(|| tree.to_string_lossy().into_owned());
    }
}

/// Whether `env` enables sccache: `RUSTC_WRAPPER` or `CARGO_BUILD_RUSTC_WRAPPER` names it, any
/// `SCCACHE_*` variable is set, or the cargo configuration (`config.toml`, else `config`, in the
/// cargo home) sets `build.rustc-wrapper` to it. The cargo home is `CARGO_HOME` in `env`, else
/// `.cargo` under `HOME` in `env`; the process's own environment is never read.
pub fn uses_sccache(env: &BTreeMap<String, String>) -> bool {
    let names_sccache = |name: &str| env.get(name).is_some_and(|value| value.contains("sccache"));
    names_sccache("RUSTC_WRAPPER")
        || names_sccache("CARGO_BUILD_RUSTC_WRAPPER")
        || env.keys().any(|name| name.starts_with("SCCACHE_"))
        || cargo_home(env).is_some_and(|home| config_names_sccache(&home))
}

fn cargo_home(env: &BTreeMap<String, String>) -> Option<PathBuf> {
    match env.get("CARGO_HOME").filter(|home| !home.is_empty()) {
        Some(home) => Some(PathBuf::from(home)),
        None => env
            .get("HOME")
            .filter(|home| !home.is_empty())
            .map(|home| Path::new(home).join(".cargo")),
    }
}

fn config_names_sccache(home: &Path) -> bool {
    ["config.toml", "config"].iter().any(|file| {
        std::fs::read_to_string(home.join(file))
            .ok()
            .and_then(|text| text.parse::<toml::Table>().ok())
            .and_then(|table| {
                table
                    .get("build")?
                    .get("rustc-wrapper")?
                    .as_str()
                    .map(|wrapper| wrapper.contains("sccache"))
            })
            .unwrap_or(false)
    })
}
