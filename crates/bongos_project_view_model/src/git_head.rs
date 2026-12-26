//! What a checkout has checked out, read from `.git/HEAD` with the file system only (no git
//! process).

use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Head {
    Branch(String),
    /// The first 7 characters of the commit id.
    Detached(String),
    Unknown,
}

/// Reads the HEAD of the checkout at `path`. A `.git` file (a linked worktree) is followed through
/// its `gitdir:` line, a relative one joined to `path`.
pub fn read(path: &Path) -> Head {
    let dot_git = path.join(".git");
    let git_dir = if dot_git.is_file() {
        let Ok(text) = std::fs::read_to_string(&dot_git) else {
            return Head::Unknown;
        };
        let Some(target) = text
            .lines()
            .find_map(|line| line.trim().strip_prefix("gitdir:"))
            .map(str::trim)
            .filter(|target| !target.is_empty())
        else {
            return Head::Unknown;
        };
        path.join(PathBuf::from(target))
    } else {
        dot_git
    };
    match std::fs::read_to_string(git_dir.join("HEAD")) {
        Ok(text) => parse(&text),
        Err(_) => Head::Unknown,
    }
}

fn parse(text: &str) -> Head {
    let text = text.trim();
    if let Some(reference) = text.strip_prefix("ref:") {
        return match reference.trim().strip_prefix("refs/heads/") {
            Some(name) if !name.is_empty() => Head::Branch(name.to_string()),
            _ => Head::Unknown,
        };
    }
    if text.len() >= 7 && text.chars().all(|c| c.is_ascii_hexdigit()) {
        return Head::Detached(text[..7].to_string());
    }
    Head::Unknown
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_accepts_branches_and_shas_only() {
        assert_eq!(parse("ref: refs/heads/a/b\n"), Head::Branch("a/b".into()));
        assert_eq!(parse("ref: refs/tags/v1\n"), Head::Unknown);
        assert_eq!(parse("abc"), Head::Unknown);
        assert_eq!(parse("zzzzzzzz"), Head::Unknown);
        assert_eq!(parse("0123456789abcdef"), Head::Detached("0123456".into()));
    }

    #[test]
    fn missing_head_is_unknown() {
        let dir = tempfile::TempDir::new().unwrap();
        assert_eq!(read(dir.path()), Head::Unknown);
    }
}
