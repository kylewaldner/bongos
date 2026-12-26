//! The Notifications settings page: the master switch with a test button, the source switches,
//! the inbox kinds sub page, sound and focus behavior.

use std::sync::Arc;

use gpui::{App, ScrollHandle, Window};
use ui::{AnyElement, Context, IntoElement as _};

use crate::{
    ActionLink, SettingField, SettingItem, SettingsPage, SettingsPageItem, SettingsWindow,
    SubPageLink, USER,
};

const TEST_BUTTON_IDLE: &str = "Shows a test notification. It needs the master switch.";
const TEST_DELIVERED: &str = "The last test notification was delivered.";

/// A switch row for a boolean under `notifications`.
macro_rules! notifications_switch {
    ($title:expr, $description:expr, $path:expr, $($field:tt)+) => {
        SettingsPageItem::SettingItem(SettingItem {
            title: $title,
            description: $description,
            field: Box::new(SettingField {
                organization_override: None,
                json_path: Some($path),
                pick: |settings_content| settings_content.notifications.as_ref()?.$($field)+.as_ref(),
                write: |settings_content, value, _| {
                    settings_content.notifications.get_or_insert_default().$($field)+ = value;
                },
            }),
            metadata: None,
            files: USER,
        })
    };
}

/// A switch row for a boolean under `notifications.inbox_kinds`.
macro_rules! inbox_kind_switch {
    ($title:expr, $description:expr, $field:ident) => {
        SettingsPageItem::SettingItem(SettingItem {
            title: $title,
            description: $description,
            field: Box::new(SettingField {
                organization_override: None,
                json_path: Some(concat!("notifications.inbox_kinds.", stringify!($field))),
                pick: |settings_content| {
                    settings_content
                        .notifications
                        .as_ref()?
                        .inbox_kinds
                        .as_ref()?
                        .$field
                        .as_ref()
                },
                write: |settings_content, value, _| {
                    settings_content
                        .notifications
                        .get_or_insert_default()
                        .inbox_kinds
                        .get_or_insert_default()
                        .$field = value;
                },
            }),
            metadata: None,
            files: USER,
        })
    };
}

/// What the test button's description says: the reason the newest test was not delivered, or that
/// it was delivered. `None` before any test ran.
pub(crate) fn test_notification_status(cx: &App) -> Option<String> {
    bongos_notify::LastTest::get(cx).map(|last| {
        last.reason
            .clone()
            .unwrap_or_else(|| TEST_DELIVERED.to_string())
    })
}

/// The rows of the Inbox kinds sub page, one switch per kind.
pub(crate) fn inbox_kinds_items() -> Vec<SettingsPageItem> {
    vec![
        SettingsPageItem::SectionHeader("Inbox kinds"),
        inbox_kind_switch!(
            "Decision default",
            "A decision with a default that is waiting for its timeout.",
            decision_default
        ),
        inbox_kind_switch!(
            "Workflow healed",
            "A workflow that healed itself.",
            workflow_healed
        ),
        inbox_kind_switch!(
            "Manual check",
            "A manual check that needs a person.",
            manual_check
        ),
        inbox_kind_switch!("Run finished", "A run that finished.", run_finished),
        inbox_kind_switch!("Run failed", "A run that failed.", run_failed),
        inbox_kind_switch!(
            "Run waiting",
            "A run that is waiting on a person.",
            run_waiting
        ),
        inbox_kind_switch!(
            "Diagram binding stale",
            "A diagram binding that went stale.",
            diagram_binding_stale
        ),
        inbox_kind_switch!(
            "Rebase needed",
            "A branch that needs a rebase.",
            rebase_needed
        ),
        inbox_kind_switch!(
            "Pull request closed outside",
            "A pull request that was closed outside bongos.",
            pr_closed_outside
        ),
        inbox_kind_switch!("Other", "Any other kind of inbox item.", other),
    ]
}

fn render_inbox_kinds_page(
    settings_window: &SettingsWindow,
    scroll_handle: &ScrollHandle,
    window: &mut Window,
    cx: &mut Context<SettingsWindow>,
) -> AnyElement {
    let items = inbox_kinds_items();
    settings_window
        .render_sub_page_items(items.iter().enumerate(), scroll_handle, window, cx)
        .into_any_element()
}

/// The Notifications page. It reads the outcome of the newest test notification, so it is rebuilt
/// when that changes.
// Not listed among the settings pages yet; it is added to the list in a later change.
#[allow(dead_code)]
pub(crate) fn notifications_page(cx: &App) -> SettingsPage {
    let status = test_notification_status(cx);
    SettingsPage {
        title: "Notifications",
        items: Box::new([
            SettingsPageItem::SectionHeader("Notifications"),
            notifications_switch!(
                "Desktop Notifications",
                "The master switch for desktop notifications. While it is off, bongos shows none.",
                "notifications.enabled",
                enabled
            ),
            SettingsPageItem::ActionLink(ActionLink {
                title: "Send a test notification".into(),
                description: Some(
                    status
                        .unwrap_or_else(|| TEST_BUTTON_IDLE.to_string())
                        .into(),
                ),
                button_text: "Send test".into(),
                on_click: Arc::new(|_, _, cx| {
                    bongos_notify::send_test(cx).detach();
                }),
                files: USER,
            }),
            notifications_switch!(
                "Lane Gates",
                "Show a notification when a lane run is waiting on a person.",
                "notifications.lane_gates",
                lane_gates
            ),
            notifications_switch!(
                "Inbox",
                "Show a notification for new inbox items.",
                "notifications.inbox",
                inbox
            ),
            SettingsPageItem::SubPageLink(SubPageLink {
                title: "Inbox kinds".into(),
                r#type: Default::default(),
                description: Some(
                    "Which kinds of inbox item show a notification while Inbox is on.".into(),
                ),
                json_path: Some("notifications.inbox_kinds"),
                in_json: true,
                files: USER,
                render: render_inbox_kinds_page,
            }),
            notifications_switch!(
                "Runs",
                "Show a notification when a run finishes, fails or waits.",
                "notifications.runs",
                runs
            ),
            notifications_switch!(
                "Sound",
                "Play a sound with a desktop notification.",
                "notifications.sound",
                sound
            ),
            notifications_switch!(
                "Also When Bongos Is Focused",
                "Keep showing notifications while a bongos window has focus.",
                "notifications.when_focused",
                when_focused
            ),
        ]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use settings::SettingsStore;

    const KINDS: [&str; 10] = [
        "decision_default",
        "workflow_healed",
        "manual_check",
        "run_finished",
        "run_failed",
        "run_waiting",
        "diagram_binding_stale",
        "rebase_needed",
        "pr_closed_outside",
        "other",
    ];

    fn setting_rows(items: &[SettingsPageItem]) -> Vec<&SettingItem> {
        items
            .iter()
            .filter_map(|item| match item {
                SettingsPageItem::SettingItem(item) => Some(item),
                _ => None,
            })
            .collect()
    }

    fn default_of(item: &SettingItem, defaults: &settings::SettingsContent) -> Option<bool> {
        let field = item
            .field
            .as_any()
            .downcast_ref::<SettingField<bool>>()
            .expect("a notifications row is a bool switch");
        (field.pick)(defaults).copied()
    }

    fn test_button_description(page: &SettingsPage) -> String {
        page.items
            .iter()
            .find_map(|item| match item {
                SettingsPageItem::ActionLink(link) if link.button_text.as_ref() == "Send test" => {
                    link.description.as_ref().map(|text| text.to_string())
                }
                _ => None,
            })
            .expect("the page has the test button")
    }

    #[gpui::test]
    fn every_notifications_key_has_a_row_with_its_default(cx: &mut gpui::TestAppContext) {
        let (page, defaults) = cx.update(|cx| {
            let store = SettingsStore::test(cx);
            (notifications_page(cx), store.raw_default_settings().clone())
        });
        let rows = setting_rows(&page.items);
        let expected = [
            ("notifications.enabled", false),
            ("notifications.lane_gates", true),
            ("notifications.inbox", false),
            ("notifications.runs", false),
            ("notifications.sound", false),
            ("notifications.when_focused", false),
        ];
        assert_eq!(rows.len(), expected.len());
        for (path, default) in expected {
            let row = rows
                .iter()
                .find(|row| row.field.json_path() == Some(path))
                .unwrap_or_else(|| panic!("no row for {path}"));
            assert_eq!(default_of(row, &defaults), Some(default), "{path}");
        }
        let kinds = inbox_kinds_items();
        let kind_rows = setting_rows(&kinds);
        for kind in KINDS {
            let path = format!("notifications.inbox_kinds.{kind}");
            let row = kind_rows
                .iter()
                .find(|row| row.field.json_path() == Some(path.as_str()))
                .unwrap_or_else(|| panic!("no row for {path}"));
            assert_eq!(default_of(row, &defaults), Some(true), "{path}");
        }
    }

    #[gpui::test]
    fn the_test_button_description_follows_the_last_test(cx: &mut gpui::TestAppContext) {
        let idle = cx.update(|cx| test_button_description(&notifications_page(cx)));
        assert_eq!(idle, TEST_BUTTON_IDLE);
        for reason in ["notifications are off", "no notification service"] {
            let text = cx.update(|cx| {
                cx.set_global(bongos_notify::LastTest {
                    seq: 1,
                    reason: Some(reason.to_string()),
                });
                test_button_description(&notifications_page(cx))
            });
            assert_eq!(text, reason);
        }
        let delivered = cx.update(|cx| {
            cx.set_global(bongos_notify::LastTest {
                seq: 2,
                reason: None,
            });
            test_button_description(&notifications_page(cx))
        });
        assert_eq!(delivered, TEST_DELIVERED);
    }

    #[gpui::test]
    fn the_inbox_kinds_sub_page_lists_each_kind(cx: &mut gpui::TestAppContext) {
        let page = cx.update(|cx| notifications_page(cx));
        assert!(page.items.iter().any(|item| matches!(
            item,
            SettingsPageItem::SubPageLink(link) if link.title.as_ref() == "Inbox kinds"
        )));
        let items = inbox_kinds_items();
        let paths: Vec<_> = setting_rows(&items)
            .iter()
            .filter_map(|row| row.field.json_path())
            .collect();
        let expected: Vec<String> = KINDS
            .iter()
            .map(|kind| format!("notifications.inbox_kinds.{kind}"))
            .collect();
        assert_eq!(paths, expected);
    }

    #[gpui::test]
    fn the_master_switch_defaults_off(cx: &mut gpui::TestAppContext) {
        let (page, defaults) = cx.update(|cx| {
            let store = SettingsStore::test(cx);
            (notifications_page(cx), store.raw_default_settings().clone())
        });
        let master = setting_rows(&page.items)[0];
        assert_eq!(master.field.json_path(), Some("notifications.enabled"));
        assert_eq!(default_of(master, &defaults), Some(false));
    }

    #[gpui::test]
    fn the_page_is_not_listed_yet(cx: &mut gpui::TestAppContext) {
        cx.update(|cx| crate::test::register_settings(cx));
        cx.update(|cx| workspace::AppState::set_global(workspace::AppState::test(cx), cx));
        let pages = cx.update(|cx| crate::page_data::settings_data(cx));
        assert!(pages.iter().all(|page| page.title != "Notifications"));
    }
}
