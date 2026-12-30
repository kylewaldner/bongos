//! The work-ahead hook against its try directory, with a fake clock (`now` is a plain number).
//! The merge tests make their own repository in a unique temporary directory, whose `main` is
//! the base, `parent` the parent's branch and `child` the child's, checked out in a run worktree.
//! Git reads no user or system configuration and a home inside the temporary directory.

use std::path::{Path, PathBuf};
use std::process::Command;

use bongos_confine::safe_git::SafeGit;
use serde_json::json;
use tempfile::TempDir;

use super::*;

const TRY_ID: &str = "try-7";
const PRE_TOOL_USE: &str = r#"{"session_id":"8f1c2d3e-0000-4000-8000-000000000001","transcript_path":"/home/u/.claude/projects/p/8f1c2d3e.jsonl","cwd":"/work/runs/child","permission_mode":"default","hook_event_name":"PreToolUse","tool_name":"Bash","tool_input":{"command":"ls"},"tool_use_id":"toolu_01"}"#;
const STOP: &str = r#"{"session_id":"8f1c2d3e-0000-4000-8000-000000000001","transcript_path":"/home/u/.claude/projects/p/8f1c2d3e.jsonl","cwd":"/work/runs/child","permission_mode":"default","hook_event_name":"Stop","stop_hook_active":false}"#;
const STOP_ACTIVE: &str = r#"{"session_id":"8f1c2d3e-0000-4000-8000-000000000001","cwd":"/work/runs/child","hook_event_name":"Stop","stop_hook_active":true}"#;

struct Fixture {
    temp: TempDir,
    repo: PathBuf,
    tree: PathBuf,
    try_dir: PathBuf,
}

impl Fixture {
    /// A repository whose `main` holds `a.txt`; `parent` and `child` start at `main`'s commit,
    /// and `child` is checked out in the run worktree `run`. The try directory is empty.
    fn new() -> Self {
        let temp = tempfile::tempdir().expect("temporary directory");
        let repo = temp.path().join("repo");
        let tree = temp.path().join("run");
        let try_dir = temp.path().join("tries").join(TRY_ID);
        std::fs::create_dir_all(&repo).unwrap();
        std::fs::create_dir_all(&try_dir).unwrap();
        let fixture = Self {
            temp,
            repo,
            tree,
            try_dir,
        };
        fixture.git(&fixture.repo, &["init", "--quiet", "-b", "main"]);
        fixture.commit_file(&fixture.repo, "a.txt", "a\n", "base");
        fixture.git(&fixture.repo, &["branch", "parent"]);
        fixture.git(&fixture.repo, &["branch", "child"]);
        fixture.git(
            &fixture.repo,
            &[
                "worktree",
                "add",
                "--quiet",
                fixture.tree.to_str().unwrap(),
                "child",
            ],
        );
        fixture
    }

    /// An empty try directory, with no repository.
    fn bare() -> (TempDir, PathBuf) {
        let temp = tempfile::tempdir().expect("temporary directory");
        let try_dir = temp.path().join(TRY_ID);
        std::fs::create_dir_all(&try_dir).unwrap();
        (temp, try_dir)
    }

    fn envs(&self) -> [(&'static str, PathBuf); 6] {
        let home = self.temp.path().to_path_buf();
        [
            ("GIT_CONFIG_GLOBAL", PathBuf::from("/dev/null")),
            ("GIT_CONFIG_NOSYSTEM", PathBuf::from("1")),
            ("HOME", home.clone()),
            ("XDG_CONFIG_HOME", home.join(".config")),
            ("GIT_AUTHOR_DATE", PathBuf::from("2000-01-01T00:00:00Z")),
            ("GIT_COMMITTER_DATE", PathBuf::from("2000-01-01T00:00:00Z")),
        ]
    }

    /// The git the hook merges with: isolated like [`Fixture::git`], with an identity.
    fn safe_git(&self) -> SafeGit {
        let mut git = SafeGit::without_work_tree(self.repo.join(".git"));
        for (key, value) in self.envs() {
            git = git.env(key, value);
        }
        for (key, value) in [
            ("GIT_AUTHOR_NAME", "Test"),
            ("GIT_AUTHOR_EMAIL", "test@example.com"),
            ("GIT_COMMITTER_NAME", "Test"),
            ("GIT_COMMITTER_EMAIL", "test@example.com"),
        ] {
            git = git.env(key, value);
        }
        git
    }

    /// Runs git in `dir` and returns its trimmed output; it must succeed.
    // Blocking is fine here: the fixtures are made before, or between, the steps of a test.
    #[allow(clippy::disallowed_methods)]
    fn git(&self, dir: &Path, args: &[&str]) -> String {
        let output = Command::new("git")
            .current_dir(dir)
            .envs(self.envs())
            .args(["-c", "user.name=Test", "-c", "user.email=test@example.com"])
            .args(args)
            .output()
            .expect("git runs");
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn commit_file(&self, dir: &Path, name: &str, contents: &str, message: &str) -> String {
        std::fs::write(dir.join(name), contents).unwrap();
        self.git(dir, &["add", name]);
        self.git(dir, &["commit", "--quiet", "-m", message]);
        self.git(dir, &["rev-parse", "HEAD"])
    }

    /// Commits `name` on `parent` without checking it out in the run worktree.
    fn commit_on_parent(&self, name: &str, contents: &str) -> String {
        let scratch = self.temp.path().join("scratch-parent");
        self.git(
            &self.repo,
            &[
                "worktree",
                "add",
                "--quiet",
                scratch.to_str().unwrap(),
                "parent",
            ],
        );
        let tip = self.commit_file(&scratch, name, contents, &format!("parent: {name}"));
        self.git(
            &self.repo,
            &["worktree", "remove", "--force", scratch.to_str().unwrap()],
        );
        tip
    }

    fn head(&self) -> String {
        self.git(&self.tree, &["rev-parse", "HEAD"])
    }

    fn parents(&self, commit: &str) -> usize {
        self.git(&self.repo, &["rev-list", "--parents", "-n", "1", commit])
            .split_whitespace()
            .count()
            - 1
    }

    /// The run worktree's own git directory.
    fn tree_git_dir(&self) -> PathBuf {
        self.repo.join(".git").join("worktrees").join("run")
    }

    fn marker(&self, try_id: &str, parent_tip: &str, since: u64) -> Marker {
        Marker {
            try_id: try_id.to_string(),
            n: 1,
            repository: self.repo.clone(),
            worktree: self.tree.clone(),
            child_branch: "child".to_string(),
            parent_branch: "parent".to_string(),
            parent_tip: parent_tip.to_string(),
            since,
        }
    }

    fn answer(&self, input: &str, now: u64) -> (HookOutput, Vec<u32>) {
        answer(
            &self.try_dir,
            input,
            now,
            DEFAULT_SAFE_POINT_WAIT_SECONDS,
            &self.safe_git(),
        )
    }

    /// Answers and marks what was told, as the hook mode does.
    fn hook(&self, input: &str, now: u64) -> HookOutput {
        let (output, told) = self.answer(input, now);
        mark_delivered(&self.try_dir, &told, now);
        output
    }
}

fn notice(n: u32) -> Notice {
    Notice {
        n,
        parent: "t-parent".to_string(),
        parent_branch: "parent".to_string(),
        commits: vec!["add the parser".to_string()],
        files: vec!["src/parser.rs".to_string()],
        findings: Some("one nit in the parser".to_string()),
        conflicts: vec!["src/lib.rs".to_string()],
    }
}

fn write_notice(try_dir: &Path, notice: &Notice) {
    let dir = try_dir.join(NOTICES_DIR);
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join(format!("{}.json", notice.n)),
        serde_json::to_string(notice).unwrap(),
    )
    .unwrap();
}

fn write_marker(try_dir: &Path, marker: &Marker) {
    std::fs::write(
        try_dir.join(MARKER_FILE),
        serde_json::to_string(marker).unwrap(),
    )
    .unwrap();
}

fn read_record(try_dir: &Path, n: u32) -> MergedRecord {
    let path = try_dir.join(MERGED_DIR).join(format!("{n}.json"));
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

fn stop_reason(output: &HookOutput) -> String {
    let value: serde_json::Value = serde_json::from_str(&output.stdout).unwrap();
    assert_eq!(value["decision"], "block", "{}", output.stdout);
    assert_eq!(value.as_object().unwrap().len(), 2, "{}", output.stdout);
    value["reason"].as_str().unwrap().to_string()
}

fn files_under(dir: &Path) -> Vec<PathBuf> {
    let mut files: Vec<PathBuf> = std::fs::read_dir(dir)
        .unwrap()
        .map(|entry| entry.unwrap().path())
        .collect();
    files.sort();
    files
}

#[test]
fn the_files_round_trip_through_json() {
    let full = notice(2);
    let bare = Notice {
        n: 1,
        parent: "t-parent".to_string(),
        parent_branch: "parent".to_string(),
        ..Notice::default()
    };
    assert_eq!(
        serde_json::to_string(&bare).unwrap(),
        r#"{"n":1,"parent":"t-parent","parent_branch":"parent"}"#
    );
    for notice in [full, bare] {
        let line = serde_json::to_string(&notice).unwrap();
        assert_eq!(serde_json::from_str::<Notice>(&line).unwrap(), notice);
    }
    let marker = Marker {
        try_id: TRY_ID.to_string(),
        n: 3,
        repository: PathBuf::from("/work/repo"),
        worktree: PathBuf::from("/work/runs/child"),
        child_branch: "child".to_string(),
        parent_branch: "parent".to_string(),
        parent_tip: "abc123".to_string(),
        since: 1_000,
    };
    let line = serde_json::to_string(&marker).unwrap();
    assert_eq!(serde_json::from_str::<Marker>(&line).unwrap(), marker);
    let records = [
        MergedRecord {
            n: 3,
            parent: "t-parent".to_string(),
            commits: 2,
            files: vec!["a.txt".to_string()],
            merged_at: 1_030,
            ..MergedRecord::default()
        },
        MergedRecord {
            n: 4,
            parent: "t-parent".to_string(),
            conflicts: vec!["a.txt".to_string()],
            delayed: Some("uncommitted edits to a.txt".to_string()),
            merged_at: 1_031,
            ..MergedRecord::default()
        },
    ];
    for record in records {
        let line = serde_json::to_string(&record).unwrap();
        assert_eq!(serde_json::from_str::<MergedRecord>(&line).unwrap(), record);
    }
}

#[test]
fn a_recorded_pre_tool_use_payload_gets_the_notice_as_additional_context() {
    let (_temp, try_dir) = Fixture::bare();
    write_notice(&try_dir, &notice(1));
    let (output, told) = answer(&try_dir, PRE_TOOL_USE, 1_000, 30, &hook_git());
    let context = "Work-ahead notice 1: the parent task t-parent (branch parent) has new work.\n\
                   Its new commits:\n\
                   - add the parser\n\
                   Changed files: src/parser.rs\n\
                   Findings: one nit in the parser\n\
                   Conflicted paths: src/lib.rs (resolve keeping the parent's change, then commit)";
    let expected = serde_json::to_string(&json!({
        "hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "additionalContext": context,
        }
    }))
    .unwrap();
    // The exact shape, keys in this order.
    assert!(expected.starts_with(r#"{"hookSpecificOutput":{"#));
    assert_eq!(
        output.stdout,
        format!(
            r#"{{"hookSpecificOutput":{{"hookEventName":"PreToolUse","additionalContext":{}}}}}"#,
            serde_json::to_string(context).unwrap()
        )
    );
    assert_eq!(
        serde_json::from_str::<serde_json::Value>(&output.stdout).unwrap(),
        serde_json::from_str::<serde_json::Value>(&expected).unwrap()
    );
    assert_eq!(output.code, 0);
    assert!(output.stderr.is_empty());
    assert_eq!(told, vec![1]);
    // Answering marks nothing: the caller does once the answer is out.
    assert!(!try_dir.join(NOTICES_DIR).join("1.delivered").exists());
}

#[test]
fn pre_tool_use_never_merges_and_asks_for_a_safe_point_only_after_the_wait() {
    let fixture = Fixture::new();
    let tip = fixture.commit_on_parent("p.txt", "p\n");
    let head = fixture.head();
    write_marker(&fixture.try_dir, &fixture.marker(TRY_ID, &tip, 1_000));

    let (before, told) = fixture.answer(PRE_TOOL_USE, 1_029);
    assert_eq!(before, HookOutput::default());
    assert!(told.is_empty());

    let (after, _) = fixture.answer(PRE_TOOL_USE, 1_030);
    let value: serde_json::Value = serde_json::from_str(&after.stdout).unwrap();
    let context = value["hookSpecificOutput"]["additionalContext"]
        .as_str()
        .unwrap();
    assert!(
        context.contains("commit your work and end your turn"),
        "{context}"
    );
    assert_eq!(after.code, 0);

    assert_eq!(fixture.head(), head);
    assert_eq!(fixture.git(&fixture.repo, &["rev-parse", "child"]), head);
    assert!(fixture.try_dir.join(MARKER_FILE).is_file());
    assert!(!fixture.try_dir.join(MERGED_DIR).exists());
}

#[test]
fn stop_with_a_marker_merges_in_the_tree_and_a_second_stop_answers_nothing() {
    let fixture = Fixture::new();
    fixture.commit_file(&fixture.tree, "c.txt", "c\n", "child: c.txt");
    let tip = fixture.commit_on_parent("p.txt", "p\n");
    write_notice(&fixture.try_dir, &notice(1));
    write_marker(&fixture.try_dir, &fixture.marker(TRY_ID, &tip, 1_000));

    let output = fixture.hook(STOP, 1_010);
    let reason = stop_reason(&output);
    assert!(reason.contains("t-parent"), "{reason}");
    assert!(reason.contains("merged into your branch"), "{reason}");
    assert_eq!(output.code, 0);

    let head = fixture.head();
    assert_eq!(fixture.parents(&head), 2);
    assert!(fixture.tree.join("p.txt").is_file());
    assert_eq!(
        read_record(&fixture.try_dir, 1),
        MergedRecord {
            n: 1,
            parent: "t-parent".to_string(),
            commits: 1,
            files: vec!["p.txt".to_string()],
            merged_at: 1_010,
            ..MergedRecord::default()
        }
    );
    assert!(!fixture.try_dir.join(MARKER_FILE).exists());
    assert_eq!(
        std::fs::read_to_string(fixture.try_dir.join(NOTICES_DIR).join("1.delivered")).unwrap(),
        "1010"
    );

    assert_eq!(fixture.hook(STOP_ACTIVE, 1_011), HookOutput::default());
    assert_eq!(fixture.head(), head);
}

#[test]
fn a_conflicting_stop_merge_stays_in_the_tree_and_names_the_paths() {
    let fixture = Fixture::new();
    fixture.commit_file(&fixture.tree, "a.txt", "child\n", "child: a.txt");
    let tip = fixture.commit_on_parent("a.txt", "parent\n");
    write_marker(&fixture.try_dir, &fixture.marker(TRY_ID, &tip, 1_000));

    let reason = stop_reason(&fixture.hook(STOP, 1_010));
    assert!(reason.contains("conflicted on: a.txt"), "{reason}");
    assert!(reason.contains(CONFLICT_ADVICE), "{reason}");
    assert!(fixture.tree_git_dir().join("MERGE_HEAD").is_file());
    assert_eq!(
        read_record(&fixture.try_dir, 1).conflicts,
        vec!["a.txt".to_string()]
    );
    assert!(!fixture.try_dir.join(MARKER_FILE).exists());
}

#[test]
fn a_delivered_notice_is_not_told_again() {
    let (_temp, try_dir) = Fixture::bare();
    write_notice(&try_dir, &notice(1));
    let (first, told) = answer(&try_dir, PRE_TOOL_USE, 1_000, 30, &hook_git());
    assert!(!first.stdout.is_empty());
    mark_delivered(&try_dir, &told, 1_000);
    let (second, told) = answer(&try_dir, PRE_TOOL_USE, 1_001, 30, &hook_git());
    assert_eq!(second, HookOutput::default());
    assert!(told.is_empty());
    let (stop, _) = answer(&try_dir, STOP, 1_002, 30, &hook_git());
    assert_eq!(stop, HookOutput::default());

    // A newer notice is told alone.
    write_notice(&try_dir, &notice(2));
    let (third, told) = answer(&try_dir, PRE_TOOL_USE, 1_003, 30, &hook_git());
    assert!(third.stdout.contains("notice 2"), "{}", third.stdout);
    assert!(!third.stdout.contains("notice 1"), "{}", third.stdout);
    assert_eq!(told, vec![2]);
}

#[test]
fn a_stop_with_notices_and_no_marker_blocks_once() {
    let (_temp, try_dir) = Fixture::bare();
    write_notice(&try_dir, &notice(2));
    write_notice(&try_dir, &notice(1));
    let (output, told) = answer(&try_dir, STOP, 1_000, 30, &hook_git());
    let reason = stop_reason(&output);
    assert!(
        reason.find("notice 1").unwrap() < reason.find("notice 2").unwrap(),
        "{reason}"
    );
    assert_eq!(told, vec![1, 2]);
    mark_delivered(&try_dir, &told, 1_000);
    let (again, _) = answer(&try_dir, STOP_ACTIVE, 1_001, 30, &hook_git());
    assert_eq!(again, HookOutput::default());
}

#[test]
fn a_marker_of_a_dead_try_is_ignored() {
    let fixture = Fixture::new();
    let tip = fixture.commit_on_parent("p.txt", "p\n");
    let head = fixture.head();
    write_marker(&fixture.try_dir, &fixture.marker("try-6", &tip, 1_000));

    assert_eq!(fixture.hook(STOP, 1_100), HookOutput::default());
    assert_eq!(fixture.hook(PRE_TOOL_USE, 1_100), HookOutput::default());
    assert_eq!(fixture.head(), head);
    assert!(!fixture.try_dir.join(MERGED_DIR).exists());

    // Garbage in the marker is ignored the same way.
    std::fs::write(fixture.try_dir.join(MARKER_FILE), "not json").unwrap();
    assert_eq!(fixture.hook(STOP, 1_200), HookOutput::default());
    assert_eq!(fixture.head(), head);
}

#[test]
fn an_empty_try_answers_nothing_and_writes_nothing() {
    let (_temp, try_dir) = Fixture::bare();
    for input in [
        PRE_TOOL_USE,
        STOP,
        STOP_ACTIVE,
        "",
        "{not json",
        r#"{"hook_event_name":"PostToolUse"}"#,
    ] {
        let (output, told) = answer(&try_dir, input, 1_000, 30, &hook_git());
        assert_eq!(output, HookOutput::default(), "{input}");
        assert!(told.is_empty());
        mark_delivered(&try_dir, &told, 1_000);
    }
    assert!(files_under(&try_dir).is_empty());
    assert_eq!(prompt_prefix(&try_dir, 1_000), None);
}

#[test]
fn a_leftover_index_lock_delays_the_merge_and_keeps_the_marker() {
    let fixture = Fixture::new();
    let tip = fixture.commit_on_parent("p.txt", "p\n");
    let head = fixture.head();
    write_marker(&fixture.try_dir, &fixture.marker(TRY_ID, &tip, 1_000));
    std::fs::write(fixture.tree_git_dir().join("index.lock"), "").unwrap();

    let reason = stop_reason(&fixture.hook(STOP, 1_010));
    assert!(reason.contains("waits"), "{reason}");
    let record = read_record(&fixture.try_dir, 1);
    assert!(
        record.delayed.as_deref().is_some_and(|delay| {
            delay.contains("index.lock") && delay.contains("may be stale after an interrupted")
        }),
        "{record:?}"
    );
    assert_eq!(record.commits, 0);
    assert!(fixture.try_dir.join(MARKER_FILE).is_file());
    assert_eq!(fixture.head(), head);
}

#[test]
fn a_stop_already_blocked_this_turn_is_allowed_when_only_a_delayed_merge_is_left() {
    let fixture = Fixture::new();
    let tip = fixture.commit_on_parent("p.txt", "p\n");
    write_marker(&fixture.try_dir, &fixture.marker(TRY_ID, &tip, 1_000));
    std::fs::write(fixture.tree_git_dir().join("index.lock"), "").unwrap();

    let (output, told) = fixture.answer(STOP_ACTIVE, 1_010);
    assert_eq!(output, HookOutput::default());
    assert!(told.is_empty());
    assert!(read_record(&fixture.try_dir, 1).delayed.is_some());
    assert!(fixture.try_dir.join(MARKER_FILE).is_file());

    // Once the lock is gone, the next stop merges and blocks to tell it.
    std::fs::remove_file(fixture.tree_git_dir().join("index.lock")).unwrap();
    let reason = stop_reason(&fixture.hook(STOP_ACTIVE, 1_020));
    assert!(reason.contains("merged into your branch"), "{reason}");
    assert!(!fixture.try_dir.join(MARKER_FILE).exists());
}

#[test]
fn the_prompt_prefix_tells_what_the_hook_did_not_and_marks_nothing() {
    let (_temp, try_dir) = Fixture::bare();
    write_notice(&try_dir, &notice(1));
    let record = MergedRecord {
        n: 1,
        parent: "t-parent".to_string(),
        commits: 2,
        files: vec!["p.txt".to_string()],
        merged_at: 1_000,
        ..MergedRecord::default()
    };
    write_atomically(
        &try_dir.join(MERGED_DIR),
        "1.json",
        &serde_json::to_vec(&record).unwrap(),
    )
    .unwrap();
    let up_to_date = MergedRecord {
        n: 2,
        parent: "t-parent".to_string(),
        merged_at: 1_001,
        ..MergedRecord::default()
    };
    write_atomically(
        &try_dir.join(MERGED_DIR),
        "2.json",
        &serde_json::to_vec(&up_to_date).unwrap(),
    )
    .unwrap();

    let prefix = prompt_prefix(&try_dir, 1_002).unwrap();
    assert!(
        prefix.text.contains("Work-ahead notice 1"),
        "{}",
        prefix.text
    );
    assert!(prefix.text.contains("2 new commits"), "{}", prefix.text);
    assert_eq!(prefix.numbers, vec![1]);
    assert_eq!(prompt_prefix(&try_dir, 1_003), Some(prefix.clone()));

    mark_prompt_told(&try_dir, &prefix.numbers, 1_004);
    assert_eq!(prompt_prefix(&try_dir, 1_005), None);
    assert_eq!(
        std::fs::read_to_string(try_dir.join(MERGED_DIR).join("1.told")).unwrap(),
        "1004"
    );
}

#[test]
fn a_merge_not_told_before_a_crash_is_told_at_the_next_stop() {
    let fixture = Fixture::new();
    let tip = fixture.commit_on_parent("p.txt", "p\n");
    let marker = fixture.marker(TRY_ID, &tip, 1_000);
    write_marker(&fixture.try_dir, &marker);

    // The hook merged and recorded, then stopped before its answer was out and before the
    // marker was removed.
    let (_lost, _) = fixture.answer(STOP, 1_010);
    let merged = read_record(&fixture.try_dir, 1);
    assert_eq!(merged.commits, 1);
    write_marker(&fixture.try_dir, &marker);
    let head = fixture.head();

    let reason = stop_reason(&fixture.hook(STOP, 1_020));
    assert!(reason.contains("merged into your branch"), "{reason}");
    assert_eq!(read_record(&fixture.try_dir, 1), merged);
    assert!(!fixture.try_dir.join(MARKER_FILE).exists());
    assert_eq!(fixture.head(), head);

    assert_eq!(fixture.hook(STOP, 1_030), HookOutput::default());
    assert_eq!(read_record(&fixture.try_dir, 1), merged);
}

#[test]
fn an_untold_merge_is_kept_when_a_leftover_index_lock_delays_the_next_check() {
    let fixture = Fixture::new();
    let tip = fixture.commit_on_parent("p.txt", "p\n");
    let marker = fixture.marker(TRY_ID, &tip, 1_000);
    write_marker(&fixture.try_dir, &marker);

    // The hook merged and recorded, then stopped before its answer was out; a git command
    // interrupted meanwhile left its lock behind.
    let (_lost, _) = fixture.answer(STOP, 1_010);
    let merged = read_record(&fixture.try_dir, 1);
    assert_eq!(merged.commits, 1);
    write_marker(&fixture.try_dir, &marker);
    std::fs::write(fixture.tree_git_dir().join("index.lock"), "").unwrap();
    let head = fixture.head();

    let reason = stop_reason(&fixture.hook(STOP, 1_020));
    assert!(reason.contains("merged into your branch"), "{reason}");
    assert!(!reason.contains("waits"), "{reason}");
    assert_eq!(read_record(&fixture.try_dir, 1), merged);
    assert_eq!(read_marker(&fixture.try_dir), Some(marker));
    assert_eq!(fixture.head(), head);

    // Told once: the stop that follows in the same turn is allowed, and once the lock is gone
    // the merge is up to date and nothing is told again.
    assert_eq!(fixture.hook(STOP_ACTIVE, 1_030), HookOutput::default());
    std::fs::remove_file(fixture.tree_git_dir().join("index.lock")).unwrap();
    assert_eq!(fixture.hook(STOP, 1_040), HookOutput::default());
    assert!(!fixture.try_dir.join(MARKER_FILE).exists());
    assert_eq!(fixture.head(), head);
}

#[test]
fn an_untold_conflict_is_kept_while_its_merge_is_still_in_the_tree() {
    let fixture = Fixture::new();
    fixture.commit_file(&fixture.tree, "a.txt", "child\n", "child: a.txt");
    let tip = fixture.commit_on_parent("a.txt", "parent\n");
    let marker = fixture.marker(TRY_ID, &tip, 1_000);
    write_marker(&fixture.try_dir, &marker);

    let (_lost, _) = fixture.answer(STOP, 1_010);
    let conflicted = read_record(&fixture.try_dir, 1);
    assert_eq!(conflicted.conflicts, vec!["a.txt".to_string()]);
    assert!(fixture.tree_git_dir().join("MERGE_HEAD").is_file());
    write_marker(&fixture.try_dir, &marker);
    std::fs::write(fixture.tree_git_dir().join("index.lock"), "").unwrap();

    let reason = stop_reason(&fixture.hook(STOP, 1_020));
    assert!(reason.contains("conflicted on: a.txt"), "{reason}");
    assert!(!reason.contains("in progress"), "{reason}");
    assert_eq!(read_record(&fixture.try_dir, 1), conflicted);
    assert_eq!(read_marker(&fixture.try_dir), Some(marker));
    assert!(fixture.tree_git_dir().join("MERGE_HEAD").is_file());

    // Told once: the stop that follows in the same turn is allowed.
    assert_eq!(fixture.hook(STOP_ACTIVE, 1_030), HookOutput::default());
}

#[test]
fn an_unfinished_merge_in_the_tree_delays_a_new_marker() {
    let fixture = Fixture::new();
    fixture.commit_file(&fixture.tree, "a.txt", "child\n", "child: a.txt");
    let tip = fixture.commit_on_parent("a.txt", "parent\n");
    write_marker(&fixture.try_dir, &fixture.marker(TRY_ID, &tip, 1_000));
    let reason = stop_reason(&fixture.hook(STOP, 1_010));
    assert!(reason.contains("conflicted on: a.txt"), "{reason}");
    assert!(fixture.tree_git_dir().join("MERGE_HEAD").is_file());

    let newer = fixture.commit_on_parent("q.txt", "q\n");
    let second = Marker {
        n: 2,
        ..fixture.marker(TRY_ID, &newer, 1_020)
    };
    write_marker(&fixture.try_dir, &second);
    let reason = stop_reason(&fixture.hook(STOP, 1_030));
    assert!(reason.contains("a merge is in progress"), "{reason}");
    let record = read_record(&fixture.try_dir, 2);
    assert_eq!(
        record.delayed.as_deref(),
        Some("a merge is in progress in the tree; resolve and commit it first")
    );
    assert!(record.conflicts.is_empty());
    assert_eq!(read_marker(&fixture.try_dir), Some(second));
    assert!(fixture.tree_git_dir().join("MERGE_HEAD").is_file());
    assert!(!fixture.tree.join("q.txt").exists());

    // Once the agent concludes the merge, the next stop merges the new tip.
    std::fs::write(fixture.tree.join("a.txt"), "parent\n").unwrap();
    fixture.git(&fixture.tree, &["add", "a.txt"]);
    fixture.git(&fixture.tree, &["commit", "--quiet", "--no-edit"]);
    let reason = stop_reason(&fixture.hook(STOP, 1_040));
    assert!(reason.contains("merged into your branch"), "{reason}");
    assert!(fixture.tree.join("q.txt").is_file());
    assert!(!fixture.try_dir.join(MARKER_FILE).exists());
}

#[test]
fn an_uncommitted_edit_to_a_file_the_merge_changes_delays_it() {
    let fixture = Fixture::new();
    let tip = fixture.commit_on_parent("a.txt", "parent\n");
    let head = fixture.head();
    write_marker(&fixture.try_dir, &fixture.marker(TRY_ID, &tip, 1_000));
    std::fs::write(fixture.tree.join("a.txt"), "dirty\n").unwrap();

    let reason = stop_reason(&fixture.hook(STOP, 1_010));
    assert!(reason.contains("uncommitted edits to a.txt"), "{reason}");
    assert_eq!(
        read_record(&fixture.try_dir, 1).delayed.as_deref(),
        Some("uncommitted edits to a.txt")
    );
    assert!(fixture.try_dir.join(MARKER_FILE).is_file());
    assert_eq!(fixture.head(), head);
    assert_eq!(
        std::fs::read_to_string(fixture.tree.join("a.txt")).unwrap(),
        "dirty\n"
    );
}

#[test]
fn a_marker_changed_meanwhile_is_kept() {
    let (_temp, try_dir) = Fixture::bare();
    let first = Marker {
        try_id: TRY_ID.to_string(),
        n: 1,
        parent_tip: "abc123".to_string(),
        ..Marker::default()
    };
    let second = Marker {
        n: 2,
        parent_tip: "def456".to_string(),
        ..first.clone()
    };
    write_marker(&try_dir, &second);
    remove_marker_if_unchanged(&try_dir, &first);
    assert_eq!(read_marker(&try_dir), Some(second.clone()));
    remove_marker_if_unchanged(&try_dir, &second);
    assert!(!try_dir.join(MARKER_FILE).exists());
}

#[test]
fn a_failing_git_call_delays_the_merge_and_keeps_the_marker() {
    let fixture = Fixture::new();
    let tip = fixture.commit_on_parent("p.txt", "p\n");
    fixture.git(&fixture.tree, &["switch", "--quiet", "-c", "elsewhere"]);
    write_marker(&fixture.try_dir, &fixture.marker(TRY_ID, &tip, 1_000));

    let reason = stop_reason(&fixture.hook(STOP, 1_010));
    assert!(reason.contains("waits"), "{reason}");
    let delayed = read_record(&fixture.try_dir, 1).delayed.unwrap();
    assert!(delayed.contains("not the child branch child"), "{delayed}");
    assert!(fixture.try_dir.join(MARKER_FILE).is_file());
    assert!(!fixture.tree.join("p.txt").exists());

    // A worktree that is gone is the same.
    let missing = Marker {
        worktree: fixture.temp.path().join("gone"),
        ..fixture.marker(TRY_ID, &tip, 1_000)
    };
    write_marker(&fixture.try_dir, &missing);
    stop_reason(&fixture.hook(STOP, 1_020));
    let record = read_record(&fixture.try_dir, 1);
    assert!(record.delayed.is_some(), "{record:?}");
    assert_eq!(record.commits, 0);
    assert_eq!(read_marker(&fixture.try_dir), Some(missing));
}

#[test]
fn a_missing_or_relative_try_dir_argument_is_refused() {
    assert_eq!(try_dir_argument(None), None);
    assert_eq!(try_dir_argument(Some(OsString::new())), None);
    assert_eq!(try_dir_argument(Some(OsString::from("tries/try-7"))), None);
    assert_eq!(
        try_dir_argument(Some(OsString::from("/work/tries/try-7"))),
        Some(PathBuf::from("/work/tries/try-7"))
    );
}
