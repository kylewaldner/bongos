//! The `profiles/` folder of `definitions/`: layout `profiles/<slug>/profile.toml` with scripts,
//! templates and scheduler adapters beside it. The validator here is the first layer, per file;
//! it sees one file and no settings, so it uses the built-in secret patterns. The settings-aware
//! rules and the rules across folders run in the landing check.

use std::path::Path;

use bongos_project_profile_model::validate::{Rules, validate};
use bongos_project_profile_model::parse_profile;
use bongos_project_repo::OVERRIDABLE_PROJECT_KEYS;
use bongos_project_repo_model::Problem;

use crate::definition_files::{PROFILE_FILE, PROFILES_FOLDER};
use crate::store::is_slug;

/// The rules of the per-folder layer: built-in secret patterns, the keys a profile may override.
pub fn default_rules() -> Rules {
    Rules::with_defaults(
        OVERRIDABLE_PROJECT_KEYS
            .iter()
            .map(|key| key.to_string())
            .collect(),
    )
}

/// Validates one file of `profiles/`: `path` is relative to `definitions/`. A file that is not a
/// `profile.toml` has no rules of its own except where it sits; a workflow inside a profile is
/// ignored, which a landing does not refuse and validation reports.
pub fn validate_profiles_folder(path: &Path, text: &str) -> Vec<Problem> {
    let shown = path.to_string_lossy().replace('\\', "/");
    let Some(rest) = shown.strip_prefix(&format!("{PROFILES_FOLDER}/")) else {
        return Vec::new();
    };
    let Some((slug, file)) = rest.split_once('/') else {
        return vec![Problem {
            path: shown.clone(),
            reason: "line 1: a profile is a folder, profiles/<name>/profile.toml".to_string(),
        }];
    };
    let mut problems = Vec::new();
    if !is_slug(slug) {
        problems.push(Problem {
            path: shown.clone(),
            reason: format!("line 1: `{slug}` is not a profile name; use a-z, 0-9 and -"),
        });
    }
    if file == PROFILE_FILE {
        match parse_profile(&shown, text) {
            Err(problem) => problems.push(problem.to_repo_problem()),
            Ok(profile) => problems.extend(
                validate(&shown, &profile, &default_rules())
                    .iter()
                    .filter(|problem| !problem.warning)
                    .map(|problem| problem.to_repo_problem()),
            ),
        }
    }
    problems
}
