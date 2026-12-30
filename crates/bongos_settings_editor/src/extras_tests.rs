use std::cell::Cell;
use std::rc::Rc;

use editor::Editor;
use gpui::{
    AnyView, AppContext as _, Entity, Focusable as _, IntoElement as _, KeyBinding, Modifiers,
    ParentElement as _, Render, TestAppContext, VisualTestContext,
};
use serde_json::{Value, json};
use settings::KeymapFile;
use ui::{Label, prelude::*};
use workspace::Workspace;

use crate::extras::{ExtraRow, Placement, register_extra};
use crate::view::{Entry, ExtraPlace, SUB_PAGE_BACK_SELECTOR, TestSchema, no_setting_text};
use crate::{SettingsEditorView, open_at_path};

fn schema() -> Value {
    json!({
        "type": "object",
        "properties": {
            "ui_font_size": {
                "type": "integer", "x-label": "UI font size", "x-section": "Appearance"
            },
            "audio.experimental.output_audio_device": {
                "type": "string", "x-label": "Output device", "x-section": "Audio"
            },
            "work": {
                "type": "object",
                "properties": {
                    "cross_task_edges": {
                        "type": "boolean", "x-label": "Cross task edges", "x-section": "Work"
                    }
                }
            }
        }
    })
}

fn extra(anchor: &'static str, placement: Placement, drawn: Option<Rc<Cell<usize>>>) -> ExtraRow {
    ExtraRow {
        anchor,
        placement,
        label: anchor.into(),
        render: Rc::new(move |_, _| {
            if let Some(drawn) = &drawn {
                drawn.set(drawn.get() + 1);
            }
            Label::new(anchor).into_any_element()
        }),
    }
}

struct Page;

impl Render for Page {
    fn render(
        &mut self,
        _: &mut gpui::Window,
        _: &mut gpui::Context<Self>,
    ) -> impl gpui::IntoElement {
        div().child("a sub page")
    }
}

gpui::actions!(extras_tests, [QuitStandIn]);

struct FieldPage {
    field: Entity<Editor>,
    quit_ran: Rc<Cell<bool>>,
}

impl Render for FieldPage {
    fn render(
        &mut self,
        _: &mut gpui::Window,
        _: &mut gpui::Context<Self>,
    ) -> impl gpui::IntoElement {
        let quit_ran = self.quit_ran.clone();
        div()
            .on_action(move |_: &QuitStandIn, _, _| quit_ran.set(true))
            .child(self.field.clone())
    }
}

/// Opens the editor over [`schema`] with `extras` registered and draws it once.
async fn open_editor(
    extras: Vec<ExtraRow>,
    cx: &mut TestAppContext,
) -> (
    Entity<Workspace>,
    Entity<SettingsEditorView>,
    &mut VisualTestContext,
) {
    let (workspace, cx) = crate::tests::workspace_with_actions(cx).await;
    cx.update(|_, cx| {
        cx.set_global(TestSchema(schema()));
        for row in extras {
            register_extra(row, cx);
        }
    });
    workspace.update_in(cx, |workspace, window, cx| {
        crate::view::open_or_focus(workspace, window, cx);
    });
    cx.run_until_parked();
    draw(cx);
    let view = workspace.read_with(cx, |workspace, cx| {
        workspace
            .item_of_type::<SettingsEditorView>(cx)
            .expect("the editor is open")
    });
    (workspace, view, cx)
}

fn draw(cx: &mut VisualTestContext) {
    cx.update(|window, cx| window.draw(cx).clear());
}

fn entries(view: &Entity<SettingsEditorView>, cx: &mut VisualTestContext) -> Vec<Entry> {
    view.read_with(cx, |view, _| view.drawn_model().entries())
}

fn index_of_row(
    view: &Entity<SettingsEditorView>,
    path: &str,
    cx: &mut VisualTestContext,
) -> usize {
    view.read_with(cx, |view, _| {
        view.entries_now()
            .iter()
            .position(|entry| match *entry {
                Entry::Row(section, row) => {
                    view.drawn_model().sections[section].rows[row]
                        .path
                        .to_string()
                        == path
                }
                _ => false,
            })
            .unwrap_or_else(|| panic!("no row {path}"))
    })
}

fn is_focused(view: &Entity<SettingsEditorView>, index: usize, cx: &mut VisualTestContext) -> bool {
    let handle = view
        .read_with(cx, |view, _| view.entry_focus(index))
        .expect("the item has a focus handle");
    cx.update(|window, _| handle.is_focused(window))
}

#[gpui::test]
async fn an_after_row_extra_draws_inside_its_settings_section(cx: &mut TestAppContext) {
    let (_workspace, view, cx) = open_editor(
        vec![extra(
            "audio.extra",
            Placement::AfterRow("audio.experimental.output_audio_device"),
            None,
        )],
        cx,
    )
    .await;
    let model = view.read_with(cx, |view, _| view.drawn_model().clone());
    let section = model
        .sections
        .iter()
        .position(|section| section.title == "Audio")
        .expect("the Audio section exists");
    assert_eq!(model.extras.len(), 1);
    assert_eq!(model.extras[0].place, ExtraPlace::AfterRow(section, 0));
    let entries = entries(&view, cx);
    let row = entries
        .iter()
        .position(|entry| *entry == Entry::Row(section, 0))
        .unwrap();
    assert_eq!(entries[row + 1], Entry::Extra(0), "{entries:?}");
    assert!(
        view.read_with(cx, |view, _| view.drawn_items().contains(&(row + 1))),
        "the extra row was drawn"
    );
}

#[gpui::test]
async fn a_section_extra_draws_after_the_schema_sections(cx: &mut TestAppContext) {
    let (_workspace, view, cx) = open_editor(
        vec![
            extra("p.one", Placement::Section("Providers"), None),
            extra("o.one", Placement::Section("Others"), None),
            extra("p.two", Placement::Section("Providers"), None),
        ],
        cx,
    )
    .await;
    let model = view.read_with(cx, |view, _| view.drawn_model().clone());
    assert_eq!(model.extra_sections, vec!["Providers", "Others"]);
    let entries = entries(&view, cx);
    let schema_sections = model.sections.len();
    let tail = entries
        .iter()
        .position(|entry| *entry == Entry::ExtraSectionTitle(0))
        .expect("the extra section is drawn");
    assert!(
        entries[..tail].contains(&Entry::SectionTitle(schema_sections - 1)),
        "every schema section comes first: {entries:?}"
    );
    assert_eq!(
        entries[tail..],
        [
            Entry::ExtraSectionTitle(0),
            Entry::Extra(0),
            Entry::Extra(2),
            Entry::ExtraSectionTitle(1),
            Entry::Extra(1),
        ]
    );
}

#[gpui::test]
async fn open_at_path_focuses_a_nested_row_a_dotted_key_and_an_extra_anchor(
    cx: &mut TestAppContext,
) {
    let (workspace, view, cx) = open_editor(
        vec![extra("p.one", Placement::Section("Providers"), None)],
        cx,
    )
    .await;
    for path in [
        "work.cross_task_edges",
        "audio.experimental.output_audio_device",
    ] {
        workspace.update_in(cx, |workspace, window, cx| {
            open_at_path(workspace, path, window, cx)
        });
        draw(cx);
        let index = index_of_row(&view, path, cx);
        assert!(is_focused(&view, index, cx), "{path} has the focus");
    }
    workspace.update_in(cx, |workspace, window, cx| {
        open_at_path(workspace, "p.one", window, cx)
    });
    draw(cx);
    let index = view.read_with(cx, |view, _| {
        view.entries_now()
            .iter()
            .position(|entry| *entry == Entry::Extra(0))
            .unwrap()
    });
    assert!(is_focused(&view, index, cx), "the extra row has the focus");
    assert_eq!(
        view.read_with(cx, |view, _| view.missing_path().map(str::to_string)),
        None
    );
}

#[gpui::test]
async fn an_unknown_path_opens_at_the_top_with_a_line_until_the_next_open(cx: &mut TestAppContext) {
    let (workspace, view, cx) = open_editor(Vec::new(), cx).await;
    workspace.update_in(cx, |workspace, window, cx| {
        open_at_path(workspace, "no.such.setting", window, cx)
    });
    draw(cx);
    view.read_with(cx, |view, _| {
        assert_eq!(view.missing_path(), Some("no.such.setting"));
        assert_eq!(view.entries_now()[1], Entry::NoSetting);
        assert_eq!(view.entries_now()[0], Entry::Title);
    });
    assert_eq!(
        no_setting_text("no.such.setting"),
        "No setting named `no.such.setting`"
    );
    workspace.update_in(cx, |workspace, window, cx| {
        open_at_path(workspace, "ui_font_size", window, cx)
    });
    draw(cx);
    view.read_with(cx, |view, _| {
        assert_eq!(view.missing_path(), None);
        assert!(!view.entries_now().contains(&Entry::NoSetting));
    });
}

#[gpui::test]
async fn a_sub_page_closes_on_cancel_and_on_back_with_focus_on_its_row(cx: &mut TestAppContext) {
    let (_workspace, view, cx) = open_editor(
        vec![extra("p.one", Placement::Section("Providers"), None)],
        cx,
    )
    .await;
    let index = view.read_with(cx, |view, _| {
        view.entries_now()
            .iter()
            .position(|entry| *entry == Entry::Extra(0))
            .unwrap()
    });
    let page: AnyView = cx.new(|_| Page).into();
    for by_back in [false, true] {
        let handle = view
            .read_with(cx, |view, _| view.entry_focus(index))
            .expect("the extra row has a handle");
        cx.update(|window, cx| window.focus(&handle, cx));
        view.update_in(cx, |view, window, cx| {
            view.open_sub_page("Sub page", page.clone(), window, cx)
        });
        cx.run_until_parked();
        assert!(view.read_with(cx, |view, _| view.has_sub_page()));
        assert!(!cx.update(|window, _| handle.is_focused(window)));
        if by_back {
            let bounds = cx
                .debug_bounds(SUB_PAGE_BACK_SELECTOR)
                .expect("the Back button is drawn");
            cx.simulate_click(bounds.center(), Modifiers::none());
        } else {
            cx.dispatch_action(menu::Cancel);
        }
        cx.run_until_parked();
        assert!(!view.read_with(cx, |view, _| view.has_sub_page()));
        assert!(
            cx.update(|window, _| handle.is_focused(window)),
            "the row has the focus again (back: {by_back})"
        );
        draw(cx);
    }
}

#[gpui::test]
async fn ctrl_g_in_a_sub_page_text_field_closes_the_page(cx: &mut TestAppContext) {
    let (_workspace, view, cx) = open_editor(Vec::new(), cx).await;
    cx.update(|_, cx| {
        // The emacs keymap binds ctrl-g to `emacs::KeyboardQuit` in its `Editor` blocks, an action
        // this crate does not link. The same keymap is loaded with that action replaced by one
        // the page handles, so it runs unless the sub page block outranks it.
        let keymap = if cfg!(target_os = "macos") {
            "keymaps/macos/emacs.json"
        } else {
            "keymaps/linux/emacs.json"
        };
        let sections: Vec<Value> = KeymapFile::asset_sections(keymap)
            .unwrap()
            .into_iter()
            .filter_map(|mut section| {
                // Only ctrl-g, so the other actions this crate does not link are not loaded.
                let bindings = section.get_mut("bindings")?.as_object_mut()?;
                bindings.retain(|key, _| key == "ctrl-g");
                if bindings.is_empty() {
                    return None;
                }
                let text = section.to_string();
                let text = text.replace("emacs::KeyboardQuit", "extras_tests::QuitStandIn");
                let section: Value = serde_json::from_str(&text).unwrap();
                let context = section.get("context").and_then(Value::as_str);
                matches!(
                    context,
                    None | Some("Editor") | Some("SettingsEditorSubPage > Editor")
                )
                .then_some(section)
            })
            .collect();
        let bindings = KeymapFile::load_asset_sections(keymap, sections, None, cx).unwrap();
        cx.bind_keys(bindings);
    });
    let field = cx.update(|window, cx| cx.new(|cx| Editor::single_line(window, cx)));
    let quit_ran = Rc::new(Cell::new(false));
    let page: AnyView = cx
        .new(|_| FieldPage {
            field: field.clone(),
            quit_ran: quit_ran.clone(),
        })
        .into();
    view.update_in(cx, |view, window, cx| {
        view.open_sub_page("Sub page", page, window, cx)
    });
    draw(cx);
    cx.update(|window, cx| window.focus(&field.focus_handle(cx), cx));
    draw(cx);
    cx.simulate_keystrokes("ctrl-g");
    cx.run_until_parked();
    assert!(!view.read_with(cx, |view, _| view.has_sub_page()));
    assert!(!quit_ran.get(), "the text field's own ctrl-g did not run");
}

#[gpui::test]
async fn an_extra_row_render_leaves_the_draft_empty(cx: &mut TestAppContext) {
    let drawn = Rc::new(Cell::new(0));
    let (_workspace, view, cx) = open_editor(
        vec![
            extra(
                "after",
                Placement::AfterRow("ui_font_size"),
                Some(drawn.clone()),
            ),
            extra(
                "section",
                Placement::Section("Providers"),
                Some(drawn.clone()),
            ),
        ],
        cx,
    )
    .await;
    draw(cx);
    assert!(drawn.get() >= 2, "both extra rows drew ({})", drawn.get());
    let file = view.read_with(cx, |view, _| view.file().clone());
    let draft = file.read_with(cx, |file, _| file.draft.clone());
    assert!(draft.staged.is_empty());
}
