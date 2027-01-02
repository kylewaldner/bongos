use std::collections::BTreeMap;
use std::sync::Arc;

use bongos_confine::{HostGit, TreeAccess, TreeGit};
use bongos_project_repo_model::documents::{DocumentFolder, DocumentPath, TaskFolder};
use bongos_workflow_model::template::{Scope, render};
use bongos_workflow_model::{FailureReason, NodeKey};

use crate::agent_confinement::{AgentJob, CONFINEMENT_LOG, prepare};
use crate::present::documents_view::*;
use crate::project_writes::{DocumentReceipt, DocumentsSource, FolderFile};

/// A source over folders held in memory; `fail` makes every read fail.
#[derive(Default)]
struct FakeSource {
    commit: String,
    folders: BTreeMap<String, Vec<(String, String)>>,
    fail: Option<String>,
}

impl DocumentsSource for FakeSource {
    fn main_commit(&self) -> Result<String, String> {
        match &self.fail {
            Some(message) if self.commit.is_empty() => Err(message.clone()),
            _ => Ok(self.commit.clone()),
        }
    }

    fn read_folder(&self, _commit: &str, folder: &TaskFolder) -> Result<Vec<FolderFile>, String> {
        if let Some(message) = &self.fail {
            return Err(message.clone());
        }
        Ok(self
            .folders
            .get(folder.as_str())
            .map(|files| {
                files
                    .iter()
                    .map(|(rel, text)| FolderFile {
                        rel: rel.clone(),
                        content: text.clone().into_bytes(),
                    })
                    .collect()
            })
            .unwrap_or_default())
    }
}

/// Removes the view when a test ends, so no read-only directory is left in the temp directory.
struct Unlock(std::path::PathBuf);

impl Drop for Unlock {
    fn drop(&mut self) {
        remove_view(&self.0);
    }
}

fn folder(name: &str) -> TaskFolder {
    TaskFolder::new(name).expect("a task folder")
}

fn scope_text(scope: &Scope, text: &str) -> String {
    render(text, scope).expect("renders")
}

#[test]
fn an_empty_state_gives_an_empty_view_with_its_variables() {
    let dir = tempfile::tempdir().unwrap();
    let source = FakeSource {
        commit: "c1".into(),
        ..Default::default()
    };
    let _unlock = Unlock(dir.path().to_path_buf());
    let view = materialize(dir.path(), &[], &source, &folder("tasks/a/tasks/b"), false).unwrap();
    assert_eq!(view.view().commit, "c1");
    assert!(view.task_dir().is_dir());
    assert!(view.group_dir().unwrap().is_dir());
    assert_eq!(std::fs::read_dir(view.task_dir()).unwrap().count(), 0);
    let mut scope = Scope::new();
    view.add_to_scope(&mut scope);
    assert_eq!(
        scope_text(&scope, "{{documents.task_path}}"),
        "definitions/tasks/a/tasks/b/documents"
    );
    assert_eq!(
        scope_text(&scope, "{{documents.group_path}}"),
        "definitions/tasks/a/documents"
    );
    assert_eq!(
        scope_text(&scope, "{{documents.task}}"),
        view.task_dir().to_string_lossy()
    );
}

#[test]
fn a_task_with_no_group_has_an_empty_group_variable() {
    let dir = tempfile::tempdir().unwrap();
    let mut source = FakeSource {
        commit: "c1".into(),
        ..Default::default()
    };
    source.folders.insert(
        "tasks/a".into(),
        vec![("notes/one.md".into(), "one".into())],
    );
    let _unlock = Unlock(dir.path().to_path_buf());
    let view = materialize(dir.path(), &[], &source, &folder("tasks/a"), false).unwrap();
    assert_eq!(view.group_dir(), None);
    assert_eq!(view.read_roots(), vec![view.task_dir()]);
    let mut scope = Scope::new();
    view.add_to_scope(&mut scope);
    assert_eq!(scope_text(&scope, "[{{documents.group}}]"), "[]");
    assert_eq!(scope_text(&scope, "[{{documents.group_path}}]"), "[]");
    assert_eq!(
        std::fs::read_to_string(view.task_dir().join("notes/one.md")).unwrap(),
        "one"
    );
    // The same view is found again from the run directory.
    assert_eq!(MaterializedView::load(dir.path()), Some(view));
}

#[test]
fn a_failed_read_fails_the_start_and_leaves_no_view() {
    let dir = tempfile::tempdir().unwrap();
    let source = FakeSource {
        commit: "c1".into(),
        fail: Some("connection reset".into()),
        ..Default::default()
    };
    let failure = materialize(dir.path(), &[], &source, &folder("tasks/a"), true)
        .expect_err("the read fails");
    assert_eq!(failure.reason, FailureReason::WorktreeUnavailable);
    assert!(
        failure.detail.contains("connection reset"),
        "{}",
        failure.detail
    );
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0);
    assert_eq!(MaterializedView::load(dir.path()), None);
}

#[test]
fn view_files_are_read_only_and_never_inside_a_worktree() {
    let root = tempfile::tempdir().unwrap();
    let worktree = root.path().join("worktree");
    let run_dir = root.path().join("runs/run-1");
    std::fs::create_dir_all(&worktree).unwrap();
    std::fs::create_dir_all(&run_dir).unwrap();
    let mut source = FakeSource {
        commit: "c1".into(),
        ..Default::default()
    };
    source
        .folders
        .insert("tasks/a".into(), vec![("deep/x.md".into(), "x".into())]);
    let _unlock = Unlock(run_dir.clone());
    let view = materialize(
        &run_dir,
        std::slice::from_ref(&worktree),
        &source,
        &folder("tasks/a"),
        true,
    )
    .unwrap();
    let file = view.task_dir().join("deep/x.md");
    assert!(std::fs::metadata(&file).unwrap().permissions().readonly());
    assert!(std::fs::write(&file, "y").is_err() || is_root());
    assert!(!view.task_dir().starts_with(&worktree));
    // A run directory inside a worktree is refused.
    let inside = worktree.join("state");
    std::fs::create_dir_all(&inside).unwrap();
    let refused = materialize(
        &inside,
        std::slice::from_ref(&worktree),
        &source,
        &folder("tasks/a"),
        true,
    )
    .expect_err("inside a worktree");
    assert!(refused.detail.contains("inside the worktree"));
    assert!(!inside.join("documents").exists());
}

// A run whose start waits for its preflight has no tree yet (an empty path): its view is built,
// not refused as inside that tree.
#[test]
fn a_tree_not_made_yet_does_not_refuse_the_view() {
    let dir = tempfile::tempdir().unwrap();
    let run_dir = dir.path().join("runs").join("r1");
    std::fs::create_dir_all(&run_dir).unwrap();
    let _unlock = Unlock(run_dir.clone());
    let mut source = FakeSource {
        commit: "c1".into(),
        ..Default::default()
    };
    source
        .folders
        .insert("tasks/a".into(), vec![("notes.md".into(), "x".into())]);
    let view = materialize(
        &run_dir,
        &[std::path::PathBuf::new()],
        &source,
        &folder("tasks/a"),
        false,
    )
    .expect("a pending tree is no tree");
    assert!(view.task_dir().join("notes.md").is_file());
}

fn is_root() -> bool {
    // SAFETY: geteuid has no preconditions and cannot fail.
    unsafe { libc::geteuid() == 0 }
}

#[test]
fn the_view_is_a_read_root_that_agent_confinement_never_makes_writable() {
    let root = tempfile::tempdir().unwrap();
    let run_dir = root.path().join("runs/run-1");
    let worktree = root.path().join("worktree");
    let try_dir = root.path().join("try");
    for dir in [&run_dir, &worktree, &try_dir] {
        std::fs::create_dir_all(dir).unwrap();
    }
    let source = FakeSource {
        commit: "c1".into(),
        ..Default::default()
    };
    let _unlock = Unlock(run_dir.clone());
    let view = materialize(&run_dir, &[], &source, &folder("tasks/a"), true).unwrap();
    let mut job = AgentJob {
        scratch: root.path().join("scratch"),
        declared_dirs: Vec::new(),
        tree_access: TreeAccess::Writable,
        tree_git: TreeGit::None,
        host_git: HostGit::default(),
        state_paths: Vec::new(),
        read_roots: run_read_roots(&run_dir),
    };
    assert_eq!(job.read_roots, view.read_roots());
    let probe: crate::runner_program::SandboxProbe = Arc::new(|_, _| Err("none".to_string()));
    let key = NodeKey::new("triage", 1);
    prepare(
        &job,
        &key,
        &worktree,
        &try_dir,
        &probe,
        "claude".into(),
        Vec::new(),
        BTreeMap::new(),
    )
    .map_err(|failure| failure.detail)
    .expect("prepared");
    let log = std::fs::read_to_string(try_dir.join(CONFINEMENT_LOG)).unwrap();
    let readable = log
        .lines()
        .find(|line| line.starts_with("readable: "))
        .expect("a readable line");
    assert!(readable.contains(&*view.task_dir().to_string_lossy()));
    let writable = log
        .lines()
        .find(|line| line.starts_with("writable: "))
        .unwrap();
    assert!(!writable.contains(&*view.task_dir().to_string_lossy()));

    // A read root inside a writable root is refused.
    job.declared_dirs = vec![run_dir];
    let refused = prepare(
        &job,
        &key,
        &worktree,
        &try_dir,
        &probe,
        "claude".into(),
        Vec::new(),
        BTreeMap::new(),
    )
    .map(|_| ())
    .expect_err("overlaps a writable root");
    assert_eq!(refused.reason, FailureReason::PermissionDenied);
    assert!(refused.detail.contains("documents view"));
    assert!(check_read_roots(&view.read_roots(), &[worktree]).is_ok());
}

#[test]
fn an_own_write_updates_the_view_file_and_the_recorded_commit() {
    let dir = tempfile::tempdir().unwrap();
    let mut source = FakeSource {
        commit: "c1".into(),
        ..Default::default()
    };
    source
        .folders
        .insert("tasks/a".into(), vec![("plan.md".into(), "old".into())]);
    let task = folder("tasks/a");
    let _unlock = Unlock(dir.path().to_path_buf());
    let mut view = materialize(dir.path(), &[], &source, &task, true).unwrap();
    let receipt = |commit: &str| DocumentReceipt {
        path: "x".into(),
        commit: commit.into(),
        replaced: true,
    };
    let plan = DocumentPath::parse(&task, "plan.md").unwrap();
    view.apply_write(DocumentFolder::Task, &plan, &receipt("c2"), b"new")
        .unwrap();
    let fresh = DocumentPath::parse(&task, "sub/fresh.md").unwrap();
    view.apply_write(DocumentFolder::Group, &fresh, &receipt("c3"), b"fresh")
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(view.task_dir().join("plan.md")).unwrap(),
        "new"
    );
    assert_eq!(
        std::fs::read_to_string(view.group_dir().unwrap().join("sub/fresh.md")).unwrap(),
        "fresh"
    );
    assert_eq!(view.view().commit, "c3");
    assert_eq!(
        MaterializedView::load(dir.path()).unwrap().view().commit,
        "c3"
    );
    assert!(
        std::fs::metadata(view.task_dir().join("plan.md"))
            .unwrap()
            .permissions()
            .readonly()
    );
    // A run with no group has nowhere to write a group document.
    let solo = tempfile::tempdir().unwrap();
    let _unlock_solo = Unlock(solo.path().to_path_buf());
    let mut view = materialize(solo.path(), &[], &source, &folder("tasks/a"), false).unwrap();
    assert!(
        view.apply_write(DocumentFolder::Group, &plan, &receipt("c4"), b"x")
            .is_err()
    );
}

#[test]
fn the_snapshot_guard_holds_the_view_and_every_document_the_run_wrote() {
    let root = tempfile::tempdir().unwrap();
    let run_dir = root.path().join("runs/run-1");
    std::fs::create_dir_all(&run_dir).unwrap();
    let source = FakeSource {
        commit: "c1".into(),
        ..Default::default()
    };
    let task = folder("tasks/a/tasks/b");
    let _unlock = Unlock(run_dir.clone());
    let mut view = materialize(&run_dir, &[], &source, &task, true).unwrap();
    assert!(snapshot_guard(&run_dir).written.is_empty());
    let receipt = DocumentReceipt {
        path: "x".into(),
        commit: "c2".into(),
        replaced: false,
    };
    let plan = DocumentPath::parse(&task, "plan.md").unwrap();
    for _ in 0..2 {
        view.apply_write(DocumentFolder::Task, &plan, &receipt, b"new")
            .unwrap();
    }
    let group = folder("tasks/a/tasks/b");
    let shared = DocumentPath::parse(&group, "notes/shared.md").unwrap();
    view.apply_write(DocumentFolder::Group, &shared, &receipt, b"shared")
        .unwrap();

    let guard = snapshot_guard(&run_dir);

    assert_eq!(guard.view_dir, Some(run_dir.join(VIEW_DIR)));
    assert_eq!(
        guard.written,
        vec![
            "definitions/tasks/a/tasks/b/documents/notes/shared.md".to_string(),
            "definitions/tasks/a/tasks/b/documents/plan.md".to_string(),
        ]
    );
    assert_eq!(
        MaterializedView::load(&run_dir).unwrap().written(),
        guard.written.iter().rev().cloned().collect::<Vec<_>>()
    );
    assert!(
        guard
            .refusal(
                root.path(),
                ["definitions/tasks/a/tasks/b/documents/plan.md"]
            )
            .is_some(),
        "a written document copied into a worktree is refused"
    );
}

#[test]
fn a_view_record_from_before_writes_were_recorded_loads_with_an_empty_snapshot_guard() {
    let dir = tempfile::tempdir().unwrap();
    std::fs::write(
        dir.path().join(VIEW_RECORD),
        r#"{"view":{"commit":"c1"},"task_path":"definitions/tasks/a/documents"}"#,
    )
    .unwrap();
    let view = MaterializedView::load(dir.path()).expect("an older record loads");
    assert!(view.written().is_empty());
    assert!(snapshot_guard(dir.path()).written.is_empty());
}

#[test]
fn a_source_listing_a_name_outside_the_folder_is_refused() {
    for name in ["../x", "/etc/x", "a/../../x"] {
        let dir = tempfile::tempdir().unwrap();
        let mut source = FakeSource {
            commit: "c1".into(),
            ..Default::default()
        };
        source
            .folders
            .insert("tasks/a".into(), vec![(name.into(), "x".into())]);
        let failure =
            materialize(dir.path(), &[], &source, &folder("tasks/a"), false).expect_err(name);
        assert_eq!(failure.reason, FailureReason::WorktreeUnavailable);
        assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 0, "{name}");
        assert!(!dir.path().parent().unwrap().join("x").exists());
    }
}

// What a hosted job shows of a view that could not be built names no document, task folder, run
// directory or worktree; the desktop text keeps them.
#[test]
fn a_hosted_view_failure_names_no_document_or_directory() {
    let dir = tempfile::tempdir().unwrap();
    let run_dir = dir.path().join("runs").join("r1");
    std::fs::create_dir_all(&run_dir).unwrap();
    let mut source = FakeSource {
        commit: "c1".into(),
        ..Default::default()
    };
    source.folders.insert(
        "tasks/billing".into(),
        vec![("../billing-secret-plan.md".into(), "x".into())],
    );
    let unreadable = materialize(&run_dir, &[], &source, &folder("tasks/billing"), false)
        .expect_err("a name outside the folder");
    assert!(
        unreadable.detail.contains("billing-secret-plan"),
        "{unreadable}"
    );
    let inside = materialize(
        &run_dir,
        &[dir.path().to_path_buf()],
        &source,
        &folder("tasks/billing"),
        false,
    )
    .expect_err("inside a worktree");
    assert!(
        inside.detail.contains(&dir.path().display().to_string()),
        "{inside}"
    );
    for (failure, said) in [
        (&unreadable, "the documents view could not be read"),
        (
            &inside,
            "the documents view would be inside a worktree of the run",
        ),
    ] {
        let shown = hosted_failure_text(failure);
        assert_eq!(shown, format!("{}: {said}", failure.reason));
        for private in ["billing", &dir.path().display().to_string()] {
            assert!(!shown.contains(private), "{private}: {shown}");
        }
    }
}

#[test]
fn removing_a_run_directory_removes_its_read_only_view_and_record() {
    let dir = tempfile::tempdir().unwrap();
    let run_dir = dir.path().join("run-1");
    std::fs::create_dir_all(&run_dir).unwrap();
    let _unlock = Unlock(run_dir.clone());
    let mut source = FakeSource {
        commit: "c1".into(),
        ..Default::default()
    };
    source
        .folders
        .insert("tasks/a".into(), vec![("deep/x.md".into(), "x".into())]);
    materialize(&run_dir, &[], &source, &folder("tasks/a"), true).unwrap();
    assert!(run_dir.join("documents.json").is_file());
    crate::worktrees::remove_run_dir(&run_dir).unwrap();
    assert!(!run_dir.exists());
}

#[cfg(unix)]
#[test]
fn locking_and_unlocking_never_follow_a_symlink() {
    let dir = tempfile::tempdir().unwrap();
    let run_dir = dir.path().join("run-1");
    std::fs::create_dir_all(&run_dir).unwrap();
    let _unlock = Unlock(run_dir.clone());
    let outside = dir.path().join("outside.txt");
    std::fs::write(&outside, "o").unwrap();
    let mut source = FakeSource {
        commit: "c1".into(),
        ..Default::default()
    };
    source
        .folders
        .insert("tasks/a".into(), vec![("plan.md".into(), "old".into())]);
    let task = folder("tasks/a");
    let mut view = materialize(&run_dir, &[], &source, &task, false).unwrap();
    {
        use std::os::unix::fs::PermissionsExt;
        let task_dir = view.task_dir();
        std::fs::set_permissions(&task_dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        std::os::unix::fs::symlink(&outside, task_dir.join("link")).unwrap();
        std::fs::set_permissions(&task_dir, std::fs::Permissions::from_mode(0o555)).unwrap();
    }
    let receipt = DocumentReceipt {
        path: "x".into(),
        commit: "c2".into(),
        replaced: true,
    };
    let plan = DocumentPath::parse(&task, "plan.md").unwrap();
    view.apply_write(DocumentFolder::Task, &plan, &receipt, b"new")
        .unwrap();
    assert!(
        !std::fs::metadata(&outside)
            .unwrap()
            .permissions()
            .readonly()
    );
}

fn written_receipt(commit: &str) -> DocumentReceipt {
    DocumentReceipt {
        path: "x".into(),
        commit: commit.into(),
        replaced: false,
    }
}

#[test]
fn a_restarted_attempt_keeps_the_documents_earlier_attempts_wrote() {
    let root = tempfile::tempdir().unwrap();
    let run_dir = root.path().join("runs/run-1");
    std::fs::create_dir_all(&run_dir).unwrap();
    let source = FakeSource {
        commit: "c1".into(),
        ..Default::default()
    };
    let task = folder("tasks/a/tasks/b");
    let _unlock = Unlock(run_dir.clone());
    let plan = DocumentPath::parse(&task, "plan.md").unwrap();
    let mut first = materialize(&run_dir, &[], &source, &task, false).unwrap();
    first
        .apply_write(DocumentFolder::Task, &plan, &written_receipt("c2"), b"one")
        .unwrap();

    // The next attempt builds its view again: the first attempt's document is still guarded.
    let mut second = materialize(&run_dir, &[], &source, &task, false).unwrap();
    assert_eq!(second.view().commit, "c1");
    assert_eq!(second.written(), [plan.repo_path()]);
    let notes = DocumentPath::parse(&task, "notes.md").unwrap();
    second
        .apply_write(DocumentFolder::Task, &notes, &written_receipt("c3"), b"two")
        .unwrap();
    assert_eq!(
        snapshot_guard(&run_dir).written,
        vec![notes.repo_path(), plan.repo_path()]
    );

    // Even with the view removed (project writes turned off at a restart) the guard holds them.
    remove_view(&run_dir);
    assert_eq!(
        snapshot_guard(&run_dir).written,
        vec![notes.repo_path(), plan.repo_path()]
    );
    let third = materialize(&run_dir, &[], &source, &task, false).unwrap();
    assert_eq!(third.written(), [plan.repo_path(), notes.repo_path()]);
}

#[test]
fn a_write_replaces_the_view_record_whole() {
    let root = tempfile::tempdir().unwrap();
    let run_dir = root.path().join("run");
    std::fs::create_dir_all(&run_dir).unwrap();
    let source = FakeSource {
        commit: "c1".into(),
        ..Default::default()
    };
    let task = folder("tasks/a");
    let _unlock = Unlock(run_dir.clone());
    let mut view = materialize(&run_dir, &[], &source, &task, false).unwrap();
    // A temporary record left by a crash mid-write is replaced, never read.
    std::fs::write(run_dir.join("documents.json.tmp"), "{ half").unwrap();
    let plan = DocumentPath::parse(&task, "plan.md").unwrap();
    view.apply_write(DocumentFolder::Task, &plan, &written_receipt("c2"), b"x")
        .unwrap();

    let names: Vec<String> = std::fs::read_dir(&run_dir)
        .unwrap()
        .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
        .filter(|name| name.ends_with(".tmp"))
        .collect();
    assert!(names.is_empty(), "no temporary file is left: {names:?}");
    let loaded = MaterializedView::load(&run_dir).expect("a whole record");
    assert_eq!(loaded.view().commit, "c2");
    assert_eq!(loaded.written(), [plan.repo_path()]);
    let all: Vec<String> =
        serde_json::from_str(&std::fs::read_to_string(run_dir.join(WRITTEN_RECORD)).unwrap())
            .unwrap();
    assert_eq!(all, [plan.repo_path()]);
}
