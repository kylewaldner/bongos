//! Which paths of a keyed cache a runner may restore into: the pure half of `github cache-place`.
//!
//! A keyed cache's paths are as [`generate::keyed_paths`](crate::generate::keyed_paths) gives
//! them: `{home}/...`, `~/...`, an absolute path, a relative path (under the clone) or an
//! exclusion (`!path`). [`confine`] decides, from the text alone, whether a path stays inside the
//! places a runner lets a job write to, its home and `$RUNNER_WORKSPACE`, and with the cache
//! limits on also `$RUNNER_TEMP` and the owner's `[cache] write_roots` (the [`Roots`]), and
//! gives the path with `{home}` and `~` expanded and `.` components dropped. It touches no file:
//! a symlink inside a root is the business of the caller, which has the file system.
//!
//! A path is refused, each with a reason of its own, when it is empty, when any component is `..`
//! (a path that climbs out cannot be told from one that stays in without the file system, and no
//! cache needs one), and when it is absolute and under no root.

use std::fmt;

use crate::generate::{keyed_paths, warm_repository};
use crate::plan::HostedPlan;

/// The places a restored cache may be written under, both absolute and without a trailing slash.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Roots {
    /// The runner's home (`HOME`), what `{home}` and a leading `~` stand for.
    pub home: String,
    /// The runner's workspace folder (`RUNNER_WORKSPACE`), when it has one.
    pub workspace: Option<String>,
    /// The runner's temporary folder (`RUNNER_TEMP`), read only with the cache limits on.
    pub temp: Option<String>,
    /// The owner's `[cache] write_roots`, given only with the cache limits on.
    pub extra: Vec<String>,
}

/// The file inside a cache path under [`Roots::temp`] or [`Roots::extra`] that claims the folder
/// as a cache: a folder without it that holds anything is never written into or removed.
pub const CACHE_MARKER: &str = ".bongos-cache";

/// `roots` that are absolute, without `..`, normalized and not `/`.
fn usable<'a>(roots: impl Iterator<Item = &'a String>) -> impl Iterator<Item = String> {
    roots
        .filter(|root| root.starts_with('/') && !has_parent_component(root))
        .map(|root| normalize_absolute(root))
        .filter(|root| root != "/")
}

impl Roots {
    /// The roots, longest first, each normalized. A root of `/` (a `HOME` of `/`) is dropped: it would
    /// allow everything.
    pub fn all(&self) -> Vec<String> {
        let mut roots: Vec<String> = Vec::new();
        for root in usable(
            std::iter::once(&self.home)
                .chain(self.workspace.iter())
                .chain(self.temp.iter())
                .chain(self.extra.iter()),
        ) {
            if !roots.contains(&root) {
                roots.push(root);
            }
        }
        roots.sort_by_key(|root| std::cmp::Reverse(root.len()));
        roots
    }

    /// The root `absolute` lies under (or is), when it lies under one.
    pub fn containing(&self, absolute: &str) -> Option<String> {
        self.all().into_iter().find(|root| is_under(absolute, root))
    }

    /// The temporary folder and the write roots, normalized, in that order: the roots outside the
    /// home and the workspace.
    pub fn outside_home(&self) -> Vec<String> {
        let mut roots: Vec<String> = Vec::new();
        for root in usable(self.temp.iter().chain(self.extra.iter())) {
            if !roots.contains(&root) {
                roots.push(root);
            }
        }
        roots
    }

    /// Whether a path under `root` (one of [`Roots::all`]) is claimed with [`CACHE_MARKER`]: `root`
    /// is the temporary folder or a write root, and not the home or the workspace.
    pub fn claims(&self, root: &str) -> bool {
        let home: Vec<String> =
            usable(std::iter::once(&self.home).chain(self.workspace.iter())).collect();
        !home.iter().any(|own| own == root) && self.outside_home().iter().any(|own| own == root)
    }
}

/// Why a path may not be restored into.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refusal {
    /// The path is empty.
    Empty,
    /// The path has a `..` component.
    ParentComponent,
    /// The path is absolute and under no root; `roots` are the roots outside the home and the
    /// workspace ([`Roots::outside_home`]), empty without the cache limits.
    OutsideRoots { roots: Vec<String> },
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Refusal::Empty => write!(f, "the path is empty"),
            Refusal::ParentComponent => {
                write!(f, "the path has a `..` component, which may leave its root")
            }
            Refusal::OutsideRoots { roots } if roots.is_empty() => write!(
                f,
                "the path is absolute and under neither the runner's home nor its workspace"
            ),
            Refusal::OutsideRoots { roots } => {
                let named: Vec<String> = roots.iter().map(|root| format!("`{root}`")).collect();
                write!(
                    f,
                    "the path is absolute and under none of the roots: the runner's home, its workspace, {}",
                    named.join(", ")
                )
            }
        }
    }
}

/// Whether `path` is `root` or under it, by whole components.
pub fn is_under(path: &str, root: &str) -> bool {
    path == root
        || path
            .strip_prefix(root)
            .is_some_and(|rest| root.ends_with('/') || rest.starts_with('/'))
}

/// Whether `path` has a `..` component.
pub fn has_parent_component(path: &str) -> bool {
    path.split('/').any(|part| part == "..")
}

/// `path` with empty and `.` components dropped, keeping a leading slash.
pub fn normalize_absolute(path: &str) -> String {
    let rest = normalize_relative(path);
    if rest == "." {
        "/".to_string()
    } else {
        format!("/{rest}")
    }
}

/// `path` with empty and `.` components dropped; `.` when nothing is left.
fn normalize_relative(path: &str) -> String {
    let parts: Vec<&str> = path
        .split('/')
        .filter(|part| !part.is_empty() && *part != ".")
        .collect();
    if parts.is_empty() {
        ".".to_string()
    } else {
        parts.join("/")
    }
}

/// The path with `{home}` or a leading `~` replaced by the home root, as written otherwise.
fn expand(path: &str, roots: &Roots) -> String {
    let home = roots.home.trim_end_matches('/');
    for lead in ["{home}", "~"] {
        match path.strip_prefix(lead) {
            Some(rest) if rest.is_empty() || rest.starts_with('/') => {
                return format!("{home}{rest}");
            }
            _ => {}
        }
    }
    path.to_string()
}

/// Confines `path` to `roots`: the path with `{home}` and a leading `~` expanded and normalized,
/// or why it is refused. A relative path is under the clone and comes back relative (normalized).
/// An exclusion (`!path`) is not a path to place and is the caller's to skip.
pub fn confine(path: &str, roots: &Roots) -> Result<String, Refusal> {
    let path = path.trim();
    if path.is_empty() {
        return Err(Refusal::Empty);
    }
    if path.split('/').any(|part| part == "..") {
        return Err(Refusal::ParentComponent);
    }
    let expanded = expand(path, roots);
    if !expanded.starts_with('/') {
        return Ok(normalize_relative(&expanded));
    }
    let normal = normalize_absolute(&expanded);
    match roots.containing(&normal) {
        Some(_) => Ok(normal),
        None => Err(Refusal::OutsideRoots {
            roots: roots.outside_home(),
        }),
    }
}

/// The paths, relative to the clone of `repository`, that a keyed cache of the plan restores into
/// that clone: for each keyed cache whose profile's warm repository is `repository`, its relative
/// paths (an exclusion `!path` is not one), each through [`confine`], normalized. A path that
/// [`confine`] refuses is left out and comes back with its reason as the second value, for the
/// caller to log. Pure; it does not read `warm_setup`: such a path matters only where a restore
/// put it in a folder that holds no valid clone, and no restore of a plan without the flag does.
pub fn clone_keep_report(
    plan: &HostedPlan,
    repository: &str,
) -> (Vec<String>, Vec<(String, Refusal)>) {
    // Only relative paths reach `confine` here, which needs no root for them.
    let roots = Roots {
        home: "/".to_string(),
        ..Roots::default()
    };
    let mut kept: Vec<String> = Vec::new();
    let mut refused = Vec::new();
    for cache in &plan.caches {
        if cache.keyed.is_none()
            || warm_repository(plan, &cache.profile).is_none_or(|warm| warm.name != repository)
        {
            continue;
        }
        let in_clone = keyed_paths(plan, cache);
        for (path, placed) in cache.paths.iter().zip(&in_clone) {
            // An absolute or home path, and an exclusion, are as written.
            if path == placed || path.trim().starts_with('!') {
                continue;
            }
            match confine(path, &roots) {
                Ok(relative) if relative != "." && !kept.contains(&relative) => kept.push(relative),
                Ok(_) => {}
                Err(reason) => refused.push((path.clone(), reason)),
            }
        }
    }
    (drop_nested(kept), refused)
}

/// `kept` without a path that is under another kept path of the list (the outer one keeps the
/// whole tree); the order of the rest is as given.
fn drop_nested(kept: Vec<String>) -> Vec<String> {
    let under = |inner: &str, outer: &str| {
        inner != outer
            && inner
                .strip_prefix(outer)
                .is_some_and(|rest| rest.starts_with('/'))
    };
    kept.iter()
        .filter(|path| !kept.iter().any(|other| under(path, other)))
        .cloned()
        .collect()
}

/// [`clone_keep_report`] without the refusals.
pub fn clone_keep(plan: &HostedPlan, repository: &str) -> Vec<String> {
    clone_keep_report(plan, repository).0
}
