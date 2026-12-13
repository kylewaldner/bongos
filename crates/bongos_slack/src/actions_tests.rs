//! The `slack` actions are hidden while `slack.enabled` is false and shown while it is true
//! (the default). `slack: dump state` is shown only in dev builds (debug assertions).

use command_palette_hooks::CommandPaletteFilter;
use gpui::{BorrowAppContext as _, TestAppContext};
use settings::{Settings as _, SettingsStore};

use crate::{SlackSettings, action_types};

const NAMES: &[&str] = &[
    "slack::Connect",
    "slack::Disconnect",
    "slack::Status",
    "slack::ReadChannel",
    "slack::ReadThread",
    "slack::LoadOlderMessages",
    "slack::Post",
    "slack::Reply",
    "slack::AllowChannel",
    "slack::DisallowChannel",
    "slack::ReviewPendingPosts",
    "slack::DumpState",
];

fn set_enabled(cx: &mut TestAppContext, enabled: Option<bool>) {
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| match enabled {
                Some(enabled) => content.slack.get_or_insert_default().enabled = Some(enabled),
                None => content.slack = None,
            });
        });
    });
}

/// Whether `name` is hidden while Slack is on: only the dump, and only outside dev builds.
fn hidden_while_on(name: &str) -> bool {
    name == "slack::DumpState" && !crate::dump::available()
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
fn actions_show_by_default_and_hide_while_off(cx: &mut TestAppContext) {
    cx.update(|cx| {
        command_palette_hooks::init(cx);
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        crate::init(cx);
        crate::init_palette(cx);
    });

    assert_eq!(NAMES.len(), action_types().len(), "every action is listed");
    cx.update(|cx| assert!(SlackSettings::get_global(cx).enabled, "on by default"));
    for name in NAMES {
        assert_eq!(
            palette_hidden(name, cx),
            hidden_while_on(name),
            "{name} by default"
        );
    }

    set_enabled(cx, Some(true));
    for name in NAMES {
        assert_eq!(
            palette_hidden(name, cx),
            hidden_while_on(name),
            "{name} while on"
        );
    }

    set_enabled(cx, Some(false));
    for name in NAMES {
        assert!(palette_hidden(name, cx), "{name} is hidden while off");
    }

    // A settings content without a `slack` key reads as on.
    let content = settings::SettingsContent::default();
    assert!(content.slack.is_none());
    assert!(SlackSettings::from_settings(&content).enabled);
}
