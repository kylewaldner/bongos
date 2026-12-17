//! The `chat` actions in the command palette follow `chats.enabled`. Split from the store tests
//! when the store moved to `bongos_chat_engine`: the palette is a UI concern and stays here.

use command_palette_hooks::CommandPaletteFilter;
use gpui::{TestAppContext, UpdateGlobal as _};
use settings::{Settings as _, SettingsStore};

use crate::{ChatsSettings, chat, init_palette};

fn set_chats_enabled(cx: &mut TestAppContext, enabled: bool) {
    cx.update(|cx| {
        SettingsStore::update_global(cx, |store, cx| {
            store.update_user_settings(cx, |content| {
                content.chats.get_or_insert_default().enabled = Some(enabled);
            });
        });
    });
}

/// Test settings with the `chats` settings registered and `chats.enabled` set to `chats_enabled`.
fn setup(cx: &mut TestAppContext, chats_enabled: bool) {
    cx.update(|cx| {
        let settings = SettingsStore::test(cx);
        cx.set_global(settings);
        ChatsSettings::register(cx);
    });
    set_chats_enabled(cx, chats_enabled);
}

#[gpui::test]
async fn actions_are_hidden_while_disabled(cx: &mut TestAppContext) {
    setup(cx, false);
    cx.update(|cx| {
        command_palette_hooks::init(cx);
        init_palette(cx);
    });
    let hidden = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let filter = CommandPaletteFilter::try_global(cx).unwrap();
            [
                filter.is_hidden(&chat::New),
                filter.is_hidden(&chat::TogglePanel),
                filter.is_hidden(&chat::SendRegion),
                filter.is_hidden(&chat::ToggleAllTasks),
            ]
        })
    };
    assert_eq!(hidden(cx), [true; 4]);
    set_chats_enabled(cx, true);
    assert_eq!(hidden(cx), [false; 4]);
    set_chats_enabled(cx, false);
    assert_eq!(hidden(cx), [true; 4]);
}

/// Chats are on in the default settings, so nothing needs to set `chats.enabled` and the actions
/// are shown; only a user who sets it false hides them.
#[gpui::test]
async fn chats_are_enabled_by_default(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let settings = SettingsStore::test(cx);
        cx.set_global(settings);
        ChatsSettings::register(cx);
        command_palette_hooks::init(cx);
        init_palette(cx);
        assert!(ChatsSettings::get_global(cx).enabled);
        let filter = CommandPaletteFilter::try_global(cx).unwrap();
        assert!(!filter.is_hidden(&chat::New));
        assert!(!filter.is_hidden(&chat::TogglePanel));
    });
    set_chats_enabled(cx, false);
    cx.update(|cx| {
        assert!(!ChatsSettings::get_global(cx).enabled);
        let filter = CommandPaletteFilter::try_global(cx).unwrap();
        assert!(filter.is_hidden(&chat::New));
    });
}
