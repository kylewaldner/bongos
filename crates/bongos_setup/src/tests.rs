use bongos_setup_model::{KeymapChoice, PromptStyleChoice};
use command_palette_hooks::CommandPaletteFilter;
use gpui::{BorrowAppContext as _, TestAppContext, VisualTestContext};
use project::Project;
use settings::{BaseKeymapContent, MinibufferStyleContent, SettingsStore};
use workspace::notifications::NotificationId;
use workspace::{AppState, MultiWorkspace, Workspace};

use crate::actions::LastToast;
use crate::controls::{
    EMACS_LINE, PROMPT_LINE, keymap_choices, keymap_from_content, keymap_to_content,
    prompt_style_choices, style_from_content, style_to_content,
};
use crate::{
    ENABLED_ACTIONS, GeneralSettingsView, OFF_MESSAGE, SetupPage, SetupToast, action_types,
};

fn use_default_settings(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        release_channel::init(semver::Version::new(0, 0, 0), cx);
        crate::init(cx);
    });
}

fn set_enabled(cx: &mut TestAppContext, enabled: bool) {
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.setup.get_or_insert_default().enabled = Some(enabled);
            });
        });
    });
}

fn palette_hidden(name: &str, cx: &mut TestAppContext) -> bool {
    cx.update(|cx| {
        let action = cx
            .build_action(name, None)
            .unwrap_or_else(|_| panic!("{name} is registered"));
        CommandPaletteFilter::try_global(cx)
            .expect("the palette filter exists")
            .is_hidden(&*action)
    })
}

#[gpui::test]
async fn setup_actions_are_hidden_while_off(cx: &mut TestAppContext) {
    cx.update(|cx| command_palette_hooks::init(cx));
    use_default_settings(cx);
    assert_eq!(ENABLED_ACTIONS.len(), action_types().len());
    set_enabled(cx, false);
    for name in ENABLED_ACTIONS {
        assert!(palette_hidden(name, cx), "{name} is hidden while off");
    }
}

#[gpui::test]
async fn setup_actions_are_shown_while_on(cx: &mut TestAppContext) {
    cx.update(|cx| command_palette_hooks::init(cx));
    use_default_settings(cx);
    set_enabled(cx, true);
    for name in ENABLED_ACTIONS {
        assert!(!palette_hidden(name, cx), "{name} shows while on");
    }
    set_enabled(cx, false);
    for name in ENABLED_ACTIONS {
        assert!(palette_hidden(name, cx), "{name} is hidden again");
    }
}

async fn workspace_with_actions(
    cx: &mut TestAppContext,
) -> (gpui::Entity<Workspace>, &mut VisualTestContext) {
    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        crate::init(cx);
        app_state
    });
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi, _| multi.workspace().clone())
        .unwrap();
    let cx = VisualTestContext::from_window(window.into(), cx).into_mut();
    workspace.update_in(cx, |workspace, window, cx| {
        crate::actions::register(workspace);
        window.focus(&gpui::Focusable::focus_handle(workspace, cx), cx)
    });
    cx.run_until_parked();
    (workspace, cx)
}

fn dispatch(name: &str, cx: &mut VisualTestContext) {
    let action = cx.update(|_, cx| cx.build_action(name, None).unwrap());
    cx.update(|window, cx| window.dispatch_action(action, cx));
    cx.run_until_parked();
}

fn toast_shown(workspace: &gpui::Entity<Workspace>, cx: &mut VisualTestContext) -> bool {
    workspace.read_with(cx, |workspace, _| {
        workspace
            .notification_ids()
            .contains(&NotificationId::unique::<SetupToast>())
    })
}

fn page_titles(workspace: &gpui::Entity<Workspace>, cx: &mut VisualTestContext) -> Vec<String> {
    workspace.read_with(cx, |workspace, cx| {
        workspace
            .active_pane()
            .read(cx)
            .items_of_type::<SetupPage>()
            .map(|page| page.read(cx).title().to_string())
            .collect()
    })
}

#[gpui::test]
async fn setup_dispatch_by_name_toasts_while_off_and_opens_a_page_while_on(
    cx: &mut TestAppContext,
) {
    let (workspace, cx) = workspace_with_actions(cx).await;
    set_enabled_in(cx, false);
    for name in ENABLED_ACTIONS {
        workspace.update(cx, |workspace, cx| {
            workspace.dismiss_notification(&NotificationId::unique::<SetupToast>(), cx)
        });
        dispatch(name, cx);
        assert!(toast_shown(&workspace, cx), "{name} shows the off toast");
        cx.update(|_, cx| assert_eq!(cx.global::<LastToast>().0, OFF_MESSAGE));
    }
    assert!(page_titles(&workspace, cx).is_empty());

    set_enabled_in(cx, true);
    dispatch("setup::RunFirstRunSetup", cx);
    assert!(page_titles(&workspace, cx).is_empty());
    let flows = |cx: &mut VisualTestContext| {
        workspace.read_with(cx, |workspace, cx| {
            workspace.items_of_type::<crate::SetupFlowView>(cx).count()
        })
    };
    assert_eq!(flows(cx), 1);
    dispatch("setup::RunFirstRunSetup", cx);
    assert_eq!(flows(cx), 1, "the flow already open is not opened twice");
    dispatch("settings::OpenGeneral", cx);
<<<<<<< HEAD
    assert_eq!(page_titles(&workspace, cx), vec!["Setup"]);
    let general_pages = |cx: &mut VisualTestContext| {
        workspace.read_with(cx, |workspace, cx| {
            workspace.items_of_type::<GeneralSettingsView>(cx).count()
        })
    };
    assert_eq!(general_pages(cx), 1);
    dispatch("settings::OpenGeneral", cx);
    assert_eq!(
        general_pages(cx),
        1,
        "the open page is focused, not opened again"
    );
=======
    assert_eq!(page_titles(&workspace, cx), vec!["General settings"]);
>>>>>>> origin/topic/43-first-run-setup
}

fn set_enabled_in(cx: &mut VisualTestContext, enabled: bool) {
    cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.setup.get_or_insert_default().enabled = Some(enabled);
            });
        });
    });
}

#[test]
fn keymap_rows_offer_none_only_when_it_is_current() {
    for current in [KeymapChoice::Emacs, KeymapChoice::Vim, KeymapChoice::VsCode] {
        let rows = keymap_choices(current);
        let titles: Vec<_> = rows.iter().map(|row| row.title.to_string()).collect();
        assert_eq!(titles, ["Emacs", "Vim", "VS Code"]);
        assert_eq!(rows.iter().filter(|row| row.selected).count(), 1);
        assert!(rows.iter().all(|row| !row.line.is_empty()));
    }
    let rows = keymap_choices(KeymapChoice::None);
    let titles: Vec<_> = rows.iter().map(|row| row.title.to_string()).collect();
    assert_eq!(titles, ["Emacs", "Vim", "VS Code", "None (current)"]);
    assert!(rows[3].selected);

    for choice in [
        KeymapChoice::Emacs,
        KeymapChoice::Vim,
        KeymapChoice::VsCode,
        KeymapChoice::None,
    ] {
        assert_eq!(keymap_from_content(keymap_to_content(choice)), choice);
    }
    assert_eq!(
        keymap_from_content(BaseKeymapContent::JetBrains),
        KeymapChoice::Emacs
    );
    for choice in [PromptStyleChoice::Modal, PromptStyleChoice::Minibuffer] {
        assert_eq!(style_from_content(style_to_content(choice)), choice);
    }
    assert_eq!(
        style_to_content(PromptStyleChoice::Minibuffer),
        MinibufferStyleContent::Minibuffer
    );
}

#[test]
fn the_emacs_and_prompt_lines_carry_the_prd_words() {
    let rows = keymap_choices(KeymapChoice::Emacs);
    let emacs = rows[0].line.to_string();
    assert_eq!(emacs, EMACS_LINE);
    assert!(emacs.contains("C-c"));
    assert!(emacs.contains(
        "prefix and the bindings of features 06 to 17; modal prompts work with every keymap"
    ));

    let prompts = prompt_style_choices();
    assert_eq!(prompts[0].title.as_ref(), "Modal dialog");
    assert_eq!(prompts[1].title.as_ref(), "Minibuffer (the bottom strip)");
    assert_eq!(prompts[1].line.as_ref(), PROMPT_LINE);
    assert!(PROMPT_LINE.contains("covers commands, full repository searches and file finds"));
}

#[test]
fn setup_crates_depend_on_no_network_crate() {
    const FORBIDDEN: [&str; 4] = ["http_client", "reqwest_client", "client", "cloud_api_"];
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("..");
    for krate in ["bongos_setup", "bongos_setup_model"] {
        let path = root.join(krate).join("Cargo.toml");
        let text = std::fs::read_to_string(&path).expect("the manifest reads");
        for line in text.lines() {
            let name = line
                .trim()
                .split(|c: char| c == ' ' || c == '=' || c == '.')
                .next()
                .unwrap_or("");
            for forbidden in FORBIDDEN {
                let hit = if forbidden.ends_with('_') {
                    name.starts_with(forbidden)
                } else {
                    name == forbidden
                };
                assert!(!hit, "{krate} depends on {name}");
            }
        }
    }
}
