//! The roll actions in the command palette: shown while `supervision.enabled` is true, hidden
//! while it is false.

use command_palette_hooks::CommandPaletteFilter;
use gpui::{Action, BorrowAppContext as _, TestAppContext};
use settings::SettingsStore;

use crate::heal_command;
use crate::roll_command::{action_types, roll, workflow};

#[test]
fn there_are_four_actions_to_hide_from_the_palette() {
    assert_eq!(heal_command::action_types().len(), 4);
}

#[gpui::test]
fn the_roll_actions_are_in_the_palette_only_while_supervision_is_on(cx: &mut TestAppContext) {
    fn hidden(cx: &gpui::App) -> Vec<bool> {
        let filter = CommandPaletteFilter::try_global(cx).expect("the filter is set");
        let commands: Vec<Box<dyn Action>> = vec![
            Box::new(workflow::Roll),
            Box::new(workflow::RunTests),
            Box::new(roll::MarkSafe),
            Box::new(roll::Apply),
            Box::new(heal_command::Now),
        ];
        assert_eq!(commands.len(), action_types().len() + 1);
        commands
            .iter()
            .map(|command| filter.is_hidden(command.as_ref()))
            .collect()
    }

    cx.update(|cx| {
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        command_palette_hooks::init(cx);
        bongos_supervision::init(cx);
        crate::init_palette(cx);
    });
    for (enabled, hidden_now) in [(false, true), (true, false)] {
        cx.update(|cx| {
            cx.update_global::<SettingsStore, _>(|store, cx| {
                store.update_user_settings(cx, |content| {
                    content.supervision.get_or_insert_default().enabled = Some(enabled);
                });
            });
        });
        cx.update(|cx| assert_eq!(hidden(cx), vec![hidden_now; 5]));
    }
}
