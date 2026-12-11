//! A diagram's entries in its task's manifest, written through a real work store over a temporary
//! directory.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use bongos_work::{ProjectSource, ProjectSources, WorkDirs, WorkSettings, WorkStore, WriteError};
use bongos_work_model::commands::Context as WorkContext;
use bongos_work_model::store::{Project, Task as WorkTask};
use bongos_work_model::{
    Kind, PersonAtKeyboard, TaskFile, Visibility, layout, read_artifacts, session_context,
};
use fs::RealFs;
use gpui::{AppContext as _, Entity, TestAppContext, UpdateGlobal as _};
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;

use super::artifacts::{
    box_notes, describe_with, description, hide_draft, inherit_human_only, set_visibility,
    toggle_human_only, write_box_note,
};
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
    // The drafts the workflow wrote for `flow`, and one of another diagram.
    write(&task.join("diagram-draft-flow.json"), "{}\n");
    write(&task.join("diagram-draft-flow-2.json"), "{}\n");
    write(&task.join("diagram-draft-flowchart.json"), "{}\n");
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

/// A new-format project with the tasks `n1` (shared by default) and `n2` (human-only by
/// default), whose files folders are under `files`.
struct NewFormat {
    project: Project,
}

impl ProjectSource for NewFormat {
    fn name(&self) -> &str {
        "diagram-test"
    }

    fn projects(&self) -> Vec<Project> {
        vec![self.project.clone()]
    }
}

fn new_format_project(files: &Path) -> Project {
    let task = |slug: &str, id: &str, visibility: Visibility, definition: &str| {
        let mut file = TaskFile::new(slug, Kind::Other);
        file.id = id.to_string();
        file.default_visibility = visibility;
        WorkTask {
            slug: slug.to_string(),
            dir: files.join(id),
            definition: Some(PathBuf::from(definition)),
            pending: None,
            needs_conversion: false,
            done_hold: None,
            file: Some(file),
            artifacts: None,
            errors: Vec::new(),
            broken_edges: Vec::new(),
            files: Default::default(),
            hashes: Default::default(),
            children: Vec::new(),
        }
    };
    let mut top = task("shared", "n1", Visibility::Shared, "");
    top.children
        .push(task("hidden", "n2", Visibility::HumanOnly, "tasks/hidden"));
    Project {
        slug: "drawn".to_string(),
        file: None,
        task: top,
    }
}

#[gpui::test]
async fn a_note_of_a_shared_new_format_diagram_needs_no_definition_writer(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap().join("work");
    seed(&root);
    let files = std::fs::canonicalize(temp.path()).unwrap().join("files");
    // Registered before the store exists, so its first load has the project; no definition
    // writer is registered at all.
    cx.update(|cx| {
        ProjectSources::register(
            Arc::new(NewFormat {
                project: new_format_project(&files),
            }),
            cx,
        )
    });
    let work = work_store(cx, &root);

    let shared_dir = files.join("n1");
    let key = cx
        .update(|cx| {
            write_box_note(
                &work,
                keyboard(),
                "n1",
                &shared_dir,
                "flow",
                "a",
                "# Box a\n".to_string(),
                cx,
            )
        })
        .await
        .unwrap();
    assert_eq!(
        std::fs::read_to_string(shared_dir.join(&key)).unwrap(),
        "# Box a\n"
    );

    // A note of a human-only diagram needs its entry first; with no writer to take it, the
    // file is not written either.
    let hidden_dir = files.join("n2");
    let error = cx
        .update(|cx| {
            write_box_note(
                &work,
                keyboard(),
                "n2",
                &hidden_dir,
                "flow",
                "a",
                "# Box a\n".to_string(),
                cx,
            )
        })
        .await
        .unwrap_err();
    assert!(matches!(error, WriteError::Refused(_)), "{error:?}");
    assert!(!hidden_dir.join("notes/flow/a.md").exists());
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
        "diagram-draft-flow.json".to_string(),
        "diagram-draft-flow-2.json".to_string(),
        "notes/other.md".to_string(),
        "diagram-draft-flowchart.json".to_string(),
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
    for hidden in &everything[..5] {
        assert!(
            !shared.contains(hidden),
            "{hidden} is still shared: {shared:?}"
        );
    }
    for kept in &everything[5..] {
        assert!(shared.contains(kept), "{kept} is hidden: {shared:?}");
    }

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

#[gpui::test]
async fn a_draft_of_another_diagram_is_not_hidden_with_this_one(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap().join("work");
    let task = seed(&root);
    // A separate diagram `flow-2` owns `diagram-draft-flow-2.json`.
    write(
        &canvas_path(&task, "flow-2"),
        &diagram_text("Flow 2", vec![node("a", 0, None)]),
    );
    let work = work_store(cx, &root);
    cx.update(|cx| describe_with(&work, keyboard(), "l1", "flow", 2, cx))
        .await
        .unwrap();
    cx.update(|cx| toggle_human_only(&work, keyboard(), "l1", "flow", Vec::new(), cx))
        .await
        .unwrap();
    let shared = shared_paths(&task);
    assert!(
        !shared.contains(&"diagram-draft-flow.json".to_string()),
        "{shared:?}"
    );
    assert!(
        shared.contains(&"diagram-draft-flow-2.json".to_string()),
        "the draft of flow-2 stays shared: {shared:?}"
    );
}

#[gpui::test]
async fn a_draft_of_a_human_only_diagram_is_hidden_before_it_exists(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap().join("work");
    let task = seed(&root);
    let work = work_store(cx, &root);
    cx.update(|cx| describe_with(&work, keyboard(), "l1", "flow", 2, cx))
        .await
        .unwrap();
    // A shared diagram writes nothing.
    let name = "diagram-draft-flow-3.json";
    assert!(
        cx.update(|cx| hide_draft(&work, keyboard(), "l1", "flow", name, cx))
            .is_none()
    );
    assert_eq!(manifest_entry(&task, name), None);

    cx.update(|cx| toggle_human_only(&work, keyboard(), "l1", "flow", Vec::new(), cx))
        .await
        .unwrap();
    cx.update(|cx| hide_draft(&work, keyboard(), "l1", "flow", name, cx))
        .expect("a human-only diagram hides its draft")
        .await
        .unwrap();
    assert!(!task.join(name).exists());
    assert_eq!(
        manifest_entry(&task, name).and_then(|(_, visibility)| visibility),
        Some(Visibility::HumanOnly)
    );
}

#[gpui::test]
async fn a_draft_of_a_diagram_whose_manifest_never_parsed_is_hidden_or_refused(
    cx: &mut TestAppContext,
) {
    let temp = TempDir::new().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap().join("work");
    let task = seed(&root);
    let broken = "[[artifacts]\npath = \n";
    write(&layout::artifacts_file(&task), broken);
    let work = work_store(cx, &root);
    // Waits for the first load; the write itself is refused, as the task has an error badge.
    cx.update(|cx| describe_with(&work, keyboard(), "l1", "flow", 2, cx))
        .await
        .ok();
    let loaded = cx.update(|cx| {
        work.read(cx)
            .snapshot()
            .and_then(|tree| tree.task_by_id("l1").cloned())
    });
    let loaded = loaded.expect("the task is loaded");
    assert!(loaded.artifacts.is_none(), "the manifest did not parse");

    // The diagram counts as human-only, as its snapshot does: a hide is queued, never skipped as
    // if the diagram were shared, and its refusal reaches the caller.
    let name = "diagram-draft-flow-3.json";
    let hide = cx
        .update(|cx| hide_draft(&work, keyboard(), "l1", "flow", name, cx))
        .expect("an unreadable manifest makes the diagram human-only");
    let result = hide.await;
    assert!(matches!(result, Err(WriteError::Refused(_))), "{result:?}");
    assert_eq!(
        std::fs::read_to_string(layout::artifacts_file(&task)).unwrap(),
        broken,
        "the broken manifest is left as it is"
    );
}

#[gpui::test]
async fn a_draft_is_not_hidden_before_the_work_store_is_loaded(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap().join("work");
    let task = seed(&root);
    let work = work_store(cx, &root);
    let name = "diagram-draft-flow-3.json";
    // Nothing is loaded yet: no write is queued, so the caller refuses and tries again.
    assert!(
        cx.update(|cx| hide_draft(&work, keyboard(), "l1", "flow", name, cx))
            .is_none()
    );
    assert_eq!(manifest_entry(&task, name), None);
}

#[gpui::test]
async fn a_draft_of_a_task_that_is_not_loaded_is_not_hidden(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap().join("work");
    let task = seed(&root);
    let work = work_store(cx, &root);
    cx.update(|cx| describe_with(&work, keyboard(), "l1", "flow", 2, cx))
        .await
        .unwrap();
    let name = "diagram-draft-flow-3.json";
    assert!(
        cx.update(|cx| hide_draft(&work, keyboard(), "nope", "flow", name, cx))
            .is_none()
    );
    assert_eq!(manifest_entry(&task, name), None);
}

#[gpui::test]
async fn human_only_hides_the_canvas_the_notes_and_the_outline_from_the_session_context(
    cx: &mut TestAppContext,
) {
    let temp = TempDir::new().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap().join("work");
    let task = seed(&root);
    write(
        &super::disk::outline_path(&task, "flow"),
        "generated from flow.canvas; edit the canvas, not this file\n",
    );
    let work = work_store(cx, &root);
    let three = [
        "diagrams/flow.canvas".to_string(),
        "notes/flow/a.md".to_string(),
        "diagrams/flow.outline.md".to_string(),
    ];
    // Waits for the first load, which the toggle reads.
    cx.update(|cx| describe_with(&work, keyboard(), "l1", "flow", 2, cx))
        .await
        .unwrap();
    let all = shared_paths(&task);
    assert!(three.iter().all(|path| all.contains(path)), "{all:?}");

    let diagram = bongos_diagram_model::parse(
        "flow",
        &std::fs::read_to_string(canvas_path(&task, "flow")).unwrap(),
    )
    .unwrap();
    let notes = box_notes(&diagram);
    cx.update(|cx| toggle_human_only(&work, keyboard(), "l1", "flow", notes.clone(), cx))
        .await
        .unwrap();
    let shared = shared_paths(&task);
    for path in &three {
        assert!(!shared.contains(path), "{path} is still shared: {shared:?}");
    }

    cx.update(|cx| toggle_human_only(&work, keyboard(), "l1", "flow", notes, cx))
        .await
        .unwrap();
    let shared = shared_paths(&task);
    for path in &three {
        assert!(shared.contains(path), "{path} is not shared: {shared:?}");
    }
}

#[gpui::test]
async fn a_draft_hidden_behind_a_queued_share_is_left_shared(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap().join("work");
    let task = seed(&root);
    let work = work_store(cx, &root);
    cx.update(|cx| describe_with(&work, keyboard(), "l1", "flow", 2, cx))
        .await
        .unwrap();
    cx.update(|cx| toggle_human_only(&work, keyboard(), "l1", "flow", Vec::new(), cx))
        .await
        .unwrap();

    // The snapshot says human-only, but the toggle queued first shares the diagram again.
    let name = "diagram-draft-flow-3.json";
    let (shared, hide) = cx.update(|cx| {
        let shared = toggle_human_only(&work, keyboard(), "l1", "flow", Vec::new(), cx);
        let hide = hide_draft(&work, keyboard(), "l1", "flow", name, cx);
        (shared, hide.expect("the snapshot still says human-only"))
    });
    assert_eq!(shared.await.unwrap(), Visibility::Shared);
    hide.await.unwrap();

    assert_eq!(
        manifest_entry(&task, "diagrams/flow.canvas").and_then(|(_, visibility)| visibility),
        Some(Visibility::Shared)
    );
    assert_eq!(manifest_entry(&task, name), None);
}

#[gpui::test]
async fn making_a_diagram_human_only_hides_its_html_export_and_publish_job_files(
    cx: &mut TestAppContext,
) {
    let temp = TempDir::new().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap().join("work");
    let task = seed(&root);
    write(&task.join("exports/flow.html"), "<!DOCTYPE html>\n");
    write(&task.join("exports/.publish/flow/job.json"), "{}\n");
    write(&task.join("exports/.publish/flow-2/job.json"), "{}\n");
    let work = work_store(cx, &root);
    cx.update(|cx| describe_with(&work, keyboard(), "l1", "flow", 2, cx))
        .await
        .unwrap();
    let ours = [
        "exports/flow.html".to_string(),
        "exports/.publish/flow/job.json".to_string(),
    ];
    let theirs = "exports/.publish/flow-2/job.json".to_string();
    let all = shared_paths(&task);
    assert!(
        ours.iter().chain([&theirs]).all(|path| all.contains(path)),
        "{all:?}"
    );

    let toggled = cx
        .update(|cx| toggle_human_only(&work, keyboard(), "l1", "flow", Vec::new(), cx))
        .await
        .unwrap();
    assert_eq!(toggled, Visibility::HumanOnly);
    let shared = shared_paths(&task);
    for hidden in &ours {
        assert!(
            !shared.contains(hidden),
            "{hidden} is still shared: {shared:?}"
        );
    }
    assert!(
        shared.contains(&theirs),
        "another diagram's job stays shared"
    );
    assert_eq!(
        manifest_entry(&task, "exports/.publish/flow").and_then(|(_, visibility)| visibility),
        Some(Visibility::HumanOnly)
    );
}

#[gpui::test]
async fn a_copy_hides_what_its_original_hides(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap().join("work");
    let task = seed(&root);
    let work = work_store(cx, &root);
    cx.update(|cx| describe_with(&work, keyboard(), "l1", "flow", 2, cx))
        .await
        .unwrap();
    let notes = vec!["notes/flow/a.md".to_string()];
    let visibility_of =
        |key: &str| manifest_entry(&task, key).and_then(|(_, visibility)| visibility);

    // A shared diagram with a shared note: nothing is hidden, nothing is written.
    assert!(
        cx.update(|cx| inherit_human_only(
            &work,
            keyboard(),
            "l1",
            "flow",
            "flow-copy",
            &notes,
            cx
        ))
        .is_none()
    );

    // A shared diagram with one human-only note: only the copy of that note is hidden.
    let hidden = notes.clone();
    cx.update(|cx| {
        let write = work.update(cx, |work, cx| {
            work.write(
                keyboard(),
                move |tree, ctx| set_visibility(tree, ctx, "l1", &hidden, Visibility::HumanOnly),
                cx,
            )
        });
        cx.background_spawn(async move { write.await.map(|_| ()) })
    })
    .await
    .unwrap();
    cx.update(|cx| inherit_human_only(&work, keyboard(), "l1", "flow", "flow-copy", &notes, cx))
        .expect("a human-only note is hidden in the copy")
        .await
        .unwrap();
    assert_eq!(
        visibility_of("notes/flow-copy/a.md"),
        Some(Visibility::HumanOnly)
    );
    assert_eq!(visibility_of("diagrams/flow-copy.canvas"), None);

    // A human-only diagram: its copy and the copies of its notes are hidden.
    cx.update(|cx| toggle_human_only(&work, keyboard(), "l1", "flow", notes.clone(), cx))
        .await
        .unwrap();
    cx.update(|cx| inherit_human_only(&work, keyboard(), "l1", "flow", "flow-copy-2", &notes, cx))
        .expect("a human-only diagram is hidden in the copy")
        .await
        .unwrap();
    assert_eq!(
        visibility_of("diagrams/flow-copy-2.canvas"),
        Some(Visibility::HumanOnly)
    );
    assert_eq!(
        visibility_of("notes/flow-copy-2/a.md"),
        Some(Visibility::HumanOnly)
    );
}

#[gpui::test]
async fn a_copy_hides_the_notes_it_copied_even_when_no_open_view_shows_their_box(
    cx: &mut TestAppContext,
) {
    let temp = TempDir::new().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap().join("work");
    let task = seed(&root);
    // A box that exists only on disk, with its note file.
    write(
        &canvas_path(&task, "flow"),
        &diagram_text(
            "Flow",
            vec![
                node("a", 0, Some("notes/flow/a.md")),
                node("c", 200, Some("notes/flow/c.md")),
            ],
        ),
    );
    write(&task.join("notes/flow/c.md"), "# Box c\n");
    let work = work_store(cx, &root);
    cx.update(|cx| describe_with(&work, keyboard(), "l1", "flow", 2, cx))
        .await
        .unwrap();
    let hidden = vec!["notes/flow/c.md".to_string()];
    cx.update(|cx| {
        let write = work.update(cx, |work, cx| {
            work.write(
                keyboard(),
                move |tree, ctx| set_visibility(tree, ctx, "l1", &hidden, Visibility::HumanOnly),
                cx,
            )
        });
        cx.background_spawn(async move { write.await.map(|_| ()) })
    })
    .await
    .unwrap();

    let copied = crate::freeform::lifecycle::copied_notes(&task, "flow").unwrap();
    assert_eq!(copied, ["notes/flow/a.md", "notes/flow/c.md"]);
    cx.update(|cx| {
        inherit_human_only(&work, keyboard(), "l1", "flow", "flow-copy", &copied, cx)
    })
    .expect("the note only the disk knows is hidden in the copy")
    .await
    .unwrap();

    let visibility_of =
        |key: &str| manifest_entry(&task, key).and_then(|(_, visibility)| visibility);
    assert_eq!(
        visibility_of("notes/flow-copy/c.md"),
        Some(Visibility::HumanOnly)
    );
    assert_eq!(visibility_of("notes/flow-copy/a.md"), None);
}
