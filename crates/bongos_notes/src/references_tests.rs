//! Tests of the broken reference marks: a prompts file and a note are scanned, a reference that
//! does not resolve is drawn in the error color, and the scan runs on open, after the idle time of
//! an edit and when the note counts change. The files are real, since references resolve on disk;
//! the clock is the fake one of the test executor.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use ::fs::{FakeFs, RealFs};
use bongos_work_model::ProjectFile;
use bongos_work_model::store::{Project as WorkProject, WorkTree};
use editor::Editor;
use gpui::{AppContext as _, Entity, TestAppContext, WindowHandle};
use project::Project;
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;
use theme::ActiveTheme as _;

use crate::NotesSettings;
use crate::counts::NoteCounts;
use crate::counts_tests::{set_enabled, task};
use crate::references::{IDLE, Scans, find_references, key};

struct Env {
    root: PathBuf,
    counts: Entity<NoteCounts>,
    project: Entity<Project>,
    _temp: TempDir,
}

impl Env {
    fn project_dir(&self) -> PathBuf {
        self.root.join("p")
    }

    fn leaf_dir(&self) -> PathBuf {
        self.root.join("p/tasks/l1")
    }

    fn tree(&self) -> Arc<WorkTree> {
        let leaf = task("l1", self.leaf_dir().to_str().unwrap(), Vec::new());
        Arc::new(WorkTree {
            root: self.root.clone(),
            projects: vec![WorkProject {
                slug: "p".to_string(),
                file: Some(ProjectFile::new("P")),
                task: task("top", self.project_dir().to_str().unwrap(), vec![leaf]),
            }],
            activities: Vec::new(),
            errors: Vec::new(),
        })
    }

    fn set_tree(&self, cx: &mut TestAppContext) {
        let tree = self.tree();
        self.counts
            .update(cx, |counts, cx| counts.set_tree(Some(tree), cx));
    }
}

fn write(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

/// A project `p` with the leaf task `l1`, the counts over it, and the marks listening. `enabled`
/// is the `notes.enabled` setting.
async fn env(cx: &mut TestAppContext, enabled: bool) -> Env {
    cx.executor().allow_parking();
    let temp = tempfile::tempdir().unwrap();
    let root = fs::canonicalize(temp.path()).unwrap().join("work");
    fs::create_dir_all(&root).unwrap();
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        NotesSettings::register(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        editor::init(cx);
        crate::references::init(cx);
    });
    set_enabled(cx, enabled);
    let fake = FakeFs::new(cx.executor());
    let counts = cx.new(|cx| NoteCounts::new(fake, None, cx));
    cx.update(|cx| NoteCounts::set_global(counts.clone(), cx));
    let real_fs = Arc::new(RealFs::new(None, cx.executor()));
    let project = Project::test(real_fs, [root.as_path()], cx).await;
    let env = Env {
        root,
        counts,
        project,
        _temp: temp,
    };
    env.set_tree(cx);
    cx.run_until_parked();
    env
}

/// Opens the file at `path` in an editor and lets its first scan finish.
async fn open(env: &Env, path: &Path, cx: &mut TestAppContext) -> WindowHandle<Editor> {
    let buffer = env
        .project
        .update(cx, |project, cx| project.open_local_buffer(path, cx))
        .await
        .unwrap();
    let project = env.project.clone();
    let window = cx.add_window(|window, cx| Editor::for_buffer(buffer, Some(project), window, cx));
    cx.run_until_parked();
    window
}

/// The ranges drawn as broken, as the text they cover, and the color of the mark.
fn marked(window: &WindowHandle<Editor>, cx: &mut TestAppContext) -> Vec<String> {
    window
        .read_with(cx, |editor, cx| {
            let snapshot = editor.buffer().read(cx).snapshot(cx);
            let Some((style, ranges)) = editor.text_highlights(key(), cx) else {
                return Vec::new();
            };
            assert_eq!(style.color, Some(cx.theme().status().error));
            ranges
                .iter()
                .map(|range| snapshot.text_for_range(range.clone()).collect::<String>())
                .collect()
        })
        .unwrap()
}

fn scans(cx: &mut TestAppContext) -> usize {
    cx.read(|cx| cx.try_global::<Scans>().map_or(0, |scans| scans.0))
}

fn set_text(window: &WindowHandle<Editor>, text: &str, cx: &mut TestAppContext) {
    window
        .update(cx, |editor, window, cx| editor.set_text(text, window, cx))
        .unwrap();
}

#[gpui::test]
async fn a_broken_reference_in_a_prompts_file_is_marked(cx: &mut TestAppContext) {
    let env = env(cx, true).await;
    let prompts = env.leaf_dir().join("prompts.txt");
    write(&prompts, "see notes/missing.md for the plan\n");
    let window = open(&env, &prompts, cx).await;
    assert_eq!(marked(&window, cx), ["notes/missing.md"]);
}

#[gpui::test]
async fn a_valid_reference_is_not_marked(cx: &mut TestAppContext) {
    let env = env(cx, true).await;
    write(&env.leaf_dir().join("notes/spec.md"), "# Spec\n");
    let prompts = env.leaf_dir().join("prompts.txt");
    write(&prompts, "see notes/spec.md\n");
    let window = open(&env, &prompts, cx).await;
    assert!(scans(cx) > 0, "the prompts file was scanned");
    assert!(marked(&window, cx).is_empty());
}

#[gpui::test]
async fn creating_the_note_clears_the_mark_after_the_counts_event(cx: &mut TestAppContext) {
    let env = env(cx, true).await;
    let prompts = env.leaf_dir().join("prompts.txt");
    write(&prompts, "see notes/later.md\n");
    let window = open(&env, &prompts, cx).await;
    assert_eq!(marked(&window, cx), ["notes/later.md"]);

    write(&env.leaf_dir().join("notes/later.md"), "# Later\n");
    cx.run_until_parked();
    assert_eq!(marked(&window, cx), ["notes/later.md"]);

    env.set_tree(cx);
    cx.run_until_parked();
    assert!(marked(&window, cx).is_empty());
}

#[gpui::test]
async fn a_project_note_resolves_from_a_tasks_prompts_file(cx: &mut TestAppContext) {
    let env = env(cx, true).await;
    write(&env.project_dir().join("notes/plan.md"), "# Plan\n");
    let prompts = env.leaf_dir().join("prompts.txt");
    write(&prompts, "read notes/plan.md and notes/nope.md\n");
    let window = open(&env, &prompts, cx).await;
    assert_eq!(marked(&window, cx), ["notes/nope.md"]);
}

#[gpui::test]
async fn an_editor_outside_any_scope_is_never_scanned(cx: &mut TestAppContext) {
    let env = env(cx, true).await;
    let outside = env.root.join("elsewhere/todo.txt");
    write(&outside, "see notes/missing.md\n");
    let window = open(&env, &outside, cx).await;
    set_text(&window, "see notes/other.md\n", cx);
    cx.executor().advance_clock(IDLE);
    cx.run_until_parked();
    env.set_tree(cx);
    cx.run_until_parked();
    assert_eq!(scans(cx), 0);
    assert!(marked(&window, cx).is_empty());
}

#[gpui::test]
async fn edits_recheck_only_after_the_idle_timer(cx: &mut TestAppContext) {
    let env = env(cx, true).await;
    let prompts = env.leaf_dir().join("prompts.txt");
    write(&prompts, "nothing yet\n");
    let window = open(&env, &prompts, cx).await;
    assert!(marked(&window, cx).is_empty());
    let opened = scans(cx);

    set_text(&window, "now notes/missing.md\n", cx);
    cx.run_until_parked();
    cx.executor().advance_clock(IDLE - Duration::from_millis(1));
    cx.run_until_parked();
    assert_eq!(scans(cx), opened);
    assert!(marked(&window, cx).is_empty());

    cx.executor().advance_clock(Duration::from_millis(1));
    cx.run_until_parked();
    assert_eq!(scans(cx), opened + 1);
    assert_eq!(marked(&window, cx), ["notes/missing.md"]);
}

#[test]
fn references_are_found_by_their_prefix() {
    let text = "a notes/x.md, (notes/y.md). /abs/notes/z.md: xnotes/w.md notes/ \"notes/q.md\"";
    let found: Vec<&str> = find_references(text)
        .into_iter()
        .map(|range| &text[range])
        .collect();
    assert_eq!(
        found,
        ["notes/x.md", "notes/y.md", "/abs/notes/z.md", "notes/q.md"]
    );
}
