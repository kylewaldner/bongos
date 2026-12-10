//! The diagram pick and `diagram: dump state`: how a diagram is listed, the diagrams of several
//! tasks listed by the store, a tab opened from a listing, and the dump of the state.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::{Duration, UNIX_EPOCH};

use bongos_diagram_model::{Diagram, DiagramKind, DiagramMeta, Node, NodeType, Published, render};
use fs::FakeFs;
use gpui::{AppContext as _, BorrowAppContext as _, Entity, TestAppContext};
use project::Project;
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;
use workspace::{AppState, Workspace};

use super::{Listed, format_modified, label, listed, open_tab, state_json};
use crate::DiagramSettings;
use crate::store::disk::{canvas_path, summarize};
use crate::store::{ActiveDiagram, DiagramStore};
use crate::view::{DiagramView, ViewRow};

/// Writes the diagram `slug` of `task` with `boxes` boxes.
fn write_diagram(task: &Path, slug: &str, title: &str, boxes: i64, kind: DiagramKind) {
    let diagram = Diagram {
        nodes: (0..boxes)
            .map(|i| Node::new(format!("n{i}"), NodeType::Text, i * 200, 0, 160, 60))
            .collect(),
        bongos: Some(DiagramMeta {
            title: Some(title.to_string()),
            kind: Some(kind),
            ..DiagramMeta::default()
        }),
        ..Diagram::default()
    };
    let path = canvas_path(task, slug);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, render(&diagram)).unwrap();
}

fn new_store(cx: &mut TestAppContext, state_dir: &Path) -> Entity<DiagramStore> {
    let fs = FakeFs::new(cx.executor());
    let state_dir = state_dir.to_path_buf();
    cx.new(|_| {
        let mut store = DiagramStore::new(fs);
        store.set_state_dir(state_dir);
        store
    })
}

#[test]
fn the_row_reads_published_only_for_an_applicable_record() {
    let row = |published: Option<Published>, task_id: &str| {
        let diagram = Diagram {
            bongos: Some(DiagramMeta {
                title: Some("Flow".to_string()),
                published,
                ..DiagramMeta::default()
            }),
            ..Diagram::default()
        };
        let summary = summarize(
            "flow",
            PathBuf::from("/t/diagrams/flow.canvas"),
            render(&diagram).as_bytes(),
            Some(UNIX_EPOCH),
        );
        label(&Listed {
            task_id: task_id.to_string(),
            task_dir: PathBuf::from("/t"),
            summary,
        })
    };
    let record = |url: &str| Published {
        url: Some(url.to_string()),
        at: Some("2026-12-10T12:34:56Z".to_string()),
        task: Some("t1".to_string()),
        slug: Some("flow".to_string()),
        ..Published::default()
    };
    let https = record("https://claude.ai/public/artifacts/one");
    assert_eq!(
        row(Some(https.clone()), "t1"),
        "Flow  [diagram]  0 boxes  1970-01-01 00:00  published 2026-12-10 12:34"
    );
    assert_eq!(
        row(None, "t1"),
        "Flow  [diagram]  0 boxes  1970-01-01 00:00"
    );
    // A copy listed under another task, or a record that is not https, is not this one's.
    assert!(!row(Some(https), "t2").contains("published"));
    let http = record("http://claude.ai/public/artifacts/one");
    assert!(!row(Some(http), "t1").contains("published"));
}

#[test]
fn a_modified_time_is_written_in_utc_to_the_minute() {
    assert_eq!(format_modified(None), "unknown");
    assert_eq!(format_modified(Some(UNIX_EPOCH)), "1970-01-01 00:00");
    let leap_day = UNIX_EPOCH + Duration::from_secs(951_868_800 - 86_400 + 13 * 3_600 + 45 * 60);
    assert_eq!(format_modified(Some(leap_day)), "2000-02-29 13:45");
    let later = UNIX_EPOCH + Duration::from_secs(1_800_000_000);
    assert_eq!(format_modified(Some(later)), "2027-01-15 08:00");
}

#[gpui::test]
async fn the_list_shows_every_diagram_with_its_title_kind_box_count_and_modified(
    cx: &mut TestAppContext,
) {
    let temp = TempDir::new().unwrap();
    let (first, second) = (temp.path().join("one"), temp.path().join("two"));
    write_diagram(&first, "flow", "Flow", 3, DiagramKind::Review);
    write_diagram(&first, "lone", "Lone", 1, DiagramKind::Freeform);
    write_diagram(&second, "deep", "Deep", 5, DiagramKind::Review);
    let store = new_store(cx, &temp.path().join("state"));
    let tasks = vec![
        ("t1".to_string(), first.clone()),
        ("t2".to_string(), second.clone()),
        ("t3".to_string(), temp.path().join("none")),
    ];
    for (_, dir) in &tasks {
        let dir = dir.clone();
        store
            .update(cx, |store, cx| {
                store.open_task(&dir, cx);
                store.reload(&dir, cx)
            })
            .await;
    }
    cx.run_until_parked();

    let found: Vec<Listed> = store.read_with(cx, |store, _| listed(&tasks, store));
    let ids: Vec<(&str, &str)> = found
        .iter()
        .map(|found| (found.task_id.as_str(), found.summary.slug.as_str()))
        .collect();
    assert_eq!(ids, [("t1", "flow"), ("t1", "lone"), ("t2", "deep")]);

    let labels: Vec<String> = found.iter().map(label).collect();
    assert_eq!(labels.len(), 3);
    for (label, (title, kind, boxes)) in labels.iter().zip([
        ("Flow", "review", "3 boxes"),
        ("Lone", "freeform", "1 box"),
        ("Deep", "review", "5 boxes"),
    ]) {
        assert!(label.starts_with(title), "{label}");
        assert!(label.contains(&format!("[{kind}]")), "{label}");
        assert!(label.contains(boxes), "{label}");
        assert!(!label.contains("unknown"), "{label} has a modified time");
    }
    assert!(!labels[1].contains("1 boxes"));

    // One task lists only its own.
    let own: Vec<Listed> = store.read_with(cx, |store, _| listed(&tasks[1..2], store));
    assert_eq!(own.len(), 1);
    assert_eq!(own[0].summary.boxes, 5);
}

#[test]
fn the_dump_names_the_active_diagram_and_has_no_view_without_a_tab() {
    let active = ActiveDiagram {
        task_id: "l1".to_string(),
        task_dir: PathBuf::from("/task"),
        slug: "flow".to_string(),
    };
    let dump = state_json(None, Some(&active));
    assert_eq!(dump["active"]["task"], "l1");
    assert_eq!(dump["active"]["slug"], "flow");
    assert!(dump["view"].is_null());
    assert!(state_json(None, None)["active"].is_null());
}

#[gpui::test]
async fn opening_a_listed_diagram_adds_one_tab_and_shows_it_again_instead_of_a_second(
    cx: &mut TestAppContext,
) {
    let app_state: Arc<AppState> = cx.update(|cx| {
        let app_state = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        DiagramSettings::register(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.diagram.get_or_insert_default().enabled = Some(true);
            });
        });
        assert!(DiagramSettings::get_global(cx).enabled);
        app_state
    });
    let temp = TempDir::new().unwrap();
    let task = temp.path().join("task");
    write_diagram(&task, "flow", "Flow", 2, DiagramKind::Review);
    let state_dir = temp.path().join("state");
    let store = cx.update(|cx| {
        let store = DiagramStore::install(app_state.fs.clone(), cx);
        store.update(cx, |store, _| store.set_state_dir(state_dir.clone()));
        store
    });
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let (workspace, cx) = cx.add_window_view(|window, cx| {
        Workspace::new(None, project.clone(), app_state.clone(), window, cx)
    });
    store
        .update(cx, |store, cx| {
            store.open_task(&task, cx);
            store.reload(&task, cx)
        })
        .await;
    let found = store.read_with(cx, |store, _| {
        listed(&[("l1".to_string(), task.clone())], store)
    });
    assert_eq!(found.len(), 1);

    for _ in 0..2 {
        workspace.update_in(cx, |workspace, window, cx| {
            open_tab(workspace, &found[0], window, cx)
        });
        cx.run_until_parked();
    }
    let views: Vec<Entity<DiagramView>> = workspace.read_with(cx, |workspace, cx| {
        workspace.items_of_type::<DiagramView>(cx).collect()
    });
    assert_eq!(views.len(), 1, "the second open shows the tab that is open");
    views[0].read_with(cx, |view, _| {
        assert_eq!(view.row(), ViewRow::new("l1", "flow"));
        assert_eq!(view.scene().boxes.len(), 2);
    });

    let dump = workspace.read_with(cx, |workspace, cx| {
        let view = workspace.active_item_as::<DiagramView>(cx).unwrap();
        let active = DiagramStore::global(cx).unwrap().read(cx).active().cloned();
        state_json(Some(view.read(cx)), active.as_ref())
    });
    assert_eq!(dump["view"]["boxes"], 2);
    assert_eq!(dump["view"]["zoom"], 1.0);
    assert_eq!(dump["view"]["pan"]["x"], 0.0);
    assert_eq!(dump["active"]["slug"], "flow");
}
