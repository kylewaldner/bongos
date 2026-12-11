//! The permalink part of a shared diagram.

/// A permanent GitHub link to lines of a file at a commit, or `None` when the
/// remote is not a GitHub repository or the commit or path is empty.
pub fn github(remote: &str, commit: &str, path: &str, start: u32, end: u32) -> Option<String> {
    let repo = github_repo(remote)?;
    let commit = commit.trim();
    if commit.is_empty() || commit.chars().any(|c| !c.is_ascii_alphanumeric()) {
        return None;
    }
    let path = path.replace('\\', "/");
    let path = path.trim_start_matches('/');
    if path.is_empty() {
        return None;
    }
    let path = encode_path(path);
    let anchor = if start == end {
        format!("#L{start}")
    } else {
        format!("#L{start}-L{end}")
    };
    Some(format!(
        "https://github.com/{repo}/blob/{commit}/{path}{anchor}"
    ))
}

/// `owner/name` of a GitHub remote in SSH or HTTPS form.
fn github_repo(remote: &str) -> Option<String> {
    let remote = remote.trim().trim_end_matches('/');
    let remote = remote.strip_suffix(".git").unwrap_or(remote);
    let remote = remote.trim_end_matches('/');
    let rest = [
        "git@github.com:",
        "ssh://git@github.com/",
        "https://github.com/",
    ]
    .iter()
    .find_map(|prefix| remote.strip_prefix(prefix))?;
    let mut parts = rest.split('/');
    let owner = parts.next()?;
    let name = parts.next()?;
    if parts.next().is_some() || !valid_segment(owner) || !valid_segment(name) {
        return None;
    }
    Some(format!("{owner}/{name}"))
}

fn valid_segment(segment: &str) -> bool {
    !segment.is_empty()
        && segment
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

fn encode_path(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.' | b'~' | b'/') {
            out.push(byte as char);
        } else {
            out.push_str(&format!("%{byte:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const LINK: &str = "https://github.com/o/r/blob/abc1234/src/a.rs#L3-L9";

    #[test]
    fn ssh_and_https_remotes_give_the_same_link() {
        for remote in [
            "git@github.com:o/r.git",
            "ssh://git@github.com/o/r.git",
            "https://github.com/o/r",
            "https://github.com/o/r.git",
        ] {
            assert_eq!(
                github(remote, "abc1234", "src/a.rs", 3, 9).as_deref(),
                Some(LINK)
            );
        }
    }

    #[test]
    fn git_suffix_whitespace_and_trailing_slash_are_trimmed() {
        for remote in [
            "  https://github.com/o/r/ \n",
            "https://github.com/o/r.git/",
        ] {
            assert_eq!(
                github(remote, "abc1234", "src/a.rs", 3, 9).as_deref(),
                Some(LINK)
            );
        }
    }

    #[test]
    fn other_hosts_give_none() {
        for remote in [
            "git@gitlab.com:o/r.git",
            "https://gitlab.com/o/r",
            "https://notgithub.com/o/r",
            "https://github.com.evil.com/o/r",
            "git@notgithub.com:o/r.git",
            "https://github.com/o",
            "https://github.com/o/r/extra",
            "",
            "garbage",
        ] {
            assert_eq!(github(remote, "abc1234", "a.rs", 1, 2), None, "{remote}");
        }
    }

    #[test]
    fn equal_lines_give_a_single_line_anchor() {
        assert_eq!(
            github("https://github.com/o/r", "abc1234", "a.rs", 5, 5).as_deref(),
            Some("https://github.com/o/r/blob/abc1234/a.rs#L5")
        );
    }

    #[test]
    fn empty_commit_or_path_gives_none() {
        let remote = "https://github.com/o/r";
        assert_eq!(github(remote, "", "a.rs", 1, 2), None);
        assert_eq!(github(remote, "abc", "", 1, 2), None);
        assert_eq!(github(remote, "abc", "/", 1, 2), None);
    }

    #[test]
    fn special_characters_in_the_path_are_encoded() {
        assert_eq!(
            github(
                "https://github.com/o/r",
                "abc",
                "/dir one/a#b?c%d\u{e9}.rs",
                1,
                1
            )
            .as_deref(),
            Some("https://github.com/o/r/blob/abc/dir%20one/a%23b%3Fc%25d%C3%A9.rs#L1")
        );
    }
}
