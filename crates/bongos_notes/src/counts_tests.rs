//! Tests of the note counts over a fake file system: what counts, the watcher events that change
//! a count, a stale recount, a new task's notes folder, and nothing at all while notes are off.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bongos_work_model::store::{Project, Task, WorkTree};
use bongos_work_model::{Artifact, ArtifactsFile, Extra, Kind, ProjectFile, TaskFile, Visibility};
use fs::{FakeFs, Fs as _, RemoveOptions};
use futures::channel::oneshot;
use gpui::{AppContext as _, BorrowAppContext as _, Entity, TestAppContext};
use settings::{Settings as _, SettingsStore};

use crate::NotesSettings;
use crate::counts::{Count, NoteCounts};
use crate::work_sources::chips;

pub(crate) const PROJECT: &str = "/work/p";
pub(crate) const GROUP: &str = "/work/p/tasks/g";
pub(crate) const LEAF: &str = "/work/p/tasks/g/tasks/l";

pub(crate) fn task(id: &str, dir: &str, children: Vec<Task>) -> Task {
    let mut file = TaskFile::new(id, Kind::PrShip);
    file.id = id.to_string();
    Task {
        slug: id.to_string(),
        dir: PathBuf::from(dir),
        definition: None,
        pending: None,
        needs_conversion: false,
        done_hold: None,
        file: Some(file),
        artifacts: None,
        errors: Vec::new(),
        broken_edges: Vec::new(),
        files: BTreeMap::new(),
        hashes: BTreeMap::new(),
        children,
    }
}

/// `path` human-only in the artifacts manifest of `task`.
pub(crate) fn lock(task: &mut Task, path: &str) {
    let manifest = task.artifacts.get_or_insert_with(ArtifactsFile::default);
    manifest.artifacts.push(Artifact {
        path: path.to_string(),
        description: String::new(),
        visibility: Some(Visibility::HumanOnly),
        extra: Extra::new(),
    });
}

/// Project `p` (top group `top`) with the group `g1` holding the leaf `l1`, plus `extra` as
/// further children of the top group.
pub(crate) fn tree_with(leaf: Task, extra: Vec<Task>) -> Arc<WorkTree> {
    let mut children = vec![task("g1", GROUP, vec![leaf])];
    children.extend(extra);
    Arc::new(WorkTree {
        root: PathBuf::from("/work"),
        projects: vec![Project {
            slug: "p".to_string(),
            file: Some(ProjectFile::new("P")),
            task: task("top", PROJECT, children),
        }],
        activities: Vec::new(),
        errors: Vec::new(),
    })
}

pub(crate) fn tree() -> Arc<WorkTree> {
    tree_with(task("l1", LEAF, Vec::new()), Vec::new())
}

pub(crate) fn set_enabled(cx: &mut TestAppContext, enabled: bool) {
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.notes.get_or_insert_default().enabled = Some(enabled);
            });
        });
    });
}

fn init_settings(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        NotesSettings::register(cx);
    });
}

pub(crate) async fn write(fs: &FakeFs, path: impl AsRef<Path>, text: &str) {
    let path = path.as_ref();
    fs.create_dir(path.parent().unwrap()).await.unwrap();
    fs.insert_file(path, text.as_bytes().to_vec()).await;
}

pub(crate) async fn mkdir(fs: &FakeFs, path: &str) {
    fs.create_dir(Path::new(path)).await.unwrap();
}

/// The task directories on the fake file system, with no notes yet.
async fn seed_dirs(fs: &FakeFs) {
    for dir in [PROJECT, GROUP, LEAF] {
        mkdir(fs, dir).await;
    }
}

/// Counts over `fs` with notes on, given `tree`, settled.
fn counts_on(fs: &Arc<FakeFs>, tree: Arc<WorkTree>, cx: &mut TestAppContext) -> Entity<NoteCounts> {
    init_settings(cx);
    set_enabled(cx, true);
    let counts = cx.new(|cx| NoteCounts::new(fs.clone(), None, cx));
    counts.update(cx, |counts, cx| counts.set_tree(Some(tree), cx));
    cx.run_until_parked();
    counts
}

fn count(counts: &Entity<NoteCounts>, id: &str, cx: &mut TestAppContext) -> Option<Count> {
    counts.read_with(cx, |counts, _| counts.count(id))
}

fn notes(n: usize) -> Option<Count> {
    Some(Count {
        notes: n,
        human_only: 0,
    })
}

const LINK: &str = "url = \"https://example.com/page\"\ntitle = \"Site\"\nkind = \"link\"\n";

#[gpui::test]
async fn counts_for_a_leaf_a_group_and_a_project(cx: &mut TestAppContext) {
    let fs = FakeFs::new(cx.executor());
    seed_dirs(&fs).await;
    write(&fs, format!("{PROJECT}/notes/a.md"), "# A\n").await;
    write(&fs, format!("{PROJECT}/notes/site.link.toml"), LINK).await;
    write(&fs, format!("{GROUP}/notes/g.md"), "# G\n").await;
    write(&fs, format!("{LEAF}/notes/one.md"), "# One\n").await;
    write(&fs, format!("{LEAF}/notes/sub/two.md"), "# Two\n").await;
    let mut leaf = task("l1", LEAF, Vec::new());
    lock(&mut leaf, "notes/one.md");

    let counts = counts_on(&fs, tree_with(leaf, Vec::new()), cx);

    assert_eq!(
        count(&counts, "top", cx),
        notes(2),
        "the project: text and link"
    );
    assert_eq!(
        count(&counts, "g1", cx),
        notes(1),
        "the group: its own only"
    );
    let leaf_count = count(&counts, "l1", cx).unwrap();
    assert_eq!(
        leaf_count,
        Count {
            notes: 2,
            human_only: 1
        }
    );
    assert_eq!(chips(leaf_count), vec!["2 notes", "1 locked"]);
}

#[gpui::test]
async fn a_note_made_or_removed_outside_changes_the_count_after_its_event(cx: &mut TestAppContext) {
    let fs = FakeFs::new(cx.executor());
    seed_dirs(&fs).await;
    write(&fs, format!("{LEAF}/notes/one.md"), "# One\n").await;
    let counts = counts_on(&fs, tree(), cx);
    assert_eq!(count(&counts, "l1", cx), notes(1));

    write(&fs, format!("{LEAF}/notes/new.md"), "# New\n").await;
    cx.run_until_parked();
    assert_eq!(count(&counts, "l1", cx), notes(2));

    write(&fs, format!("{LEAF}/notes/deep/inner.md"), "# Inner\n").await;
    cx.run_until_parked();
    assert_eq!(
        count(&counts, "l1", cx),
        notes(3),
        "a new subfolder is read"
    );

    fs.remove_file(
        Path::new(&format!("{LEAF}/notes/new.md")),
        RemoveOptions::default(),
    )
    .await
    .unwrap();
    cx.run_until_parked();
    assert_eq!(count(&counts, "l1", cx), notes(2));
}

#[gpui::test]
async fn trash_and_hidden_files_never_count(cx: &mut TestAppContext) {
    let fs = FakeFs::new(cx.executor());
    seed_dirs(&fs).await;
    write(&fs, format!("{LEAF}/notes/a.md"), "# A\n").await;
    write(&fs, format!("{LEAF}/notes/.trash/old.md"), "# Old\n").await;
    write(
        &fs,
        format!("{LEAF}/notes/.notes.toml"),
        "default = \"a.md\"\n",
    )
    .await;
    write(&fs, format!("{LEAF}/notes/.draft.md"), "# Draft\n").await;
    write(&fs, format!("{LEAF}/notes/readme.txt"), "not a note\n").await;
    let counts = counts_on(&fs, tree(), cx);
    assert_eq!(count(&counts, "l1", cx), notes(1));

    write(&fs, format!("{LEAF}/notes/.trash/more.md"), "# More\n").await;
    cx.run_until_parked();
    assert_eq!(count(&counts, "l1", cx), notes(1), "trashing adds nothing");
}

#[gpui::test]
async fn a_request_during_a_recount_waits_and_runs_once_when_it_ends(cx: &mut TestAppContext) {
    let fs = FakeFs::new(cx.executor());
    seed_dirs(&fs).await;
    write(&fs, format!("{LEAF}/notes/a.md"), "# A\n").await;
    let counts = counts_on(&fs, tree(), cx);
    assert_eq!(count(&counts, "l1", cx), notes(1));
    let started = counts.read_with(cx, |counts, _| counts.recounts_started());

    let (release, held) = oneshot::channel::<()>();
    let mut held = Some(held);
    counts.update(cx, |counts, _| {
        counts.recount_gate = Some(Box::new(move |dir, _| {
            (dir == Path::new(LEAF)).then(|| held.take()).flatten()
        }));
    });

    write(&fs, format!("{LEAF}/notes/b.md"), "# B\n").await;
    cx.run_until_parked();
    assert_eq!(
        count(&counts, "l1", cx),
        notes(1),
        "the first recount is held"
    );

    write(&fs, format!("{LEAF}/notes/c.md"), "# C\n").await;
    cx.run_until_parked();
    assert_eq!(
        counts.read_with(cx, |counts, _| counts.recounts_started()),
        started + 1,
        "no second recount starts while one is running"
    );

    release.send(()).unwrap();
    cx.run_until_parked();
    assert_eq!(
        count(&counts, "l1", cx),
        notes(3),
        "one more recount ran after the first ended"
    );
    assert_eq!(
        counts.read_with(cx, |counts, _| counts.recounts_started()),
        started + 2
    );
}

#[gpui::test]
async fn a_new_tasks_notes_folder_is_picked_up(cx: &mut TestAppContext) {
    let fs = FakeFs::new(cx.executor());
    seed_dirs(&fs).await;
    let counts = counts_on(&fs, tree(), cx);
    const NEW: &str = "/work/p/tasks/new";
    mkdir(&fs, NEW).await;

    let grown = tree_with(
        task("l1", LEAF, Vec::new()),
        vec![task("n1", NEW, Vec::new())],
    );
    counts.update(cx, |counts, cx| counts.set_tree(Some(grown), cx));
    cx.run_until_parked();
    assert_eq!(count(&counts, "n1", cx), notes(0), "no notes folder yet");
    assert!(fs.watched_paths().contains(&PathBuf::from(NEW)));

    mkdir(&fs, &format!("{NEW}/notes")).await;
    write(&fs, format!("{NEW}/notes/first.md"), "# First\n").await;
    cx.run_until_parked();
    assert_eq!(count(&counts, "n1", cx), notes(1));
    assert!(chips(notes(1).unwrap()) == vec!["1 note"]);

    counts.update(cx, |counts, cx| counts.set_tree(Some(tree()), cx));
    cx.run_until_parked();
    assert!(
        !fs.watched_paths().contains(&PathBuf::from(NEW)),
        "a scope that left the tree is no longer watched"
    );
}

#[gpui::test]
async fn a_tree_change_that_locks_a_note_notifies_and_changes_the_chips(cx: &mut TestAppContext) {
    let fs = FakeFs::new(cx.executor());
    seed_dirs(&fs).await;
    write(&fs, format!("{LEAF}/notes/one.md"), "# One\n").await;
    let counts = counts_on(&fs, tree(), cx);
    assert_eq!(chips(count(&counts, "l1", cx).unwrap()), vec!["1 note"]);

    let notified = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let seen = notified.clone();
    let _observed = cx.update(|cx| {
        cx.observe(&counts, move |_, _| {
            seen.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        })
    });

    let mut leaf = task("l1", LEAF, Vec::new());
    lock(&mut leaf, "notes/one.md");
    counts.update(cx, |counts, cx| {
        counts.set_tree(Some(tree_with(leaf, Vec::new())), cx)
    });
    cx.run_until_parked();

    assert!(
        notified.load(std::sync::atomic::Ordering::SeqCst) > 0,
        "a new tree notifies the observers of the counts"
    );
    assert_eq!(
        chips(count(&counts, "l1", cx).unwrap()),
        vec!["1 note", "1 locked"]
    );
}

#[gpui::test]
async fn with_notes_off_nothing_is_watched_or_recounted(cx: &mut TestAppContext) {
    let fs = FakeFs::new(cx.executor());
    seed_dirs(&fs).await;
    write(&fs, format!("{LEAF}/notes/a.md"), "# A\n").await;
    init_settings(cx);
    set_enabled(cx, false);
    let counts = cx.new(|cx| NoteCounts::new(fs.clone(), None, cx));
    counts.update(cx, |counts, cx| counts.set_tree(Some(tree()), cx));
    write(&fs, format!("{LEAF}/notes/b.md"), "# B\n").await;
    cx.run_until_parked();

    assert!(fs.watched_paths().is_empty());
    assert_eq!(
        counts.read_with(cx, |counts, _| counts.recounts_started()),
        0
    );
    assert_eq!(count(&counts, "l1", cx), None);

    set_enabled(cx, true);
    cx.run_until_parked();
    assert_eq!(count(&counts, "l1", cx), notes(2));
    assert!(!fs.watched_paths().is_empty());

    set_enabled(cx, false);
    cx.run_until_parked();
    assert!(
        fs.watched_paths().is_empty(),
        "turning notes off drops every watch"
    );
    let started = counts.read_with(cx, |counts, _| counts.recounts_started());
    write(&fs, format!("{LEAF}/notes/c.md"), "# C\n").await;
    cx.run_until_parked();
    assert_eq!(
        counts.read_with(cx, |counts, _| counts.recounts_started()),
        started
    );
}

#[test]
fn an_event_under_the_canonical_folder_touches_the_notes() {
    let event = |path: &str| fs::PathEvent {
        path: PathBuf::from(path),
        kind: Some(fs::PathEventKind::Created),
    };
    let dir = Path::new("/link/work/l");
    let canonical = Path::new("/real/work/l");
    let batch = [event("/real/work/l/notes/a.md")];
    assert!(crate::counts::touches_notes(dir, Some(canonical), &batch));
    assert!(!crate::counts::touches_notes(dir, None, &batch));
    assert!(!crate::counts::touches_notes(
        dir,
        Some(canonical),
        &[event("/real/work/l/task.toml")]
    ));
}

#[gpui::test]
async fn the_canonical_folder_resolves_a_symlink_above_a_folder_not_made_yet(
    cx: &mut TestAppContext,
) {
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree("/real/work", serde_json::json!({})).await;
    fs.insert_symlink("/link", PathBuf::from("/real")).await;
    let resolved = crate::counts::canonical_dir(fs.as_ref(), Path::new("/link/work/l1")).await;
    assert_eq!(resolved, Some(PathBuf::from("/real/work/l1")));
}

#[gpui::test]
async fn a_tree_whose_notes_changed_recounts_the_scope_without_a_watcher_event(
    cx: &mut TestAppContext,
) {
    let fs = FakeFs::new(cx.executor());
    seed_dirs(&fs).await;
    let counts = counts_on(&fs, tree(), cx);
    let started = counts.read_with(cx, |counts, _| counts.recounts_started());

    let leaf_with = |files: &[(&str, u64)]| {
        let mut leaf = task("l1", LEAF, Vec::new());
        for (path, secs) in files {
            leaf.files.insert(
                PathBuf::from(path),
                std::time::UNIX_EPOCH + std::time::Duration::from_secs(*secs),
            );
        }
        tree_with(leaf, Vec::new())
    };
    // Files outside notes/ do not count.
    counts.update(cx, |counts, cx| {
        counts.set_tree(Some(leaf_with(&[("chats/a.jsonl", 1)])), cx)
    });
    cx.run_until_parked();
    assert_eq!(
        counts.read_with(cx, |counts, _| counts.recounts_started()),
        started
    );

    counts.update(cx, |counts, cx| {
        counts.set_tree(
            Some(leaf_with(&[("chats/a.jsonl", 1), ("notes/a.md", 2)])),
            cx,
        )
    });
    cx.run_until_parked();
    assert_eq!(
        counts.read_with(cx, |counts, _| counts.recounts_started()),
        started + 1
    );
}

#[gpui::test]
async fn a_scope_behind_a_symlink_is_watched_and_counted_by_its_resolved_path(
    cx: &mut TestAppContext,
) {
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        "/real/work/l1/notes",
        serde_json::json!({ "a.md": "# A\n" }),
    )
    .await;
    fs.insert_symlink("/link", PathBuf::from("/real")).await;
    let tree = tree_with(task("l1", "/link/work/l1", Vec::new()), Vec::new());
    let counts = counts_on(&fs, tree, cx);

    assert_eq!(count(&counts, "l1", cx), notes(1));
    let watched = fs.watched_paths();
    assert!(
        watched.contains(&PathBuf::from("/real/work/l1")),
        "{watched:?}"
    );
    assert!(
        !watched.contains(&PathBuf::from("/link/work/l1")),
        "{watched:?}"
    );

    write(&fs, "/real/work/l1/notes/b.md", "# B\n").await;
    cx.run_until_parked();
    assert_eq!(count(&counts, "l1", cx), notes(2));
}

#[gpui::test]
async fn the_default_note_is_marked_in_the_counted_entries(cx: &mut TestAppContext) {
    let fs = FakeFs::new(cx.executor());
    seed_dirs(&fs).await;
    write(&fs, format!("{LEAF}/notes/a.md"), "# A\n").await;
    write(&fs, format!("{LEAF}/notes/b.md"), "# B\n").await;
    write(
        &fs,
        format!("{LEAF}/notes/.notes.toml"),
        "default = \"b.md\"\n",
    )
    .await;
    let counts = counts_on(&fs, tree(), cx);
    let defaults: Vec<(String, bool)> = counts.read_with(cx, |counts, _| {
        counts
            .notes(Path::new(LEAF))
            .unwrap()
            .entries
            .iter()
            .map(|entry| (entry.path.clone(), entry.is_default))
            .collect()
    });
    assert_eq!(
        defaults,
        vec![
            ("notes/a.md".to_string(), false),
            ("notes/b.md".to_string(), true)
        ]
    );
}
