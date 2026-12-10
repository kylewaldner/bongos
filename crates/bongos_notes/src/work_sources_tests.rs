//! Tests of the notes in the Work panel: the `Notes` section of a task's details, RET on one of
//! its rows, and no chip for a task without notes.

use std::path::PathBuf;
use std::sync::Arc;

use bongos_work::{RowChipsRegistry, TaskSectionsRegistry};
use db::AppDatabase;
use editor::Editor;
use fs::{FakeFs, Fs as _};
use gpui::{AppContext as _, TestAppContext, VisualTestContext};
use project::Project;
use settings::Settings as _;
use workspace::{AppState, MultiWorkspace};

use crate::NotesSettings;
use crate::counts::NoteCounts;
use crate::counts_tests::{GROUP, LEAF, PROJECT, set_enabled, tree, write};
use crate::work_sources::{self, SECTION_TITLE, SOURCE};

/// Notes on, the counts over `fs` as the global ones, and both sources registered.
fn install(fs: Arc<FakeFs>, cx: &mut TestAppContext) {
    cx.update(|cx| NotesSettings::register(cx));
    set_enabled(cx, true);
    cx.update(|cx| {
        let counts = cx.new(|cx| NoteCounts::new(fs, None, cx));
        counts.update(cx, |counts, cx| counts.set_tree(Some(tree()), cx));
        NoteCounts::set_global(counts, cx);
        work_sources::init(cx);
    });
    cx.run_until_parked();
}

#[gpui::test]
async fn the_section_lists_the_notes_and_return_opens_a_text_note(cx: &mut TestAppContext) {
    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        editor::init(cx);
        cx.set_global(AppDatabase::test_new());
        app_state
    });
    let fs = app_state.fs.as_fake();
    for dir in [PROJECT, GROUP, LEAF] {
        fs.create_dir(std::path::Path::new(dir)).await.unwrap();
    }
    write(&fs, format!("{LEAF}/notes/plan.md"), "# The plan\n").await;
    write(
        &fs,
        format!("{LEAF}/notes/site.link.toml"),
        "url = \"https://example.com/page\"\ntitle = \"Site\"\nkind = \"link\"\n",
    )
    .await;
    install(fs.clone(), cx);

    let sections = cx.update(|cx| TaskSectionsRegistry::sections("l1", false, cx));
    assert_eq!(sections.len(), 1);
    let (name, section) = &sections[0];
    assert_eq!(name, SOURCE);
    assert_eq!(section.title, SECTION_TITLE);
    assert_eq!(section.header, "2 notes");
    let rows: Vec<(&str, &str)> = section
        .rows
        .iter()
        .map(|row| (row.id.as_str(), row.text.as_str()))
        .collect();
    assert_eq!(
        rows,
        vec![
            ("notes/plan.md", "text  The plan"),
            ("notes/site.link.toml", "link  Site"),
        ]
    );
    let summaries = cx.update(|cx| TaskSectionsRegistry::summaries("l1", cx));
    assert_eq!(summaries, vec!["Notes: 2 notes"]);

    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let workspace = window
        .read_with(cx, |multi, _| multi.workspace().clone())
        .unwrap();
    let cx = VisualTestContext::from_window(window.into(), cx).into_mut();
    cx.update(|window, cx| {
        TaskSectionsRegistry::activate(SOURCE, "l1", "notes/plan.md", window, cx)
    });
    cx.run_until_parked();

    let opened = workspace.update(cx, |workspace, cx| {
        workspace.active_item_as::<Editor>(cx)?;
        let path = workspace.active_item(cx)?.project_path(cx)?;
        project.read(cx).absolute_path(&path, cx)
    });
    assert_eq!(opened, Some(PathBuf::from(format!("{LEAF}/notes/plan.md"))));
}

#[gpui::test]
async fn a_task_without_notes_has_no_chip(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = settings::SettingsStore::test(cx);
        cx.set_global(store);
    });
    let fs = FakeFs::new(cx.executor());
    for dir in [PROJECT, GROUP, LEAF] {
        fs.create_dir(std::path::Path::new(dir)).await.unwrap();
    }
    write(&fs, format!("{LEAF}/notes/one.md"), "# One\n").await;
    install(fs.clone(), cx);

    let chips = |id: &str, cx: &mut TestAppContext| -> Vec<String> {
        cx.update(|cx| {
            RowChipsRegistry::chips(id, cx)
                .into_iter()
                .map(|chip| chip.to_string())
                .collect()
        })
    };
    assert_eq!(chips("l1", cx), vec!["1 note"]);
    assert!(
        chips("g1", cx).is_empty(),
        "the group has no notes of its own"
    );
    assert!(chips("top", cx).is_empty());
    let sections = cx.update(|cx| TaskSectionsRegistry::sections("g1", false, cx));
    assert!(sections.is_empty());
}
