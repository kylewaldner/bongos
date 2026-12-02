//! Tests of the switcher extension seam: annotations, hidden rows and a handled kill.

use std::{cell::Cell, rc::Rc};

use bongos_minibuffer::{Candidate, ReadKeyView, SessionHandle};
use editor::Editor;
use gpui::{
    BorrowAppContext as _, Entity, EntityId, Focusable as _, SharedString, TestAppContext,
    VisualTestContext, WindowHandle,
};
use project::{Project, ProjectPath};
use serde_json::json;
use settings::{KeymapFile, SettingsStore};
use workspace::{AppState, ItemHandle, MultiWorkspace, Pane, Workspace, WorkspaceHandle as _};
use zed_actions::minibuffer;

use crate::actions::KillBuffer;
use crate::switcher::extensions::{HiddenRow, SwitcherExtension, register};
use crate::switcher::{HOST, candidates, start};

async fn setup(cx: &mut TestAppContext) -> (Entity<Workspace>, VisualTestContext) {
    let params = cx.update(|cx| {
        let params = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        command_palette_hooks::init(cx);
        editor::init(cx);
        bongos_minibuffer::init(cx);
        crate::init(cx);
        let bindings =
            KeymapFile::load_asset_allow_partial_failure("keymaps/specific-overrides.json", cx)
                .expect("the overrides keymap loads");
        cx.bind_keys(bindings);
        params
    });
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                let minibuffer = content.minibuffer.get_or_insert_default();
                minibuffer.enabled_for = Some(vec![HOST.to_string()]);
                minibuffer.style = Some(settings::MinibufferStyleContent::Minibuffer);
            });
        });
    });
    params
        .fs
        .as_fake()
        .insert_tree("/root", json!({ "a.txt": "a\n", "b.txt": "b\n" }))
        .await;
    let project = Project::test(params.fs.clone(), ["/root".as_ref()], cx).await;
    let window: WindowHandle<MultiWorkspace> =
        cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .expect("the window holds a workspace");
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    workspace.update_in(&mut cx, |workspace, window, cx| {
        window.focus(&workspace.focus_handle(cx), cx);
    });
    cx.run_until_parked();
    (workspace, cx)
}

async fn open(
    workspace: &Entity<Workspace>,
    pane: &Entity<Pane>,
    rel: &str,
    cx: &mut VisualTestContext,
) -> Entity<Editor> {
    let path: ProjectPath = cx
        .read(|cx| workspace.file_project_paths(cx))
        .into_iter()
        .find(|path| path.path.as_unix_str() == rel)
        .unwrap_or_else(|| panic!("{rel} is in the worktree"));
    let weak = pane.downgrade();
    let task = workspace.update_in(cx, |workspace, window, cx| {
        workspace.open_path(path, Some(weak), true, window, cx)
    });
    let item = task.await.expect("the file opens");
    cx.run_until_parked();
    cx.read(|cx| item.act_as::<Editor>(cx))
        .expect("a file opens as an editor")
}

fn active_pane(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Entity<Pane> {
    cx.read(|cx| workspace.read(cx).active_pane().clone())
}

fn items(pane: &Entity<Pane>, cx: &mut VisualTestContext) -> Vec<EntityId> {
    cx.read(|cx| pane.read(cx).items().map(|item| item.item_id()).collect())
}

fn rows(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Vec<Candidate> {
    cx.read(|cx| candidates(workspace.read(cx), cx))
}

fn summary(rows: &[Candidate]) -> Vec<(String, Option<String>)> {
    rows.iter()
        .map(|row| {
            (
                row.primary.to_string(),
                row.kind.as_ref().map(|kind| kind.to_string()),
            )
        })
        .collect()
}

fn open_switcher(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> SessionHandle {
    let handle = cx.update(|window, cx| start(workspace, window, cx));
    cx.run_until_parked();
    handle.expect("the switcher opens")
}

/// An extension with fixed answers.
#[derive(Default)]
struct Fake {
    annotation: Option<&'static str>,
    hidden: Vec<(&'static str, &'static str)>,
    kills: bool,
    opened: Rc<Cell<usize>>,
    kill_calls: Rc<Cell<usize>>,
}

impl SwitcherExtension for Fake {
    fn annotate(&self, _: &dyn ItemHandle, _: &gpui::App) -> Option<SharedString> {
        self.annotation.map(SharedString::from)
    }

    fn hidden_rows(&self, _: &Workspace, _: &gpui::App) -> Vec<HiddenRow> {
        self.hidden
            .iter()
            .map(|(label, kind)| {
                let opened = self.opened.clone();
                HiddenRow {
                    label: SharedString::from(*label),
                    kind: SharedString::from(*kind),
                    open: Rc::new(move |_, _, _| opened.set(opened.get() + 1)),
                }
            })
            .collect()
    }

    fn kill(&self, _: &dyn ItemHandle, _: &mut gpui::Window, _: &mut gpui::App) -> bool {
        self.kill_calls.set(self.kill_calls.get() + 1);
        self.kills
    }
}

fn install(extension: Fake, cx: &mut VisualTestContext) {
    cx.update(|_, cx| register(Rc::new(extension), cx));
}

#[gpui::test]
async fn an_annotation_shows_in_the_kind_of_the_row(cx: &mut TestAppContext) {
    let (workspace, mut cx) = setup(cx).await;
    let cx = &mut cx;
    let pane = active_pane(&workspace, cx);
    open(&workspace, &pane, "a.txt", cx).await;
    let plain = summary(&rows(&workspace, cx));
    let plain_kind = plain[0].1.clone().expect("an open item has a kind");

    install(
        Fake {
            annotation: Some("note"),
            ..Fake::default()
        },
        cx,
    );

    let annotated = summary(&rows(&workspace, cx));
    assert_eq!(annotated[0].1, Some(format!("note {plain_kind}")));
}

#[gpui::test]
async fn a_hidden_row_lists_after_the_open_items_and_confirming_it_runs_its_open(
    cx: &mut TestAppContext,
) {
    let (workspace, mut cx) = setup(cx).await;
    let cx = &mut cx;
    let pane = active_pane(&workspace, cx);
    open(&workspace, &pane, "a.txt", cx).await;
    open(&workspace, &pane, "b.txt", cx).await;
    let opened = Rc::new(Cell::new(0));
    install(
        Fake {
            hidden: vec![("Hidden thing", "extra")],
            opened: opened.clone(),
            ..Fake::default()
        },
        cx,
    );

    let listed = summary(&rows(&workspace, cx));
    let hidden = listed
        .iter()
        .position(|(label, _)| label == "Hidden thing")
        .expect("the hidden row is listed");
    assert_eq!(hidden, 2, "after both open items");
    assert_eq!(listed[hidden].1.as_deref(), Some("extra"));

    let handle = open_switcher(&workspace, cx);
    cx.update(|window, cx| handle.set_input("Hidden", window, cx));
    cx.run_until_parked();
    cx.dispatch_action(minibuffer::Confirm);
    cx.run_until_parked();
    assert_eq!(opened.get(), 1);
}

#[gpui::test]
async fn a_handled_kill_closes_no_item_and_asks_nothing(cx: &mut TestAppContext) {
    let (workspace, mut cx) = setup(cx).await;
    let cx = &mut cx;
    let pane = active_pane(&workspace, cx);
    let a = open(&workspace, &pane, "a.txt", cx).await;
    open(&workspace, &pane, "b.txt", cx).await;
    // A dirty item would be asked about by an ordinary kill.
    cx.update(|window, cx| a.update(cx, |editor, cx| editor.insert("X", window, cx)));
    cx.run_until_parked();
    let before = items(&pane, cx);
    let kill_calls = Rc::new(Cell::new(0));
    install(
        Fake {
            kills: true,
            kill_calls: kill_calls.clone(),
            ..Fake::default()
        },
        cx,
    );

    let handle = open_switcher(&workspace, cx);
    // The first row is the previous item, a.
    cx.dispatch_action(KillBuffer);
    cx.run_until_parked();

    assert_eq!(kill_calls.get(), 1);
    assert_eq!(items(&pane, cx), before);
    assert!(handle.is_open(), "the switcher stays");
    let prompt = cx.read(|cx| workspace.read(cx).active_modal::<ReadKeyView>(cx).is_some());
    assert!(!prompt, "nothing is asked");
}

#[gpui::test]
async fn with_no_extension_the_rows_are_unchanged(cx: &mut TestAppContext) {
    let (workspace, mut cx) = setup(cx).await;
    let cx = &mut cx;
    let pane = active_pane(&workspace, cx);
    open(&workspace, &pane, "a.txt", cx).await;
    open(&workspace, &pane, "b.txt", cx).await;
    let before = summary(&rows(&workspace, cx));

    install(Fake::default(), cx);

    assert_eq!(summary(&rows(&workspace, cx)), before);
    assert_eq!(before.len(), 2, "only the open items");
}

#[gpui::test]
async fn hidden_rows_filter_by_label(cx: &mut TestAppContext) {
    let (workspace, mut cx) = setup(cx).await;
    let cx = &mut cx;
    let pane = active_pane(&workspace, cx);
    open(&workspace, &pane, "a.txt", cx).await;
    let opened = Rc::new(Cell::new(0));
    install(
        Fake {
            hidden: vec![("Zebra", "extra"), ("Yak", "extra")],
            opened: opened.clone(),
            ..Fake::default()
        },
        cx,
    );

    let handle = open_switcher(&workspace, cx);
    cx.update(|window, cx| handle.set_input("Yak", window, cx));
    cx.run_until_parked();
    cx.dispatch_action(minibuffer::Confirm);
    cx.run_until_parked();

    assert_eq!(opened.get(), 1, "the only match opened");
}
