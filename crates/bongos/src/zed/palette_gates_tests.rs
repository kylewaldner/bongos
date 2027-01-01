//! The palette gates of the whole app: every crate's own `init` installs its gate, each exactly
//! once, no action type sits in two gates, and one settings change refreshes the palette filter
//! once per gate. The test runs the crates' `init`s in a fixed order after `init_test` has run
//! `command_palette::init`, so it checks the gates, not the order `main` runs them in.

use std::{collections::HashSet, path::Path, sync::Arc};

use command_palette_hooks::{gate_applications, installed_gates};
use gpui::{BorrowAppContext as _, TestAppContext};
use settings::SettingsStore;

use super::tests::init_test;

/// The gates that apply once and do not follow the settings.
const UNOBSERVED_GATES: &[&str] = &["emacs.meta_key"];

/// The gates whose install moved from `main` into the crate's own `init`.
const MOVED_GATES: &[&str] = &[
    "work",
    "inbox",
    "chats",
    "prompts",
    "task_builder",
    "language_extensions",
    "linear",
    "slack",
    "notion",
    "task_checks",
    "lanes",
    "runners",
    "scratch",
    "notes",
    "pools",
    "graph",
    "project_profile",
    "unattended",
    "emacs.meta_key",
    "review",
    "diagram",
];

/// Runs the `init` of every crate whose palette gate the app installs.
pub(super) fn init_every_crate(home: &Path, data: &Path, cx: &mut gpui::App) {
    let fs: Arc<dyn fs::Fs> = fs::FakeFs::new(cx.background_executor().clone());
    let work_dirs = bongos_work::WorkDirs::for_test(home.join(".bongos"));
    bongos_inbox::init(
        bongos_inbox::InboxDirs::new(&home.join(".bongos")),
        fs.clone(),
        cx,
    );
    bongos_work::init(fs.clone(), work_dirs, cx);
    bongos_chat::init(
        bongos_chat::ChatDirs::new(home, data),
        bongos_chat::ChannelConfig {
            reporter: vec!["true".to_string()],
        },
        cx,
    );
    bongos_prompts::init(cx);
    bongos_builder::init(fs, bongos_builder::BuilderDirs::new(home), cx);
    bongos_extensions::init(cx);
    bongos_linear::init(cx);
    bongos_slack::init(cx);
    bongos_notion::init(cx);
    bongos_workflow::init(cx);
    bongos_checks::init(cx);
    bongos_checks_ui::init(cx);
    bongos_review_ui::init(cx);
    bongos_diagram::init(cx);
    bongos_lanes_ui::init(cx);
    bongos_scratch::init(cx);
    bongos_notes::init(cx);
    bongos_graph::init(cx);
    bongos_graph_ui::init(cx);
    bongos_pools::init(cx);
    bongos_pools_ui::init(cx);
    bongos_project_profile::init(cx);
    bongos_project_profile_ui::init(cx);
    bongos_unattended::init(cx);
    bongos_unattended_ui::init(cx);
    bongos_runners::init(cx);
    bongos_emacs::init(cx);
    bongos_workflow_ui::init(cx);
    bongos_hosted_ui::init(cx);
    bongos_hosted_ui::register_openers(cx);
    bongos_supervision_ui::heal_command::init(cx);
}

#[gpui::test]
async fn every_gate_is_installed_once_by_the_crate_inits_and_refreshes_once(
    cx: &mut TestAppContext,
) {
    init_test(cx);
    let temp = tempfile::TempDir::new().unwrap();
    let home = std::fs::canonicalize(temp.path()).unwrap().join("home");
    let data = home.join("data");
    cx.executor().allow_parking();
    cx.update(|cx| init_every_crate(&home, &data, cx));
    cx.run_until_parked();

    let gates = cx.update(|cx| installed_gates(cx));
    let ids: Vec<&str> = gates.iter().map(|(id, _)| *id).collect();
    let distinct_ids: HashSet<&str> = ids.iter().copied().collect();
    assert_eq!(
        distinct_ids.len(),
        ids.len(),
        "a gate is installed twice: {ids:?}"
    );
    for expected in MOVED_GATES.iter().chain(&["github_lanes", "supervision"]) {
        assert!(
            ids.contains(expected),
            "the {expected} gate is not installed: {ids:?}"
        );
    }

    let mut owner = std::collections::HashMap::new();
    for (id, types) in &gates {
        for type_id in types {
            if let Some(first) = owner.insert(*type_id, *id) {
                assert_eq!(
                    first, *id,
                    "an action type is in the gates {first} and {id}"
                );
            }
        }
    }

    let before = cx.update(|cx| gate_applications(cx));
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.work.get_or_insert_default().enabled = Some(true);
            });
        });
    });
    cx.run_until_parked();
    let after = cx.update(|cx| gate_applications(cx));
    let ids_before: Vec<&str> = before.iter().map(|(id, _)| *id).collect();
    let ids_after: Vec<&str> = after.iter().map(|(id, _)| *id).collect();
    assert_eq!(ids_before, ids_after, "the gates changed with the settings");
    for ((id, before), (_, after)) in before.iter().zip(&after) {
        let expected = usize::from(!UNOBSERVED_GATES.contains(id));
        assert_eq!(
            after - before,
            expected,
            "the {id} gate applied {} times for one settings change",
            after - before
        );
    }
}
