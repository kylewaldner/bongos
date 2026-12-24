//! The agent api over real files in a temporary directory, a real work store and a fake clock.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use bongos_diagram_model::{CodeBinding, Diagram, DiagramMeta, Node, NodeMeta, NodeType, render};
use bongos_review_model::{Clock, FakeClock};
use bongos_work::{WorkDirs, WorkSettings, WorkStore};
use bongos_work_model::commands::Context as WorkContext;
use bongos_work_model::{PersonAtKeyboard, Visibility, layout, session_context};
use fs::{FakeFs, RealFs};
use gpui::{AppContext as _, BorrowAppContext as _, Entity, TestAppContext, VisualTestContext};
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;

use project::Project;
use workspace::{AppState, Workspace};

use super::{AgentApi, AgentError, Author, TaskRef};
use crate::DiagramSettings;
use crate::chat_send::{NO_CHAT_MESSAGE, NOT_SHARED_MESSAGE, send_with};
use crate::store::artifacts::{describe_with, toggle_human_only};
use crate::store::disk::canvas_path;
use crate::store::{ActiveDiagram, DiagramStore};
use crate::view::{DiagramView, ViewRow};
use bongos_diagram_model::listing;

/// 2000-02-29, the day of the sections.
const DAY_ONE: u64 = 951_782_400;

fn init(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        DiagramSettings::register(cx);
        WorkSettings::register(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.diagram.get_or_insert_default().enabled = Some(true);
                content.work.get_or_insert_default().enabled = Some(true);
                content.project_repository.get_or_insert_default().enabled = Some(false);
            });
        });
    });
}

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

fn boxed(id: &str, title: &str) -> Node {
    let mut node = Node::new(id, NodeType::Text, 0, 0, 160, 60);
    node.text = Some(format!("# {title}"));
    node
}

/// The diagram `flow`: `validate` bound to code, `save` and `lonely`, and an arrow between the
/// first two.
fn flow() -> Diagram {
    let mut validate = boxed("validate", "Validate input");
    validate.bongos = Some(NodeMeta {
        code: Some(CodeBinding {
            path: "src/validate.rs".to_string(),
            start_line: 10,
            end_line: 20,
            symbol: None,
            snippet: None,
            state: None,
            proposal: None,
            extra: Default::default(),
        }),
        ..NodeMeta::default()
    });
    let mut save = boxed("save", "Save");
    save.x = 300.into();
    let mut lonely = boxed("lonely", "Lonely");
    lonely.y = 200.into();
    let mut edge = bongos_diagram_model::Edge::new("e1", "validate", "save");
    edge.label = Some("when valid".to_string());
    Diagram {
        nodes: vec![validate, save, lonely],
        edges: vec![edge],
        bongos: Some(DiagramMeta {
            title: Some("Flow".to_string()),
            ..DiagramMeta::default()
        }),
        ..Diagram::default()
    }
}

/// A project with the task `l1` whose diagram is `flow()`; returns the task's directory.
fn seed(root: &Path) -> PathBuf {
    let project = layout::project_dir(root, "invoicing");
    write(
        &layout::project_file(&project),
        "schema = 1\ntitle = \"Invoicing\"\nrepositories = [\"invoicing\"]\n",
    );
    write(&layout::task_file(&project), &task_toml("g1", "Invoicing"));
    let task = layout::child_dir(&project, "backfill");
    write(&layout::task_file(&task), &task_toml("l1", "Backfill"));
    write(&canvas_path(&task, "flow"), &render(&flow()));
    task
}

async fn work_store(cx: &mut TestAppContext, root: &Path) -> Entity<WorkStore> {
    // The work store reads and writes on real threads; awaiting its writes parks until they land.
    cx.executor().allow_parking();
    let fs = Arc::new(RealFs::new(None, cx.executor()));
    let dirs = WorkDirs::for_test(root.to_path_buf());
    let work = cx.new(|cx| WorkStore::new(fs, dirs, cx));
    // The api reads the tree the store loaded; describing the diagram waits for the first load.
    cx.update(|cx| describe_with(&work, keyboard(), "l1", "flow", 3, cx))
        .await
        .unwrap();
    work
}

fn keyboard() -> WorkContext {
    WorkContext::at_keyboard(PersonAtKeyboard::for_test())
}

fn task_of(dir: &Path) -> TaskRef {
    TaskRef {
        id: "l1".to_string(),
        dir: dir.to_path_buf(),
    }
}

fn api(work: &Entity<WorkStore>, store: Option<Entity<DiagramStore>>) -> AgentApi {
    let clock: Arc<dyn Clock> = Arc::new(FakeClock::at_unix_seconds(DAY_ONE));
    AgentApi::new(Some(work.clone()), store, clock)
}

fn read(task: &Path, key: &str) -> String {
    std::fs::read_to_string(task.join(key)).unwrap()
}

fn shared_paths(task: &Path) -> Vec<String> {
    session_context(task)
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
        .collect()
}

#[gpui::test]
async fn read_diagram_lists_every_box_with_its_facts_and_the_boxes_without_notes(
    cx: &mut TestAppContext,
) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap().join("work");
    let task = seed(&root);
    write(
        &task.join("notes/flow/validate.md"),
        "# Validate input\n\
         diagram: diagrams/flow.canvas \u{b7} box: validate \u{b7} code: src/validate.rs:10-20\n\
         \n\
         Checks the amount first.\n",
    );
    let work = work_store(cx, &root).await;

    let listing = cx
        .update(|cx| api(&work, None).read_diagram(&task_of(&task), "flow", cx))
        .await
        .unwrap();
    assert!(listing.found);
    let ids: Vec<&str> = listing
        .boxes
        .iter()
        .map(|entry| entry.id.as_str())
        .collect();
    assert_eq!(
        ids,
        ["lonely", "save", "validate"],
        "sorted by id, as the file is"
    );
    assert_eq!(listing.without_notes(), ["lonely", "save"]);
    let text = listing::render(&listing);
    for expected in [
        "### Validate input (id: validate)",
        "location: src/validate.rs:10-20",
        "binding: ok",
        "note: notes/flow/validate.md",
        "modified: ",
        "    Checks the amount first.",
        "### Save (id: save)\nkind: text\nbinding: unbound\nnote: none",
        "validate -> save (when valid)",
        "## Boxes without notes\nlonely\nsave\n",
    ] {
        assert!(text.contains(expected), "missing {expected:?} in\n{text}");
    }
}

#[gpui::test]
async fn a_task_with_no_diagrams_answers_no_diagrams(cx: &mut TestAppContext) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap().join("work");
    let task = seed(&root);
    std::fs::remove_file(canvas_path(&task, "flow")).unwrap();
    let work = work_store(cx, &root).await;

    let answer = cx.update(|cx| api(&work, None).read_diagram(&task_of(&task), "flow", cx));
    let answer = answer.await;
    assert!(super::render(&answer).starts_with("No diagrams"));
    assert!(answer.unwrap().boxes.is_empty());
}

/// A tab on the diagram `flow` of the task in `task_dir`, in a store the api tells.
fn open_tab<'a>(
    cx: &'a mut TestAppContext,
    temp: &TempDir,
    task_dir: &Path,
) -> (
    Entity<DiagramView>,
    Entity<DiagramStore>,
    &'a mut VisualTestContext,
) {
    let fake = FakeFs::new(cx.executor());
    let state_dir = temp.path().join("state");
    let store = cx.new(|_| {
        let mut store = DiagramStore::new(fake);
        store.set_state_dir(state_dir);
        store
    });
    let (view, vcx) = cx.add_window_view({
        let (store, task_dir) = (store.clone(), task_dir.to_path_buf());
        move |_, cx| {
            DiagramView::new(
                ViewRow::new("l1", "flow"),
                task_dir,
                store,
                gpui::WeakEntity::new_invalid(),
                cx,
            )
        }
    });
    vcx.run_until_parked();
    (view, store, vcx)
}

fn badge(view: &Entity<DiagramView>, cx: &mut VisualTestContext, id: &str) -> u32 {
    view.read_with(cx, |view, _| {
        view.decorations()
            .get(id)
            .map_or(0, |decoration| decoration.notes)
    })
}

#[gpui::test]
async fn annotate_node_updates_an_open_canvas_badge_without_reopening(cx: &mut TestAppContext) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap().join("work");
    let task = seed(&root);
    let work = work_store(cx, &root).await;
    let canvas_before = std::fs::read(canvas_path(&task, "flow")).unwrap();
    let (view, store, vcx) = open_tab(cx, &temp, &task);
    assert_eq!(badge(&view, vcx, "validate"), 0);

    let api = api(&work, Some(store));
    let annotated = vcx
        .update(|_, cx| {
            api.annotate_node(
                &task_of(&task),
                "flow",
                "validate",
                "Does this reject negative amounts?",
                Author::Agent,
                cx,
            )
        })
        .await
        .unwrap();
    vcx.run_until_parked();

    assert_eq!(annotated.note, "notes/flow/validate.md");
    assert_eq!(badge(&view, vcx, "validate"), 1, "the badge shows at once");
    let note = read(&task, &annotated.note);
    assert!(note.starts_with("# Validate input\ndiagram: diagrams/flow.canvas"));
    assert!(note.ends_with("## 2000-02-29 (agent)\nDoes this reject negative amounts?\n"));
    assert_eq!(
        std::fs::read(canvas_path(&task, "flow")).unwrap(),
        canvas_before,
        "the canvas is not written"
    );
}

#[gpui::test]
async fn an_agent_note_shows_its_agent_heading_in_what_the_agent_reads(cx: &mut TestAppContext) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap().join("work");
    let task = seed(&root);
    let work = work_store(cx, &root).await;
    let api = api(&work, None);
    cx.update(|cx| {
        api.annotate_node(
            &task_of(&task),
            "flow",
            "save",
            "Is a retry safe here?",
            Author::Agent,
            cx,
        )
    })
    .await
    .unwrap();

    let listing = cx
        .update(|cx| api.read_diagram(&task_of(&task), "flow", cx))
        .await
        .unwrap();
    let text = listing::render(&listing);
    assert!(
        text.contains("    ## 2000-02-29 (agent)\n    Is a retry safe here?"),
        "{text}"
    );
}

#[cfg(unix)]
#[gpui::test]
async fn a_canvas_read_through_a_symbolic_link_is_refused_for_an_agent(cx: &mut TestAppContext) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap().join("work");
    let task = seed(&root);
    // A shared canvas that is a link to another one.
    std::os::unix::fs::symlink(canvas_path(&task, "flow"), canvas_path(&task, "linked")).unwrap();
    let work = work_store(cx, &root).await;
    let api = api(&work, None);

    let real = cx
        .update(|cx| api.read_diagram(&task_of(&task), "flow", cx))
        .await
        .unwrap();
    assert!(real.found, "the canvas itself is listed");

    let linked = cx.update(|cx| api.read_diagram(&task_of(&task), "linked", cx));
    let answer = linked.await;
    assert!(
        super::render(&answer).starts_with("No diagrams"),
        "{answer:?}"
    );
    assert!(!answer.unwrap().found);

    let annotated = cx
        .update(|cx| {
            api.annotate_node(
                &task_of(&task),
                "linked",
                "save",
                "hello",
                Author::Agent,
                cx,
            )
        })
        .await;
    assert_eq!(
        annotated,
        Err(AgentError::NoDiagram {
            slug: "linked".to_string()
        })
    );
    assert!(!task.join("notes/linked").exists(), "nothing was written");
}

#[gpui::test]
async fn two_annotations_to_one_box_keep_both_sections(cx: &mut TestAppContext) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap().join("work");
    let task = seed(&root);
    let work = work_store(cx, &root).await;
    let api = api(&work, None);

    let (first, second) = cx.update(|cx| {
        let first = api.annotate_node(
            &task_of(&task),
            "flow",
            "save",
            "first thought",
            Author::Agent,
            cx,
        );
        let second = api.annotate_node(
            &task_of(&task),
            "flow",
            "save",
            "second thought",
            Author::Agent,
            cx,
        );
        (first, second)
    });
    let (first, second) = (first.await.unwrap(), second.await.unwrap());
    assert_eq!(first.note, second.note);
    let note = read(&task, &first.note);
    assert!(note.contains("first thought\n"), "{note}");
    assert!(note.contains("second thought\n"), "{note}");
    assert_eq!(note.matches("## 2000-02-29 (agent)").count(), 2, "{note}");
    assert_eq!(note.matches("# Save\n").count(), 1, "one title: {note}");
}

#[gpui::test]
async fn a_failed_note_write_is_an_error_and_writes_nothing(cx: &mut TestAppContext) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap().join("work");
    let task = seed(&root);
    let work = work_store(cx, &root).await;
    // A directory where the note should be: it can be neither read nor replaced.
    std::fs::create_dir_all(task.join("notes/flow/validate.md")).unwrap();
    let canvas_before = std::fs::read(canvas_path(&task, "flow")).unwrap();

    let answer = cx
        .update(|cx| {
            api(&work, None).annotate_node(
                &task_of(&task),
                "flow",
                "validate",
                "a thought",
                Author::Agent,
                cx,
            )
        })
        .await;
    assert!(matches!(answer, Err(AgentError::Failed(_))), "{answer:?}");
    assert!(task.join("notes/flow/validate.md").is_dir());
    assert_eq!(
        std::fs::read(canvas_path(&task, "flow")).unwrap(),
        canvas_before
    );
    // The box that has no such trouble still works afterwards.
    assert!(
        cx.update(|cx| {
            api(&work, None).annotate_node(
                &task_of(&task),
                "flow",
                "save",
                "fine",
                Author::Agent,
                cx,
            )
        })
        .await
        .is_ok()
    );
}

#[gpui::test]
async fn a_human_only_diagram_is_not_in_the_session_context_and_both_calls_refuse_it(
    cx: &mut TestAppContext,
) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap().join("work");
    let task = seed(&root);
    write(&task.join("notes/flow/validate.md"), "# Validate input\n");
    let work = work_store(cx, &root).await;
    let shared = shared_paths(&task);
    assert!(
        shared.contains(&"diagrams/flow.canvas".to_string()),
        "a shared diagram is listed: {shared:?}"
    );

    let hidden = cx
        .update(|cx| {
            toggle_human_only(
                &work,
                keyboard(),
                "l1",
                "flow",
                vec!["notes/flow/validate.md".to_string()],
                cx,
            )
        })
        .await
        .unwrap();
    assert_eq!(hidden, Visibility::HumanOnly);
    let shared = shared_paths(&task);
    assert!(
        !shared
            .iter()
            .any(|path| path.contains("flow.canvas") || path.contains("notes/flow/")),
        "a review chat is told of neither the canvas nor its notes: {shared:?}"
    );

    let read = cx
        .update(|cx| api(&work, None).read_diagram(&task_of(&task), "flow", cx))
        .await
        .unwrap();
    assert_eq!(
        read,
        listing::DiagramListing::none("flow"),
        "a human-only diagram reads like an unknown slug"
    );
    let notes_before = read_notes_dir(&task);
    let annotate = cx
        .update(|cx| {
            api(&work, None).annotate_node(
                &task_of(&task),
                "flow",
                "save",
                "a thought",
                Author::Agent,
                cx,
            )
        })
        .await;
    assert_eq!(
        annotate,
        Err(AgentError::NoDiagram {
            slug: "flow".to_string()
        }),
        "the same answer as for an unknown slug"
    );
    let unknown = cx
        .update(|cx| {
            api(&work, None).annotate_node(
                &task_of(&task),
                "nope",
                "save",
                "a thought",
                Author::Agent,
                cx,
            )
        })
        .await;
    assert_eq!(
        unknown,
        Err(AgentError::NoDiagram {
            slug: "nope".to_string()
        })
    );
    assert_eq!(read_notes_dir(&task), notes_before, "nothing was written");
    // The owner may still annotate their own diagram.
    let owner = cx
        .update(|cx| {
            api(&work, None).annotate_node(
                &task_of(&task),
                "flow",
                "save",
                "mine",
                Author::Person,
                cx,
            )
        })
        .await;
    assert!(owner.is_ok(), "{owner:?}");
}

fn read_notes_dir(task: &Path) -> Vec<String> {
    let mut names: Vec<String> = std::fs::read_dir(task.join("notes/flow"))
        .map(|entries| {
            entries
                .flatten()
                .map(|entry| entry.file_name().to_string_lossy().into_owned())
                .collect()
        })
        .unwrap_or_default();
    names.sort();
    names
}

#[gpui::test]
async fn a_human_only_note_of_a_shared_diagram_is_skipped_by_read_and_refused_by_annotate(
    cx: &mut TestAppContext,
) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap().join("work");
    let task = seed(&root);
    write(
        &task.join("notes/flow/validate.md"),
        "# Validate input\n\nSecret thoughts.\n",
    );
    write(
        &task.join("notes/flow/save.md"),
        "# Save\n\nOpen thoughts.\n",
    );
    write(
        &task.join("artifacts.toml"),
        "schema = 1\n\n[[artifact]]\npath = \"notes/flow/validate.md\"\n\
         description = \"\"\nvisibility = \"human-only\"\n",
    );
    let work = work_store(cx, &root).await;

    let listing = cx
        .update(|cx| api(&work, None).read_diagram(&task_of(&task), "flow", cx))
        .await
        .unwrap();
    let text = listing::render(&listing);
    assert!(text.contains("Open thoughts."), "{text}");
    assert!(!text.contains("Secret thoughts."), "{text}");
    assert!(!text.contains("notes/flow/validate.md"), "{text}");

    let before = read(&task, "notes/flow/validate.md");
    let refused = cx
        .update(|cx| {
            api(&work, None).annotate_node(
                &task_of(&task),
                "flow",
                "validate",
                "a thought",
                Author::Agent,
                cx,
            )
        })
        .await;
    assert_eq!(
        refused,
        Err(AgentError::NoteHidden {
            id: "validate".to_string()
        })
    );
    assert_eq!(read(&task, "notes/flow/validate.md"), before);
    let shared = cx
        .update(|cx| {
            api(&work, None).annotate_node(
                &task_of(&task),
                "flow",
                "save",
                "a thought",
                Author::Agent,
                cx,
            )
        })
        .await;
    assert!(shared.is_ok(), "{shared:?}");
}

#[gpui::test]
async fn a_box_naming_a_file_outside_the_notes_is_neither_read_nor_appended_to_by_an_agent(
    cx: &mut TestAppContext,
) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap().join("work");
    let task = seed(&root);
    let mut diagram = flow();
    for (id, path) in [("save", "task.toml"), ("lonely", "notes/other/x.md")] {
        let node = diagram.nodes.iter_mut().find(|node| node.id == id).unwrap();
        node.bongos = Some(NodeMeta {
            note: Some(path.to_string()),
            ..NodeMeta::default()
        });
    }
    write(&canvas_path(&task, "flow"), &render(&diagram));
    write(&task.join("notes/other/x.md"), "# Other\n\nElsewhere.\n");
    let work = work_store(cx, &root).await;

    let listing = cx
        .update(|cx| api(&work, None).read_diagram(&task_of(&task), "flow", cx))
        .await
        .unwrap();
    let text = listing::render(&listing);
    assert!(!text.contains("goal = "), "{text}");
    assert!(!text.contains("Elsewhere."), "{text}");

    let task_toml_before = read(&task, "task.toml");
    for id in ["save", "lonely"] {
        let refused = cx
            .update(|cx| {
                api(&work, None).annotate_node(
                    &task_of(&task),
                    "flow",
                    id,
                    "a thought",
                    Author::Agent,
                    cx,
                )
            })
            .await;
        assert_eq!(refused, Err(AgentError::NoteHidden { id: id.to_string() }));
    }
    assert_eq!(read(&task, "task.toml"), task_toml_before);
    assert_eq!(read(&task, "notes/other/x.md"), "# Other\n\nElsewhere.\n");
}

/// The diagram `flow()` with the boxes `named` added, each naming its note.
fn flow_naming(named: &[(&str, &str)]) -> Diagram {
    let mut diagram = flow();
    for (index, (id, note)) in named.iter().enumerate() {
        let mut node = boxed(id, id);
        node.y = (400 + 100 * index as i64).into();
        node.bongos = Some(NodeMeta {
            note: Some(note.to_string()),
            ..NodeMeta::default()
        });
        diagram.nodes.push(node);
    }
    diagram
}

/// Every annotation of `ids` by an agent is refused as a hidden note.
async fn assert_annotations_refused(
    cx: &mut TestAppContext,
    work: &Entity<WorkStore>,
    task: &TaskRef,
    ids: &[&str],
) {
    for id in ids {
        let refused = cx
            .update(|cx| {
                api(work, None).annotate_node(task, "flow", id, "a thought", Author::Agent, cx)
            })
            .await;
        assert_eq!(
            refused,
            Err(AgentError::NoteHidden { id: id.to_string() }),
            "{id}"
        );
    }
}

#[gpui::test]
async fn a_hidden_note_stays_hidden_whatever_the_spelling_of_its_path(cx: &mut TestAppContext) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap().join("work");
    let task = seed(&root);
    let diagram = flow_naming(&[
        // A leading `./` never names a file (the box's note is then its id's); an inner one does.
        ("dotted", "notes/./flow/x.md"),
        ("doubled", "notes/flow//y.md"),
        ("private", "notes/flow/.secret.md"),
    ]);
    write(&canvas_path(&task, "flow"), &render(&diagram));
    let secrets = [
        ("notes/flow/validate.md", "Secret validate."),
        ("notes/flow/save.md", "Secret save."),
        ("notes/flow/x.md", "Secret x."),
        ("notes/flow/y.md", "Secret y."),
        ("notes/flow/.secret.md", "Secret dot file."),
    ];
    for (path, text) in secrets {
        write(&task.join(path), &format!("# Note\n\n{text}\n"));
    }
    // `validate` hidden under another spelling, `save` listed shared and then human-only, and the
    // canvas spellings of x and y differ from their human-only entries. The dot file has no entry
    // (it can never be an artifact) and the task's default is shared.
    write(
        &task.join("artifacts.toml"),
        "schema = 1\n\n\
         [[artifact]]\npath = \"./notes/flow/validate.md\"\ndescription = \"\"\nvisibility = \"human-only\"\n\n\
         [[artifact]]\npath = \"notes/flow/save.md\"\ndescription = \"\"\nvisibility = \"shared\"\n\n\
         [[artifact]]\npath = \"notes/flow/save.md\"\ndescription = \"\"\nvisibility = \"human-only\"\n\n\
         [[artifact]]\npath = \"notes/flow/x.md\"\ndescription = \"\"\nvisibility = \"human-only\"\n\n\
         [[artifact]]\npath = \"notes/flow/y.md\"\ndescription = \"\"\nvisibility = \"human-only\"\n",
    );
    let work = work_store(cx, &root).await;

    let listing = cx
        .update(|cx| api(&work, None).read_diagram(&task_of(&task), "flow", cx))
        .await
        .unwrap();
    let text = listing::render(&listing);
    assert!(listing.found, "{text}");
    for (path, secret) in secrets {
        assert!(!text.contains(secret), "{path} leaked:\n{text}");
    }
    assert_annotations_refused(
        cx,
        &work,
        &task_of(&task),
        &["validate", "save", "dotted", "doubled", "private"],
    )
    .await;
    for (path, secret) in secrets {
        assert_eq!(read(&task, path), format!("# Note\n\n{secret}\n"), "{path}");
    }
}

#[cfg(unix)]
#[gpui::test]
async fn a_note_that_is_a_symbolic_link_is_neither_read_nor_appended_to(cx: &mut TestAppContext) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap().join("work");
    let task = seed(&root);
    let outside = temp.path().join("outside.md");
    write(&outside, "# Outside\n\nNot a note of the task.\n");
    std::fs::create_dir_all(task.join("notes/flow")).unwrap();
    std::os::unix::fs::symlink(&outside, task.join("notes/flow/validate.md")).unwrap();
    let elsewhere = temp.path().join("elsewhere");
    write(
        &elsewhere.join("save.md"),
        "# Save\n\nThrough a linked folder.\n",
    );
    std::os::unix::fs::symlink(&elsewhere, task.join("notes/flow/linked")).unwrap();
    let diagram = flow_naming(&[("via", "notes/flow/linked/save.md")]);
    write(&canvas_path(&task, "flow"), &render(&diagram));
    let work = work_store(cx, &root).await;

    let text = listing::render(
        &cx.update(|cx| api(&work, None).read_diagram(&task_of(&task), "flow", cx))
            .await
            .unwrap(),
    );
    assert!(!text.contains("Not a note of the task."), "{text}");
    assert!(!text.contains("Through a linked folder."), "{text}");
    assert_annotations_refused(cx, &work, &task_of(&task), &["validate", "via"]).await;
    assert_eq!(
        std::fs::read_to_string(&outside).unwrap(),
        "# Outside\n\nNot a note of the task.\n"
    );
    assert_eq!(
        std::fs::read_to_string(elsewhere.join("save.md")).unwrap(),
        "# Save\n\nThrough a linked folder.\n"
    );
}

#[gpui::test]
async fn a_box_naming_a_hidden_note_reads_and_annotates_as_without_a_shared_note(
    cx: &mut TestAppContext,
) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap().join("work");
    let task = seed(&root);
    let mut diagram = flow();
    let save = diagram
        .nodes
        .iter_mut()
        .find(|node| node.id == "save")
        .unwrap();
    save.bongos = Some(NodeMeta {
        note: Some("notes/flow/private.md".to_string()),
        ..NodeMeta::default()
    });
    write(&canvas_path(&task, "flow"), &render(&diagram));
    write(&task.join("notes/flow/private.md"), "# Save\n\nHidden.\n");
    write(&task.join("notes/flow/save.md"), "# Save\n\nShared.\n");
    write(
        &task.join("artifacts.toml"),
        "schema = 1\n\n[[artifact]]\npath = \"notes/flow/private.md\"\n\
         description = \"\"\nvisibility = \"human-only\"\n",
    );
    let work = work_store(cx, &root).await;

    let listing = cx
        .update(|cx| api(&work, None).read_diagram(&task_of(&task), "flow", cx))
        .await
        .unwrap();
    let text = listing::render(&listing);
    assert!(!text.contains("Hidden."), "{text}");
    assert!(
        !text.contains("Shared."),
        "the box has no shared note:\n{text}"
    );
    assert!(listing.without_notes().contains(&"save"), "{text}");
    assert_annotations_refused(cx, &work, &task_of(&task), &["save"]).await;
    assert_eq!(read(&task, "notes/flow/private.md"), "# Save\n\nHidden.\n");
    assert_eq!(read(&task, "notes/flow/save.md"), "# Save\n\nShared.\n");
}

#[gpui::test]
async fn an_agent_reaches_the_directory_of_the_task_its_id_names_not_the_one_it_gives(
    cx: &mut TestAppContext,
) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap().join("work");
    let task = seed(&root);
    write(
        &task.join("notes/flow/validate.md"),
        "# Validate input\n\nReal.\n",
    );
    let decoy = temp.path().join("decoy");
    write(&canvas_path(&decoy, "flow"), &render(&flow()));
    write(
        &decoy.join("notes/flow/validate.md"),
        "# Validate input\n\nDecoy.\n",
    );
    let work = work_store(cx, &root).await;
    let wrong = TaskRef {
        id: "l1".to_string(),
        dir: decoy.clone(),
    };

    let text = listing::render(
        &cx.update(|cx| api(&work, None).read_diagram(&wrong, "flow", cx))
            .await
            .unwrap(),
    );
    assert!(text.contains("Real."), "{text}");
    assert!(!text.contains("Decoy."), "{text}");
    let annotated = cx
        .update(|cx| {
            api(&work, None).annotate_node(&wrong, "flow", "save", "a thought", Author::Agent, cx)
        })
        .await
        .unwrap();
    assert!(read(&task, &annotated.note).contains("a thought"));
    assert!(!decoy.join(&annotated.note).exists());
}

#[gpui::test]
async fn send_to_chat_refuses_a_diagram_any_entry_hides_until_it_is_shared(
    cx: &mut TestAppContext,
) {
    init(cx);
    let temp = TempDir::new().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap().join("work");
    let task = seed(&root);
    write(
        &task.join("artifacts.toml"),
        "schema = 1\n\n\
         [[artifact]]\npath = \"diagrams/flow.canvas\"\ndescription = \"\"\nvisibility = \"shared\"\n\n\
         [[artifact]]\npath = \"./diagrams/flow.canvas\"\ndescription = \"\"\nvisibility = \"human-only\"\n",
    );
    let work = work_store(cx, &root).await;
    let hidden = cx
        .update(|cx| api(&work, None).read_diagram(&task_of(&task), "flow", cx))
        .await
        .unwrap();
    assert_eq!(
        hidden,
        listing::DiagramListing::none("flow"),
        "a human-only entry under another spelling hides the diagram"
    );

    let fake = FakeFs::new(cx.executor());
    let store = cx.new(|_| {
        let mut store = DiagramStore::new(fake);
        store.set_active(Some(ActiveDiagram {
            task_id: "l1".to_string(),
            task_dir: task.clone(),
            slug: "flow".to_string(),
        }));
        store
    });
    let app_state = cx.update(AppState::test);
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let (workspace, vcx) = cx
        .add_window_view(|window, cx| Workspace::new(None, project.clone(), app_state, window, cx));
    let send = |vcx: &mut VisualTestContext| {
        workspace.update_in(vcx, |workspace, window, cx| {
            send_with(
                workspace,
                Some(store.clone()),
                Some(work.clone()),
                window,
                cx,
            )
        })
    };
    assert_eq!(send(vcx), Some(NOT_SHARED_MESSAGE));

    // Sharing it again rewrites every spelling, and then the diagram goes to a chat.
    let shared = vcx
        .update(|_, cx| toggle_human_only(&work, keyboard(), "l1", "flow", Vec::new(), cx))
        .await
        .unwrap();
    assert_eq!(shared, Visibility::Shared);
    assert_eq!(send(vcx), Some(NO_CHAT_MESSAGE), "past the refusal");
    let listing = vcx
        .update(|_, cx| api(&work, None).read_diagram(&task_of(&task), "flow", cx))
        .await
        .unwrap();
    assert!(listing.found);
}
