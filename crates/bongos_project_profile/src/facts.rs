//! The environment facts of the active profile that other features read (the drives a project
//! expects, the floors of its locations and the places worth sampling), and the text of
//! `project profile: dump`.
//!
//! The three lists are pure reads of the profile already parsed in memory, at master, with the
//! lane locations as they apply now (each lane's applied row, else master's): they touch no
//! mount, run nothing and never block, so they may be asked on every recheck. Paths are
//! expanded with the profile's tokens and deduplicated by their expanded text, never by real
//! path. With no active profile, or before master is read in this process, they are empty.

use std::collections::BTreeSet;
use std::path::PathBuf;

use bongos_project_profile_model::requirements::{GB, Kind, graph};
use gpui::App;

use crate::profiles::ProjectProfiles;

pub fn init(_cx: &mut App) {}

/// A drive the active profile expects.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfileDrive {
    pub name: String,
    /// The mount path, expanded.
    pub mount: PathBuf,
    pub label: Option<String>,
    /// What the drive is for; empty when the profile says nothing.
    pub role: String,
    pub floor_bytes: Option<u64>,
    pub hint: Option<String>,
}

/// A free-space floor the active profile sets on a place.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProfileFloor {
    /// The drive's name (`fast`), or the lane location's (`build-2:target`).
    pub name: String,
    /// The drive's mount, or the location's path, expanded.
    pub path: PathBuf,
    pub floor_bytes: u64,
    /// Where the floor comes from, as a person reads it: "project profile Desk: drive fast" or
    /// "project profile Desk: lane build-2 target".
    pub from: String,
}

impl ProjectProfiles {
    /// Every drive of the active profile of `project`, with its expanded mount, label, role,
    /// floor and hint. Empty with no active profile.
    pub fn expected_drives(&self, project: &str) -> Vec<ProfileDrive> {
        let Some(inputs) = self.effective(project) else {
            return Vec::new();
        };
        inputs
            .profile
            .drives
            .iter()
            .filter_map(|(name, drive)| {
                let mount = inputs.scope.drives.get(name)?;
                Some(ProfileDrive {
                    name: name.clone(),
                    mount: PathBuf::from(mount),
                    label: drive.label.clone(),
                    role: drive.role.clone().unwrap_or_default(),
                    floor_bytes: drive.floor_gb.map(|gb| gb.saturating_mul(GB)),
                    hint: drive.hint.clone(),
                })
            })
            .collect()
    }

    /// Every free-space floor of the active profile of `project`: each drive's at its mount and
    /// each lane location's at its path, with the text of where it comes from. Empty with no
    /// active profile.
    pub fn location_floors(&self, project: &str) -> Vec<ProfileFloor> {
        let Some(inputs) = self.effective(project) else {
            return Vec::new();
        };
        let profile_name = &inputs.profile.name;
        graph(&inputs.profile, &inputs.applied, &inputs.scope)
            .into_iter()
            .filter_map(|requirement| match requirement.kind {
                Kind::FreeDrive {
                    name,
                    mount,
                    floor_bytes,
                } => Some(ProfileFloor {
                    from: format!("project profile {profile_name}: drive {name}"),
                    name,
                    path: PathBuf::from(mount),
                    floor_bytes,
                }),
                Kind::FreeLocation {
                    location,
                    path,
                    floor_bytes,
                } => {
                    let place = match location.split_once(':') {
                        Some((lane, name)) => format!("lane {lane} {name}"),
                        None => format!("location {location}"),
                    };
                    Some(ProfileFloor {
                        from: format!("project profile {profile_name}: {place}"),
                        name: location,
                        path: PathBuf::from(path),
                        floor_bytes,
                    })
                }
                _ => None,
            })
            .collect()
    }

    /// The places worth sampling for `project`: every drive mount, then every location that has
    /// a floor or is on a drive (a location whose path is still a template, by the folder
    /// before its first token), each named and kept once by its expanded path. Empty with no
    /// active profile.
    pub fn sample_locations(&self, project: &str) -> Vec<(String, PathBuf)> {
        let Some(inputs) = self.effective(project) else {
            return Vec::new();
        };
        let mut seen = BTreeSet::new();
        let mut out = Vec::new();
        let mut keep = |name: String, path: String| {
            if !path.is_empty() && seen.insert(path.clone()) {
                out.push((name, PathBuf::from(path)));
            }
        };
        let requirements = graph(&inputs.profile, &inputs.applied, &inputs.scope);
        for requirement in &requirements {
            if let Kind::Drive { name, mount, .. } = &requirement.kind {
                keep(name.clone(), mount.clone());
            }
        }
        for requirement in requirements {
            match requirement.kind {
                Kind::OnDrive { location, path, .. }
                | Kind::FreeLocation { location, path, .. } => keep(location, path),
                _ => {}
            }
        }
        out
    }
}

/// The text `project profile: dump` writes for `project`: whether the feature is on, the
/// active profile, the environment facts, the names of the secrets the writer keeps and the
/// last verify. Names and paths only: never a secret value.
pub fn dump_text(profiles: &ProjectProfiles, project: &str, cached_secrets: &[String]) -> String {
    let mut out = String::new();
    out.push_str("project profile dump\n");
    out.push_str(&format!("enabled: {}\n", profiles.is_enabled()));
    out.push_str(&format!("project: {project}\n"));
    let lookup = profiles.lookup(project);
    match &lookup.active {
        Some(active) => out.push_str(&format!(
            "active: {} ({}) at commit {}\n",
            active.slug, active.name, active.commit
        )),
        None => out.push_str("active: none\n"),
    }
    if let Some(warning) = &lookup.warning {
        out.push_str(&format!("warning: {warning}\n"));
    }

    out.push_str("\ndrives:\n");
    for drive in profiles.expected_drives(project) {
        out.push_str(&format!("  {} at {}", drive.name, drive.mount.display()));
        if !drive.role.is_empty() {
            out.push_str(&format!(", role {}", drive.role));
        }
        if let Some(label) = &drive.label {
            out.push_str(&format!(", label {label}"));
        }
        if let Some(floor) = drive.floor_bytes {
            out.push_str(&format!(", floor {} GB", floor / GB));
        }
        if let Some(hint) = &drive.hint {
            out.push_str(&format!(", hint: {hint}"));
        }
        out.push('\n');
    }
    out.push_str("\nfloors:\n");
    for floor in profiles.location_floors(project) {
        out.push_str(&format!(
            "  {} at {}: {} GB ({})\n",
            floor.name,
            floor.path.display(),
            floor.floor_bytes / GB,
            floor.from
        ));
    }
    out.push_str("\nsample locations:\n");
    for (name, path) in profiles.sample_locations(project) {
        out.push_str(&format!("  {name} at {}\n", path.display()));
    }
    out.push_str("\nsecrets the writer keeps (names only):\n");
    for name in cached_secrets {
        out.push_str(&format!("  {name}\n"));
    }
    out.push_str("\nlast verify:\n");
    match profiles.last_verify(project) {
        Some(report) => out.push_str(&crate::report::report_text(project, &report)),
        None => out.push_str("none\n"),
    }
    out
}
