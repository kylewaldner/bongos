use std::path::PathBuf;

use crate::key::{PrKey, RefName, parse_pr_ref};
use crate::snapshot::{
    artifact_dir, artifact_key, pr_description, render_pr, render_threads, threads_description,
};
use crate::types::{
    Checks, Comment, FileStatus, PrFile, PrState, PullRequest, Side, StackEntry, Thread,
    ThreadState,
};

const HEAD: &str = "9f3c2ab1d4e5f60718293a4b5c6d7e8f90a1b2c3";
const NOTES: &str = "# Review notes: acme/billing#418\n\n## Rounds half-up\nfile: src/money.rs:42, new, 9f3c2ab1\nid: n1 · by: kyle · state: draft\n\nSECRET NOTE: the spec says half-even.\n";

fn key() -> PrKey {
    parse_pr_ref("acme/billing#418").unwrap()
}

fn pull_request() -> PullRequest {
    PullRequest {
        key: key(),
        title: "Round invoices half-up".into(),
        state: PrState::Open,
        is_draft: false,
        author: "alice".into(),
        body: "Rounds totals.\n\n## Why\nThe tax office asked.".into(),
        base_ref: RefName::new("parent").unwrap(),
        head_ref: RefName::new("rounding").unwrap(),
        head_oid: HEAD.into(),
        is_cross_repository: false,
        labels: vec!["money".into()],
        reviewers: Vec::new(),
        linked_issues: vec![12],
        checks: Checks {
            passed: 3,
            failed: 0,
            pending: 1,
        },
    }
}

fn file(path: &str, status: FileStatus, added: u64, removed: u64) -> PrFile {
    PrFile {
        path: path.into(),
        old_path: None,
        status,
        added,
        removed,
        old_oid: "1".repeat(40),
        new_oid: "2".repeat(40),
        binary: false,
    }
}

fn thread(path: &str, line: Option<u32>, state: ThreadState, body: &str) -> Thread {
    Thread {
        id: "T1".into(),
        path: path.into(),
        line,
        start_line: None,
        original_line: Some(40),
        side: Side::Right,
        state,
        outdated: line.is_none(),
        diff_hunk: "@@ -1 +1 @@".into(),
        comments: vec![Comment {
            id: "C1".into(),
            author: "bob".into(),
            body: body.into(),
            created_at: "2020-01-01T10:00:00Z".into(),
            url: "https://github.com/acme/billing/pull/418#discussion_r1".into(),
            by_viewer: false,
        }],
    }
}

#[test]
fn pr_md_has_title_base_head_sha_and_the_file_list() {
    let stack = vec![StackEntry {
        key: parse_pr_ref("acme/billing#417").unwrap(),
        title: "Add the parent".into(),
        state: PrState::Open,
        base_ref: RefName::new("main").unwrap(),
        head_ref: RefName::new("parent").unwrap(),
    }];
    let mut renamed = file("src/cents.rs", FileStatus::Renamed, 1, 1);
    renamed.old_path = Some("src/money.rs".into());
    let files = vec![
        file("src/round.rs", FileStatus::Modified, 12, 3),
        renamed,
        PrFile {
            binary: true,
            ..file("logo.png", FileStatus::Added, 0, 0)
        },
    ];

    let text = render_pr(&pull_request(), &stack, &files);

    assert!(
        text.starts_with("# acme/billing#418: Round invoices half-up\n"),
        "{text}"
    );
    for expected in [
        "- Number: 418\n",
        "- URL: https://github.com/acme/billing/pull/418\n",
        "- State: open\n",
        "- Base: parent\n",
        &format!("- Head: rounding at {HEAD}\n"),
        "- Stacked on: acme/billing#417 (Add the parent, open)\n",
        "- Checks: 3 passed, 0 failed, 1 pending\n",
        "> Rounds totals.\n>\n> ## Why\n> The tax office asked.\n",
        "## Files (3 changed, +13 -4)\n",
        "- src/round.rs (+12 -3, modified)\n",
        "- src/money.rs -> src/cents.rs (+1 -1, renamed)\n",
        "- logo.png (binary, added)\n",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
    }
}

#[test]
fn pr_md_says_when_nothing_is_below_it() {
    let mut pr = pull_request();
    pr.body = String::new();
    pr.is_draft = true;
    let text = render_pr(&pr, &[], &[]);
    assert!(text.contains("- State: open (draft)\n"), "{text}");
    assert!(text.contains("- Stacked on: nothing\n"), "{text}");
    assert!(text.contains("(no description)\n"), "{text}");
    assert!(text.contains("(no changed files)\n"), "{text}");
}

#[test]
fn threads_md_has_thread_text_and_no_note_text() {
    let threads = vec![
        thread(
            "src/money.rs",
            Some(42),
            ThreadState::Open,
            "Should this round half-even?",
        ),
        thread("src/old.rs", None, ThreadState::Resolved, "Fixed, thanks."),
    ];

    let text = render_threads(&key(), &threads);

    for expected in [
        "# Review threads: acme/billing#418\n",
        "2 threads on GitHub: 1 open, 1 resolved.\n",
        "## src/money.rs:42\n",
        "State: open · side: new\n",
        "bob at 2020-01-01T10:00:00Z:\n",
        "> Should this round half-even?\n",
        "## src/old.rs (outdated, was line 40)\n",
        "State: resolved, outdated · side: new\n",
        "> Fixed, thanks.\n",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in:\n{text}");
    }
    assert!(!text.contains("SECRET NOTE"), "{text}");
    assert!(!text.contains("Rounds half-up"), "{text}");
    // Neither renderer takes the notes, so the notes text never reaches a snapshot.
    let pr = render_pr(&pull_request(), &[], &[]);
    for line in NOTES.lines().filter(|line| !line.starts_with('#')) {
        if !line.trim().is_empty() {
            assert!(!pr.contains(line) && !text.contains(line), "{line}");
        }
    }
}

#[test]
fn lone_carriage_returns_in_a_comment_stay_quoted() {
    let body = "x\r## src/a.rs:1\rState: open";
    let text = render_threads(
        &key(),
        &[thread("src/money.rs", Some(42), ThreadState::Open, body)],
    );
    assert!(!text.contains('\r'), "{text:?}");
    assert!(
        text.contains("> x\n> ## src/a.rs:1\n> State: open\n"),
        "{text}"
    );
    let headings = text.lines().filter(|line| line.starts_with("##")).count();
    assert_eq!(headings, 1, "{text}");
}

#[test]
fn a_range_thread_names_both_lines() {
    let mut range = thread("a.rs", Some(9), ThreadState::Open, "x");
    range.start_line = Some(7);
    let text = render_threads(&key(), &[range]);
    assert!(text.contains("## a.rs:7-9\n"), "{text}");
}

#[test]
fn the_artifacts_live_beside_the_notes_and_have_fixed_descriptions() {
    assert_eq!(
        artifact_dir(&key()),
        PathBuf::from("review/acme/billing/418")
    );
    assert_eq!(
        artifact_key(&key(), "pr.md"),
        "review/acme/billing/418/pr.md"
    );
    assert_eq!(
        pr_description(&key()),
        "acme/billing#418: PR metadata and file list"
    );
    assert_eq!(
        threads_description(&key()),
        "acme/billing#418: review threads on GitHub"
    );
}
