//! Reading the files a node declares from a branch's worktree.

use std::fs::File;
use std::io::{ErrorKind, Read};
use std::path::{Component, Path, PathBuf};

use bongos_workflow_model::branch_files::{CollectedFile, FileDecl, size_text};
use sha2::{Digest, Sha256};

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

    let file = match File::open(&resolved) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return missing(decl),
        Err(error) => return Err(unreadable(error)),
    };
    let metadata = file.metadata().map_err(unreadable)?;
    if !metadata.is_file() {
        return Err(format!("{name}: {path} is not a regular file"));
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

    let sha256 = Sha256::digest(&content)
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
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
        Err(error) if error.kind() == ErrorKind::NotFound => {}
        Err(error) => return Err(Failure::Io(error)),
    }

    // Nothing is there. Still refuse a path that would be outside the worktree if it existed:
    // check the deepest folder that does exist.
    let normal = normalize(&joined);
    let mut probe = normal.as_path();
    while !probe.exists() {
        match probe.parent() {
            Some(parent) => probe = parent,
            None => return Err(Failure::Outside),
        }
    }
    let canonical = probe.canonicalize().map_err(Failure::Io)?;
    if canonical.starts_with(root) {
        Ok(Resolved::Missing)
    } else {
        Err(Failure::Outside)
    }
}

fn normalize(path: &Path) -> PathBuf {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::ParentDir => {
                out.pop();
            }
            Component::CurDir => {}
            other => out.push(other.as_os_str()),
        }
    }
    out
}
