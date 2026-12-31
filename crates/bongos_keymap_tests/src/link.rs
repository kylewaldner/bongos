//! What a strict load of the shipped keymaps needs registered: every action crate of the app, kept
//! linked by one item each, and test-only stand-ins for the app crate's own actions that the
//! keymaps name. The app crate is a binary, so no other crate can link its actions; the stand-ins
//! carry the same namespaces and names, `app_actions.txt` lists them, and the app's
//! `app_action_stand_in_tests` checks that each listed name is still a real app action.

use std::sync::atomic::AtomicPtr;

/// Holds one item of each action crate, so the linker keeps the crate and its action
/// registrations in the test binary.
macro_rules! keep {
    ($($item:expr),* $(,)?) => {
        #[used]
        static KEEP: [AtomicPtr<()>; [$(stringify!($item)),*].len()] =
            [$(AtomicPtr::new($item as *mut ())),*];
    };
}

keep![
    activity_indicator::ActivityIndicator::new,
    bongos_app::ensure_config_files,
    bongos_attach::init,
    bongos_avy::init,
    bongos_buffer_list::init,
    bongos_buffers::init,
    bongos_builder::init,
    bongos_chat::init,
    bongos_checks_ui::init,
    bongos_diagram::init,
    bongos_emacs::init,
    bongos_extensions::init,
    bongos_graph_ui::init,
    bongos_hosted_ui::actions::register,
    bongos_inbox::init,
    bongos_isearch::init,
    bongos_java::init,
    bongos_kotlin::init,
    bongos_lanes_ui::init,
    bongos_language_status::init,
    bongos_linear::init,
    bongos_markdown::init,
    bongos_mcp_ui::register_workspace,
    bongos_minibuffer::init,
    bongos_modes::init,
    bongos_navigation::init,
    bongos_notes::init,
    bongos_notify::init,
    bongos_notion::init,
    bongos_pools_ui::init,
    bongos_project_profile_ui::init,
    bongos_project_view::init,
    bongos_prompts::init,
    bongos_query_replace::init,
    bongos_review::init,
    bongos_runners::init,
    bongos_save_flow::init,
    bongos_scratch::init,
    bongos_server::init,
    bongos_setup::init,
    bongos_slack::init,
    bongos_supervision_ui::register,
    bongos_terminal::init,
    bongos_unattended_ui::init,
    bongos_undo_tree::init,
    bongos_window::init,
    bongos_work::init,
    bongos_workflow_ui::init,
    copilot::Copilot::is_authenticated,
    csv_preview::init,
    debugger_tools::init,
    debugger_ui::init,
    diagnostics::init,
    edit_prediction::init,
    edit_prediction_ui::init,
    editor::init,
    encoding_selector::init,
    extension_host::init,
    extensions_ui::init,
    file_finder::init,
    // `::git`: the `git` stand-in module below shadows the crate.
    ::git::Oid::display_short,
    git_ui::init,
    gpui::Keymap::new,
    image_viewer::init,
    input_latency_ui::format_input_latency_report,
    install_cli::install_cli_binary,
    keymap_editor::init,
    language_models::init,
    language_selector::init,
    language_tools::init,
    line_ending_selector::init,
    markdown::Markdown::is_parsing,
    markdown_preview::init,
    menu::init,
    outline_panel::init,
    picker::highlighted_match_with_paths::HighlightedMatch::color,
    project_panel::init,
    recent_projects::init,
    search::init,
    settings::init,
    snippets_ui::init,
    svg_preview::init,
    terminal_view::init,
    theme_selector::init,
    title_bar::init,
    toolchain_selector::init,
    vim::init,
    workspace::init,
    zed_actions::init,
];

/// Makes sure the kept items and the stand-ins are part of the test binary.
pub fn keep() {
    std::hint::black_box(&KEEP);
}

/// Declares each stand-in with `actions!` in its own namespace and lists every one in
/// `STAND_INS`, so the list cannot drift from the declarations.
macro_rules! stand_ins {
    ($($namespace:ident: [$($(#[$attr:meta])* $name:ident),* $(,)?]),* $(,)?) => {
        $(
            pub mod $namespace {
                gpui::actions!($namespace, [$($(#[$attr])* $name),*]);
            }
        )*

        /// The stand-ins' action names, `namespace::Name`, in declaration order.
        pub const STAND_INS: &[&str] = &[
            $($(concat!(stringify!($namespace), "::", stringify!($name)),)*)*
        ];
    };
}

stand_ins! {
    bongos: [
        /// Stands in for the app's action that hides the application window.
        Hide,
        /// Stands in for the app's action that hides all other application windows.
        HideOthers,
        /// Stands in for the app's action that minimizes the current window.
        Minimize,
        /// Stands in for the app's action that opens the default settings.
        OpenDefaultSettings,
        /// Stands in for the app's action that opens the project settings file.
        OpenProjectSettingsFile,
        /// Stands in for the app's action that shows all application windows.
        ShowAll,
        /// Stands in for the app's action that zooms the current window.
        Zoom,
        /// Stands in for the app's action that toggles fullscreen mode.
        ToggleFullScreen,
    ],
    project_tree: [
        /// Stands in for the app's action that shows the project tree.
        Show,
    ],
    outline: [
        /// Stands in for the app's action that shows the outline.
        ShowOutline,
    ],
    git: [
        /// Stands in for the app's action that shows the git panel.
        ShowPanel,
    ],
    debugger: [
        /// Stands in for the app's action that shows the debugger.
        Show,
    ],
}

mod tests {
    use std::collections::{BTreeMap, BTreeSet};
    use std::panic::AssertUnwindSafe;
    use std::path::Path;

    use gpui::TestAppContext;
    use settings::{BaseKeymap, KeymapFile, MetaModifier};

    use super::STAND_INS;

    const APP_ACTIONS: &str = include_str!("../app_actions.txt");
    /// Every action the app menus name, kept equal to the menus by the app's
    /// `app_menu_actions_txt_is_current`.
    const APP_MENU_ACTIONS: &str = include_str!("../app_menu_actions.txt");

    /// Combinations that fail to load on main today, each with its reason. The list may only
    /// shrink: an entry that loads fails the test until it is removed.
    const EXCEPTIONS: &[(&str, &str)] = &[(
        "file keymaps/storybook.json",
        "binds cmd-q to storybook::Quit, the storybook app's action, which bongos does not link \
         (the storybook crate is not in the workspace; the app's test_bundled_keymaps_load skips \
         this file too)",
    )];

    /// Every keymap asset the app ships, as the asset path `KeymapFile::load_asset` takes, sorted.
    fn shipped_keymaps() -> Vec<String> {
        fn walk(dir: &Path, prefix: &str, out: &mut Vec<String>) {
            let entries =
                std::fs::read_dir(dir).unwrap_or_else(|error| panic!("{}: {error}", dir.display()));
            for entry in entries {
                let entry = entry.unwrap();
                let name = entry.file_name().to_string_lossy().into_owned();
                let path = format!("{prefix}/{name}");
                if entry.file_type().unwrap().is_dir() {
                    walk(&entry.path(), &path, out);
                } else if name.ends_with(".json") {
                    out.push(path);
                }
            }
        }
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/keymaps");
        let mut out = Vec::new();
        walk(&dir, "keymaps", &mut out);
        out.sort();
        out
    }

    fn panic_text(panic: Box<dyn std::any::Any + Send>) -> String {
        panic
            .downcast_ref::<String>()
            .cloned()
            .or_else(|| panic.downcast_ref::<&str>().map(|text| text.to_string()))
            .unwrap_or_else(|| "a panic without a message".to_string())
    }

    #[gpui::test]
    fn every_shipped_binding_names_a_registered_action(cx: &mut TestAppContext) {
        crate::harness::init(cx);
        let mut failures = BTreeMap::new();
        for (_, base) in BaseKeymap::OPTIONS {
            for vim in [false, true] {
                for macos in [false, true] {
                    for meta in [MetaModifier::Alt, MetaModifier::Command] {
                        let label =
                            format!("profile {base:?} vim={vim} macos={macos} meta={meta:?}");
                        let loaded = cx.update(|cx| {
                            std::panic::catch_unwind(AssertUnwindSafe(|| {
                                settings::profile_key_bindings(base, vim, macos, meta, cx).len()
                            }))
                        });
                        match loaded {
                            Ok(0) => {
                                failures.insert(label, "no bindings".to_string());
                            }
                            Ok(_) => {}
                            Err(panic) => {
                                failures.insert(label, panic_text(panic));
                            }
                        }
                    }
                }
            }
        }
        let files = shipped_keymaps();
        assert!(
            files.contains(&"keymaps/default-linux.json".to_string()),
            "{files:?}"
        );
        for path in files {
            if let Err(error) = cx.update(|cx| KeymapFile::load_asset(&path, None, cx)) {
                failures.insert(format!("file {path}"), format!("{error:#}"));
            }
        }
        cx.update(|cx| {
            for name in APP_MENU_ACTIONS
                .lines()
                .map(str::trim)
                .filter(|line| !line.is_empty())
            {
                if let Err(error) = cx.build_action(name, None) {
                    failures.insert(format!("app menu action {name}"), format!("{error:#}"));
                }
            }
        });
        let mut problems = Vec::new();
        for (label, reason) in &failures {
            if !EXCEPTIONS.iter().any(|(exception, _)| exception == label) {
                problems.push(format!("{label}: {reason}"));
            }
        }
        for (label, reason) in EXCEPTIONS {
            if !failures.contains_key(*label) {
                problems.push(format!(
                    "{label} loads now; remove it from EXCEPTIONS (it was: {reason})"
                ));
            }
        }
        assert!(problems.is_empty(), "{}", problems.join("\n"));
    }

    #[gpui::test]
    fn the_stand_ins_are_exactly_the_names_in_app_actions_txt(cx: &mut TestAppContext) {
        crate::harness::init(cx);
        let listed: BTreeSet<&str> = APP_ACTIONS
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
            .collect();
        let declared: BTreeSet<&str> = STAND_INS.iter().copied().collect();
        assert_eq!(
            declared.len(),
            STAND_INS.len(),
            "a stand-in is declared twice"
        );
        assert_eq!(
            declared, listed,
            "link.rs stand-ins against app_actions.txt"
        );
        cx.update(|cx| {
            for name in STAND_INS {
                assert!(
                    cx.build_action(name, None).is_ok(),
                    "{name} is declared but not registered"
                );
            }
        });
    }
}
