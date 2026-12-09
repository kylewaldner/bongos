//! A diagram's entries in its task's manifest, written through a real work store over a temporary
//! directory.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use bongos_work::{WorkDirs, WorkSettings, WorkStore};
use bongos_work_model::commands::Context as WorkContext;
use bongos_work_model::{PersonAtKeyboard, Visibility, layout, read_artifacts, session_context};
use fs::RealFs;
use gpui::{AppContext as _, Entity, TestAppContext, UpdateGlobal as _};
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;

use super::artifacts::{box_notes, describe_with, description, toggle_human_only, write_box_note};
use super::disk::canvas_path;
use super::disk_tests::{diagram_text, node};

fn task_toml(id: &str, goal: &str) -> String {
    format!(
        "schema = 1\nid = \"{id}\"\ngoal = \"{goal}\"\nkind = \"pr-ship\"\nstatus = \"open\"\n\
         created = 2020-01-01T10:00:00Z\n"
    )
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// A project with one task `l1`, whose diagram `flow` has the box `a` (with the note
/// `notes/flow/a.md`) and the box `b`; the notes folder also holds `extra.md`, and `notes/other.md`
/// belongs to no diagram. Returns the task's directory.
fn seed(root: &Path) -> PathBuf {
    let project = layout::project_dir(root, "invoicing");
    write(
        &layout::project_file(&project),
        "schema = 1\ntitle = \"Invoicing\"\nrepositories = [\"invoicing\"]\n",
    );
    write(&layout::task_file(&project), &task_toml("g1", "Invoicing"));
    let task = layout::child_dir(&project, "backfill");
    write(&layout::task_file(&task), &task_toml("l1", "Backfill"));
    write(
        &canvas_path(&task, "flow"),
        &diagram_text(
            "Flow",
            vec![node("a", 0, Some("notes/flow/a.md")), node("b", 100, None)],
        ),
    );
    write(&task.join("notes/flow/a.md"), "# Box a\n");
    write(&task.join("notes/flow/extra.md"), "# Extra\n");
    write(&task.join("notes/other.md"), "# Other\n");
    task
}

fn work_store(cx: &mut TestAppContext, root: &Path) -> Entity<WorkStore> {
    // The work store reads and writes on real threads; awaiting its writes parks until they land.
    cx.executor().allow_parking();
    cx.update(|cx| {
        let settings = SettingsStore::test(cx);
        cx.set_global(settings);
        WorkSettings::register(cx);
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |content| {
                content.work.get_or_insert_default().enabled = Some(true);
                content.project_repository.get_or_insert_default().enabled = Some(false);
            });
        });
    });
    let fs = Arc::new(RealFs::new(None, cx.executor()));
    let dirs = WorkDirs::for_test(root.to_path_buf());
    cx.new(|cx| WorkStore::new(fs, dirs, cx))
}

fn keyboard() -> WorkContext {
    WorkContext::at_keyboard(PersonAtKeyboard::for_test())
}

fn shared_paths(task: &Path) -> Vec<String> {
    let mut paths: Vec<String> = session_context(task)
        .unwrap()
        .artifacts
        .iter()
        .map(|artifact| {
            artifact
                .path
                .strip_prefix(task)
                .unwrap()
                .to_string_lossy()
                .into_owned()
        })
        .collect();
    paths.sort();
    paths
}

fn manifest_entry(task: &Path, key: &str) -> Option<(String, Option<Visibility>)> {
    let manifest = read_artifacts(&layout::artifacts_file(task)).ok()?;
    manifest
        .artifacts
        .into_iter()
        .find(|entry| entry.path == key)
        .map(|entry| (entry.description, entry.visibility))
}

#[gpui::test]
async fn descriptions_are_written_and_visibility_is_not(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap().join("work");
    let task = seed(&root);
    let work = work_store(cx, &root);

    cx.update(|cx| describe_with(&work, keyboard(), "l1", "flow", 2, cx))
        .await
        .unwrap();
    assert_eq!(
        manifest_entry(&task, "diagrams/flow.canvas"),
        Some((
            "Diagram flow: 2 boxes; notes in notes/flow/".to_string(),
            None
        ))
    );

    // A hidden diagram stays hidden when its description changes.
    let written = cx
        .update(|cx| toggle_human_only(&work, keyboard(), "l1", "flow", Vec::new(), cx))
        .await
        .unwrap();
    assert_eq!(written, Visibility::HumanOnly);
    cx.update(|cx| describe_with(&work, keyboard(), "l1", "flow", 1, cx))
        .await
        .unwrap();
    assert_eq!(
        manifest_entry(&task, "diagrams/flow.canvas"),
        Some((description("flow", 1), Some(Visibility::HumanOnly)))
    );
    assert_eq!(
        description("flow", 1),
        "Diagram flow: 1 box; notes in notes/flow/"
    );
}

#[gpui::test]
async fn two_quick_toggles_end_shared_and_a_new_note_follows_the_diagram(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap().join("work");
    let task = seed(&root);
    let work = work_store(cx, &root);
    // Waits for the first load, which the toggles read.
    cx.update(|cx| describe_with(&work, keyboard(), "l1", "flow", 2, cx))
        .await
        .unwrap();

    // Both are queued before either is written; the second sees what the first wrote.
    let (first, second) = cx.update(|cx| {
        (
            toggle_human_only(&work, keyboard(), "l1", "flow", Vec::new(), cx),
            toggle_human_only(&work, keyboard(), "l1", "flow", Vec::new(), cx),
        )
    });
    assert_eq!(first.await.unwrap(), Visibility::HumanOnly);
    assert_eq!(second.await.unwrap(), Visibility::Shared);
    assert_eq!(
        manifest_entry(&task, "diagrams/flow.canvas").and_then(|(_, visibility)| visibility),
        Some(Visibility::Shared)
    );

    // Hidden and written at once: the note decides on the writer's turn, after the toggle.
    let (toggle, note) = cx.update(|cx| {
        (
            toggle_human_only(&work, keyboard(), "l1", "flow", Vec::new(), cx),
            write_box_note(
                &work,
                keyboard(),
                "l1",
                &task,
                "flow",
                "b",
                "# Box b\n".to_string(),
                cx,
            ),
        )
    });
    assert_eq!(toggle.await.unwrap(), Visibility::HumanOnly);
    let key = note.await.unwrap();
    assert!(task.join(&key).is_file());
    assert_eq!(
        manifest_entry(&task, &key).and_then(|(_, visibility)| visibility),
        Some(Visibility::HumanOnly)
    );

    // A note of a shared diagram is written without a manifest entry.
    cx.update(|cx| toggle_human_only(&work, keyboard(), "l1", "flow", Vec::new(), cx))
        .await
        .unwrap();
    let shared = cx
        .update(|cx| {
            write_box_note(
                &work,
                keyboard(),
                "l1",
                &task,
                "flow",
                "c",
                "# Box c\n".to_string(),
                cx,
            )
        })
        .await
        .unwrap();
    assert!(task.join(&shared).is_file());
    assert_eq!(manifest_entry(&task, &shared), None);
    assert!(shared_paths(&task).contains(&shared));
}

#[gpui::test]
async fn human_only_hides_the_canvas_and_its_notes_from_the_session_context(
    cx: &mut TestAppContext,
) {
    let temp = TempDir::new().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap().join("work");
    let task = seed(&root);
    let work = work_store(cx, &root);
    let everything = [
        "diagrams/flow.canvas".to_string(),
        "notes/flow/a.md".to_string(),
        "notes/flow/extra.md".to_string(),
        "notes/other.md".to_string(),
    ];
    // Waits for the first load, which the toggle reads.
    cx.update(|cx| describe_with(&work, keyboard(), "l1", "flow", 2, cx))
        .await
        .unwrap();
    let all = shared_paths(&task);
    assert!(everything.iter().all(|path| all.contains(path)), "{all:?}");

    let diagram = bongos_diagram_model::parse(
        "flow",
        &std::fs::read_to_string(canvas_path(&task, "flow")).unwrap(),
    )
    .unwrap();
    let notes = box_notes(&diagram);
    let toggled = cx
        .update(|cx| toggle_human_only(&work, keyboard(), "l1", "flow", notes.clone(), cx))
        .await
        .unwrap();
    assert_eq!(toggled, Visibility::HumanOnly);
    let shared = shared_paths(&task);
    for hidden in &everything[..3] {
        assert!(
            !shared.contains(hidden),
            "{hidden} is still shared: {shared:?}"
        );
    }
    assert!(shared.contains(&"notes/other.md".to_string()));

    // A new note of the hidden diagram is human-only from the moment its file appears.
    let key = cx
        .update(|cx| {
            write_box_note(
                &work,
                keyboard(),
                "l1",
                &task,
                "flow",
                "b",
                "# Box b\n".to_string(),
                cx,
            )
        })
        .await
        .unwrap();
    assert_eq!(key, "notes/flow/b.md");
    assert!(task.join(&key).is_file());
    assert_eq!(
        manifest_entry(&task, &key).and_then(|(_, visibility)| visibility),
        Some(Visibility::HumanOnly)
    );
    assert!(!shared_paths(&task).contains(&key));

    let toggled = cx
        .update(|cx| toggle_human_only(&work, keyboard(), "l1", "flow", notes, cx))
        .await
        .unwrap();
    assert_eq!(toggled, Visibility::Shared);
    let shared = shared_paths(&task);
    for path in everything.iter().chain([&key]) {
        assert!(shared.contains(path), "{path} is not shared: {shared:?}");
    }
}
