//! Reading the files a node declares from a branch's worktree, and landing them in the run's
//! folder, outside every worktree.

use std::collections::{BTreeSet, VecDeque};
use std::fs::{self, File};
use std::io::{ErrorKind, Read};
use std::path::{Component, Path, PathBuf};

use bongos_hosted::fan::FinishedFile;
use bongos_workflow_model::branch_files::{
    BranchRole, CollectedFile, FileDecl, FileEntry, landed_path, latest, roles, size_text,
};
use bongos_workflow_model::definition::NodeKind;
use bongos_workflow_model::{Definition, Event, NodeKey, RunState, template};
use sha2::{Digest, Sha256};

use crate::runtime::RunBinding;
use crate::worktrees::branch_worktree_path;

/// The marker of the round a node's folder holds, read only to decide whether to clear it.
const ROUND_MARKER: &str = ".round";
const STAGING_PREFIX: &str = ".staging-";
const OLD_PREFIX: &str = ".old-";
/// The folder of an attempt's directory that holds its landed files.
const FILES_DIR: &str = "files";

/// The files the finished try `try_number` of `key` declares, collected from its branch's
/// worktree and landed in the current attempt's folder (a restarted run's fresh log starts its
/// rounds again, so it starts with no files): `FilesLanded` to append before its finish, or the
/// detail its try fails `OutputFileInvalid` with. `None` when there is nothing to land: the node
/// declares no files or does not run in a fan's branch.
pub fn land_key(
    definition: &Definition,
    state: &RunState,
    binding: &RunBinding,
    key: &NodeKey,
    try_number: u32,
) -> Option<Result<Event, String>> {
    let worktree = |fan: &str, index: u32| {
        if binding.setup.branchless() {
            binding.worktree.path.clone()
        } else {
            branch_worktree_path(&binding.worktree.run_dir, fan, index)
        }
    };
    land_with(
        definition,
        state,
        binding,
        key,
        try_number,
        |decls, fan, index| collect(&worktree(fan, index), decls),
    )
}

/// [`land_key`] for a key placed elsewhere: the files come from the hosted branch's reports, one
/// per declared file in slot order ([`hosted_collected`]), and no worktree is read.
pub fn land_hosted(
    definition: &Definition,
    state: &RunState,
    binding: &RunBinding,
    key: &NodeKey,
    try_number: u32,
    files: &[FinishedFile],
) -> Option<Result<Event, String>> {
    land_with(
        definition,
        state,
        binding,
        key,
        try_number,
        |decls, _, _| hosted_collected(decls, files),
    )
}

/// What [`land_key`] and [`land_hosted`] share: `read` gives the files of the node's declarations
/// (`fan` and `index` name the branch), which land in the attempt's folder.
fn land_with(
    definition: &Definition,
    state: &RunState,
    binding: &RunBinding,
    key: &NodeKey,
    try_number: u32,
    read: impl FnOnce(&[FileDecl], &str, u32) -> Result<Vec<CollectedFile>, String>,
) -> Option<Result<Event, String>> {
    let node = definition.node(&key.node)?;
    if node.files.is_empty() {
        return None;
    }
    let (fan, index) = key.branch.last()?;
    let role = roles(definition).remove(&key.node)?;
    let (BranchRole::Item { fan: role_fan } | BranchRole::Once { fan: role_fan }) = &role;
    if role_fan != fan {
        return None;
    }
    let round = round(state, key);
    let branch = matches!(role, BranchRole::Item { .. }).then_some(*index);
    let landed = read(&node.files, fan, *index).and_then(|collected| {
        if collected.len() < node.files.len() {
            return Err(format!(
                "{} of {} declared files were collected",
                collected.len(),
                node.files.len()
            ));
        }
        land(&binding.attempt_dir, key, round, branch, &collected)
    });
    Some(landed.map(|files| Event::FilesLanded {
        key: key.clone(),
        try_number,
        round,
        files,
    }))
}

/// The attempt's files folder, `<attempt_dir>/files`: where every landed file is.
pub fn files_dir(attempt_dir: &Path) -> PathBuf {
    attempt_dir.join(FILES_DIR)
}

/// Checks, before a node that reads landed files starts, that every present file of the latest
/// round of `nodes` (as [`latest`] gives them from the log, never from listing a folder) is in
/// `files_dir` with its recorded size and SHA-256. The detail its try fails `OutputFileInvalid`
/// with names each node's files that are gone or changed; a file that cannot be read fails it
/// too.
pub fn check_landed(
    state: &RunState,
    files_dir: &Path,
    nodes: &BTreeSet<String>,
) -> Result<(), String> {
    let mut problems = Vec::new();
    for (node, landed) in latest(state) {
        if !nodes.contains(&node) {
            continue;
        }
        let mut gone = Vec::new();
        for file in landed.files.iter().filter(|file| !file.missing) {
            let path = landed_path(files_dir, &node, file);
            let label = match file.branch {
                Some(branch) => format!("{branch}/{}", file.name),
                None => file.name.clone(),
            };
            match fs::read(&path) {
                Ok(content) => {
                    if content.len() as u64 != file.bytes || sha256_text(&content) != file.sha256 {
                        gone.push(label);
                    }
                }
                Err(error) if is_missing(&error) => gone.push(label),
                Err(error) => {
                    return Err(format!(
                        "files of '{node}' (round {}): could not read {}: {error}",
                        landed.round,
                        path.display()
                    ));
                }
            }
        }
        if !gone.is_empty() {
            problems.push(format!(
                "files of '{node}' (round {}) are not in this run's directory: {}",
                landed.round,
                gone.join(", ")
            ));
        }
    }
    if problems.is_empty() {
        Ok(())
    } else {
        Err(problems.join("; "))
    }
}

/// The nodes whose landed files the node `reader` of `definition` reads, or `None` when it reads
/// none: a program node given `BONGOS_FILES` reads them all; a
/// node whose prompt (`prompt`, its text) or `with` names `files.<node>.<name>` reads those
/// nodes'.
pub fn readers_nodes(
    definition: &Definition,
    reader: &str,
    prompt: Option<&str>,
    given_folder: bool,
) -> Option<BTreeSet<String>> {
    let node = definition.node(reader)?;
    if given_folder && node.kind.value == NodeKind::Program {
        return Some(
            definition
                .nodes
                .iter()
                .filter(|node| !node.files.is_empty())
                .map(|node| node.name.clone())
                .collect(),
        );
    }
    let mut texts: Vec<&str> = prompt.into_iter().collect();
    for value in node.with.values() {
        strings_of(value, &mut texts);
    }
    let named: BTreeSet<String> = texts
        .into_iter()
        .filter_map(|text| template::references(text).ok())
        .flatten()
        .filter_map(|reference| {
            let rest = reference.name.strip_prefix("files.")?;
            Some(rest.split('.').next()?.to_string())
        })
        .collect();
    (!named.is_empty()).then_some(named)
}

fn strings_of<'a>(value: &'a toml::Value, texts: &mut Vec<&'a str>) {
    match value {
        toml::Value::String(text) => texts.push(text),
        toml::Value::Array(items) => items.iter().for_each(|item| strings_of(item, texts)),
        toml::Value::Table(table) => table.values().for_each(|item| strings_of(item, texts)),
        _ => {}
    }
}

/// The files a hosted branch reported for the declarations `decls`, checked again here as the
/// local [`collect`] would read them: one report per declaration, in slot order, under its
/// declared name and path; a missing file only when it is optional, with no body; a present one
/// with a body within its `max_bytes`. Its size and digest are the body's, the text that lands
/// (the branch job scrubs a file before it writes its record). The first report that is not
/// acceptable fails the whole call with a detail that starts with its name.
pub fn hosted_collected(
    decls: &[FileDecl],
    files: &[FinishedFile],
) -> Result<Vec<CollectedFile>, String> {
    if files.len() != decls.len() {
        return Err(format!(
            "{} of {} declared files were reported",
            files.len(),
            decls.len()
        ));
    }
    decls
        .iter()
        .zip(files)
        .enumerate()
        .map(|(slot, (decl, file))| {
            let report = &file.report;
            let (name, path) = (&decl.name, &decl.path);
            if usize::from(report.slot) != slot || report.name != *name || report.path != *path {
                return Err(format!(
                    "{name}: slot {slot} was reported as {} at {} in slot {}",
                    report.name, report.path, report.slot
                ));
            }
            if report.missing {
                if file.body.is_some() {
                    return Err(format!("{name}: {path} was reported missing with a body"));
                }
                return missing(decl);
            }
            let Some(text) = &file.body else {
                return Err(format!("{name}: {path} was reported with no body"));
            };
            let limit = decl.limit();
            let bytes = text.len() as u64;
            if bytes > limit {
                return Err(format!(
                    "{name}: {path} is {}, above max_bytes {}",
                    size_text(bytes),
                    size_text(limit)
                ));
            }
            Ok(CollectedFile {
                name: name.clone(),
                path: path.clone(),
                bytes,
                missing: false,
                sha256: sha256_text(text.as_bytes()),
                text: Some(text.clone()),
            })
        })
        .collect()
}

fn sha256_text(content: &[u8]) -> String {
    Sha256::digest(content)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The pass of the fan `key`'s branch runs under: the last finished pass of the fan's source
/// node in the branch around it, 1 before any.
pub fn round(state: &RunState, key: &NodeKey) -> u32 {
    let Some(((fan, _), outer)) = key.branch.split_last() else {
        return 1;
    };
    state
        .finished
        .iter()
        .filter(|finished| finished.key.node == *fan && finished.key.branch == outer)
        .map(|finished| finished.key.pass)
        .max()
        .unwrap_or(1)
}

/// Writes the files `key`'s try collected into `<attempt_dir>/files/<node>`: each file as `<name>`
/// for a node that runs once for its fan (`branch` none), or the branch's folder `<branch>` of
/// them for a node that runs per item. A folder holding an earlier round is cleared first, and
/// what this key landed before is replaced: a missing optional file leaves no file. Every file is
/// written to a staging folder and renamed into place; leftovers of an interrupted landing are
/// swept here. Any write fails the whole landing.
pub fn land(
    attempt_dir: &Path,
    key: &NodeKey,
    round: u32,
    branch: Option<u32>,
    collected: &[CollectedFile],
) -> Result<Vec<FileEntry>, String> {
    let node = key.node.as_str();
    for file in collected {
        if !is_plain_name(&file.name) {
            return Err(format!("{}: not a name a file can land under", file.name));
        }
    }
    let files = files_dir(attempt_dir);
    let failed = |what: &str, path: &Path, error: std::io::Error| {
        format!("could not {what} {}: {error}", path.display())
    };
    fs::create_dir_all(&files).map_err(|error| failed("create", &files, error))?;
    sweep(&files, OLD_PREFIX)?;

    let folder = files.join(node);
    let marker = folder.join(ROUND_MARKER);
    let held = match fs::read_to_string(&marker) {
        Ok(text) => Some(text.trim().parse::<u32>().unwrap_or(0)),
        Err(error) if is_missing(&error) => None,
        Err(error) => return Err(failed("read", &marker, error)),
    };
    if folder.exists() && held.is_none_or(|held| held < round) {
        let old = files.join(format!("{OLD_PREFIX}{node}-{round}"));
        if old.exists() {
            fs::remove_dir_all(&old).map_err(|error| failed("remove", &old, error))?;
        }
        fs::rename(&folder, &old).map_err(|error| failed("move", &folder, error))?;
        fs::remove_dir_all(&old).map_err(|error| failed("remove", &old, error))?;
    }
    if !folder.exists() {
        fs::create_dir_all(&folder).map_err(|error| failed("create", &folder, error))?;
        fs::write(&marker, round.to_string()).map_err(|error| failed("write", &marker, error))?;
    }
    sweep(&folder, STAGING_PREFIX)?;

    let label = format!("{}-{}", key.branch_label(), key.pass);
    let staging = folder.join(format!("{STAGING_PREFIX}{label}"));
    fs::create_dir_all(&staging).map_err(|error| failed("create", &staging, error))?;
    for file in collected.iter().filter(|file| !file.missing) {
        let path = staging.join(&file.name);
        let content = file.text.as_deref().unwrap_or_default();
        fs::write(&path, content).map_err(|error| failed("write", &path, error))?;
    }

    match branch {
        Some(index) => {
            let target = folder.join(index.to_string());
            if fs::symlink_metadata(&target).is_ok() {
                remove_any(&target).map_err(|error| failed("remove", &target, error))?;
            }
            fs::rename(&staging, &target).map_err(|error| failed("move", &staging, error))?;
        }
        None => {
            for file in collected {
                let target = folder.join(&file.name);
                if file.missing {
                    match fs::remove_file(&target) {
                        Ok(()) => {}
                        Err(error) if is_missing(&error) => {}
                        Err(error) => return Err(failed("remove", &target, error)),
                    }
                } else {
                    let staged = staging.join(&file.name);
                    fs::rename(&staged, &target).map_err(|error| failed("move", &staged, error))?;
                }
            }
            fs::remove_dir(&staging).map_err(|error| failed("remove", &staging, error))?;
        }
    }

    Ok(collected
        .iter()
        .map(|file| FileEntry {
            name: file.name.clone(),
            path: file.path.clone(),
            bytes: file.bytes,
            missing: file.missing,
            sha256: file.sha256.clone(),
            branch,
        })
        .collect())
}

/// One path component that does not start with a dot (the landing's own names do).
fn is_plain_name(name: &str) -> bool {
    !name.starts_with('.')
        && matches!(
            Path::new(name).components().collect::<Vec<_>>().as_slice(),
            [Component::Normal(_)]
        )
}

/// Removes every entry of `dir` whose name starts with `prefix`.
fn sweep(dir: &Path, prefix: &str) -> Result<(), String> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(error) if is_missing(&error) => return Ok(()),
        Err(error) => return Err(format!("could not read {}: {error}", dir.display())),
    };
    for entry in entries {
        let entry = entry.map_err(|error| format!("could not read {}: {error}", dir.display()))?;
        if entry.file_name().to_string_lossy().starts_with(prefix) {
            let path = entry.path();
            remove_any(&path)
                .map_err(|error| format!("could not remove {}: {error}", path.display()))?;
        }
    }
    Ok(())
}

/// Removes a folder with what it holds, or a file or link.
fn remove_any(path: &Path) -> std::io::Result<()> {
    if fs::symlink_metadata(path)?.is_dir() {
        fs::remove_dir_all(path)
    } else {
        fs::remove_file(path)
    }
}

/// Reads every declared file of `worktree`, one result per declaration in declared order. The
/// first file that is not acceptable fails the whole call with a detail that starts with its
/// name; nothing partial is returned.
pub fn collect(worktree: &Path, decls: &[FileDecl]) -> Result<Vec<CollectedFile>, String> {
    if decls.is_empty() {
        return Ok(Vec::new());
    }
    let root = worktree.canonicalize().map_err(|error| {
        format!(
            "{}: {} could not be read: {error}",
            decls[0].name, decls[0].path
        )
    })?;
    decls.iter().map(|decl| collect_one(&root, decl)).collect()
}

enum Resolved {
    Present(PathBuf),
    Missing,
}

fn collect_one(root: &Path, decl: &FileDecl) -> Result<CollectedFile, String> {
    let name = &decl.name;
    let path = &decl.path;
    let unreadable = |error: std::io::Error| format!("{name}: {path} could not be read: {error}");

    let resolved = match resolve(root, path) {
        Ok(Resolved::Present(resolved)) => resolved,
        Ok(Resolved::Missing) => return missing(decl),
        Err(Failure::Outside) => return Err(format!("{name}: {path} leaves the worktree")),
        Err(Failure::Io(error)) => return Err(unreadable(error)),
    };

    // Check the kind before opening: opening a named pipe would block until a writer comes.
    let before = match fs::metadata(&resolved) {
        Ok(metadata) => metadata,
        Err(error) if is_missing(&error) => return missing(decl),
        Err(error) => return Err(unreadable(error)),
    };
    if !before.is_file() {
        return Err(format!("{name}: {path} is not a regular file"));
    }
    let file = match open(&resolved) {
        Ok(file) => file,
        Err(error) if is_missing(&error) => return missing(decl),
        Err(error) => return Err(unreadable(error)),
    };
    let metadata = file.metadata().map_err(unreadable)?;
    if !metadata.is_file() {
        return Err(format!("{name}: {path} is not a regular file"));
    }
    // The path could have been swapped between the checks and the open: confirm the open file
    // is the one that was checked, and that it is still inside the worktree.
    if !same_file(&before, &metadata) {
        return Err(format!("{name}: {path} changed while it was being read"));
    }
    if !opened_inside(&file, root) {
        return Err(format!("{name}: {path} leaves the worktree"));
    }

    let limit = decl.limit();
    let mut content = Vec::new();
    file.take(limit.saturating_add(1))
        .read_to_end(&mut content)
        .map_err(unreadable)?;
    if content.len() as u64 > limit {
        let real = metadata.len().max(content.len() as u64);
        return Err(format!(
            "{name}: {path} is {}, above max_bytes {}",
            size_text(real),
            size_text(limit)
        ));
    }

    let sha256 = sha256_text(&content);
    let bytes = content.len() as u64;
    let text =
        String::from_utf8(content).map_err(|_| format!("{name}: {path} is not UTF-8 text"))?;
    Ok(CollectedFile {
        name: name.clone(),
        path: path.clone(),
        bytes,
        missing: false,
        sha256,
        text: Some(text),
    })
}

/// Opens for reading without blocking, so a file swapped for a named pipe after the kind check
/// cannot hang the call.
#[cfg(unix)]
fn open(path: &Path) -> std::io::Result<File> {
    use std::os::unix::fs::OpenOptionsExt;
    fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK)
        .open(path)
}

#[cfg(not(unix))]
fn open(path: &Path) -> std::io::Result<File> {
    File::open(path)
}

#[cfg(unix)]
fn same_file(before: &fs::Metadata, after: &fs::Metadata) -> bool {
    use std::os::unix::fs::MetadataExt;
    before.dev() == after.dev() && before.ino() == after.ino()
}

#[cfg(not(unix))]
fn same_file(_before: &fs::Metadata, _after: &fs::Metadata) -> bool {
    true
}

/// Whether the kernel's own name for the open file is inside `root`. When that name cannot be
/// read, the device and inode check stands alone.
#[cfg(target_os = "linux")]
fn opened_inside(file: &File, root: &Path) -> bool {
    use std::os::fd::AsRawFd;
    match fs::read_link(format!("/proc/self/fd/{}", file.as_raw_fd())) {
        Ok(target) => target.starts_with(root),
        Err(_) => true,
    }
}

#[cfg(not(target_os = "linux"))]
fn opened_inside(_file: &File, _root: &Path) -> bool {
    true
}

/// Not found, or a component of the path is a file rather than a folder.
fn is_missing(error: &std::io::Error) -> bool {
    if matches!(error.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) {
        return true;
    }
    #[cfg(unix)]
    if error.raw_os_error() == Some(libc::ENOTDIR) {
        return true;
    }
    false
}

fn missing(decl: &FileDecl) -> Result<CollectedFile, String> {
    if !decl.optional {
        return Err(format!(
            "{}: {} is missing and not marked optional",
            decl.name, decl.path
        ));
    }
    Ok(CollectedFile {
        name: decl.name.clone(),
        path: decl.path.clone(),
        bytes: 0,
        missing: true,
        sha256: String::new(),
        text: None,
    })
}

enum Failure {
    Outside,
    Io(std::io::Error),
}

/// Where `path` lands inside the canonical `root`: the canonical file, or missing when it does
/// not exist. A path that lands outside fails even when nothing exists there.
fn resolve(root: &Path, path: &str) -> Result<Resolved, Failure> {
    let joined = root.join(path);
    match joined.canonicalize() {
        Ok(canonical) => {
            return if canonical.starts_with(root) {
                Ok(Resolved::Present(canonical))
            } else {
                Err(Failure::Outside)
            };
        }
        Err(error) if is_missing(&error) => {}
        Err(error) => return Err(Failure::Io(error)),
    }

    // Nothing is there. Still refuse a path that would be outside the worktree if it existed:
    // walk it the way the system would, following every link that exists (so `link/..` is the
    // parent of the link's target), and treat only what follows the first absent name lexically.
    let landing = walk(root, Path::new(path)).map_err(Failure::Io)?;
    if landing.starts_with(root) {
        Ok(Resolved::Missing)
    } else {
        Err(Failure::Outside)
    }
}

/// The most links one walk follows before it gives up, as Linux does.
const MAX_LINKS: usize = 40;

/// Where `path`, taken from `root`, would land: existing names resolved through their links, and
/// the rest, from the first name that does not exist (or sits under a file), applied lexically.
fn walk(root: &Path, path: &Path) -> std::io::Result<PathBuf> {
    let mut current = root.to_path_buf();
    let mut pending: VecDeque<PathBuf> = components(path);
    let mut links = 0;
    let mut absent = false;
    while let Some(part) = pending.pop_front() {
        match part.components().next() {
            Some(Component::Prefix(_) | Component::RootDir) => current.push(&part),
            Some(Component::CurDir) | None => {}
            Some(Component::ParentDir) => {
                current.pop();
            }
            Some(Component::Normal(_)) => {
                let candidate = current.join(&part);
                if absent {
                    current = candidate;
                    continue;
                }
                match fs::symlink_metadata(&candidate) {
                    Ok(metadata) if metadata.file_type().is_symlink() => {
                        links += 1;
                        if links > MAX_LINKS {
                            return Err(std::io::Error::other("too many levels of links"));
                        }
                        let target = fs::read_link(&candidate)?;
                        for (index, piece) in components(&target).into_iter().enumerate() {
                            pending.insert(index, piece);
                        }
                    }
                    Ok(metadata) => {
                        // A name under a file cannot exist: the rest is absent.
                        absent = !metadata.is_dir();
                        current = candidate;
                    }
                    Err(error) if is_missing(&error) => {
                        absent = true;
                        current = candidate;
                    }
                    Err(error) => return Err(error),
                }
            }
        }
    }
    Ok(current)
}

fn components(path: &Path) -> VecDeque<PathBuf> {
    path.components()
        .map(|component| PathBuf::from(component.as_os_str()))
        .collect()
}

#[cfg(test)]
#[path = "branch_files_land_tests.rs"]
mod land_tests;
