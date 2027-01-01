//! Locations no job may write: the run-state database, the master repository, the engine host
//! socket and the approval keys.
//!
//! The process registers its protected locations once it knows them ([`ProtectedLocations::set`]).
//! Every plan reads one snapshot ([`ProtectedLocations::current`]) and refuses a writable root that equals, contains or lies inside one
//! of them, and the refusal annotations name the rule a write to one of them broke.

use std::{
    path::{Component, Path, PathBuf},
    sync::{Arc, RwLock},
};


/// What a protected location holds.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProtectedKind {
    RunState,
    Master,
    HostSocket,
    Approvals,
}

impl ProtectedKind {
    /// The location's name in a refusal, as in "overlaps the run-state database".
    pub fn noun(self) -> &'static str {
        match self {
            Self::RunState => "the run-state database",
            Self::Master => "the master repository",
            Self::HostSocket => "the engine host socket",
            Self::Approvals => "the approval keys",
        }
    }

    /// The rule a job broke by touching the location.
    pub fn rule(self) -> &'static str {
        match self {
            Self::RunState => "writing run state from a job is refused",
            Self::Master => "writing the master repository from a job is refused",
            Self::HostSocket => "talking to the engine host from a job is refused",
            Self::Approvals => "writing approval keys from a job is refused",
        }
    }
}

/// One location no job may write.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProtectedLocation {
    pub path: PathBuf,
    pub kind: ProtectedKind,
}

/// The protected locations of one context: a shared handle, so a job started off the main thread
/// reads the list its context holds now. A clone shares the list; [`Default`] is a new, empty one.
#[derive(Clone, Default)]
pub struct ProtectedLocations(Arc<RwLock<Vec<ProtectedLocation>>>);

impl ProtectedLocations {
    /// Replaces the list.
    pub fn set(&self, locations: Vec<ProtectedLocation>) {
        *self.0.write().unwrap_or_else(|error| error.into_inner()) = locations;
    }

    /// A snapshot of the list, in the order it was set.
    pub fn current(&self) -> Vec<ProtectedLocation> {
        self.0
            .read()
            .unwrap_or_else(|error| error.into_inner())
            .clone()
    }
}

impl std::fmt::Debug for ProtectedLocations {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("ProtectedLocations")
            .field(&self.current())
            .finish()
    }
}

impl PartialEq for ProtectedLocations {
    fn eq(&self, other: &Self) -> bool {
        self.current() == other.current()
    }
}

impl Eq for ProtectedLocations {}

/// The forms a path is compared in: as given and, when absolute, resolved. A path that cannot be
/// canonicalized is resolved as far as its deepest existing ancestor, with the rest appended
/// lexically (`.` skipped, `..` popping the previous name). A relative path has no resolved form
/// and is compared as given only.
pub(crate) fn forms(path: &Path) -> Vec<PathBuf> {
    let mut forms = vec![path.to_path_buf()];
    if let Some(resolved) = resolve(path)
        && resolved != path
    {
        forms.push(resolved);
    }
    forms
}

fn resolve(path: &Path) -> Option<PathBuf> {
    if !path.is_absolute() {
        return None;
    }
    if let Ok(resolved) = std::fs::canonicalize(path) {
        return Some(resolved);
    }
    let mut rest = Vec::new();
    let mut ancestor = path;
    loop {
        rest.push(ancestor.components().next_back()?);
        ancestor = ancestor.parent()?;
        if let Ok(mut resolved) = std::fs::canonicalize(ancestor) {
            for component in rest.iter().rev() {
                match component {
                    Component::Normal(name) => resolved.push(name),
                    Component::ParentDir => {
                        resolved.pop();
                    }
                    _ => {}
                }
            }
            return Some(resolved);
        }
    }
}

/// Whether two paths are equal or one lies inside the other.
pub(crate) fn paths_overlap(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

/// Why a directory was reported against a protected location.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OverlapReason {
    /// The directory equals, contains or lies inside the location.
    Overlaps,
    /// The directory is relative or cannot be resolved, so it cannot be shown to stay clear.
    Unresolvable,
}

/// One directory that overlaps, or cannot be shown to avoid, a protected location.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProtectedOverlap {
    /// The directory, as it was passed in.
    pub dir: PathBuf,
    pub kind: ProtectedKind,
    /// The protected path, as registered.
    pub protected: PathBuf,
    pub reason: OverlapReason,
}

impl std::fmt::Display for ProtectedOverlap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.reason {
            OverlapReason::Overlaps => write!(
                f,
                "the directory {} overlaps {} {}",
                self.dir.display(),
                self.kind.noun(),
                self.protected.display()
            ),
            OverlapReason::Unresolvable => write!(
                f,
                "the directory {} is relative or cannot be resolved, so it may overlap {} {}",
                self.dir.display(),
                self.kind.noun(),
                self.protected.display()
            ),
        }
    }
}

/// Every directory that overlaps a protected location, in location order and then directory order.
///
/// A directory overlaps a location when, as given or resolved, it equals, contains or lies inside
/// the location as given or resolved. A directory with no resolved form (relative, or with no
/// existing ancestor) that does not overlap as given is reported with
/// [`OverlapReason::Unresolvable`] against every location, so it fails closed. A relative
/// protected path is compared as given only. Empty input gives an empty result.
pub fn overlaps(dirs: &[PathBuf], locations: &[ProtectedLocation]) -> Vec<ProtectedOverlap> {
    let dir_forms: Vec<(Vec<PathBuf>, bool)> = dirs
        .iter()
        .map(|dir| {
            let resolvable = resolve(dir).is_some();
            (forms(dir), resolvable)
        })
        .collect();
    let mut found = Vec::new();
    for location in locations {
        let location_forms = forms(&location.path);
        for (dir, (forms, resolvable)) in dirs.iter().zip(&dir_forms) {
            let overlaps = forms.iter().any(|form| {
                location_forms
                    .iter()
                    .any(|protected| paths_overlap(form, protected))
            });
            let reason = if overlaps {
                OverlapReason::Overlaps
            } else if !resolvable {
                OverlapReason::Unresolvable
            } else {
                continue;
            };
            found.push(ProtectedOverlap {
                dir: dir.clone(),
                kind: location.kind,
                protected: location.path.clone(),
                reason,
            });
        }
    }
    found
}
