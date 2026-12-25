//! `github cache-place --profile <profile> --index <n>`: the folders of one keyed cache, made
//! ready for its restore without ever touching a place outside the runner's home and workspace.
//!
//! A restore writes where a cache's paths say, and those come from the project's profile. Before
//! the restore step, this word confines each path to the roots ([`confine`]: `..` and an absolute
//! path under no root are refused), walks what exists of the path with `symlink_metadata`
//! (a symlink whose target resolves outside every root is refused; one inside the roots is
//! allowed), and makes the missing folders one level at a time with `create_dir`, checking each
//! again as a real directory (a symlink or file that appeared in between is refused). A failed
//! `create_dir` is a path not placed, never a panic. A half-made path is reused by the next run.
//! A relative path is under the clone (`GITHUB_WORKSPACE`, else the current directory), which must
//! itself lie inside a root. The check precedes the later restore, which follows whatever is on
//! disk then; this is one job with no locks.
//!
//! The word runs in two places like `cache-key`: the engine host answers with the
//! [`KeyRequest`] of the profile ([`answer_of`](crate::cache_words::answer_of)), and the calling
//! process places the paths of the `n`-th keyed cache (the same `n` as `key-<n>`) with its own
//! environment and file system. `placed=true` is appended to the file named by
//! [`OUTPUT_ENV`] only when at least one path exists and every path was placed; otherwise
//! nothing is written, so a restore that depends on it is skipped. Each refusal logs `cache `<name>`: path `<path>` refused: <why>`.
//! Always exit 0.
//!
//! With the cache limits on, the request names the owner's `[cache] write_roots`, and those and
//! `RUNNER_TEMP` are roots too. A path under one of them (not under the home or the workspace)
//! is claimed: the folder must be one this run made, an empty one or one holding
//! [`CACHE_MARKER`], and the first two get the marker ([`Reason::NotACache`] otherwise). The root
//! itself must exist; nothing above a root is ever made.

use std::fmt;
use std::io;
use std::path::{Path, PathBuf};

use bongos_hosted_model::cache_paths::{self, CACHE_MARKER, Roots};
use serde_json::Value;

use crate::cache_words::{KeyRequest, OUTPUT_ENV, append_output, run_answer_with};

/// What a path is, without following a symlink.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Directory,
    File,
    Symlink,
}

/// The file system calls [`place`] makes, so a test can use a fake or a temporary directory.
pub trait Fs {
    /// What `path` is, a symlink itself not followed.
    fn symlink_metadata(&self, path: &Path) -> io::Result<Kind>;
    /// Makes the one folder `path`; its parent exists.
    fn create_dir(&self, path: &Path) -> io::Result<()>;
    /// `path` with every symlink resolved.
    fn canonicalize(&self, path: &Path) -> io::Result<PathBuf>;
    /// Whether the folder `path` holds nothing.
    fn is_empty_dir(&self, path: &Path) -> io::Result<bool>;
    /// Makes the empty file [`CACHE_MARKER`] in the folder `path`, failing when anything is
    /// already there under that name (a symlink is never followed).
    fn write_marker(&self, path: &Path) -> io::Result<()>;
}

/// The file system of this machine.
pub struct StdFs;

impl Fs for StdFs {
    fn symlink_metadata(&self, path: &Path) -> io::Result<Kind> {
        let kind = std::fs::symlink_metadata(path)?.file_type();
        Ok(if kind.is_symlink() {
            Kind::Symlink
        } else if kind.is_dir() {
            Kind::Directory
        } else {
            Kind::File
        })
    }

    fn create_dir(&self, path: &Path) -> io::Result<()> {
        std::fs::create_dir(path)
    }

    fn canonicalize(&self, path: &Path) -> io::Result<PathBuf> {
        std::fs::canonicalize(path)
    }

    fn is_empty_dir(&self, path: &Path) -> io::Result<bool> {
        Ok(std::fs::read_dir(path)?.next().is_none())
    }

    fn write_marker(&self, path: &Path) -> io::Result<()> {
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(path.join(CACHE_MARKER))
            .map(drop)
    }
}

/// Why one path was not placed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reason {
    /// The path is not confined to the roots.
    Confine(cache_paths::Refusal),
    /// The root the path lies under does not exist.
    RootMissing { root: String },
    /// A component is a symlink whose target is outside every root, or cannot be resolved.
    SymlinkOut { component: String },
    /// A component that must be a folder is a file, or became something else while it was made.
    NotDirectory { component: String },
    /// A component could not be read or made.
    Failed { component: String, error: String },
    /// The path is under the temporary folder or a write root and is not a cache: a folder that
    /// holds something but not [`CACHE_MARKER`], a file or a symlink, or it changed kind while it
    /// was checked.
    NotACache { path: String },
}

impl fmt::Display for Reason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Reason::Confine(refusal) => refusal.fmt(f),
            Reason::RootMissing { root } => write!(f, "the root `{root}` does not exist"),
            Reason::SymlinkOut { component } => write!(
                f,
                "`{component}` is a symlink whose target is outside the runner's home and workspace, or cannot be resolved"
            ),
            Reason::NotDirectory { component } => {
                write!(f, "`{component}` is not a real directory")
            }
            Reason::Failed { component, error } => {
                write!(f, "`{component}` could not be made: {error}")
            }
            Reason::NotACache { path } => write!(
                f,
                "`{path}` is not a cache: it is not an empty folder or one holding `{CACHE_MARKER}`"
            ),
        }
    }
}

/// What [`place`] did with each path.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Placement {
    /// The paths that are ready, as given.
    pub placed: Vec<String>,
    /// The paths that are not, as given, with why.
    pub refused: Vec<(String, Reason)>,
}

impl Placement {
    /// Whether every path is ready.
    pub fn all_placed(&self) -> bool {
        self.refused.is_empty()
    }
}

/// Makes ready each of `paths` (an exclusion, `!path`, is skipped: it names nothing to make).
/// Nothing is ever created outside `roots`.
pub fn place(paths: &[String], roots: &Roots, fs: &dyn Fs) -> Placement {
    place_in(paths, roots, None, fs)
}

/// [`place`] with the folder a relative path is under (`base`; the workspace, else the home, when
/// `None`). A base outside every root refuses each relative path.
pub fn place_in(paths: &[String], roots: &Roots, base: Option<&str>, fs: &dyn Fs) -> Placement {
    let mut placement = Placement::default();
    for path in paths {
        if path.trim_start().starts_with('!') {
            continue;
        }
        match place_one(path, roots, base, fs) {
            Ok(()) => placement.placed.push(path.clone()),
            Err(reason) => placement.refused.push((path.clone(), reason)),
        }
    }
    placement
}

/// The roots as the file system knows them, to compare a resolved symlink with.
fn canonical_roots(roots: &Roots, fs: &dyn Fs) -> Vec<PathBuf> {
    roots
        .all()
        .into_iter()
        .map(|root| {
            fs.canonicalize(Path::new(&root))
                .unwrap_or(PathBuf::from(root))
        })
        .collect()
}

fn place_one(path: &str, roots: &Roots, base: Option<&str>, fs: &dyn Fs) -> Result<(), Reason> {
    let confined = cache_paths::confine(path, roots).map_err(Reason::Confine)?;
    // A relative path is under the clone: the workspace, else the home.
    let absolute = if confined.starts_with('/') {
        confined
    } else {
        let base = match base {
            Some(base) if base.starts_with('/') => base,
            Some(_) => {
                return Err(Reason::Confine(cache_paths::Refusal::OutsideRoots {
                    roots: roots.outside_home(),
                }));
            }
            None => roots.workspace.as_ref().unwrap_or(&roots.home),
        };
        if cache_paths::has_parent_component(base) {
            return Err(Reason::Confine(cache_paths::Refusal::ParentComponent));
        }
        let base = cache_paths::normalize_absolute(base);
        let base = base.trim_end_matches('/');
        match confined.as_str() {
            "." => base.to_string(),
            relative => format!("{base}/{relative}"),
        }
    };
    let root =
        roots
            .containing(&absolute)
            .ok_or(Reason::Confine(cache_paths::Refusal::OutsideRoots {
                roots: roots.outside_home(),
            }))?;
    // A path under the temporary folder or a write root is claimed with the marker.
    let claims = roots.claims(&root);
    let canonical = canonical_roots(roots, fs);
    let mut current = PathBuf::from(&root);
    let mut last_kind = match fs.symlink_metadata(&current) {
        Ok(kind @ (Kind::Directory | Kind::Symlink)) => kind,
        _ => return Err(Reason::RootMissing { root }),
    };
    let mut created = false;
    let below = absolute.get(root.len()..).unwrap_or_default();
    let parts: Vec<&str> = below.split('/').filter(|part| !part.is_empty()).collect();
    if parts.contains(&"..") {
        return Err(Reason::Confine(cache_paths::Refusal::ParentComponent));
    }
    // A claimed path must lie below its root: the temporary folder or a write root itself is
    // never marked, or a failed restore would remove the whole root.
    if claims && parts.is_empty() {
        return Err(Reason::NotACache { path: root });
    }
    for (at, part) in parts.iter().enumerate() {
        current.push(part);
        let last = at + 1 == parts.len();
        let component = current.display().to_string();
        created = false;
        let kind = match fs.symlink_metadata(&current) {
            Ok(kind) => kind,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                match fs.create_dir(&current) {
                    Ok(()) => created = true,
                    Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
                    Err(error) => {
                        return Err(Reason::Failed {
                            component,
                            error: error.to_string(),
                        });
                    }
                }
                match fs.symlink_metadata(&current) {
                    Ok(Kind::Directory) => Kind::Directory,
                    Ok(_) => return Err(Reason::NotDirectory { component }),
                    Err(error) => {
                        return Err(Reason::Failed {
                            component,
                            error: error.to_string(),
                        });
                    }
                }
            }
            Err(error) => {
                return Err(Reason::Failed {
                    component,
                    error: error.to_string(),
                });
            }
        };
        last_kind = kind;
        match kind {
            Kind::Directory => {}
            Kind::File | Kind::Symlink if last && claims => {
                return Err(Reason::NotACache { path: component });
            }
            Kind::File if last => {}
            Kind::File => return Err(Reason::NotDirectory { component }),
            Kind::Symlink => match fs.canonicalize(&current) {
                Ok(target) if canonical.iter().any(|root| target.starts_with(root)) => {}
                _ => return Err(Reason::SymlinkOut { component }),
            },
        }
    }
    if claims {
        if last_kind != Kind::Directory {
            return Err(Reason::NotACache {
                path: current.display().to_string(),
            });
        }
        claim(&current, created, fs)?;
    }
    Ok(())
}

/// Claims the folder `dir` as a cache: a folder this run made, or an existing empty one, gets
/// [`CACHE_MARKER`]; an existing folder that holds the marker is reused; any other is refused,
/// and so is one that stops being a real folder between the checks. A failed check or marker
/// write is a path not placed; the marker is never written into a folder that holds something.
fn claim(dir: &Path, created: bool, fs: &dyn Fs) -> Result<(), Reason> {
    let path = dir.display().to_string();
    let failed = |error: io::Error| Reason::Failed {
        component: path.clone(),
        error: error.to_string(),
    };
    let not_a_cache = || Reason::NotACache { path: path.clone() };
    let marker = dir.join(CACHE_MARKER);
    let still_a_folder = || match fs.symlink_metadata(dir) {
        Ok(Kind::Directory) => Ok(()),
        Ok(_) => Err(not_a_cache()),
        Err(error) => Err(failed(error)),
    };
    if !created {
        match fs.symlink_metadata(&marker) {
            Ok(Kind::File) => return still_a_folder(),
            Ok(_) => return Err(not_a_cache()),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(failed(error)),
        }
        match fs.is_empty_dir(dir) {
            Ok(true) => {}
            Ok(false) => return Err(not_a_cache()),
            Err(error) => return Err(failed(error)),
        }
    }
    still_a_folder()?;
    // A known gap: between the checks above and the marker write, another process of the same
    // user can fill the folder or swap it for a symlink, and the marker still lands (`O_EXCL`
    // stops only a planted marker name). No portable call checks and writes in one step; the
    // runner is single-tenant, so such a process could already write anywhere the job can.
    match fs.write_marker(dir) {
        Ok(()) => {}
        // Something took the name in between: only a marker file is one.
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {
            match fs.symlink_metadata(&marker) {
                Ok(Kind::File) => {}
                _ => return Err(not_a_cache()),
            }
        }
        Err(error) => return Err(failed(error)),
    }
    still_a_folder()
}

/// `--profile <profile> --index <n>` of the arguments after `cache-place`.
pub fn parse_args(args: &[String]) -> Result<(String, usize), String> {
    let mut profile = None;
    let mut index = None;
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        match arg.as_str() {
            "--profile" => profile = rest.next().cloned(),
            "--index" => {
                let value = rest.next().cloned().unwrap_or_default();
                index = Some(value.parse::<usize>().map_err(|_| {
                    format!("github cache-place: --index needs a number, not `{value}`")
                })?);
            }
            other => {
                return Err(format!(
                    "github cache-place: unknown argument {other}; try --profile <profile> --index <n>"
                ));
            }
        }
    }
    let profile = profile
        .filter(|profile| !profile.trim().is_empty())
        .ok_or_else(|| "github cache-place needs --profile <profile>".to_string())?;
    let index = index.ok_or_else(|| "github cache-place needs --index <n>".to_string())?;
    Ok((profile, index))
}

/// The roots of this runner from `env`: `HOME` and `RUNNER_WORKSPACE` (a `/` root is refused when
/// they are compared). With `write_roots` (given only with the cache limits on), also
/// `RUNNER_TEMP` and those roots.
pub fn roots_of(
    env: &dyn Fn(&str) -> Option<String>,
    write_roots: Option<&[String]>,
) -> Option<Roots> {
    let home = env("HOME").filter(|home| home.starts_with('/'))?;
    let workspace = env("RUNNER_WORKSPACE").filter(|path| path.starts_with('/'));
    let (temp, extra) = match write_roots {
        Some(extra) => (
            env("RUNNER_TEMP").filter(|path| path.starts_with('/')),
            extra.to_vec(),
        ),
        None => (None, Vec::new()),
    };
    Some(Roots {
        home,
        workspace,
        temp,
        extra,
    })
}

/// Places the paths of the `index`-th keyed cache of `request` ([`place`]) and appends
/// `placed=true` to the file `env` names as [`OUTPUT_ENV`] when every path was placed, nothing
/// otherwise. Each refusal is a line of `log`. Always 0.
pub fn run_cache_place(
    request: &KeyRequest,
    index: usize,
    env: &dyn Fn(&str) -> Option<String>,
    fs: &dyn Fs,
    log: &mut dyn FnMut(&str),
) -> i32 {
    let Some(cache) = request.caches.get(index) else {
        log(&format!(
            "github cache-place: profile `{}` has {} keyed caches, no index {index}; nothing placed",
            request.profile,
            request.caches.len()
        ));
        return 0;
    };
    let Some(roots) = roots_of(env, request.write_roots.as_deref()) else {
        log("github cache-place: HOME is not set to an absolute path; nothing placed");
        return 0;
    };
    let base = env("GITHUB_WORKSPACE")
        .filter(|path| path.starts_with('/'))
        .or_else(|| env("PWD").filter(|path| path.starts_with('/')))
        .or_else(|| {
            std::env::current_dir()
                .ok()
                .map(|dir| dir.display().to_string())
        });
    let placement = place_in(&cache.paths, &roots, base.as_deref(), fs);
    for (path, reason) in &placement.refused {
        log(&format!(
            "cache `{}`: path `{path}` refused: {reason}",
            cache.name
        ));
    }
    if !placement.all_placed() {
        return 0;
    }
    if placement.placed.is_empty() {
        log(&format!(
            "cache `{}`: the cache lists no paths; nothing placed",
            cache.name
        ));
        return 0;
    }
    match env(OUTPUT_ENV).filter(|path| !path.is_empty()) {
        Some(path) => {
            if let Err(error) = append_output(Path::new(&path), "placed=true\n") {
                log(&format!(
                    "github cache-place: the output file could not be written: {error}"
                ));
            }
        }
        None => log(&format!(
            "github cache-place: {OUTPUT_ENV} is not set; no output written"
        )),
    }
    0
}

/// The calling process's half: the engine host's `answer`, then [`run_cache_place`]. A plan that
/// did not load, or an answer this version cannot read, logs a line, writes nothing and exits 0.
pub fn run_place_answer(
    answer: &Value,
    index: usize,
    env: &dyn Fn(&str) -> Option<String>,
    fs: &dyn Fs,
    log: &mut dyn FnMut(&str),
) -> i32 {
    run_answer_with("cache-place", answer, log, |request, log| {
        run_cache_place(request, index, env, fs, log)
    })
}
