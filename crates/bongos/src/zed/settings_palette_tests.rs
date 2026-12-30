//! The old settings window's launch buttons and command lines are gone; each of their commands
//! is registered and shown in the command palette, where its key is shown too.

use gpui::{Action as _, TestAppContext};

use super::palette_gates_tests::init_every_crate;
use super::tests::init_test;

/// The commands the old window's custom pages ran: the work repositories page, the notifications
/// page, the launch buttons of the schema pages, and the Keys section of the project repository
/// page.
const COMMANDS: &[&str] = &[
    "work::EditWorktreeRoot",
    "project::ShowAuthority",
    "notifications::SendTest",
    "work::AddRepository",
    "project_profile::Status",
    "routing::AddTable",
    "settings::OpenGeneral",
    "bongos::OpenKeymap",
    "project::OpenRepository",
    "project::AddExisting",
    "project::Edit",
    "project::OpenWorkingCopy",
    "project::Land",
    "project::Check",
    "project::ShowChanges",
    "project::Approve",
    "project::VerifyApprovals",
    "project::Abandon",
    "project::ShowHistory",
    "project::Revert",
    "project::BackupStatus",
    "project::BackupNow",
    "project::Restore",
    "project::Convert",
    "task::MoveToProject",
];

#[gpui::test]
async fn every_command_of_the_old_settings_pages_is_registered_and_in_the_palette(
    cx: &mut TestAppContext,
) {
    init_test(cx);
    let temp = tempfile::TempDir::new().unwrap();
    let home = std::fs::canonicalize(temp.path()).unwrap().join("home");
    let data = home.join("data");
    cx.executor().allow_parking();
    cx.update(|cx| {
        init_every_crate(&home, &data, cx);
        bongos_notify::init(cx);
    });
    cx.run_until_parked();

    // The keymap editor's action is the one the old page dispatched.
    assert_eq!(zed_actions::OpenKeymap.name(), "bongos::OpenKeymap");

    let missing: Vec<String> = cx.update(|cx| {
        let filter = command_palette_hooks::CommandPaletteFilter::try_global(cx)
            .expect("the palette filter exists");
        COMMANDS
            .iter()
            .filter_map(|name| match cx.build_action(name, None) {
                Err(_) => Some(format!("{name}: not registered")),
                Ok(action) if filter.is_hidden(&*action) => {
                    Some(format!("{name}: hidden in the palette"))
                }
                Ok(_) => None,
            })
            .collect()
    });
    assert!(missing.is_empty(), "{missing:#?}");
    assert_eq!(COMMANDS.len(), 8 + 17, "the list holds every command");
}
