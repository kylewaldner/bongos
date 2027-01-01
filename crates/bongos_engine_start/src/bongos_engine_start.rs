//! The headless starts of the app's own executable: the engine host (`--engine-host`), the watcher
//! host (`--watcher-host`) and the small re-entry modes an agent or a hook runs (`--chat-report`,
//! `--slack`, `--mcp-bridge`). [`reentry`] decides from the command line which one a process is.
//! [`person_proof`] is the proof of a person a person's own command asks for (`--person-proof`).

pub mod cache_facts;
pub mod engine_host;
pub mod engine_parts;
pub mod person_proof;
pub mod project_check;
pub mod reentry;
pub mod watcher_host;

#[cfg(test)]
mod engine_host_tests;
#[cfg(test)]
mod engine_parts_tests;
#[cfg(test)]
mod project_check_tests;

use std::io;
use std::path::Path;
use std::sync::OnceLock;

use collections::HashMap;

static BUILD_IDENTITY: OnceLock<(Option<&'static str>, Option<&'static str>)> = OnceLock::new();

/// Gives the build id and commit sha the executable was built with (`ZED_BUILD_ID` and
/// `ZED_COMMIT_SHA`, which only the executable's own build script sets), so the version of a
/// headless start carries the same build metadata as the app's. Call before [`reentry`]; the first
/// call wins.
pub fn set_build_identity(build_id: Option<&'static str>, commit_sha: Option<&'static str>) {
    BUILD_IDENTITY.get_or_init(|| (build_id, commit_sha));
}

pub(crate) fn build_identity() -> (Option<&'static str>, Option<&'static str>) {
    BUILD_IDENTITY.get().copied().unwrap_or((None, None))
}

/// Creates the directories every start needs; the ones that could not be made, by error kind.
pub fn init_paths() -> HashMap<io::ErrorKind, Vec<&'static Path>> {
    [
        paths::config_dir(),
        paths::extensions_dir(),
        paths::languages_dir(),
        paths::debug_adapters_dir(),
        paths::database_dir(),
        paths::logs_dir(),
        paths::temp_dir(),
        paths::hang_traces_dir(),
    ]
    .into_iter()
    .fold(HashMap::default(), |mut errors, path| {
        if let Err(e) = std::fs::create_dir_all(path) {
            errors.entry(e.kind()).or_insert_with(Vec::new).push(path);
        }
        errors
    })
}

#[cfg(test)]
mod registrations_tests;
#[cfg(test)]
mod validation_hooks_tests;

#[cfg(test)]
mod tests {
    use super::*;

    /// The checks that compare with master, read live state or start a run are landing checks
    /// only: none of them is a tree check, and the ones that judge a tree alone are.
    #[test]
    fn the_checks_that_need_more_than_the_files_are_not_tree_checks() {
        use bongos_project_repo::{CheckSettings, DefinitionRuleSet, RuleContext};

        let settings = CheckSettings::empty()
            .with("pools.enabled", true.into())
            .with("project_profile.enabled", true.into())
            .with("supervision.enabled", true.into());
        let context = RuleContext::new(settings);
        let mut set = DefinitionRuleSet::default();
        bongos_checks::contribute(&mut set, &context);
        bongos_graph::contribute(&mut set, &context);
        bongos_pools::contribute(&mut set, &context);
        bongos_project_profile::contribute(&mut set, &context);
        bongos_supervision::contribute(&mut set, &context);

        let names: Vec<&str> = set
            .tree_checks()
            .iter()
            .map(|check| check.name.as_str())
            .collect();
        for judged in [
            "checks-valid",
            "pool-references",
            "graph-settings",
            "heal-tiers",
            "project-profile",
        ] {
            assert!(
                names.contains(&judged),
                "{judged} is a tree check: {names:?}"
            );
        }
        for registered in [
            "flaky-registry",
            "compatibility-mark",
            "graph-review",
            "repositories-valid",
        ] {
            assert!(set.has_check(registered), "{registered} is registered");
            assert!(
                !names.contains(&registered),
                "{registered} is not a tree check: {names:?}"
            );
        }
    }

    /// A host and a client built together report the same version, so the check that compares
    /// them passes: the process's version is the committed one.
    #[test]
    fn test_process_version_is_the_committed_version() {
        let committed: semver::Version = bongos_version::COMMITTED
            .parse()
            .expect("the committed version parses");
        let version = engine_host::process_version();
        assert_eq!(
            (version.major, version.minor, version.patch),
            (committed.major, committed.minor, committed.patch)
        );
        assert_eq!(version.pre, committed.pre);
    }
}
