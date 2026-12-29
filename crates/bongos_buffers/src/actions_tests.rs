//! Tests of the `scratch_buffers` settings and of the scratch `buffer` actions: their palette
//! visibility, their echo and their prefix arguments.

use std::{cell::RefCell, rc::Rc};

use bongos_emacs::prefix_arg::{Meaning, meaning};
use command_palette_hooks::CommandPaletteFilter;
use gpui::{BorrowAppContext as _, TestAppContext, VisualTestContext, WindowHandle, actions};
use project::Project;
use settings::{Settings as _, SettingsStore};
use workspace::{AppState, MinibufferRouting, MultiWorkspace};

use super::{IGNORED, OFF_MESSAGE, READS, action_types};
use crate::ScratchBuffersSettings;

actions!(
    buffer,
    [
        /// An action of the `buffer` namespace that is not a scratch action.
        DummyBufferAction,
    ]
);

fn init(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        command_palette_hooks::init(cx);
        cx.set_global(MinibufferRouting::default());
        bongos_emacs::init(cx);
        crate::init(cx);
    });
}

fn set_enabled(cx: &mut TestAppContext, enabled: bool) {
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.scratch_buffers.get_or_insert_default().enabled = Some(enabled);
            });
        });
    });
}

fn hidden(cx: &mut TestAppContext, name: &str) -> bool {
    cx.update(|cx| {
        let action = cx
            .build_action(name, None)
            .unwrap_or_else(|_| panic!("{name} is registered"));
        CommandPaletteFilter::try_global(cx)
            .expect("the filter is installed")
            .is_hidden(action.as_ref())
    })
}

const NAMES: [&str; 4] = [
    "buffer::Scratch",
    "buffer::NewScratch",
    "buffer::FundamentalMode",
    "buffer::ToggleReadOnly",
];

#[gpui::test]
async fn save_flow_setting_is_on_by_default(cx: &mut TestAppContext) {
    init(cx);
    cx.update(|cx| {
        assert!(ScratchBuffersSettings::get_global(cx).save_flow);
    });
}

#[gpui::test]
async fn default_settings_and_the_append_limit_clamp(cx: &mut TestAppContext) {
    init(cx);
    cx.update(|cx| {
        let settings = ScratchBuffersSettings::get_global(cx);
        assert!(settings.enabled);
        assert_eq!(settings.append_limit_mb, 64);
        assert_eq!(settings.quit_notice_chars, 200);
    });
    for (written, expected) in [(0, 1), (1, 1), (500, 500), (1024, 1024), (5000, 1024)] {
        cx.update(|cx| {
            cx.update_global::<SettingsStore, _>(|store, cx| {
                store.update_user_settings(cx, |content| {
                    content
                        .scratch_buffers
                        .get_or_insert_default()
                        .append_limit_mb = Some(written);
                });
            });
            assert_eq!(
                ScratchBuffersSettings::get_global(cx).append_limit_mb,
                expected,
                "{written}"
            );
        });
    }
}

#[gpui::test]
async fn no_kill_scratch_action_exists(cx: &mut TestAppContext) {
    init(cx);
    cx.update(|cx| {
        assert!(cx.build_action("buffer::KillScratch", None).is_err());
        assert!(!cx.all_action_names().contains(&"buffer::KillScratch"));
        assert!(cx.build_action("buffer::KillBuffer", None).is_ok());
    });
}

#[gpui::test]
async fn init_installs_the_palette_gate_once(cx: &mut TestAppContext) {
    init(cx);
    cx.update(|cx| {
        let gates = command_palette_hooks::installed_gates(cx);
        let ours: Vec<_> = gates
            .iter()
            .filter(|(id, _)| *id == "scratch-buffers")
            .collect();
        assert_eq!(ours.len(), 1, "one gate after init");
        assert_eq!(ours[0].1, action_types());
    });
}

#[gpui::test]
async fn the_scratch_actions_are_hidden_while_off_and_shown_while_on(cx: &mut TestAppContext) {
    init(cx);
    assert_eq!(action_types().len(), NAMES.len());
    for name in NAMES {
        assert!(!hidden(cx, name), "{name} by default");
    }
    set_enabled(cx, false);
    for name in NAMES {
        assert!(hidden(cx, name), "{name} while off");
    }
    set_enabled(cx, true);
    for name in NAMES {
        assert!(!hidden(cx, name), "{name} while on");
    }
    set_enabled(cx, false);
    for name in NAMES {
        assert!(hidden(cx, name), "{name} off again");
    }
}

#[gpui::test]
async fn a_command_dispatched_while_off_echoes_the_off_message(cx: &mut TestAppContext) {
    init(cx);
    set_enabled(cx, false);
    let messages = Rc::new(RefCell::new(Vec::<String>::new()));
    cx.update(|cx| {
        let messages = messages.clone();
        cx.update_global::<MinibufferRouting, _>(|routing, _| {
            routing.set_message_hook(Some(Rc::new(move |_, _, text, _| {
                messages.borrow_mut().push(text.to_string());
                true
            })));
        });
    });
    let params = cx.update(AppState::test);
    let project = Project::test(params.fs.clone(), [], cx).await;
    let window: WindowHandle<MultiWorkspace> =
        cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let cx = &mut VisualTestContext::from_window(window.into(), cx);
    cx.run_until_parked();
    cx.dispatch_action(crate::actions::Scratch);
    assert_eq!(*messages.borrow(), [OFF_MESSAGE]);
    assert_eq!(
        OFF_MESSAGE,
        "Scratch buffers are off (scratch_buffers.enabled)"
    );
}

#[gpui::test]
async fn other_buffer_actions_are_not_hidden(cx: &mut TestAppContext) {
    init(cx);
    assert!(!hidden(cx, "buffer::DummyBufferAction"));
    set_enabled(cx, true);
    assert!(!hidden(cx, "buffer::DummyBufferAction"));
    set_enabled(cx, false);
    assert!(!hidden(cx, "buffer::DummyBufferAction"));
}

#[gpui::test]
async fn every_scratch_action_has_a_prefix_argument_meaning(cx: &mut TestAppContext) {
    init(cx);
    cx.update(|cx| {
        assert_eq!(READS, ["buffer::Scratch"]);
        assert_eq!(READS.len() + IGNORED.len(), NAMES.len());
        for name in NAMES {
            let expected_reads = name == "buffer::Scratch";
            match meaning(cx, name) {
                Some(Meaning::Reads) => assert!(expected_reads, "{name}"),
                Some(Meaning::Ignored) => assert!(!expected_reads, "{name}"),
                _ => panic!("{name} has no meaning"),
            }
        }
    });
}
