//! A profile may not declare a directory that overlaps a protected location: the run-state
//! database, the master repository, the engine host socket or the approval keys. Jobs are
//! confined away from those, so a lane directory there could never be written.
//!
//! Two places check it, both against the protected locations this process registered
//! (`bongos_confine::protected`):
//!
//! - the landing check ([`profile_refusals`]): every literal absolute directory of a profile the
//!   change touches (its named locations and its lane bindings' directories and trees); a path
//!   that still holds tokens is checked once it is expanded;
//! - the preflight ([`requirement_problems`]): every expanded directory of the active profile,
//!   before any run starts.
//!
//! The `repository` location and the `repo.<name>` clone locations are left out: they name where
//! the project's repositories are, which may be the master repository itself, and no job is given
//! them as directories through the profile.

use std::path::PathBuf;

use bongos_confine::protected::{self, OverlapReason, ProtectedLocation};
use bongos_lanes::Problem;
use bongos_project_profile_model::format::Profile;
use bongos_project_profile_model::requirements::{Kind, REPO_LOCATION_PREFIX, Requirement};
use bongos_project_repo_model::Diagnostic;

use crate::applied::REPOSITORY_LOCATION;

/// Whether the named location says where a repository is, rather than a directory jobs use.
fn names_a_repository(location: &str) -> bool {
    location == REPOSITORY_LOCATION || location.starts_with(REPO_LOCATION_PREFIX)
}

/// The requirement a preflight problem of this check names.
pub const REQUIREMENT: &str = "protected-locations";

/// The words of one refusal: the profile, the directory and the protected location it overlaps.
pub fn overlap_text(
    profile: &str,
    location: &str,
    path: &str,
    found: &protected::ProtectedOverlap,
) -> String {
    format!(
        "profile '{profile}' declares {location} at {path}, which overlaps {} {}; \
         no job may write there",
        found.kind.noun(),
        found.protected.display()
    )
}

/// The first protected location `path` overlaps, as given or resolved. A path that is not
/// absolute is not judged here: it is a template, or the profile's own validation reports it.
fn overlap_of(path: &str, locations: &[ProtectedLocation]) -> Option<protected::ProtectedOverlap> {
    let dir = PathBuf::from(path);
    if !dir.is_absolute() {
        return None;
    }
    protected::overlaps(std::slice::from_ref(&dir), locations)
        .into_iter()
        .find(|found| found.reason == OverlapReason::Overlaps)
}

/// The literal directories `profile` declares, by dotted key: its named locations but the
/// repositories', and every lane binding's directories and trees. A path with a token is left out.
fn literal_dirs(profile: &Profile) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for (name, place) in &profile.locations.named {
        if !names_a_repository(name) {
            out.push((format!("locations.{name}"), place.path.clone()));
        }
    }
    for (kind, section) in &profile.lanes {
        for (index, binding) in section.lane.iter().enumerate() {
            let base = format!("lanes.{kind}.lane.{index}");
            for (name, place) in &binding.dirs {
                out.push((format!("{base}.dirs.{name}"), place.path.clone()));
            }
            for (repo, place) in &binding.trees {
                out.push((format!("{base}.trees.{repo}"), place.path.clone()));
            }
        }
    }
    out.retain(|(_, path)| !path.contains('{'));
    out
}

/// The landing's refusals for one profile `slug` read from `file`: one error, with the line of
/// the key, per literal directory that overlaps a protected location.
pub fn profile_refusals(
    file: &str,
    slug: &str,
    profile: &Profile,
    locations: &[ProtectedLocation],
) -> Vec<Diagnostic> {
    literal_dirs(profile)
        .into_iter()
        .filter_map(|(key, path)| {
            let found = overlap_of(&path, locations)?;
            let line = u32::try_from(profile.lines.of(&key)).unwrap_or(u32::MAX);
            Some(Diagnostic::new(file, overlap_text(slug, &key, &path, &found)).at(line))
        })
        .collect()
}

/// The preflight's problems for the active profile `slug`: one per expanded directory of
/// `requirements` (each location's `writable` requirement) that overlaps a protected location.
pub fn requirement_problems(
    slug: &str,
    requirements: &[Requirement],
    locations: &[ProtectedLocation],
) -> Vec<Problem> {
    requirements
        .iter()
        .filter_map(|requirement| match &requirement.kind {
            Kind::Writable { location, path } if !names_a_repository(location) => {
                let found = overlap_of(path, locations)?;
                Some(Problem {
                    requirement: REQUIREMENT.to_string(),
                    message: overlap_text(slug, location, path, &found),
                    hint: Some(
                        "move the directory outside the protected location in the profile"
                            .to_string(),
                    ),
                })
            }
            _ => None,
        })
        .collect()
}
