//! The forge repository a clone URL names.

use bongos_forge::RepoRef;

/// The `owner/name` of a clone URL (`https://host/owner/name.git` or `git@host:owner/name.git`).
pub fn repo_ref_of_url(url: &str) -> Option<RepoRef> {
    let trimmed = url.trim().trim_end_matches('/');
    let trimmed = trimmed.strip_suffix(".git").unwrap_or(trimmed);
    let mut parts = trimmed.rsplit(['/', ':']);
    let name = parts.next()?;
    let owner = parts.next()?;
    RepoRef::parse(&format!("{owner}/{name}"))
}
