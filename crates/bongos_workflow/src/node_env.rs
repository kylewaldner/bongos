//! The environment of a node's process: the variables taken from the base environment
//! ([`PASSED_ENV`]), the run's edits and the node's `BONGOS_*` names, shared by the runners.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use bongos_workflow_model::{EnvEdit, NodeKey};

/// The variables taken from the base environment; everything else in it is dropped.
pub const PASSED_ENV: &[&str] = &["PATH", "HOME", "LANG", "TMPDIR"];

/// The entries of `base` whose name is in [`PASSED_ENV`].
pub fn passed(base: &BTreeMap<String, String>) -> BTreeMap<String, String> {
    base.iter()
        .filter(|(name, _)| PASSED_ENV.contains(&name.as_str()))
        .map(|(name, value)| (name.clone(), value.clone()))
        .collect()
}

/// The environment of a confined try: `env` plus `CLAUDE_CONFIG_DIR` set to `<HOME>/.claude`, so
/// the CLI writes only under that directory (a bound `~/.claude.json` fails on its lock and
/// temporary files in a read-only home). Without a `HOME` the variable is left unset.
pub(crate) fn confined_env(mut env: BTreeMap<String, String>) -> BTreeMap<String, String> {
    if let Some(home) = env.get("HOME").filter(|home| !home.is_empty()) {
        let dir = Path::new(home).join(".claude");
        env.insert(
            "CLAUDE_CONFIG_DIR".to_string(),
            dir.to_string_lossy().into_owned(),
        );
    }
    env
}

/// The per-node values behind [`crate::runner_claude::ENV_NAMES`]; shared with the other runners.
pub(crate) struct NodeEnv<'a> {
    pub task_id: &'a str,
    pub task_dir: &'a Path,
    pub worktree: &'a Path,
    pub node_result: &'a Path,
    /// The run's edits, applied after the passed variables and before [`crate::runner_claude::ENV_NAMES`], which no
    /// edit changes.
    pub edits: &'a [EnvEdit],
    /// The run's tree of each repository, by name, each set as its
    /// [`crate::repo_trees::worktree_variable`]; empty for a run in one repository.
    pub trees: &'a [(String, PathBuf)],
}

pub(crate) fn node_env(
    base: &BTreeMap<String, String>,
    run: &str,
    key: &NodeKey,
    node: &NodeEnv<'_>,
) -> BTreeMap<String, String> {
    let mut env = passed(base);
    apply_env_edits(&mut env, node.edits);
    let path = |path: &Path| path.to_string_lossy().into_owned();
    for (name, value) in [
        ("BONGOS_RUN_ID", run.to_string()),
        ("BONGOS_RUN_NODE", key.to_string()),
        ("BONGOS_TASK_ID", node.task_id.to_string()),
        ("BONGOS_TASK_DIR", path(node.task_dir)),
        ("BONGOS_WORKTREE", path(node.worktree)),
        ("BONGOS_NODE_RESULT", path(node.node_result)),
    ] {
        env.insert(name.to_string(), value);
    }
    for (repo, tree) in node.trees {
        env.insert(crate::repo_trees::worktree_variable(repo), path(tree));
    }
    // With sccache in use, hash paths relative to this node's tree, so trees at different
    // paths share cache entries. A value already set wins. Needs a recent sccache (0.12+,
    // unverified on runners).
    let uses_sccache = env
        .get("RUSTC_WRAPPER")
        .is_some_and(|wrapper| wrapper.contains("sccache"))
        || env.keys().any(|name| name.starts_with("SCCACHE_"));
    if uses_sccache {
        env.entry("SCCACHE_BASEDIRS".to_string())
            .or_insert_with(|| path(node.worktree));
    }
    env
}

/// Applies `edits` to `env` in order: `Set` replaces a variable, `Unset` removes it and
/// `PrependPath` puts its directories before the current `PATH`.
pub fn apply_env_edits(env: &mut BTreeMap<String, String>, edits: &[EnvEdit]) {
    for edit in edits {
        match edit {
            EnvEdit::Set { name, value } => {
                env.insert(name.clone(), value.clone());
            }
            // A secret read back from a record has no value: the variable is left as it is.
            EnvEdit::SetSecret { name, value, .. } => {
                if let Some(value) = value.get() {
                    env.insert(name.clone(), value.to_string());
                }
            }
            EnvEdit::Refused { .. } => {}
            EnvEdit::Unset { name } => {
                env.remove(name);
            }
            EnvEdit::PrependPath { dirs } => {
                let current = env.get("PATH").cloned().unwrap_or_default();
                let mut paths: Vec<PathBuf> = dirs.clone();
                // An empty entry would put the working directory on `PATH`.
                paths.extend(
                    std::env::split_paths(&current).filter(|path| !path.as_os_str().is_empty()),
                );
                if let Ok(joined) = std::env::join_paths(paths) {
                    env.insert("PATH".to_string(), joined.to_string_lossy().into_owned());
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn passed_then_edits_keeps_only_passed_names_with_edits_applied() {
        let base: BTreeMap<String, String> = [
            ("PATH", "/usr/bin:/bin"),
            ("HOME", "/home/x"),
            ("LANG", "C"),
            ("TMPDIR", "/tmp/x"),
            ("SECRET_TOKEN", "hunter2"),
            ("EDITOR", "vi"),
        ]
        .into_iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect();
        let edits = [
            EnvEdit::Set {
                name: "FOO".to_string(),
                value: "bar".to_string(),
            },
            EnvEdit::Unset {
                name: "LANG".to_string(),
            },
            EnvEdit::PrependPath {
                dirs: vec![PathBuf::from("/opt/bin")],
            },
        ];
        let mut env = passed(&base);
        apply_env_edits(&mut env, &edits);
        let expected: BTreeMap<String, String> = [
            ("PATH", "/opt/bin:/usr/bin:/bin"),
            ("HOME", "/home/x"),
            ("TMPDIR", "/tmp/x"),
            ("FOO", "bar"),
        ]
        .into_iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect();
        assert_eq!(env, expected);
    }
}
