//! What the bar shows after the keymap or the command palette filter changes: the menus are set
//! again, an entry shows the binding the live keymap gives its action, and an entry the palette
//! hides is not in the bar.
//!
//! The test platform keeps no menus, so `menus::set_menus` records every bar it sets, with the
//! binding the keymap gives each entry at that moment (what a platform menu shows).

use std::path::PathBuf;
use std::sync::Arc;

use command_palette_hooks::CommandPaletteFilter;
use gpui::{Action, App, Global, Keymap, Menu, MenuItem, TestAppContext, actions};
use settings::BaseKeymap;
use workspace::AppState;

use super::{Entry, MenuSpec, build_filtered};
use crate::zed::keybinding_profile_tests::{keys_of, load_profile};
use crate::zed::tests::init_keymap_test;

actions!(menu_binding_hidden, [HiddenOne, HiddenTwo]);
actions!(menu_binding_kept, [Kept]);

/// One action entry of a bar that was set.
#[derive(Clone, Debug, PartialEq)]
struct Row {
    path: String,
    action: &'static str,
    /// The binding text the entry shows, `None` for an entry with no binding.
    binding: Option<String>,
}

#[derive(Default)]
struct SetLog {
    sets: Vec<Vec<Row>>,
    /// The actions of the entries of the last set, in the order of its rows.
    last_actions: Vec<Box<dyn Action>>,
}

impl Global for SetLog {}

/// The binding shown for `action`: the last one the keymap gives it.
fn binding_text(keymap: &Keymap, action: &dyn Action) -> Option<String> {
    keymap
        .bindings_for_action(action)
        .last()
        .map(|binding| keys_of(binding).join(" "))
}

fn rows(
    path: &str,
    items: &[MenuItem],
    keymap: &Keymap,
    out: &mut Vec<Row>,
    actions: &mut Vec<Box<dyn Action>>,
) {
    for item in items {
        match item {
            MenuItem::Action { name, action, .. } => {
                out.push(Row {
                    path: format!("{path}/{name}"),
                    action: action.name(),
                    binding: binding_text(keymap, action.as_ref()),
                });
                actions.push(action.boxed_clone());
            }
            MenuItem::Submenu(menu) => rows(
                &format!("{path}/{}", menu.name),
                &menu.items,
                keymap,
                out,
                actions,
            ),
            MenuItem::SystemMenu(_) | MenuItem::Separator => {}
        }
    }
}

/// Called by `menus::set_menus` with the bar about to be set.
pub(super) fn record(menus: &[Menu], cx: &mut App) {
    let keymap = cx.key_bindings();
    let (mut set, mut actions) = (Vec::new(), Vec::new());
    for menu in menus {
        rows(
            &menu.name,
            &menu.items,
            &keymap.borrow(),
            &mut set,
            &mut actions,
        );
    }
    let log = cx.default_global::<SetLog>();
    log.sets.push(set);
    log.last_actions = actions;
}

fn sets(cx: &TestAppContext) -> Vec<Vec<Row>> {
    cx.update(|cx| {
        cx.try_global::<SetLog>()
            .map_or_else(Vec::new, |log| log.sets.clone())
    })
}

fn shown(set: &[Row], action: &str) -> Option<Option<String>> {
    set.iter()
        .find(|row| row.action == action)
        .map(|row| row.binding.clone())
}

const FORWARD: &str = "isearch::Forward";

async fn save(app_state: &Arc<AppState>, path: &std::path::Path, content: &str) {
    app_state
        .fs
        .save(path, &content.into(), Default::default())
        .await
        .unwrap();
}

/// Starts the keymap and settings watchers the way the app does, over a fake file system holding
/// `base` as the base keymap and `user_keymap` as `/keymap.json`, with the bar kept in step.
async fn start(cx: &mut TestAppContext, base: &str, user_keymap: &str) -> Arc<AppState> {
    let executor = cx.executor();
    let app_state = init_keymap_test(cx);
    save(
        &app_state,
        paths::settings_file(),
        &format!(r#"{{"base_keymap": "{base}"}}"#),
    )
    .await;
    save(&app_state, "/keymap.json".as_ref(), user_keymap).await;
    executor.run_until_parked();
    cx.update(|cx| {
        command_palette_hooks::init(cx);
        let (keymap_rx, keymap_watcher) = settings::watch_config_file(
            &executor,
            app_state.fs.clone(),
            PathBuf::from("/keymap.json"),
        );
        crate::zed::watch_settings_files(app_state.fs.clone(), cx);
        crate::zed::handle_keymap_file_changes(keymap_rx, keymap_watcher, cx);
        super::init(cx);
    });
    executor.run_until_parked();
    app_state
}

#[gpui::test]
async fn a_base_keymap_switch_sets_the_bar_again_with_the_new_bindings(cx: &mut TestAppContext) {
    let app_state = start(cx, "Emacs", "[]").await;
    let before = sets(cx);
    assert_eq!(
        shown(before.last().unwrap(), FORWARD),
        Some(Some("ctrl-s".to_string()))
    );

    save(
        &app_state,
        paths::settings_file(),
        r#"{"base_keymap": "VSCode"}"#,
    )
    .await;
    cx.executor().run_until_parked();

    let after = sets(cx);
    assert_eq!(after.len(), before.len() + 1, "the bar is set again");
    let now = after.last().unwrap();
    // Every entry shows what the VS Code profile binds, which is nothing for isearch.
    let vscode = Keymap::new(load_profile(BaseKeymap::VSCode, false, false, cx));
    let expected: Vec<Option<String>> = cx.update(|cx| {
        cx.global::<SetLog>()
            .last_actions
            .iter()
            .map(|action| binding_text(&vscode, action.as_ref()))
            .collect()
    });
    assert_eq!(
        now.iter()
            .map(|row| row.binding.clone())
            .collect::<Vec<_>>(),
        expected
    );
    assert_eq!(shown(now, FORWARD), Some(None));
    let previous = before.last().unwrap();
    assert!(
        now.iter()
            .zip(previous)
            .any(|(now, previous)| now.binding != previous.binding),
        "the switch changes at least one shown binding"
    );
}

#[gpui::test]
async fn a_user_keymap_row_rebinding_an_entry_shows_after_the_reload(cx: &mut TestAppContext) {
    let app_state = start(cx, "Emacs", "[]").await;
    let before = sets(cx);

    save(
        &app_state,
        "/keymap.json".as_ref(),
        r#"[{"bindings": {"ctrl-alt-j": "isearch::Forward"}}]"#,
    )
    .await;
    cx.executor().run_until_parked();

    let after = sets(cx);
    assert_eq!(after.len(), before.len() + 1, "the bar is set again");
    assert_eq!(
        shown(after.last().unwrap(), FORWARD),
        Some(Some("ctrl-alt-j".to_string()))
    );
}

#[gpui::test]
async fn an_entry_with_no_binding_shows_no_binding_text(cx: &mut TestAppContext) {
    start(cx, "None", "[]").await;
    let set = sets(cx).pop().unwrap();
    // The entry is in the bar, and no base keymap binds it.
    assert_eq!(shown(&set, FORWARD), Some(None));
}

#[gpui::test]
async fn an_unreadable_user_keymap_leaves_the_previous_bindings(cx: &mut TestAppContext) {
    let app_state = start(
        cx,
        "Emacs",
        r#"[{"bindings": {"ctrl-alt-j": "isearch::Forward"}}]"#,
    )
    .await;
    let before = sets(cx);
    assert_eq!(
        shown(before.last().unwrap(), FORWARD),
        Some(Some("ctrl-alt-j".to_string()))
    );

    save(&app_state, "/keymap.json".as_ref(), "[{").await;
    cx.executor().run_until_parked();

    let after = sets(cx);
    assert_eq!(after.len(), before.len(), "nothing is reloaded");
    let live = cx.update(|cx| {
        binding_text(
            &cx.key_bindings().borrow(),
            &bongos_isearch::actions::Forward,
        )
    });
    assert_eq!(live, Some("ctrl-alt-j".to_string()));
}

#[gpui::test]
async fn hiding_a_namespace_drops_its_entries_and_sets_the_bar_again(cx: &mut TestAppContext) {
    start(cx, "Emacs", "[]").await;
    let before = sets(cx);
    let previous = before.last().unwrap();
    let hidden = previous
        .iter()
        .filter(|row| row.action.starts_with("isearch::"))
        .count();
    assert!(hidden > 0, "the bar has isearch entries");

    cx.update(|cx| {
        CommandPaletteFilter::update_global(cx, |filter, _| filter.hide_namespace("isearch"))
    });
    cx.executor().run_until_parked();

    let after = sets(cx);
    assert_eq!(after.len(), before.len() + 1, "the bar is set again");
    let now = after.last().unwrap();
    assert!(now.iter().all(|row| !row.action.starts_with("isearch::")));
    assert_eq!(now.len(), previous.len() - hidden);

    cx.update(|cx| {
        CommandPaletteFilter::update_global(cx, |filter, _| filter.show_namespace("isearch"))
    });
    cx.executor().run_until_parked();
    assert_eq!(sets(cx).last().unwrap(), previous);
}

#[gpui::test]
async fn a_filter_change_and_a_keymap_reload_set_the_same_bar_twice(cx: &mut TestAppContext) {
    let app_state = start(cx, "Emacs", "[]").await;
    let before = sets(cx).len();

    cx.update(|cx| {
        CommandPaletteFilter::update_global(cx, |filter, _| filter.hide_namespace("isearch"))
    });
    cx.executor().run_until_parked();
    save(&app_state, "/keymap.json".as_ref(), "[ ]").await;
    cx.executor().run_until_parked();

    let all = sets(cx);
    assert_eq!(all.len(), before + 2);
    assert_eq!(all[before], all[before + 1]);
    assert!(
        all[before]
            .iter()
            .all(|row| !row.action.starts_with("isearch::"))
    );
}

#[test]
fn a_menu_emptied_by_the_filter_is_dropped_with_its_stray_separators() {
    let specs = vec![
        MenuSpec::new(
            "Gone",
            vec![
                Entry::action("One", HiddenOne),
                Entry::Separator,
                Entry::Submenu(MenuSpec::new(
                    "Inner",
                    vec![Entry::action("Two", HiddenTwo)],
                )),
            ],
        ),
        MenuSpec::new(
            "Stays",
            vec![
                Entry::action("One", HiddenOne),
                Entry::Separator,
                Entry::action("Three", Kept),
                Entry::Separator,
                Entry::action("Two", HiddenTwo),
            ],
        ),
    ];
    let mut filter = CommandPaletteFilter::default();
    filter.hide_namespace("menu_binding_hidden");
    let menus = build_filtered(specs, Some(&filter));
    assert_eq!(menus.len(), 1);
    assert_eq!(menus[0].name.as_ref(), "Stays");
    assert_eq!(menus[0].items.len(), 1);
    assert!(matches!(&menus[0].items[0], MenuItem::Action { name, .. } if name == "Three"));
}
