//! The snapshots a review writes for chat sessions: `pr.md` (the pull request's metadata and its
//! file list) and `threads.md` (its review threads on GitHub), written beside the review's
//! `notes.md` in the task's directory, under [`artifact_dir`].
//!
//! The renderers take only what GitHub and git said about the pull request, never the notes, so
//! no snapshot holds note text and no artifact copies another: making `notes.md` human-only keeps
//! the notes away from every chat. Pure functions; no file access.

use std::fmt::Write as _;
use std::path::PathBuf;

use crate::key::PrKey;
use crate::notes::side_word;
use crate::types::{FileStatus, PrFile, PrState, PullRequest, StackEntry, Thread, ThreadState};

/// The directory of a task that holds its reviews, one subdirectory per pull request.
pub const REVIEW_DIR: &str = "review";
/// The notes file of a pull request, in its [`artifact_dir`].
pub const NOTES_FILE: &str = "notes.md";
/// The pull request snapshot, in its [`artifact_dir`].
pub const PR_SNAPSHOT_FILE: &str = "pr.md";
/// The review threads snapshot, in its [`artifact_dir`].
pub const THREADS_SNAPSHOT_FILE: &str = "threads.md";

/// The directory of the review of `key`, relative to the task's directory:
/// `review/<owner>/<repo>/<number>`.
pub fn artifact_dir(key: &PrKey) -> PathBuf {
    PathBuf::from(REVIEW_DIR)
        .join(key.owner())
        .join(key.repo())
        .join(key.number().to_string())
}

/// The manifest key (`/`-separated, relative to the task's directory) of `file` in the review of
/// `key`, such as `review/acme/billing/418/pr.md`.
pub fn artifact_key(key: &PrKey, file: &str) -> String {
    format!(
        "{REVIEW_DIR}/{}/{}/{}/{file}",
        key.owner(),
        key.repo(),
        key.number()
    )
}

/// The description `pr.md` gets in the task's artifact list.
pub fn pr_description(key: &PrKey) -> String {
    format!("{key}: PR metadata and file list")
}

/// The description `threads.md` gets in the task's artifact list.
pub fn threads_description(key: &PrKey) -> String {
    format!("{key}: review threads on GitHub")
}

fn state_word(state: PrState) -> &'static str {
    match state {
        PrState::Open => "open",
        PrState::Closed => "closed",
        PrState::Merged => "merged",
    }
}

fn status_word(status: FileStatus) -> &'static str {
    match status {
        FileStatus::Added => "added",
        FileStatus::Modified => "modified",
        FileStatus::Deleted => "deleted",
        FileStatus::Renamed => "renamed",
        FileStatus::Copied => "copied",
        FileStatus::TypeChanged => "type changed",
    }
}

/// Text on one line: line breaks become spaces.
fn one_line(text: &str) -> String {
    text.split(['\r', '\n'])
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join(" ")
}

/// `text` with every line quoted with `> `, so a heading in it stays inside the quote.
fn quoted(text: &str) -> String {
    // CommonMark treats a lone carriage return as a line break too.
    let text = text.replace("\r\n", "\n").replace('\r', "\n");
    let text = text.trim_matches('\n');
    if text.trim().is_empty() {
        return "> (empty)\n".to_string();
    }
    let mut out = String::new();
    for line in text.split('\n') {
        if line.is_empty() {
            out.push_str(">\n");
        } else {
            let _ = writeln!(out, "> {line}");
        }
    }
    out
}

/// `pr.md`: the number, title, URL, state, author, base, head branch and commit, the pull request
/// it is stacked on, the checks, the description and the changed files with their line counts.
pub fn render_pr(pr: &PullRequest, stack: &[StackEntry], files: &[PrFile]) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "# {}: {}\n", pr.key, one_line(&pr.title));
    let _ = writeln!(out, "- Number: {}", pr.key.number());
    let _ = writeln!(out, "- URL: {}", pr.key.url());
    let draft = if pr.is_draft { " (draft)" } else { "" };
    let _ = writeln!(out, "- State: {}{draft}", state_word(pr.state));
    let _ = writeln!(out, "- Author: {}", one_line(&pr.author));
    let _ = writeln!(out, "- Base: {}", pr.base_ref);
    let fork = if pr.is_cross_repository {
        " (from a fork)"
    } else {
        ""
    };
    let _ = writeln!(out, "- Head: {}{fork} at {}", pr.head_ref, pr.head_oid);
    let parent = stack.iter().find(|entry| entry.head_ref == pr.base_ref);
    match parent {
        Some(parent) => {
            let _ = writeln!(
                out,
                "- Stacked on: {} ({}, {})",
                parent.key,
                one_line(&parent.title),
                state_word(parent.state)
            );
        }
        None => {
            let _ = writeln!(out, "- Stacked on: nothing");
        }
    }
    for child in stack.iter().filter(|entry| entry.base_ref == pr.head_ref) {
        let _ = writeln!(
            out,
            "- Stacked under: {} ({}, {})",
            child.key,
            one_line(&child.title),
            state_word(child.state)
        );
    }
    let checks = pr.checks;
    let _ = writeln!(
        out,
        "- Checks: {} passed, {} failed, {} pending",
        checks.passed, checks.failed, checks.pending
    );
    if !pr.labels.is_empty() {
        let _ = writeln!(out, "- Labels: {}", one_line(&pr.labels.join(", ")));
    }
    if !pr.reviewers.is_empty() {
        let _ = writeln!(out, "- Reviewers: {}", one_line(&pr.reviewers.join(", ")));
    }
    if !pr.linked_issues.is_empty() {
        let issues: Vec<String> = pr
            .linked_issues
            .iter()
            .map(|number| format!("#{number}"))
            .collect();
        let _ = writeln!(out, "- Closes: {}", issues.join(", "));
    }

    let _ = writeln!(out, "\n## Description\n");
    if pr.body.trim().is_empty() {
        let _ = writeln!(out, "(no description)");
    } else {
        out.push_str(&quoted(&pr.body));
    }

    let added: u64 = files.iter().map(|file| file.added).sum();
    let removed: u64 = files.iter().map(|file| file.removed).sum();
    let _ = writeln!(
        out,
        "\n## Files ({} changed, +{added} -{removed})\n",
        files.len()
    );
    if files.is_empty() {
        let _ = writeln!(out, "(no changed files)");
    }
    for file in files {
        let path = match &file.old_path {
            Some(old) if *old != file.path => format!("{old} -> {}", file.path),
            _ => file.path.clone(),
        };
        let counts = if file.binary {
            "binary".to_string()
        } else {
            format!("+{} -{}", file.added, file.removed)
        };
        let _ = writeln!(
            out,
            "- {} ({counts}, {})",
            one_line(&path),
            status_word(file.status)
        );
    }
    out
}

/// Where a thread sits, as its heading says it: the path and its line or range, or that it is
/// outdated with the line it was made on.
fn thread_place(thread: &Thread) -> String {
    let path = one_line(&thread.path);
    match (thread.start_line, thread.line) {
        (Some(start), Some(line)) if start != line => format!("{path}:{start}-{line}"),
        (_, Some(line)) => format!("{path}:{line}"),
        (_, None) => match thread.original_line {
            Some(line) => format!("{path} (outdated, was line {line})"),
            None => format!("{path} (outdated)"),
        },
    }
}

/// `threads.md`: each review thread's path, line, side and state, and every comment with its
/// author and time.
pub fn render_threads(key: &PrKey, threads: &[Thread]) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "# Review threads: {key}\n");
    let open = threads
        .iter()
        .filter(|thread| thread.state == ThreadState::Open)
        .count();
    let _ = writeln!(
        out,
        "{} threads on GitHub: {open} open, {} resolved.",
        threads.len(),
        threads.len() - open
    );
    for thread in threads {
        let state = match thread.state {
            ThreadState::Open => "open",
            ThreadState::Resolved => "resolved",
        };
        let outdated = if thread.outdated { ", outdated" } else { "" };
        let _ = writeln!(out, "\n## {}\n", thread_place(thread));
        let _ = writeln!(
            out,
            "State: {state}{outdated} · side: {}",
            side_word(thread.side)
        );
        for comment in &thread.comments {
            let _ = writeln!(
                out,
                "\n{} at {}:\n",
                one_line(&comment.author),
                one_line(&comment.created_at)
            );
            out.push_str(&quoted(&comment.body));
        }
    }
    out
}
