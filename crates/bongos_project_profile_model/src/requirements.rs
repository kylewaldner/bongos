//! The requirements a profile sets for a machine, as a graph: each requirement has an id, a
//! kind with the expanded paths it checks, the requirements it depends on, and the lanes that
//! use it. Built purely from the effective profile; the app's verify runs it.
//!
//! A requirement whose dependency failed is skipped and names the dependency. Everything on a
//! drive depends on `drive:<name>`, `writable` and `free` of a location depend on its `exists`,
//! and `tool-version` depends on `tool`.
//!
//! The `manifest` and `variable` requirements read what an install recorded: [`installed`]
//! builds them from the manifest. The `timer` requirements are not built here.

use std::collections::{BTreeMap, BTreeSet};

use bongos_lanes_model::LaneId;

use crate::format::{LaneBinding, Location, Profile};
use crate::manifest::{EntryState, Manifest};
use crate::scope::{LanePattern, Target, VariableScope};
use crate::tokens::{TokenScope, expand};

/// Bytes in one `_gb`: profile sizes are gigabytes of 10^9 bytes.
pub const GB: u64 = 1_000_000_000;

/// The named location that says where the project's repository is expected.
pub const REPOSITORY_LOCATION: &str = "repository";
/// The prefix of the named locations that say where a code repository's clone is expected.
pub const REPO_LOCATION_PREFIX: &str = "repo.";

/// The lane locations as they apply now: by lane, each location by 48's name (`<dir>`,
/// `tree:<repo>`) with its path expanded.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Applied {
    pub lanes: BTreeMap<LaneId, BTreeMap<String, String>>,
}

/// One requirement of the graph.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Requirement {
    /// `drive:fast`, `exists:ws`, `free:build-1:target`, `secret:API_TOKEN`, ...
    pub id: String,
    pub kind: Kind,
    /// The ids this one depends on; a failed or skipped one skips this one.
    pub depends_on: Vec<String>,
    /// A failed advisory requirement does not fail verify.
    pub advisory: bool,
    /// Runs only on a deep verify.
    pub deep: bool,
    /// The lanes that use what this requirement checks.
    pub lanes: Vec<LaneId>,
}

/// Where a secret is read from, in order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SecretSource {
    /// The environment of the process that reads it, by the secret's name.
    Env,
    /// The system keychain.
    Keychain,
    /// A file, its path expanded.
    File(String),
    /// A source this version does not know, as written; it never resolves.
    Unknown(String),
}

impl SecretSource {
    /// The source as a person reads it in a message.
    pub fn label(&self) -> String {
        match self {
            Self::Env => "environment".to_string(),
            Self::Keychain => "keychain".to_string(),
            Self::File(path) => format!("file {path}"),
            Self::Unknown(text) => text.clone(),
        }
    }
}

/// What one requirement checks. Every path is expanded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Kind {
    /// The host pattern, the OS and the drive labels the profile expects.
    Machine {
        host: Option<String>,
        os: Option<String>,
        drive_labels: Vec<String>,
    },
    /// The drive is mounted at its mount path.
    Drive {
        name: String,
        mount: String,
        role: Option<String>,
        hint: Option<String>,
    },
    /// The drive mounted there carries the label.
    DriveLabel {
        name: String,
        mount: String,
        label: String,
    },
    /// The nearest existing ancestor of `path` is on the drive, checked before anything exists.
    OnDrive {
        location: String,
        path: String,
        drive: String,
        mount: String,
    },
    Exists {
        location: String,
        path: String,
    },
    Writable {
        location: String,
        path: String,
    },
    Link {
        name: String,
        path: String,
        target: String,
    },
    /// The free space of a drive against its floor.
    FreeDrive {
        name: String,
        mount: String,
        floor_bytes: u64,
    },
    /// The free space of a lane location's disk against its floor.
    FreeLocation {
        location: String,
        path: String,
        floor_bytes: u64,
    },
    /// The byte length of a path against its limit.
    Length {
        location: String,
        path: String,
        limit: u64,
    },
    /// No two of the locations are equal or one inside another, by real path.
    Separate {
        locations: Vec<(String, String)>,
    },
    Tool {
        name: String,
        hint: Option<String>,
    },
    /// The version command of a tool; it runs only from a confirmed copy.
    ToolVersion {
        name: String,
    },
    Secret {
        name: String,
        sources: Vec<SecretSource>,
        /// A timer that runs while the user is logged out uses it.
        logged_out: bool,
    },
    /// The project's repository is where the profile expects it.
    Repository {
        expected: String,
    },
    /// A code repository's clone is where the profile expects it.
    Repo {
        name: String,
        expected: String,
    },
    /// A probe script of `[[requirement]]`; it runs only from a confirmed copy.
    Probe {
        script: String,
        timeout_seconds: Option<u32>,
    },
    /// What the install manifest records as made by action `action_id` is still there as
    /// recorded.
    Manifest {
        action_id: String,
        recorded: Vec<Recorded>,
    },
    /// The installed environment file of `scope` holds `name`.
    Variable {
        scope: String,
        name: String,
        file: String,
    },
    /// The timer an install put in the machine's scheduler is still there, enabled, unchanged.
    Timer {
        timer: String,
        record: crate::manifest::TimerRecord,
    },
    /// A path of the profile whose tokens do not expand.
    Unexpandable {
        what: String,
        error: String,
    },
}

/// The requirements of `profile` on this machine. `applied` holds the lane locations as they
/// apply now; `machine` carries the machine facts the paths need (`{home}`, `{host}`, the
/// project, the drive mounts, the locations and values).
pub fn graph(profile: &Profile, applied: &Applied, machine: &TokenScope) -> Vec<Requirement> {
    let mut out = Vec::new();

    out.push(plain(
        "machine".to_string(),
        Kind::Machine {
            host: profile.expects.host.clone(),
            os: profile.expects.os.clone(),
            drive_labels: profile.expects.drive_labels.clone(),
        },
    ));

    // The lanes whose locations are on each drive.
    let mut lanes_on: BTreeMap<String, BTreeSet<LaneId>> = BTreeMap::new();
    for (lane, locations) in &applied.lanes {
        let binding = binding_of(profile, lane);
        for name in locations.keys() {
            if let Some(drive) = binding.and_then(|binding| lane_drive(binding, name)) {
                lanes_on
                    .entry(drive.to_string())
                    .or_default()
                    .insert(lane.clone());
            }
        }
    }

    for (name, drive) in &profile.drives {
        let id = format!("drive:{name}");
        let on: Vec<LaneId> = lanes_on
            .get(name)
            .map(|lanes| lanes.iter().cloned().collect())
            .unwrap_or_default();
        let Some(mount) = machine.drives.get(name).cloned() else {
            out.push(unexpandable(id, format!("drive '{name}'"), "no mount path"));
            continue;
        };
        out.push(Requirement {
            lanes: on.clone(),
            ..plain(
                id.clone(),
                Kind::Drive {
                    name: name.clone(),
                    mount: mount.clone(),
                    role: drive.role.clone(),
                    hint: drive.hint.clone(),
                },
            )
        });
        if let Some(label) = &drive.label {
            out.push(Requirement {
                depends_on: vec![id.clone()],
                lanes: on.clone(),
                ..plain(
                    format!("drive-label:{name}"),
                    Kind::DriveLabel {
                        name: name.clone(),
                        mount: mount.clone(),
                        label: label.clone(),
                    },
                )
            });
        }
        if let Some(floor) = drive.floor_gb {
            out.push(Requirement {
                depends_on: vec![id.clone()],
                lanes: on,
                ..plain(
                    format!("free:{name}"),
                    Kind::FreeDrive {
                        name: name.clone(),
                        mount,
                        floor_bytes: floor.saturating_mul(GB),
                    },
                )
            });
        }
    }

    for (name, link) in &profile.links {
        let id = format!("link:{name}");
        match (expand(&link.path, machine), expand(&link.target, machine)) {
            (Ok(path), Ok(target)) => out.push(plain(
                id,
                Kind::Link {
                    name: name.clone(),
                    path,
                    target,
                },
            )),
            (Err(error), _) | (_, Err(error)) => {
                out.push(unexpandable(id, format!("link '{name}'"), error))
            }
        }
    }

    // The project-wide locations.
    let mut expanded: BTreeMap<String, String> = BTreeMap::new();
    for (name, place) in &profile.locations.named {
        let path = match expand(&place.path, machine) {
            Ok(path) => path,
            Err(error) => {
                out.push(unexpandable(
                    format!("exists:{name}"),
                    format!("location '{name}'"),
                    error,
                ));
                continue;
            }
        };
        expanded.insert(name.clone(), path.clone());
        if name == REPOSITORY_LOCATION {
            out.push(plain(
                "repository".to_string(),
                Kind::Repository { expected: path },
            ));
            continue;
        }
        if let Some(repo) = name.strip_prefix(REPO_LOCATION_PREFIX) {
            out.push(plain(
                format!("repo:{repo}"),
                Kind::Repo {
                    name: repo.to_string(),
                    expected: path,
                },
            ));
            continue;
        }
        location_requirements(
            &mut out,
            profile,
            machine,
            Place {
                name,
                path: &path,
                max_bytes: place.max_bytes,
                drive: place.drive.as_deref(),
                floor_bytes: None,
                lanes: &[],
            },
        );
    }

    // The lane locations, as they apply now.
    for (lane, locations) in &applied.lanes {
        let binding = binding_of(profile, lane);
        for (name, path) in locations {
            let place = binding.and_then(|binding| lane_place(binding, name));
            let drive = binding.and_then(|binding| lane_drive(binding, name));
            let own_floor = binding
                .and_then(|binding| floor_of(&binding.floors_gb, name))
                .map(|gb| gb.saturating_mul(GB));
            let drive_floor = drive
                .and_then(|drive| profile.drives.get(drive))
                .and_then(|drive| drive.floor_gb)
                .map(|gb| gb.saturating_mul(GB));
            location_requirements(
                &mut out,
                profile,
                machine,
                Place {
                    name: &format!("{lane}:{name}"),
                    path,
                    max_bytes: place.and_then(|place| place.max_bytes),
                    drive,
                    floor_bytes: own_floor.max(drive_floor),
                    lanes: std::slice::from_ref(lane),
                },
            );
        }
    }

    for (index, group) in profile.locations.separate.iter().enumerate() {
        let locations = group
            .iter()
            .filter_map(|name| Some((name.clone(), expanded.get(name)?.clone())))
            .collect();
        out.push(plain(
            format!("separate:{}", index + 1),
            Kind::Separate { locations },
        ));
    }

    for (name, tool) in &profile.tools {
        let id = format!("tool:{name}");
        out.push(plain(
            id.clone(),
            Kind::Tool {
                name: name.clone(),
                hint: tool.hint.clone(),
            },
        ));
        if !tool.version.is_empty() {
            out.push(Requirement {
                depends_on: vec![id],
                ..plain(
                    format!("tool-version:{name}"),
                    Kind::ToolVersion { name: name.clone() },
                )
            });
        }
    }

    for name in secret_names(profile) {
        let used_by: Vec<LaneId> = applied
            .lanes
            .keys()
            .filter(|lane| {
                profile.variable.iter().any(|variable| {
                    variable.secret.as_deref() == Some(name.as_str())
                        && scope_covers(&variable.scope, lane)
                })
            })
            .cloned()
            .collect();
        let logged_out = profile.variable.iter().any(|variable| {
            variable.secret.as_deref() == Some(name.as_str())
                && timer_of(&variable.scope).is_some_and(|timer| {
                    profile
                        .timers
                        .get(&timer)
                        .is_some_and(|timer| timer.logged_out == Some(true))
                })
        });
        let required = profile
            .secrets
            .get(&name)
            .is_some_and(|secret| secret.required == Some(true));
        out.push(Requirement {
            advisory: !required,
            lanes: used_by,
            ..plain(
                format!("secret:{name}"),
                Kind::Secret {
                    sources: secret_sources(profile, &name, machine),
                    name,
                    logged_out,
                },
            )
        });
    }

    for (index, requirement) in profile.requirement.iter().enumerate() {
        out.push(Requirement {
            advisory: requirement.advisory,
            deep: requirement.deep,
            ..plain(
                format!("probe:{}", index + 1),
                Kind::Probe {
                    script: requirement.probe.clone(),
                    timeout_seconds: requirement.timeout_seconds,
                },
            )
        });
    }
    out
}

/// One thing an install recorded as made.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Recorded {
    Directory { path: String },
    Link { path: String, target: String },
    File { path: String, sha256: String },
}

/// The requirements of what an install recorded: `manifest:<action id>` for every entry that
/// made something (created directories; the link or file of an entry that ended done), and
/// `variable:<scope>:<name>` for every name of an installed environment file.
pub fn installed(manifest: &Manifest) -> Vec<Requirement> {
    let mut out = Vec::new();
    for entry in &manifest.entries {
        let mut recorded: Vec<Recorded> = entry
            .created
            .iter()
            .map(|path| Recorded::Directory { path: path.clone() })
            .collect();
        if entry.state == EntryState::Done {
            if let Some(link) = &entry.link {
                recorded.push(Recorded::Link {
                    path: link.path.clone(),
                    target: link.target.clone(),
                });
            }
            if let Some(file) = &entry.file {
                recorded.push(Recorded::File {
                    path: file.path.clone(),
                    sha256: file.sha256.clone(),
                });
            }
        }
        if !recorded.is_empty() {
            out.push(plain(
                format!("manifest:{}", entry.id),
                Kind::Manifest {
                    action_id: entry.id.clone(),
                    recorded,
                },
            ));
        }
        if let Some(record) = &entry.timer
            && entry.state == EntryState::Done
        {
            out.push(plain(
                format!("timer:{}", record.timer),
                Kind::Timer {
                    timer: record.timer.clone(),
                    record: record.clone(),
                },
            ));
        }
        if let Some(env) = &entry.env
            && entry.state.is_done()
        {
            for name in &env.names {
                out.push(plain(
                    format!("variable:{}:{name}", env.scope),
                    Kind::Variable {
                        scope: env.scope.clone(),
                        name: name.clone(),
                        file: env.path.clone(),
                    },
                ));
            }
        }
    }
    out
}

/// One location to check, project-wide or of a lane.
struct Place<'a> {
    /// `ws`, or `build-1:target` for a lane's.
    name: &'a str,
    path: &'a str,
    max_bytes: Option<u64>,
    drive: Option<&'a str>,
    floor_bytes: Option<u64>,
    lanes: &'a [LaneId],
}

/// The requirements of one location: on its drive, existing, writable, its free space and its
/// length. A path that is still a template (`{repo}`, `{slug}`) is only checked to be on its
/// drive, by the folder before its first token, and for its length.
fn location_requirements(
    out: &mut Vec<Requirement>,
    profile: &Profile,
    machine: &TokenScope,
    place: Place,
) {
    let Place {
        name,
        path,
        max_bytes,
        drive,
        floor_bytes,
        lanes,
    } = place;
    let drive = drive.filter(|drive| profile.drives.contains_key(*drive));
    let on_drive: Vec<String> = drive
        .map(|drive| format!("drive:{drive}"))
        .into_iter()
        .collect();
    let template = path.find('{');
    if let Some((drive, mount)) = drive.and_then(|drive| Some((drive, machine.drives.get(drive)?)))
    {
        let checked = match template {
            Some(open) => path[..open]
                .rfind('/')
                .map_or_else(String::new, |slash| path[..slash.max(1)].to_string()),
            None => path.to_string(),
        };
        if !checked.is_empty() {
            out.push(Requirement {
                depends_on: on_drive.clone(),
                lanes: lanes.to_vec(),
                ..plain(
                    format!("on-drive:{name}"),
                    Kind::OnDrive {
                        location: name.to_string(),
                        path: checked,
                        drive: drive.to_string(),
                        mount: mount.clone(),
                    },
                )
            });
        }
    }
    if let Some(limit) = max_bytes {
        out.push(Requirement {
            lanes: lanes.to_vec(),
            ..plain(
                format!("length:{name}"),
                Kind::Length {
                    location: name.to_string(),
                    path: path.to_string(),
                    limit,
                },
            )
        });
    }
    if template.is_some() {
        return;
    }
    let exists = format!("exists:{name}");
    out.push(Requirement {
        depends_on: on_drive,
        lanes: lanes.to_vec(),
        ..plain(
            exists.clone(),
            Kind::Exists {
                location: name.to_string(),
                path: path.to_string(),
            },
        )
    });
    out.push(Requirement {
        depends_on: vec![exists.clone()],
        lanes: lanes.to_vec(),
        ..plain(
            format!("writable:{name}"),
            Kind::Writable {
                location: name.to_string(),
                path: path.to_string(),
            },
        )
    });
    if let Some(floor_bytes) = floor_bytes {
        out.push(Requirement {
            depends_on: vec![exists],
            lanes: lanes.to_vec(),
            ..plain(
                format!("free:{name}"),
                Kind::FreeLocation {
                    location: name.to_string(),
                    path: path.to_string(),
                    floor_bytes,
                },
            )
        });
    }
}

fn plain(id: String, kind: Kind) -> Requirement {
    Requirement {
        id,
        kind,
        depends_on: Vec::new(),
        advisory: false,
        deep: false,
        lanes: Vec::new(),
    }
}

fn unexpandable(id: String, what: String, error: impl ToString) -> Requirement {
    plain(
        id,
        Kind::Unexpandable {
            what,
            error: error.to_string(),
        },
    )
}

/// Every secret the profile declares or a variable references, by name.
pub fn secret_names(profile: &Profile) -> BTreeSet<String> {
    profile
        .secrets
        .keys()
        .cloned()
        .chain(
            profile
                .variable
                .iter()
                .filter_map(|variable| variable.secret.clone()),
        )
        .collect()
}

/// The secrets a live variable references: one of scope `all`, `kind:<kind>` or
/// `lane:<lane>`, not a timer's (a timer's are installed).
pub fn live_secret_names(profile: &Profile) -> BTreeSet<String> {
    profile
        .variable
        .iter()
        .filter(|variable| !matches!(variable.scope.parse(), Ok(VariableScope::Timer(_))))
        .filter_map(|variable| variable.secret.clone())
        .collect()
}

/// Where `name` is read from, in order: its `from` list, or the environment then the keychain
/// when it names none. A file path that does not expand never resolves.
pub fn secret_sources(profile: &Profile, name: &str, machine: &TokenScope) -> Vec<SecretSource> {
    let from = profile
        .secrets
        .get(name)
        .map(|secret| secret.from.clone())
        .unwrap_or_default();
    if from.is_empty() {
        return vec![SecretSource::Env, SecretSource::Keychain];
    }
    from.iter()
        .map(|source| match source.as_str() {
            "env" => SecretSource::Env,
            "keychain" => SecretSource::Keychain,
            other => match other.strip_prefix("file:") {
                Some(path) => match expand(path, machine) {
                    Ok(path) => SecretSource::File(path),
                    Err(error) => SecretSource::Unknown(format!("{other} ({error})")),
                },
                None => SecretSource::Unknown(other.to_string()),
            },
        })
        .collect()
}

/// Whether a variable of `scope` reaches `lane`: `all`, `kind:<its kind>`, or `lane:<its name
/// or a pattern matching it>`.
pub fn scope_covers(scope: &str, lane: &LaneId) -> bool {
    scope
        .parse::<VariableScope>()
        .is_ok_and(|scope| scope.reaches(Target::Lane(lane)))
}

/// Whether an instance name or a pattern with `{lane_index}` names `lane`.
pub fn lane_matches(pattern: &str, lane: &LaneId) -> bool {
    LanePattern::new(pattern).matches(lane)
}

/// The timer a variable of `scope` is set for, when it is a timer's.
fn timer_of(scope: &str) -> Option<String> {
    match scope.parse() {
        Ok(VariableScope::Timer(timer)) => Some(timer),
        _ => None,
    }
}

/// The binding of `lane` in `profile`: the entry whose `match` is the lane's name, else the
/// first whose pattern matches it.
pub fn binding_of<'a>(profile: &'a Profile, lane: &LaneId) -> Option<&'a LaneBinding> {
    let bindings = &profile.lanes.get(&lane.kind)?.lane;
    let name = lane.to_string();
    bindings
        .iter()
        .find(|binding| binding.pattern == name)
        .or_else(|| {
            bindings
                .iter()
                .find(|binding| lane_matches(&binding.pattern, lane))
        })
}

/// The place of a binding a 48 location name (`<dir>`, `tree:<repo>`) stands for.
fn lane_place<'a>(binding: &'a LaneBinding, name: &str) -> Option<&'a Location> {
    match name.strip_prefix("tree:") {
        Some(repo) => binding.trees.get(repo),
        None => binding.dirs.get(name),
    }
}

/// The drive a lane location is on: its own, else the binding's.
fn lane_drive<'a>(binding: &'a LaneBinding, name: &str) -> Option<&'a str> {
    lane_place(binding, name)
        .and_then(|place| place.drive.as_deref())
        .or(binding.drive.as_deref())
}

/// The `floors_gb` entry of a 48 location name.
fn floor_of(floors: &BTreeMap<String, u64>, name: &str) -> Option<u64> {
    match name.strip_prefix("tree:") {
        Some(repo) => floors.get(repo).copied(),
        None => floors.get(name).copied(),
    }
}
