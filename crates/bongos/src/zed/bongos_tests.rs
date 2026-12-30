//! Promise tests: surfaces bongos removed must stay removed.

use gpui::TestAppContext;

use super::tests::init_keymap_test;

/// Namespaces that belonged to Zed's account, cloud, collaboration and hosted AI.
pub(crate) const REMOVED_NAMESPACES: &[&str] = &[
    "call",
    "channel",
    "collab",
    "collab_panel",
    "contacts",
    "auto_update",
    "feedback",
    "telemetry",
    "zed_predict_onboarding",
    "ai_onboarding",
    "cloud",
    "account",
    "onboarding",
    "zeta",
    "channel_modal",
    "client",
    "welcome",
];

/// Exact names of actions that were deleted.
pub(crate) const REMOVED_ACTIONS: &[&str] = &[
    "zed::OpenAccountSettings",
    "zed::OpenStatusPage",
    "zed::OpenOnboarding",
    "zed::ShowUpdateNotification",
    "agent::ResetTrialUpsell",
    "agent::ResetTrialEndUpsell",
    "client::SignIn",
    "client::SignOut",
    "feedback::EmailZed",
    "editor::ToggleSelectionMenu",
    // Guard entries: these names were removed and catch any future additions of them.
    "agent::ResetOnboarding",
    "edit_prediction::RatePredictions",
    "edit_prediction::ResetOnboarding",
    "workspace::RestoreBanner",
    "zed::OpenZedRepo",
    "zed::ShowWelcome",
    "zed::ToggleBaseKeymapSelector",
    "zed::CopySystemSpecsIntoClipboard",
    "zed::CopyInstalledExtensionsIntoClipboard",
    // The find in files actions, replaced by the `project_search::Quick` family.
    "navigation::FindInFiles",
    "navigation::ToggleRegex",
    "navigation::ToggleCaseSensitive",
    "navigation::ToggleWholeWord",
    "navigation::ScopeOpenBuffers",
    "navigation::ScopeDirectory",
    "navigation::ToggleReplace",
    "navigation::ReplaceAll",
    "navigation::ExportToMultibuffer",
];

/// Fragments that must not appear in any action name (lowercased, underscores removed, so they
/// match the namespace and the action part alike).
const REMOVED_WORDS: &[&str] = &[
    "zedaccount",
    "zedpredict",
    "zedpro",
    "signintozed",
    "upsell",
    "aionboarding",
    "predictonboarding",
    "collab",
    "feedback",
    "telemetry",
    "checkforupdate",
    "autoupdate",
    "requestfeature",
    "filebugreport",
    "emailzed",
    "joinchannel",
    "accountsettings",
    "statuspage",
    "openonboarding",
    "releasenotes",
];

// `bongos::Extensions` and `bongos::ReloadExtensions` stay on purpose: local extensions (installed
// and dev) remain usable, and nothing is fetched from the gallery, which is gone.
/// Actions that must survive: the core editor and workspace surface.
const KEPT_ACTIONS: &[&str] = &[
    "editor::Copy",
    "editor::Paste",
    "editor::Undo",
    "workspace::Save",
    "workspace::NewFile",
    "command_palette::Toggle",
    "file_finder::Toggle",
    "bongos::OpenSettings",
    "bongos::Extensions",
    "bongos::ReloadExtensions",
];

/// Names removed by the Zed leftovers removal, one slice per removal step. An entry ending in `::` is a
/// namespace: every action in it is removed. Each step fills only its own slice.
pub(crate) const REMOVED_BY_ZED_LEFTOVERS: &[&[&str]] = &[
    // Step 3: the three bongos themes.
    // Add names this step removes; an entry ending in `::` is a namespace.
    &[],
    // Step 4: the icon theme choice.
    &["icon_theme_selector::"],
    // Step 5: the icon theme setting and its readers.
    // Add names this step removes; an entry ending in `::` is a namespace.
    &[],
    // Step 6: Import Zed Settings.
    &["bongos::ImportZedSettings"],
    // Step 7: the remote ways in from the app and command line.
    &["remote_debug::"],
    // Step 8: recent projects trimmed to local projects.
    &["projects::OpenRemote", "projects::OpenDevContainer"],
    // Step 9: the callers of the remote connection crates.
    // Add names this step removes; an entry ending in `::` is a namespace.
    &[],
    // Step 10: the remote connection and remote server crates.
    // Add names this step removes; an entry ending in `::` is a namespace.
    &[],
    // Step 11: the Jupyter REPL crate and its commands.
    &["repl::", "notebook::"],
    // Step 12: the jupyter and repl settings.
    // Add names this step removes; an entry ending in `::` is a namespace.
    &[],
    // Step 13: Zed documentation links in the app crate and starter files.
    &["zed::OpenDocs"],
    // Step 14: Zed links and buttons in the theme selector, debugger panel and Python banner.
    // Add names this step removes; an entry ending in `::` is a namespace.
    &[],
    // Step 15: Zed links in workspace, editor, client, settings, project, release channel and remote.
    // Add names this step removes; an entry ending in `::` is a namespace.
    &[],
    // Step 16: the extension marketplace buttons.
    // Add names this step removes; an entry ending in `::` is a namespace.
    &[],
    // Step 17: dead settings rows.
    // Add names this step removes; an entry ending in `::` is a namespace.
    &[],
    // Step 18: settings keys of removed features.
    // Add names this step removes; an entry ending in `::` is a namespace.
    &[],
    // Step 19: dead commands.
    &[
        "workspace::OpenComponentPreview",
        "dev::OpenUrlPrompt",
        "journal::",
    ],
    // Step 20: the zed action namespace renamed to bongos.
    // Add names this step removes; an entry ending in `::` is a namespace.
    &[],
    // Step 21: what other programs see.
    // Add names this step removes; an entry ending in `::` is a namespace.
    &[],
    // Step 22: the keyring label.
    // Add names this step removes; an entry ending in `::` is a namespace.
    &[],
    // Step 23: Zed in the font aliases, edit prediction line and create-skill skill.
    // Add names this step removes; an entry ending in `::` is a namespace.
    &[],
    // Step 24: Zed in log messages and other remaining text.
    // Add names this step removes; an entry ending in `::` is a namespace.
    &[],
];

/// Names removed by the agent UI removal, one slice per removal step (steps 3 to 12). An entry ending in
/// `::` is a namespace: every action in it is removed; any other entry is an exact action name. Each
/// step fills only its own slice. No action may be available, and no default keymap may bind one.
///
/// Final contents, once every step is done: the namespaces `agent::`, `assistant::`, `assistant2::`,
/// `agents_sidebar::`, `context_server::`, `skill_creator::`, and the names `bongos::AcpRegistry`,
/// `multi_workspace::NextThread`, `multi_workspace::PreviousThread`, `multi_workspace::NewThread`. `review::NextThread` is
/// unrelated and stays.
pub(crate) const REMOVED_BY_AGENT_UI: &[&[&str]] = &[
    // Step 3: the agent panel and its actions.
    // Add names this step removes (actions).
    &[
        "agent::RerunRulesToSkillsMigration",
        "agent::ManageProfiles",
        "agent::AddContextServer",
    ],
    // Step 4: the agent settings and profiles.
    // Add names this step removes (actions).
    &[
        "skill_creator::",
        "agent::OpenSkillCreator",
        "agent::CreateSkillFromUrl",
    ],
    // Step 5: the agent servers and context servers.
    // Add names this step removes (actions).
    &[
        "agent::",
        "assistant::",
        "assistant2::",
        "agents_sidebar::",
        "context_server::",
        "bongos::AcpRegistry",
        "multi_workspace::NextThread",
        "multi_workspace::PreviousThread",
        "multi_workspace::NewThread",
    ],
    // Step 6: the inline assistant.
    // Add names this step removes (actions).
    &[],
    // Step 7: the agents sidebar and thread switching.
    // Add names this step removes (actions).
    &[],
    // Step 8: the agent protocol registry.
    // Add names this step removes (actions).
    &[],
    // Step 9: the agent crates, first batch.
    // Add names this step removes (actions).
    &[],
    // Step 10: the agent crates, second batch.
    // Add names this step removes (actions).
    &[],
    // Step 11: the agent crates, third batch.
    // Add names this step removes (actions).
    &[],
    // Step 12: the last agent dependencies.
    // Add names this step removes (actions).
    &[],
];

/// Crates removed by the agent UI removal, one slice per removal step (steps 3 to 12), each a crate
/// name. No workspace member path `crates/<name>`, no workspace dependency and no `crates/*/Cargo.toml`
/// dependency may name it.
///
/// Final contents, once every step is done: `agent_ui`, `agent`, `agent_servers`, `acp_thread`,
/// `agent_settings`, `action_log`, `streaming_diff`, `eval_utils`, `html_to_markdown`,
/// `context_server`, `prompt_store`, `agent_skills`, `agent-client-protocol`.
const REMOVED_AGENT_CRATES: &[&[&str]] = &[
    // Step 3: the agent panel and its actions.
    // Add names this step removes (crate names).
    &["agent_ui"],
    // Step 4: the agent settings and profiles.
    // Add names this step removes (crate names).
    &[],
    // Step 5: the agent servers and context servers.
    // Add names this step removes (crate names).
    &[],
    // Step 6: the inline assistant.
    // Add names this step removes (crate names).
    &[
        "agent",
        "agent_servers",
        "acp_thread",
        "agent_settings",
        "action_log",
        "streaming_diff",
        "eval_utils",
        "html_to_markdown",
        "agent-client-protocol",
    ],
    // Step 7: the agents sidebar and thread switching.
    // Add names this step removes (crate names).
    // (The store and id types of the removed crates are not crates, so a manifest check cannot see them.)
    &[],
    // Step 8: the agent protocol registry.
    // Add names this step removes (crate names).
    &["context_server"],
    // Step 9: the agent crates, first batch.
    // Add names this step removes (crate names).
    &[],
    // Step 10: the agent crates, second batch.
    // Add names this step removes (crate names).
    &["prompt_store", "agent_skills"],
    // Step 11: the agent crates, third batch.
    // Add names this step removes (crate names).
    &[],
    // Step 12: the last agent dependencies.
    // Add names this step removes (crate names).
    &[],
];

/// Whether `name` is removed by the entry `removed`: a namespace entry (ending in `::`) matches every
/// name inside it, any other entry matches the exact name.
pub(crate) fn removed_name_matches(removed: &str, name: &str) -> bool {
    if removed.ends_with("::") {
        name.starts_with(removed)
    } else {
        name == removed
    }
}

/// The removed names, from every step, that `name` matches.
pub(crate) fn matching_removed_names(lists: &[&[&'static str]], name: &str) -> Vec<&'static str> {
    lists
        .iter()
        .flat_map(|slice| slice.iter().copied())
        .filter(|removed| removed_name_matches(removed, name))
        .collect()
}

/// The removed names a keymap file binds. The text is searched for quoted names, not split on
/// quotes, so an escaped quote in a key (`"ctrl-\""`) cannot shift which strings are names: a
/// namespace entry matches a quote followed by the namespace, an exact entry matches the quoted name.
fn keymap_text_removed_names(lists: &[&[&'static str]], text: &str) -> Vec<&'static str> {
    lists
        .iter()
        .flat_map(|slice| slice.iter().copied())
        .filter(|removed| {
            if removed.ends_with("::") {
                text.contains(&format!("\"{removed}"))
            } else {
                text.contains(&format!("\"{removed}\""))
            }
        })
        .collect()
}

/// Whether a Cargo manifest names the crate: a dependency line (`name = ...`, `name.workspace = true`)
/// or a workspace member path (`"crates/name"`).
fn manifest_names_crate(text: &str, name: &str) -> bool {
    let member = format!("\"crates/{name}\"");
    let table = format!("dependencies.{name}]");
    let rename = format!("package = \"{name}\"");
    text.lines().map(str::trim).any(|line| {
        line.contains(&member)
            || line.contains(&rename)
            || (line.starts_with('[') && line.ends_with(&table))
            || line
                .strip_prefix(name)
                .and_then(|rest| rest.chars().next())
                .is_some_and(|next| matches!(next, ' ' | '.' | '='))
    })
}

fn removed_crates_named_by(lists: &[&[&'static str]], text: &str) -> Vec<&'static str> {
    lists
        .iter()
        .flat_map(|slice| slice.iter().copied())
        .filter(|name| manifest_names_crate(text, name))
        .collect()
}

fn default_keymap_files() -> Vec<std::path::PathBuf> {
    fn visit(dir: &std::path::Path, found: &mut Vec<std::path::PathBuf>) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                visit(&path, found);
            } else if path.extension().is_some_and(|ext| ext == "json") {
                found.push(path);
            }
        }
    }
    let mut found = Vec::new();
    visit(
        &std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/keymaps"),
        &mut found,
    );
    found
}

/// The removal guards, over the given lists, return what they find in the real keymaps and manifests.
fn removal_guard_offenders(actions: &[&[&'static str]], crates: &[&[&'static str]]) -> Vec<String> {
    let mut offenders = Vec::new();
    let keymaps = default_keymap_files();
    assert!(keymaps.len() >= 5, "the keymaps were read");
    for path in keymaps {
        let text = std::fs::read_to_string(&path).unwrap();
        for name in keymap_text_removed_names(actions, &text) {
            offenders.push(format!("{} binds {name}", path.display()));
        }
    }
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut manifests = vec![root.join("Cargo.toml")];
    for entry in std::fs::read_dir(root.join("crates")).unwrap() {
        let manifest = entry.unwrap().path().join("Cargo.toml");
        if manifest.is_file() {
            manifests.push(manifest);
        }
    }
    assert!(manifests.len() > 50, "the manifests were read");
    for manifest in manifests {
        let text = std::fs::read_to_string(&manifest).unwrap();
        for name in removed_crates_named_by(crates, &text) {
            offenders.push(format!("{} names the crate {name}", manifest.display()));
        }
    }
    offenders
}

/// The agent UI removal guards work on synthetic data (so they are not vacuous), and pass over the
/// real keymaps and manifests with the lists as they stand.
#[test]
fn agent_ui_removal_guards_pass_with_the_current_lists() {
    // A namespace entry matches inside the namespace only; an exact entry matches that name only.
    assert!(removed_name_matches("agent::", "agent::ToggleFocus"));
    assert!(!removed_name_matches("agent::", "agents_sidebar::Toggle"));
    assert!(!removed_name_matches("agent::", "review_agent::Open"));
    assert!(removed_name_matches("review::Gone", "review::Gone"));
    assert!(!removed_name_matches("review::Gone", "review::NextThread"));
    assert!(!removed_name_matches("review::Gone", "review::GoneToo"));

    let lists: &[&[&str]] = &[&[], &["agent::", "multi_workspace::NextThread"]];
    let keymap = r#"[{ "bindings": { "a": "agent::Toggle", "b": ["multi_workspace::NextThread"],
        "c": "review::NextThread", "d": "editor::Copy" } }]"#;
    assert_eq!(
        keymap_text_removed_names(lists, keymap),
        ["agent::", "multi_workspace::NextThread"]
    );
    assert!(keymap_text_removed_names(&[&[], &[]], keymap).is_empty());

    // An escaped quote in a key before a name does not hide the name (namespace and exact entries).
    let escaped = r#"[{ "bindings": { "ctrl-\"": "x", "b": "agent::Toggle",
        "c": ["multi_workspace::NextThread"], "\"": "editor::Copy" } }]"#;
    assert_eq!(
        keymap_text_removed_names(lists, escaped),
        ["agent::", "multi_workspace::NextThread"]
    );

    let manifest = "members = [\n  \"crates/agent_ui\",\n]\n[dependencies]\n\
        agent.workspace = true\nacp_thread = { workspace = true }\nagent_ui_extra = \"1\"\n\
        [dependencies.agent_servers]\nworkspace = true\n\
        [dev-dependencies]\nrenamed = { package = \"context_server\", workspace = true }\n";
    assert!(manifest_names_crate(manifest, "agent_servers"));
    assert!(manifest_names_crate(manifest, "context_server"));
    assert!(manifest_names_crate(manifest, "agent_ui"));
    assert!(manifest_names_crate(manifest, "agent"));
    assert!(manifest_names_crate(manifest, "acp_thread"));
    assert!(!manifest_names_crate(manifest, "prompt_store"));
    assert!(!manifest_names_crate(manifest, "extra"));
    assert_eq!(
        removed_crates_named_by(&[&["agent_ui"], &["nothing"]], manifest),
        ["agent_ui"]
    );

    // The real lists: nothing listed is still bound or named.
    assert_eq!(REMOVED_BY_AGENT_UI.len(), 10);
    assert_eq!(REMOVED_AGENT_CRATES.len(), 10);
    let offenders = removal_guard_offenders(REMOVED_BY_AGENT_UI, REMOVED_AGENT_CRATES);
    assert!(offenders.is_empty(), "{offenders:?}");

    // Listing a name that is still present would be found in the real keymaps and manifests.
    let offenders = removal_guard_offenders(&[&["editor::Copy"]], &[&["gpui"]]);
    assert!(
        offenders
            .iter()
            .any(|line| line.contains("binds editor::Copy")),
        "{offenders:?}"
    );
    assert!(
        offenders
            .iter()
            .any(|line| line.contains("names the crate gpui")),
        "{offenders:?}"
    );
}

/// The agent registry page and the profiles, context server and rules-to-skills actions are gone:
/// no action of those names exists, so nothing can open their pages or modals.
#[gpui::test]
async fn removed_agent_ui_actions_are_not_available(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    cx.update(|cx| {
        for name in [
            "agent::ManageProfiles",
            "agent::AddContextServer",
            "agent::RerunRulesToSkillsMigration",
        ] {
            assert!(
                cx.build_action(name, None).is_err(),
                "{name} should not be an action"
            );
            assert!(
                !cx.all_action_names().contains(&name),
                "{name} is registered"
            );
        }
    });
}

#[gpui::test]
async fn available_actions(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    cx.update(|cx| {
        let names: Vec<&str> = cx.all_action_names().iter().copied().collect();

        let mut offenders = Vec::new();
        for name in &names {
            let namespace = name.rsplit_once("::").map_or("", |(ns, _)| ns);
            let flat = name.replace('_', "").to_lowercase();
            if REMOVED_NAMESPACES.contains(&namespace)
                || REMOVED_ACTIONS.contains(name)
                || REMOVED_BY_ZED_LEFTOVERS
                    .iter()
                    .flat_map(|slice| slice.iter())
                    .any(|removed| match removed.strip_suffix("::") {
                        Some(removed_namespace) => {
                            namespace == removed_namespace || name.starts_with(removed)
                        }
                        None => name == removed,
                    })
                || !matching_removed_names(REMOVED_BY_AGENT_UI, name).is_empty()
                || REMOVED_WORDS.iter().any(|word| flat.contains(word))
            {
                offenders.push(*name);
            }
        }
        assert!(
            offenders.is_empty(),
            "removed actions are available again: {offenders:?}"
        );

        for kept in KEPT_ACTIONS {
            assert!(names.contains(kept), "kept action is missing: {kept}");
        }
    });
}

/// No removed name resolves, directly or through the namespace alias that builds `bongos::X` for an
/// unregistered `zed::X`.
#[gpui::test]
async fn removed_names_do_not_resolve_through_the_namespace_alias(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    cx.update(|cx| {
        let exact_names = REMOVED_ACTIONS
            .iter()
            .chain(
                REMOVED_BY_ZED_LEFTOVERS
                    .iter()
                    .flat_map(|slice| slice.iter()),
            )
            .filter(|name| !name.ends_with("::"));
        for name in exact_names {
            match cx.build_action(name, None) {
                Err(gpui::ActionBuildError::NotFound { .. }) => {}
                Err(error) => panic!("removed action {name} resolves: {error}"),
                Ok(action) => panic!("removed action {name} resolves to {}", action.name()),
            }
        }
    });
}

/// Every action of the `bongos` namespace is also reached by its old `zed::` name, with no
/// deprecation entry, and the old name builds the same action.
#[gpui::test]
async fn old_namespace_names_build_bongos_actions(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    cx.update(|cx| {
        let action = cx
            .build_action("zed::OpenSettings", None)
            .expect("zed::OpenSettings resolves through the alias");
        assert!(action.partial_eq(&zed_actions::OpenSettings));
        assert_eq!(action.name(), "bongos::OpenSettings");
        assert!(
            cx.build_action("zed::Quit", None)
                .unwrap()
                .partial_eq(&zed_actions::Quit)
        );

        let names: Vec<&str> = cx.all_action_names().to_vec();
        for name in names.iter().filter(|name| name.starts_with("bongos::")) {
            let old = name.replacen("bongos::", "zed::", 1);
            assert!(!names.contains(&old.as_str()), "{old} is registered");
            assert!(
                !cx.deprecated_actions_to_preferred_actions()
                    .contains_key(old.as_str()),
                "{old} is a deprecated alias"
            );
            match (cx.build_action(name, None), cx.build_action(&old, None)) {
                (Ok(current), Ok(aliased)) => {
                    assert!(aliased.partial_eq(current.as_ref()), "{old}");
                    assert_eq!(aliased.name(), *name);
                }
                (Err(gpui::ActionBuildError::BuildError { .. }), Err(error)) => assert!(
                    matches!(error, gpui::ActionBuildError::BuildError { .. }),
                    "{old}: {error}"
                ),
                (current, aliased) => panic!(
                    "{name} and {old} differ: {:?} / {:?}",
                    current.map(|action| action.name()),
                    aliased.map(|action| action.name())
                ),
            }
        }
    });
}

/// M-x lists no `zed:` command: the only names left in the `zed` namespace are gpui's built-in
/// `NoAction` and `Unbind`.
#[gpui::test]
async fn no_command_is_in_the_zed_namespace(cx: &mut TestAppContext) {
    use gpui::Action as _;

    init_keymap_test(cx);
    cx.update(|cx| {
        let builtin = [gpui::NoAction.name(), gpui::Unbind::name_for_type()];
        let zed_names: Vec<&str> = cx
            .all_action_names()
            .iter()
            .copied()
            .filter(|name| {
                name.starts_with("zed::")
                    || command_palette::humanize_action_name(name).starts_with("zed:")
            })
            .collect();
        assert_eq!(zed_names.len(), 2, "{zed_names:?}");
        for name in zed_names {
            assert!(builtin.contains(&name), "{name} is in the zed namespace");
        }
        assert_eq!(
            command_palette::humanize_action_name("bongos::OpenSettings"),
            "bongos: open settings"
        );
    });
}

/// A user keymap written with the old `zed::` names, including gpui's `zed::NoAction` and
/// `zed::Unbind`, loads with no error or warning and binds the `bongos` actions.
#[gpui::test]
async fn user_keymap_with_old_namespace_rows_loads_cleanly(cx: &mut TestAppContext) {
    use gpui::Keystroke;
    use settings::{KeymapFile, KeymapFileLoadResult};

    init_keymap_test(cx);
    cx.update(|cx| {
        let content = r#"[
            {
                "bindings": {
                    "ctrl-alt-q": "zed::Quit",
                    "ctrl-alt-s": "zed::OpenSettings",
                    "ctrl-alt-=": ["zed::IncreaseBufferFontSize", { "persist": false }],
                    "ctrl-alt-n": "zed::NoAction",
                    "ctrl-alt-h": ["zed::Unbind", "zed::Hide"]
                }
            },
            { "unbind": { "ctrl-alt-m": "zed::Minimize" } }
        ]"#;
        let bindings = match KeymapFile::load(content, cx) {
            KeymapFileLoadResult::Success { key_bindings } => key_bindings,
            KeymapFileLoadResult::SomeFailedToLoad { error_message, .. } => {
                panic!("the keymap warned: {}", error_message.0)
            }
            KeymapFileLoadResult::JsonParseFailure { error } => panic!("{error}"),
        };
        let action_for = |keys: &str| {
            let keystrokes = keys
                .split(' ')
                .map(|key| Keystroke::parse(key).unwrap())
                .collect::<Vec<_>>();
            bindings
                .iter()
                .find(|binding| {
                    binding
                        .keystrokes()
                        .iter()
                        .map(|keystroke| keystroke.inner().clone())
                        .eq(keystrokes.iter().cloned())
                })
                .unwrap_or_else(|| panic!("no binding for {keys}"))
                .action()
                .boxed_clone()
        };
        assert!(action_for("ctrl-alt-q").partial_eq(&zed_actions::Quit));
        assert!(action_for("ctrl-alt-s").partial_eq(&zed_actions::OpenSettings));
        assert!(
            action_for("ctrl-alt-=")
                .partial_eq(&zed_actions::IncreaseBufferFontSize { persist: false })
        );
        assert!(gpui::is_no_action(action_for("ctrl-alt-n").as_ref()));
        let unbind = action_for("ctrl-alt-h");
        let unbind = unbind.as_any().downcast_ref::<gpui::Unbind>().unwrap();
        assert!(gpui::action_name_refers_to(&unbind.0, "bongos::Hide"));
        assert!(action_for("ctrl-alt-m").partial_eq(&gpui::Unbind("bongos::Minimize".into())));
    });
}

fn menu_item_names(items: &[gpui::MenuItem], names: &mut Vec<String>) {
    for item in items {
        match item {
            gpui::MenuItem::Action { name, .. } => names.push(name.to_string()),
            gpui::MenuItem::Submenu(menu) => menu_item_names(&menu.items, names),
            _ => {}
        }
    }
}

#[gpui::test]
async fn app_menus_have_no_icon_theme_item(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    let mut names = Vec::new();
    cx.update(|cx| {
        for menu in super::app_menus(cx) {
            menu_item_names(&menu.items, &mut names);
        }
    });
    assert!(names.iter().any(|name| name == "Select Theme..."));
    assert!(
        !names
            .iter()
            .any(|name| name.to_lowercase().contains("icon theme")),
        "an icon theme menu item is back: {names:?}"
    );
}

#[gpui::test]
async fn switch_profile_dispatches_by_name(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    cx.update(|cx| {
        let switch_profile = cx
            .build_action("settings::SwitchProfile", None)
            .expect("settings::SwitchProfile is registered");
        assert!(switch_profile.partial_eq(&zed_actions::settings::SwitchProfile));

        let old_name = cx
            .build_action("settings_profile_selector::Toggle", None)
            .expect("the old name still resolves as an alias");
        assert!(old_name.partial_eq(&zed_actions::settings::SwitchProfile));
    });
}

#[gpui::test]
async fn set_keybindings_dispatches_by_name(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    cx.update(|cx| {
        let action = cx
            .build_action("settings::SetKeybindings", None)
            .expect("settings::SetKeybindings is registered");
        assert!(action.partial_eq(&zed_actions::settings::SetKeybindings));
    });
}

#[gpui::test]
async fn kotlin_show_jdk_dispatches_by_name(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    cx.update(|cx| {
        let show_jdk = cx
            .build_action("kotlin::ShowJdk", None)
            .expect("kotlin::ShowJdk is registered");
        assert!(show_jdk.partial_eq(&bongos_kotlin::ShowJdk));
        assert_eq!(
            command_palette::humanize_action_name("kotlin::ShowJdk"),
            "kotlin: show jdk"
        );
    });
}

#[gpui::test]
async fn java_show_jdk_dispatches_by_name(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    cx.update(|cx| {
        let show_jdk = cx
            .build_action("java::ShowJdk", None)
            .expect("java::ShowJdk is registered");
        assert!(show_jdk.partial_eq(&bongos_java::ShowJdk));
        assert_eq!(
            command_palette::humanize_action_name("java::ShowJdk"),
            "java: show jdk"
        );
    });
}

#[gpui::test]
async fn kotlin_status_actions_dispatch_by_name(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    cx.update(|cx| {
        let cases: [(&str, Box<dyn gpui::Action>, &str); 10] = [
            (
                "kotlin::SwitchServer",
                Box::new(bongos_kotlin::SwitchServer),
                "kotlin: switch server",
            ),
            (
                "kotlin::RestartServer",
                Box::new(bongos_kotlin::RestartServer),
                "kotlin: restart server",
            ),
            (
                "kotlin::ReimportProject",
                Box::new(bongos_kotlin::ReimportProject),
                "kotlin: reimport project",
            ),
            (
                "kotlin::ShowLogs",
                Box::new(bongos_kotlin::ShowLogs),
                "kotlin: show logs",
            ),
            (
                "kotlin::ShowStatusMenu",
                Box::new(bongos_kotlin::ShowStatusMenu),
                "kotlin: show status menu",
            ),
            (
                "kotlin::CancelInstall",
                Box::new(bongos_kotlin::CancelInstall),
                "kotlin: cancel install",
            ),
            (
                "kotlin::LicenseStatus",
                Box::new(bongos_kotlin::LicenseStatus),
                "kotlin: license status",
            ),
            (
                "kotlin::LicenseActivate",
                Box::new(bongos_kotlin::LicenseActivate),
                "kotlin: license activate",
            ),
            (
                "kotlin::LicenseTrial",
                Box::new(bongos_kotlin::LicenseTrial),
                "kotlin: license trial",
            ),
            (
                "kotlin::ReviewIntellijEula",
                Box::new(bongos_kotlin::ReviewIntellijEula),
                "kotlin: review intellij eula",
            ),
        ];
        for (name, expected, humanized) in cases {
            let action = cx
                .build_action(name, None)
                .unwrap_or_else(|_| panic!("{name} is registered"));
            assert!(action.partial_eq(expected.as_ref()), "{name}");
            assert_eq!(command_palette::humanize_action_name(name), humanized);
        }
        // The menu's "Open protocol log" entry builds this action by name.
        assert!(cx.build_action("dev::OpenLanguageServerLogs", None).is_ok());
    });
}

#[gpui::test]
async fn language_status_actions_dispatch_by_name(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    cx.update(|cx| {
        let cases: [(&str, Box<dyn gpui::Action>, &str); 3] = [
            (
                "languages::ShowLogs",
                Box::new(bongos_language_status::ShowLogs),
                "languages: show logs",
            ),
            (
                "languages::RetryServer",
                Box::new(bongos_language_status::RetryServer),
                "languages: retry server",
            ),
            (
                "languages::CancelDownload",
                Box::new(bongos_language_status::CancelDownload),
                "languages: cancel download",
            ),
        ];
        for (name, expected, humanized) in cases {
            let action = cx
                .build_action(name, None)
                .unwrap_or_else(|_| panic!("{name} is registered"));
            assert!(action.partial_eq(expected.as_ref()), "{name}");
            assert_eq!(command_palette::humanize_action_name(name), humanized);
        }
    });
}

#[gpui::test]
async fn cursor_toggle_style_dispatches_by_name(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    cx.update(|cx| {
        let action = cx
            .build_action("cursor::ToggleStyle", None)
            .expect("cursor::ToggleStyle is registered");
        assert!(action.partial_eq(&bongos_emacs::actions::ToggleStyle));
        assert_eq!(
            command_palette::humanize_action_name("cursor::ToggleStyle"),
            "cursor: toggle style"
        );
    });
}

/// The `task` and `todo` actions that name a task or todo, with the palette text of each.
const WORK_ACTIONS: [(&str, &str); 18] = [
    ("task::New", "task: new"),
    ("task::NewChild", "task: new child"),
    ("task::Advance", "task: advance"),
    ("task::AdvanceOverride", "task: advance override"),
    ("task::Complete", "task: complete"),
    ("task::Close", "task: close"),
    ("task::Drop", "task: drop"),
    ("task::Reopen", "task: reopen"),
    ("task::Edit", "task: edit"),
    ("todo::Add", "todo: add"),
    ("todo::Remove", "todo: remove"),
    ("todo::Skip", "todo: skip"),
    ("todo::Reopen", "todo: reopen"),
    ("todo::Move", "todo: move"),
    ("todo::SetWorkflow", "todo: set workflow"),
    ("todo::SetRole", "todo: set role"),
    ("todo::MarkNotADependency", "todo: mark not A dependency"),
    ("todo::Start", "todo: start"),
];

#[gpui::test]
async fn work_task_and_todo_actions_dispatch_by_name(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    cx.update(|cx| {
        for (name, humanized) in WORK_ACTIONS {
            let action = cx
                .build_action(name, None)
                .unwrap_or_else(|_| panic!("{name} is registered"));
            assert_eq!(action.name(), name);
            assert_eq!(command_palette::humanize_action_name(name), humanized);
        }
        assert!(
            cx.build_action("task::Drop", None)
                .unwrap()
                .partial_eq(&bongos_work::task::DropTask)
        );
        assert!(
            cx.build_action("todo::SetWorkflow", None)
                .unwrap()
                .partial_eq(&bongos_work::todo::SetWorkflow)
        );
    });
}

/// `task` is shared with Zed's task runner: the work actions add names and take none of its, and
/// `todo` holds only the work actions.
#[gpui::test]
async fn work_actions_share_the_task_namespace_without_colliding(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    cx.update(|cx| {
        let names: Vec<&str> = cx.all_action_names().iter().copied().collect();
        let ours: Vec<&str> = WORK_ACTIONS.iter().map(|(name, _)| *name).collect();
        for kept in ["task::Spawn", "task::Rerun"] {
            assert!(names.contains(&kept), "{kept} is gone");
            assert!(!ours.contains(&kept), "{kept} is taken");
        }
        for name in &names {
            if name.starts_with("todo::") {
                assert!(ours.contains(name), "unexpected action in todo: {name}");
            }
        }
        for name in ours {
            assert_eq!(
                names.iter().filter(|existing| **existing == name).count(),
                1,
                "{name}"
            );
        }
    });
}

/// The `chat` commands of chat sessions parts 1 and 2, with the palette text of each.
const CHAT_ACTIONS: [(&str, &str); 17] = [
    ("chat::New", "chat: new"),
    ("chat::NewWithOptions", "chat: new with options"),
    ("chat::NewPlan", "chat: new plan"),
    ("chat::NewImplement", "chat: new implement"),
    ("chat::NewReview", "chat: new review"),
    ("chat::NewThinking", "chat: new thinking"),
    ("chat::NewFree", "chat: new free"),
    ("chat::Open", "chat: open"),
    ("chat::OpenAny", "chat: open any"),
    ("chat::Next", "chat: next"),
    ("chat::Previous", "chat: previous"),
    ("chat::Close", "chat: close"),
    ("chat::Archive", "chat: archive"),
    ("chat::Restore", "chat: restore"),
    ("chat::ShowArchive", "chat: show archive"),
    ("chat::Rename", "chat: rename"),
    ("chat::Delete", "chat: delete"),
];

/// The `prompts` commands, with the palette text of each.
const PROMPTS_ACTIONS: [(&str, &str); 13] = [
    ("prompts::Send", "prompts: send"),
    (
        "prompts::SendWithoutMarking",
        "prompts: send without marking",
    ),
    ("prompts::SendRegion", "prompts: send region"),
    ("prompts::New", "prompts: new"),
    ("prompts::Previous", "prompts: previous"),
    ("prompts::Next", "prompts: next"),
    ("prompts::NextPending", "prompts: next pending"),
    ("prompts::Copy", "prompts: copy"),
    ("prompts::UseFile", "prompts: use file"),
    ("prompts::UseDefault", "prompts: use default"),
    ("prompts::ToggleAutoSubmit", "prompts: toggle auto submit"),
    ("prompts::Open", "prompts: open"),
    ("prompts::Mode", "prompts: mode"),
];

/// The `minibuffer` commands, with the palette text of each.
const MINIBUFFER_ACTIONS: [(&str, &str); 15] = [
    ("minibuffer::Cancel", "minibuffer: cancel"),
    ("minibuffer::Confirm", "minibuffer: confirm"),
    ("minibuffer::ConfirmInput", "minibuffer: confirm input"),
    ("minibuffer::SelectNext", "minibuffer: select next"),
    ("minibuffer::SelectPrev", "minibuffer: select prev"),
    ("minibuffer::PageDown", "minibuffer: page down"),
    ("minibuffer::PageUp", "minibuffer: page up"),
    (
        "minibuffer::CompleteCommonPrefix",
        "minibuffer: complete common prefix",
    ),
    ("minibuffer::HistoryPrev", "minibuffer: history prev"),
    ("minibuffer::HistoryNext", "minibuffer: history next"),
    ("minibuffer::Actions", "minibuffer: actions"),
    ("minibuffer::ToggleMark", "minibuffer: toggle mark"),
    ("minibuffer::Open", "minibuffer: open"),
    ("minibuffer::Focus", "minibuffer: focus"),
    ("minibuffer::ShowMessages", "minibuffer: show messages"),
];

#[gpui::test]
async fn minibuffer_commands_dispatch_by_name(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    cx.update(|cx| {
        for (name, humanized) in MINIBUFFER_ACTIONS {
            let action = cx
                .build_action(name, None)
                .unwrap_or_else(|_| panic!("{name} is registered"));
            assert_eq!(action.name(), name);
            assert_eq!(command_palette::humanize_action_name(name), humanized);
        }
        assert!(
            cx.build_action("minibuffer::Cancel", None)
                .unwrap()
                .partial_eq(&zed_actions::minibuffer::Cancel)
        );
    });
}

/// The `isearch` commands, with the palette text of each.
pub(super) const ISEARCH_ACTIONS: [(&str, &str); 29] = [
    ("isearch::Forward", "isearch: forward"),
    ("isearch::Backward", "isearch: backward"),
    ("isearch::ForwardRegexp", "isearch: forward regexp"),
    ("isearch::BackwardRegexp", "isearch: backward regexp"),
    ("isearch::RepeatForward", "isearch: repeat forward"),
    ("isearch::RepeatBackward", "isearch: repeat backward"),
    ("isearch::DelChar", "isearch: del char"),
    ("isearch::Abort", "isearch: abort"),
    ("isearch::Quit", "isearch: quit"),
    ("isearch::Exit", "isearch: exit"),
    ("isearch::ExitOtherEnd", "isearch: exit other end"),
    ("isearch::RingPrevious", "isearch: ring previous"),
    ("isearch::RingNext", "isearch: ring next"),
    ("isearch::YankWord", "isearch: yank word"),
    ("isearch::YankChar", "isearch: yank char"),
    ("isearch::YankLine", "isearch: yank line"),
    ("isearch::YankSymbol", "isearch: yank symbol"),
    ("isearch::YankKill", "isearch: yank kill"),
    ("isearch::QuoteNewline", "isearch: quote newline"),
    ("isearch::EditString", "isearch: edit string"),
    ("isearch::ToggleCaseFold", "isearch: toggle case fold"),
    ("isearch::ToggleRegexp", "isearch: toggle regexp"),
    (
        "isearch::ToggleLaxWhitespace",
        "isearch: toggle lax whitespace",
    ),
    ("isearch::FirstMatch", "isearch: first match"),
    ("isearch::LastMatch", "isearch: last match"),
    ("isearch::Recenter", "isearch: recenter"),
    ("isearch::Occur", "isearch: occur"),
    ("isearch::QueryReplace", "isearch: query replace"),
    (
        "isearch::QueryReplaceRegexp",
        "isearch: query replace regexp",
    ),
];

#[gpui::test]
async fn isearch_commands_dispatch_by_name(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    cx.update(|cx| {
        for (name, humanized) in ISEARCH_ACTIONS {
            let action = cx
                .build_action(name, None)
                .unwrap_or_else(|_| panic!("{name} is registered"));
            assert_eq!(action.name(), name);
            assert_eq!(command_palette::humanize_action_name(name), humanized);
        }
        let isearch_names = cx
            .all_action_names()
            .iter()
            .filter(|name| name.starts_with("isearch::"))
            .count();
        assert_eq!(isearch_names, ISEARCH_ACTIONS.len());
        for name in bongos_isearch::actions::IN_SESSION {
            assert!(
                ISEARCH_ACTIONS.iter().any(|(action, _)| action == name),
                "{name} is an isearch command"
            );
        }
        assert!(
            cx.build_action("isearch::Forward", None)
                .unwrap()
                .partial_eq(&bongos_isearch::actions::Forward)
        );
    });
}

/// The `query_replace` commands, with the palette text of each.
const QUERY_REPLACE_ACTIONS: [(&str, &str); 18] = [
    (
        "query_replace::QueryReplace",
        "query replace: query replace",
    ),
    (
        "query_replace::QueryReplaceRegexp",
        "query replace: query replace regexp",
    ),
    (
        "query_replace::ReplaceString",
        "query replace: replace string",
    ),
    (
        "query_replace::ReplaceRegexp",
        "query replace: replace regexp",
    ),
    ("query_replace::ToggleCase", "query replace: toggle case"),
    (
        "query_replace::QuotedInsert",
        "query replace: quoted insert",
    ),
    ("query_replace::Abort", "query replace: abort"),
    ("query_replace::Yes", "query replace: yes"),
    ("query_replace::No", "query replace: no"),
    ("query_replace::All", "query replace: all"),
    ("query_replace::ThisAndExit", "query replace: this and exit"),
    ("query_replace::ThisAndWait", "query replace: this and wait"),
    ("query_replace::Previous", "query replace: previous"),
    ("query_replace::Undo", "query replace: undo"),
    (
        "query_replace::EditReplacement",
        "query replace: edit replacement",
    ),
    ("query_replace::Exit", "query replace: exit"),
    ("query_replace::Recenter", "query replace: recenter"),
    ("query_replace::Help", "query replace: help"),
];

#[gpui::test]
async fn query_replace_commands_dispatch_by_name(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    cx.update(|cx| {
        for (name, humanized) in QUERY_REPLACE_ACTIONS {
            let action = cx
                .build_action(name, None)
                .unwrap_or_else(|_| panic!("{name} is registered"));
            assert_eq!(action.name(), name);
            assert_eq!(command_palette::humanize_action_name(name), humanized);
        }
        let names = cx
            .all_action_names()
            .iter()
            .filter(|name| name.starts_with("query_replace::"))
            .count();
        assert_eq!(names, QUERY_REPLACE_ACTIONS.len());
        assert!(
            cx.build_action("query_replace::ToggleCase", None)
                .unwrap()
                .partial_eq(&bongos_query_replace::actions::ToggleCase)
        );
    });
}

/// The `navigation` commands, with the palette text of each.
const NAVIGATION_ACTIONS: [(&str, &str); 8] = [
    ("navigation::SwitchBuffer", "navigation: switch buffer"),
    ("navigation::KillBuffer", "navigation: kill buffer"),
    ("navigation::OpenInPane", "navigation: open in pane"),
    ("navigation::GoToFile", "navigation: go to file"),
    (
        "navigation::GoToFileOtherPane",
        "navigation: go to file other pane",
    ),
    (
        "navigation::GoToFileSplitRight",
        "navigation: go to file split right",
    ),
    (
        "navigation::GoToFileSplitDown",
        "navigation: go to file split down",
    ),
    (
        "navigation::SearchBufferLines",
        "navigation: search buffer lines",
    ),
];

#[gpui::test]
async fn navigation_commands_dispatch_by_name(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    cx.update(|cx| {
        for (name, humanized) in NAVIGATION_ACTIONS {
            let action = cx
                .build_action(name, None)
                .unwrap_or_else(|_| panic!("{name} is registered"));
            assert_eq!(action.name(), name);
            assert_eq!(command_palette::humanize_action_name(name), humanized);
        }
        let names = cx
            .all_action_names()
            .iter()
            .filter(|name| name.starts_with("navigation::"))
            .count();
        assert_eq!(names, NAVIGATION_ACTIONS.len());
        assert!(
            cx.build_action("navigation::SwitchBuffer", None)
                .unwrap()
                .partial_eq(&bongos_navigation::actions::SwitchBuffer)
        );
    });
}

/// The quick project search commands, with the palette text of each.
const PROJECT_SEARCH_ACTIONS: [(&str, &str); 16] = [
    ("project_search::Quick", "project search: quick"),
    ("project_search::QuickRegex", "project search: quick regex"),
    (
        "project_search::QuickCaseSensitive",
        "project search: quick case sensitive",
    ),
    (
        "project_search::QuickWholeWord",
        "project search: quick whole word",
    ),
    (
        "project_search::QuickInclude",
        "project search: quick include",
    ),
    (
        "project_search::QuickExclude",
        "project search: quick exclude",
    ),
    (
        "project_search::QuickToBuffer",
        "project search: quick to buffer",
    ),
    (
        "project_search::QuickToggleRegex",
        "project search: quick toggle regex",
    ),
    (
        "project_search::QuickToggleCaseSensitive",
        "project search: quick toggle case sensitive",
    ),
    (
        "project_search::QuickToggleWholeWord",
        "project search: quick toggle whole word",
    ),
    (
        "project_search::QuickSetInclude",
        "project search: quick set include",
    ),
    (
        "project_search::QuickSetExclude",
        "project search: quick set exclude",
    ),
    (
        "project_search::QuickScopeDirectory",
        "project search: quick scope directory",
    ),
    (
        "project_search::QuickScopeOpenBuffers",
        "project search: quick scope open buffers",
    ),
    (
        "project_search::QuickToggleReplace",
        "project search: quick toggle replace",
    ),
    (
        "project_search::QuickReplaceAll",
        "project search: quick replace all",
    ),
];

#[gpui::test]
async fn project_search_commands_dispatch_by_name(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    cx.update(|cx| {
        for (name, humanized) in PROJECT_SEARCH_ACTIONS {
            let action = cx
                .build_action(name, None)
                .unwrap_or_else(|_| panic!("{name} is registered"));
            assert_eq!(action.name(), name);
            assert_eq!(command_palette::humanize_action_name(name), humanized);
        }
        let names = cx
            .all_action_names()
            .iter()
            .filter(|name| name.starts_with("project_search::Quick"))
            .count();
        assert_eq!(names, PROJECT_SEARCH_ACTIONS.len());
        assert!(
            cx.build_action("project_search::Quick", None)
                .unwrap()
                .partial_eq(&bongos_navigation::quick::actions::Quick)
        );
    });
}

/// The `emacs` commands, with the palette text of each.
const EMACS_ACTIONS: [(&str, &str); 81] = [
    ("emacs::KeyboardQuit", "emacs: keyboard quit"),
    ("emacs::ForwardWord", "emacs: forward word"),
    ("emacs::BackwardWord", "emacs: backward word"),
    ("emacs::KillWord", "emacs: kill word"),
    ("emacs::BackwardKillWord", "emacs: backward kill word"),
    ("emacs::UpcaseWord", "emacs: upcase word"),
    ("emacs::DowncaseWord", "emacs: downcase word"),
    ("emacs::CapitalizeWord", "emacs: capitalize word"),
    ("emacs::UpcasePreviousWord", "emacs: upcase previous word"),
    (
        "emacs::DowncasePreviousWord",
        "emacs: downcase previous word",
    ),
    (
        "emacs::CapitalizePreviousWord",
        "emacs: capitalize previous word",
    ),
    ("emacs::TransposeWords", "emacs: transpose words"),
    (
        "emacs::TransposeWordsReverse",
        "emacs: transpose words reverse",
    ),
    ("emacs::TransposeChars", "emacs: transpose chars"),
    ("emacs::TransposeLines", "emacs: transpose lines"),
    ("emacs::MoveLineUp", "emacs: move line up"),
    ("emacs::MoveLineDown", "emacs: move line down"),
    ("emacs::DuplicateLine", "emacs: duplicate line"),
    ("emacs::DuplicateAndComment", "emacs: duplicate and comment"),
    ("emacs::CommentDwim", "emacs: comment dwim"),
    ("emacs::CopyFromAbove", "emacs: copy from above"),
    (
        "emacs::DeleteHorizontalSpace",
        "emacs: delete horizontal space",
    ),
    ("emacs::JustOneSpace", "emacs: just one space"),
    ("emacs::DeleteBlankLines", "emacs: delete blank lines"),
    ("emacs::ZapToChar", "emacs: zap to char"),
    ("emacs::ZapUpToChar", "emacs: zap up to char"),
    ("emacs::ZapBackToChar", "emacs: zap back to char"),
    ("emacs::ZapBackUpToChar", "emacs: zap back up to char"),
    ("emacs::KillLine", "emacs: kill line"),
    ("emacs::KillRegionOrLine", "emacs: kill region or line"),
    ("emacs::CopyRegionOrLine", "emacs: copy region or line"),
    ("emacs::KillWholeLine", "emacs: kill whole line"),
    ("emacs::AppendNextKill", "emacs: append next kill"),
    ("emacs::Yank", "emacs: yank"),
    ("emacs::YankPop", "emacs: yank pop"),
    ("emacs::BrowseKillRing", "emacs: browse kill ring"),
    ("emacs::Recenter", "emacs: recenter"),
    ("emacs::Reposition", "emacs: reposition"),
    ("emacs::GotoLine", "emacs: goto line"),
    ("emacs::ExpandRegion", "emacs: expand region"),
    ("emacs::ContractRegion", "emacs: contract region"),
    ("emacs::SetMarkCommand", "emacs: set mark command"),
    (
        "emacs::ExchangePointAndMark",
        "emacs: exchange point and mark",
    ),
    ("emacs::PopMark", "emacs: pop mark"),
    ("emacs::PopGlobalMark", "emacs: pop global mark"),
    ("emacs::BeginningOfBuffer", "emacs: beginning of buffer"),
    ("emacs::EndOfBuffer", "emacs: end of buffer"),
    ("emacs::XrefFindDefinitions", "emacs: xref find definitions"),
    (
        "emacs::XrefFindImplementations",
        "emacs: xref find implementations",
    ),
    ("emacs::SymbolJumpNext", "emacs: symbol jump next"),
    ("emacs::SymbolJumpPrev", "emacs: symbol jump prev"),
    ("emacs::SymbolOverlayPut", "emacs: symbol overlay put"),
    (
        "emacs::SymbolOverlayRemoveAll",
        "emacs: symbol overlay remove all",
    ),
    ("emacs::GotoStackBack", "emacs: goto stack back"),
    ("emacs::GotoStackForward", "emacs: goto stack forward"),
    ("emacs::GotoStackPush", "emacs: goto stack push"),
    ("emacs::XrefHistoryList", "emacs: xref history list"),
    ("emacs::UniversalArgument", "emacs: universal argument"),
    ("emacs::DigitArgument", "emacs: digit argument"),
    ("emacs::NegativeArgument", "emacs: negative argument"),
    ("emacs::OpenLine", "emacs: open line"),
    ("emacs::RectangleMarkMode", "emacs: rectangle mark mode"),
    (
        "emacs::CopyRectangleAsKill",
        "emacs: copy rectangle as kill",
    ),
    ("emacs::KillRectangle", "emacs: kill rectangle"),
    ("emacs::DeleteRectangle", "emacs: delete rectangle"),
    ("emacs::OpenRectangle", "emacs: open rectangle"),
    ("emacs::ClearRectangle", "emacs: clear rectangle"),
    ("emacs::StringRectangle", "emacs: string rectangle"),
    ("emacs::YankRectangle", "emacs: yank rectangle"),
    ("emacs::KeepRectangle", "emacs: keep rectangle"),
    ("emacs::ToggleMetaKey", "emacs: toggle meta key"),
    ("emacs::ForwardSentence", "emacs: forward sentence"),
    ("emacs::BackwardSentence", "emacs: backward sentence"),
    ("emacs::KillSentence", "emacs: kill sentence"),
    ("emacs::ForwardSexp", "emacs: forward sexp"),
    ("emacs::BackwardSexp", "emacs: backward sexp"),
    ("emacs::MarkParagraph", "emacs: mark paragraph"),
    ("emacs::MarkWord", "emacs: mark word"),
    ("emacs::MarkSexp", "emacs: mark sexp"),
    ("emacs::DabbrevExpand", "emacs: dabbrev expand"),
    ("emacs::Ignore", "emacs: ignore"),
];

#[gpui::test]
async fn emacs_commands_dispatch_by_name(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    cx.update(|cx| {
        for (name, humanized) in EMACS_ACTIONS {
            let action = cx
                .build_action(name, None)
                .unwrap_or_else(|_| panic!("{name} is registered"));
            assert_eq!(action.name(), name);
            assert_eq!(command_palette::humanize_action_name(name), humanized);
        }
        let emacs_names = cx
            .all_action_names()
            .iter()
            .filter(|name| name.starts_with("emacs::"))
            .count();
        assert_eq!(emacs_names, EMACS_ACTIONS.len());

        // The count and select arguments, as feature keymaps and the prefix argument pass them.
        assert!(
            cx.build_action(
                "emacs::ForwardWord",
                Some(serde_json::json!({ "count": 3, "select": true }))
            )
            .unwrap()
            .partial_eq(&bongos_emacs::actions::ForwardWord {
                count: Some(3),
                select: true,
            })
        );
        assert!(
            cx.build_action("emacs::KillWord", Some(serde_json::json!({ "count": -2 })))
                .unwrap()
                .partial_eq(&bongos_emacs::actions::KillWord { count: Some(-2) })
        );
        assert!(
            cx.build_action(
                "emacs::ZapToChar",
                Some(serde_json::json!({ "count": 2, "char": "x" }))
            )
            .unwrap()
            .partial_eq(&bongos_emacs::actions::ZapToChar {
                count: Some(2),
                char: Some('x'),
            })
        );
        assert!(
            cx.build_action("emacs::KillWord", Some(serde_json::json!({ "cnt": 1 })))
                .is_err()
        );
    });
}

/// The word commands run on an editor when dispatched by name with their count argument, as
/// the palette and a keymap entry reach them.
#[gpui::test]
async fn emacs_word_commands_run_on_an_editor_by_name(cx: &mut TestAppContext) {
    use gpui::{Action as _, Focusable as _, VisualTestContext};

    init_keymap_test(cx);
    cx.update(|cx| {
        editor::init(cx);
        bongos_emacs::init(cx);
    });
    let window = cx.add_window(|window, cx| {
        let mut editor = editor::Editor::single_line(window, cx);
        editor.set_text("one two three four", window, cx);
        editor
    });
    let editor = window.root(cx).unwrap();
    let cx = &mut VisualTestContext::from_window(window.into(), cx);
    cx.update(|window, cx| window.focus(&editor.focus_handle(cx), cx));
    let run = |name: &str, args: serde_json::Value, cx: &mut VisualTestContext| {
        let action = cx.update(|_, cx| cx.build_action(name, Some(args)).unwrap());
        cx.update(|window, cx| window.dispatch_action(action, cx));
        cx.run_until_parked();
    };
    let to_start = |cx: &mut VisualTestContext| {
        cx.update(|window, cx| {
            window.dispatch_action(
                editor::actions::MoveToBeginningOfLine::default().boxed_clone(),
                cx,
            )
        });
    };
    let text = |cx: &mut VisualTestContext| editor.update(cx, |editor, cx| editor.text(cx));

    to_start(cx);
    run("emacs::KillWord", serde_json::json!({ "count": 2 }), cx);
    assert_eq!(text(cx), " three four");
    let clipboard = cx.update(|_, cx| cx.read_from_clipboard()).unwrap();
    assert_eq!(clipboard.text().as_deref(), Some("one two"));

    to_start(cx);
    run("emacs::UpcaseWord", serde_json::json!({ "count": 2 }), cx);
    assert_eq!(text(cx), " THREE FOUR");

    run("emacs::DowncasePreviousWord", serde_json::json!({}), cx);
    assert_eq!(text(cx), " THREE four");
}

/// An editor in a window, focused, the way a keymap entry reaches it.
async fn emacs_editor<'a>(
    text: &str,
    cx: &'a mut TestAppContext,
) -> (
    gpui::Entity<editor::Editor>,
    &'a mut gpui::VisualTestContext,
) {
    use gpui::{Focusable as _, VisualTestContext};

    init_keymap_test(cx);
    cx.update(|cx| {
        editor::init(cx);
        bongos_emacs::init(cx);
    });
    let window = cx.add_window(|window, cx| {
        let mut editor = editor::Editor::multi_line(window, cx);
        editor.set_text(text, window, cx);
        editor
    });
    let editor = window.root(cx).unwrap();
    let cx = VisualTestContext::from_window(window.into(), cx).into_mut();
    cx.update(|window, cx| window.focus(&editor.focus_handle(cx), cx));
    editor.update(cx, |editor, cx| {
        let buffer = editor.buffer().read(cx).as_singleton().unwrap();
        buffer.update(cx, |buffer, _| {
            buffer.set_group_interval(std::time::Duration::ZERO)
        });
    });
    (editor, cx)
}

fn run_emacs(name: &str, args: serde_json::Value, cx: &mut gpui::VisualTestContext) {
    let action = cx.update(|_, cx| cx.build_action(name, Some(args)).unwrap());
    cx.update(|window, cx| window.dispatch_action(action, cx));
    cx.run_until_parked();
}

fn select_offsets(
    editor: &gpui::Entity<editor::Editor>,
    ranges: &[std::ops::Range<usize>],
    cx: &mut gpui::VisualTestContext,
) {
    editor.update_in(cx, |editor, window, cx| {
        editor.change_selections(editor::SelectionEffects::no_scroll(), window, cx, |s| {
            s.select_ranges(ranges.iter().map(|range| {
                editor::MultiBufferOffset(range.start)..editor::MultiBufferOffset(range.end)
            }))
        })
    });
    cx.run_until_parked();
}

fn clipboard_text(cx: &mut gpui::VisualTestContext) -> Option<String> {
    cx.update(|_, cx| cx.read_from_clipboard())
        .and_then(|item| item.text())
}

/// C-w with no region kills the line and `editor::Paste` puts it back as a line; M-w copies
/// the line and changes nothing; C-k kills to the line end. Reached by action name with a
/// count argument, with the default clipboard kill sink.
#[gpui::test]
async fn emacs_line_kills_run_on_an_editor_by_name(cx: &mut TestAppContext) {
    let (editor, cx) = emacs_editor("one\ntwo\nthree", cx).await;
    let text = |cx: &mut gpui::VisualTestContext| editor.update(cx, |editor, cx| editor.text(cx));

    select_offsets(&editor, &[5..5], cx);
    run_emacs("emacs::CopyRegionOrLine", serde_json::json!({}), cx);
    assert_eq!(text(cx), "one\ntwo\nthree");
    assert_eq!(clipboard_text(cx).as_deref(), Some("two\n"));

    run_emacs("emacs::KillRegionOrLine", serde_json::json!({}), cx);
    assert_eq!(text(cx), "one\nthree");
    assert_eq!(clipboard_text(cx).as_deref(), Some("two\n"));

    // Paste restores the whole line above the caret's line, not at the caret.
    select_offsets(&editor, &[6..6], cx);
    cx.update(|window, cx| window.dispatch_action(Box::new(editor::actions::Paste), cx));
    cx.run_until_parked();
    assert_eq!(text(cx), "one\ntwo\nthree");

    // The last line without a newline: the line and the newline before it go.
    select_offsets(&editor, &[12..12], cx);
    run_emacs("emacs::KillRegionOrLine", serde_json::json!({}), cx);
    assert_eq!(text(cx), "one\ntwo");
    assert_eq!(clipboard_text(cx).as_deref(), Some("three\n"));

    // C-k with a count: through two line ends; then at the end of the buffer, nothing.
    select_offsets(&editor, &[1..1], cx);
    run_emacs("emacs::KillLine", serde_json::json!({ "count": 2 }), cx);
    assert_eq!(text(cx), "o");
    assert_eq!(clipboard_text(cx).as_deref(), Some("ne\ntwo"));
    run_emacs("emacs::KillLine", serde_json::json!({}), cx);
    assert_eq!(text(cx), "o");
    assert_eq!(clipboard_text(cx).as_deref(), Some("ne\ntwo"));
}

/// Three carets give three pieces, one undo step, and Paste at three carets restores each.
#[gpui::test]
async fn emacs_line_kills_at_three_carets_are_one_undo_step(cx: &mut TestAppContext) {
    let (editor, cx) = emacs_editor("aa\nbb\ncc\ndd", cx).await;
    let text = |cx: &mut gpui::VisualTestContext| editor.update(cx, |editor, cx| editor.text(cx));

    select_offsets(&editor, &[1..1, 4..4, 7..7], cx);
    run_emacs("emacs::KillRegionOrLine", serde_json::json!({}), cx);
    assert_eq!(text(cx), "dd");
    assert_eq!(clipboard_text(cx).as_deref(), Some("aa\nbb\ncc\n"));
    cx.update(|window, cx| window.dispatch_action(Box::new(editor::actions::Undo), cx));
    cx.run_until_parked();
    assert_eq!(text(cx), "aa\nbb\ncc\ndd");
}

/// Yank puts back the newest kill and yank-pop swaps it for the one before, reached by action
/// name with a count argument; neither writes the clipboard, and yank-pop after another command
/// changes nothing.
#[gpui::test]
async fn emacs_yank_and_yank_pop_run_on_an_editor_by_name(cx: &mut TestAppContext) {
    let (editor, cx) = emacs_editor("one\ntwo", cx).await;
    let text = |cx: &mut gpui::VisualTestContext| editor.update(cx, |editor, cx| editor.text(cx));

    select_offsets(&editor, &[0..0], cx);
    run_emacs("emacs::KillWord", serde_json::json!({}), cx);
    select_offsets(&editor, &[1..1], cx);
    run_emacs("emacs::KillWord", serde_json::json!({}), cx);
    assert_eq!(text(cx), "\n");
    assert_eq!(clipboard_text(cx).as_deref(), Some("two"));

    run_emacs("emacs::Yank", serde_json::json!({}), cx);
    assert_eq!(text(cx), "\ntwo");
    run_emacs("emacs::YankPop", serde_json::json!({}), cx);
    assert_eq!(text(cx), "\none");
    run_emacs("emacs::YankPop", serde_json::json!({ "count": -1 }), cx);
    assert_eq!(text(cx), "\ntwo");
    assert_eq!(clipboard_text(cx).as_deref(), Some("two"));

    select_offsets(&editor, &[0..0], cx);
    run_emacs("emacs::Yank", serde_json::json!({ "count": 2 }), cx);
    assert_eq!(text(cx), "one\ntwo");

    // Another command in between: yank-pop changes nothing.
    run_emacs("emacs::ForwardWord", serde_json::json!({}), cx);
    run_emacs("emacs::YankPop", serde_json::json!({}), cx);
    assert_eq!(text(cx), "one\ntwo");
}

/// Isearch `C-y` reads the kill ring through the installed source: the newest kill, or text
/// another app put on the clipboard since.
#[gpui::test]
async fn isearch_yank_reads_the_kill_ring(cx: &mut TestAppContext) {
    let (editor, cx) = emacs_editor("one two", cx).await;
    cx.update(|_, cx| super::install_isearch_kill_source(cx));

    select_offsets(&editor, &[0..0], cx);
    run_emacs("emacs::KillWord", serde_json::json!({}), cx);
    select_offsets(&editor, &[1..1], cx);
    run_emacs("emacs::KillWord", serde_json::json!({}), cx);
    let yanked =
        |cx: &mut gpui::VisualTestContext| cx.update(|_, cx| bongos_isearch::seams::kill_text(cx));
    assert_eq!(yanked(cx).as_deref(), Some("two"));

    cx.update(|_, cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string("outside".into())));
    assert_eq!(yanked(cx).as_deref(), Some("outside"));
}

/// The zap commands run on an editor when dispatched by name with their count and character
/// arguments; a character that is not there leaves the text and the clipboard alone.
#[gpui::test]
async fn emacs_zap_commands_run_on_an_editor_by_name(cx: &mut TestAppContext) {
    let (editor, cx) = emacs_editor("foo(bar) baz(qux) end", cx).await;
    let text = |cx: &mut gpui::VisualTestContext| editor.update(cx, |editor, cx| editor.text(cx));

    select_offsets(&editor, &[0..0], cx);
    run_emacs(
        "emacs::ZapToChar",
        serde_json::json!({ "count": 2, "char": ")" }),
        cx,
    );
    assert_eq!(text(cx), " end");
    assert_eq!(clipboard_text(cx).as_deref(), Some("foo(bar) baz(qux)"));

    select_offsets(&editor, &[4..4], cx);
    run_emacs(
        "emacs::ZapBackUpToChar",
        serde_json::json!({ "char": "e" }),
        cx,
    );
    assert_eq!(text(cx), " e");
    assert_eq!(clipboard_text(cx).as_deref(), Some("nd"));
    run_emacs("emacs::ZapToChar", serde_json::json!({ "char": "z" }), cx);
    assert_eq!(text(cx), " e");
    assert_eq!(clipboard_text(cx).as_deref(), Some("nd"));
}

/// Recenter and reposition run on an editor when dispatched by name; a count reaches recenter
/// as an argument, and reposition leaves one caret and no region.
#[gpui::test]
async fn emacs_recenter_and_reposition_run_on_an_editor_by_name(cx: &mut TestAppContext) {
    let text = (0..100)
        .map(|ix| format!("line {ix}"))
        .collect::<Vec<_>>()
        .join("\n");
    let (editor, cx) = emacs_editor(&text, cx).await;
    let top = |cx: &mut gpui::VisualTestContext| {
        editor.update(cx, |editor, cx| editor.scroll_position(cx).y as u32)
    };

    select_offsets(&editor, &[400..400], cx);
    let row = editor.update(cx, |editor, cx| {
        let display = editor.display_snapshot(cx);
        editor.selections.newest_display(&display).head().row().0
    });
    run_emacs("emacs::Recenter", serde_json::json!({ "count": 10 }), cx);
    assert_eq!(top(cx), row.saturating_sub(10));
    run_emacs("emacs::Recenter", serde_json::json!({}), cx);
    assert!(top(cx) < row);

    select_offsets(&editor, &[0..4, 20..30], cx);
    run_emacs("emacs::Reposition", serde_json::json!({}), cx);
    let selections = editor.update(cx, |editor, cx| {
        let display = editor.display_snapshot(cx);
        editor.selections.all_display(&display)
    });
    assert_eq!(selections.len(), 1);
    assert!(selections[0].is_empty());
}

/// Goto-line runs on an editor when dispatched by name; a count jumps with no prompt and clamps
/// to the buffer.
#[gpui::test]
async fn emacs_goto_line_runs_on_an_editor_by_name(cx: &mut TestAppContext) {
    let text = (1..=20)
        .map(|ix| format!("line {ix}"))
        .collect::<Vec<_>>()
        .join("\n");
    let (editor, cx) = emacs_editor(&text, cx).await;
    let row = |cx: &mut gpui::VisualTestContext| {
        editor.update(cx, |editor, cx| {
            let display = editor.display_snapshot(cx);
            editor.selections.newest_display(&display).head().row().0
        })
    };

    run_emacs("emacs::GotoLine", serde_json::json!({ "count": 7 }), cx);
    assert_eq!(row(cx), 6);
    run_emacs("emacs::GotoLine", serde_json::json!({ "count": 500 }), cx);
    assert_eq!(row(cx), 19);
    run_emacs("emacs::GotoLine", serde_json::json!({ "count": 0 }), cx);
    assert_eq!(row(cx), 0);
}

/// The whitespace commands run on an editor when dispatched by name with their count argument,
/// as the palette and a keymap entry reach them; two carets are one undo step.
#[gpui::test]
async fn emacs_whitespace_commands_run_on_an_editor_by_name(cx: &mut TestAppContext) {
    let (editor, cx) = emacs_editor("a  b\nc  d\n\n\ne f", cx).await;
    let text = |cx: &mut gpui::VisualTestContext| editor.update(cx, |editor, cx| editor.text(cx));
    let undo = |cx: &mut gpui::VisualTestContext| {
        cx.update(|window, cx| window.dispatch_action(Box::new(editor::actions::Undo), cx));
        cx.run_until_parked();
    };

    select_offsets(&editor, &[2..2, 7..7], cx);
    run_emacs("emacs::DeleteHorizontalSpace", serde_json::json!({}), cx);
    assert_eq!(text(cx), "ab\ncd\n\n\ne f");
    undo(cx);
    assert_eq!(text(cx), "a  b\nc  d\n\n\ne f");

    select_offsets(&editor, &[2..2], cx);
    run_emacs("emacs::JustOneSpace", serde_json::json!({ "count": 3 }), cx);
    assert_eq!(text(cx), "a   b\nc  d\n\n\ne f");
    undo(cx);

    select_offsets(&editor, &[10..10], cx);
    run_emacs("emacs::DeleteBlankLines", serde_json::json!({}), cx);
    assert_eq!(text(cx), "a  b\nc  d\n\ne f");
}

/// The transpose commands run on an editor when dispatched by name with their count argument;
/// two carets are one undo step.
#[gpui::test]
async fn emacs_transpose_commands_run_on_an_editor_by_name(cx: &mut TestAppContext) {
    let (editor, cx) = emacs_editor("one two three\nfour five six", cx).await;
    let text = |cx: &mut gpui::VisualTestContext| editor.update(cx, |editor, cx| editor.text(cx));
    let undo = |cx: &mut gpui::VisualTestContext| {
        cx.update(|window, cx| window.dispatch_action(Box::new(editor::actions::Undo), cx));
        cx.run_until_parked();
    };

    select_offsets(&editor, &[7..7, 23..23], cx);
    run_emacs("emacs::TransposeWords", serde_json::json!({}), cx);
    assert_eq!(text(cx), "one three two\nfour six five");
    undo(cx);
    assert_eq!(text(cx), "one two three\nfour five six");

    select_offsets(&editor, &[13..13, 27..27], cx);
    run_emacs("emacs::TransposeWordsReverse", serde_json::json!({}), cx);
    assert_eq!(text(cx), "one three two\nfour six five");
    undo(cx);

    select_offsets(&editor, &[2..2, 16..16], cx);
    run_emacs(
        "emacs::TransposeChars",
        serde_json::json!({ "count": 2 }),
        cx,
    );
    assert_eq!(text(cx), "oe ntwo three\nfuro five six");
    undo(cx);
    assert_eq!(text(cx), "one two three\nfour five six");
}

/// The line commands run on an editor when dispatched by name with their count argument; a
/// moved block and a duplicate are each one undo step.
#[gpui::test]
async fn emacs_line_commands_run_on_an_editor_by_name(cx: &mut TestAppContext) {
    let (editor, cx) = emacs_editor("one\ntwo\nthree\nfour", cx).await;
    let text = |cx: &mut gpui::VisualTestContext| editor.update(cx, |editor, cx| editor.text(cx));
    let undo = |cx: &mut gpui::VisualTestContext| {
        cx.update(|window, cx| window.dispatch_action(Box::new(editor::actions::Undo), cx));
        cx.run_until_parked();
    };

    select_offsets(&editor, &[1..1], cx);
    run_emacs("emacs::MoveLineDown", serde_json::json!({ "count": 3 }), cx);
    assert_eq!(text(cx), "two\nthree\nfour\none");
    undo(cx);
    assert_eq!(text(cx), "one\ntwo\nthree\nfour");

    select_offsets(&editor, &[14..14], cx);
    run_emacs("emacs::MoveLineUp", serde_json::json!({ "count": 2 }), cx);
    assert_eq!(text(cx), "one\nfour\ntwo\nthree");
    undo(cx);

    select_offsets(&editor, &[5..5], cx);
    run_emacs(
        "emacs::DuplicateLine",
        serde_json::json!({ "count": 2 }),
        cx,
    );
    assert_eq!(text(cx), "one\ntwo\ntwo\ntwo\nthree\nfour");
    undo(cx);
    assert_eq!(text(cx), "one\ntwo\nthree\nfour");

    select_offsets(&editor, &[4..4], cx);
    run_emacs(
        "emacs::CopyFromAbove",
        serde_json::json!({ "count": 2 }),
        cx,
    );
    assert_eq!(text(cx), "one\nontwo\nthree\nfour");
    undo(cx);
    assert_eq!(text(cx), "one\ntwo\nthree\nfour");
}

/// The comment commands run on an editor with comment syntax when dispatched by name; each is
/// one undo step, and comment-dwim toggles.
#[gpui::test]
async fn emacs_comment_commands_run_on_an_editor_by_name(cx: &mut TestAppContext) {
    use language::{BlockCommentConfig, Language, LanguageConfig};

    let (editor, cx) = emacs_editor("one\ntwo\nthree", cx).await;
    let language = std::sync::Arc::new(Language::new(
        LanguageConfig {
            name: "Slashes".into(),
            line_comments: vec!["// ".into()],
            block_comment: Some(BlockCommentConfig {
                start: "/* ".into(),
                end: " */".into(),
                prefix: "".into(),
                tab_size: 0,
            }),
            ..Default::default()
        },
        None,
    ));
    editor.update(cx, |editor, cx| {
        let buffer = editor.buffer().read(cx).as_singleton().unwrap();
        buffer.update(cx, |buffer, cx| buffer.set_language(Some(language), cx));
    });
    let text = |cx: &mut gpui::VisualTestContext| editor.update(cx, |editor, cx| editor.text(cx));
    let undo = |cx: &mut gpui::VisualTestContext| {
        cx.update(|window, cx| window.dispatch_action(Box::new(editor::actions::Undo), cx));
        cx.run_until_parked();
    };

    select_offsets(&editor, &[5..5], cx);
    run_emacs("emacs::CommentDwim", serde_json::json!({}), cx);
    assert_eq!(text(cx), "one\n// two\nthree");
    run_emacs("emacs::CommentDwim", serde_json::json!({}), cx);
    assert_eq!(text(cx), "one\ntwo\nthree");

    select_offsets(&editor, &[1..2], cx);
    run_emacs("emacs::CommentDwim", serde_json::json!({}), cx);
    assert_eq!(text(cx), "o/* n */e\ntwo\nthree");
    undo(cx);
    assert_eq!(text(cx), "one\ntwo\nthree");

    select_offsets(&editor, &[5..5], cx);
    run_emacs("emacs::DuplicateAndComment", serde_json::json!({}), cx);
    assert_eq!(text(cx), "one\n// two\ntwo\nthree");
    undo(cx);
    assert_eq!(text(cx), "one\ntwo\nthree");
}

/// An editor that cannot be edited still copies, and C-w and C-k do nothing.
#[gpui::test]
async fn emacs_line_kills_in_a_read_only_editor(cx: &mut TestAppContext) {
    let (editor, cx) = emacs_editor("one\ntwo", cx).await;
    editor.update(cx, |editor, _| editor.set_read_only(true));
    select_offsets(&editor, &[5..5], cx);

    run_emacs("emacs::CopyRegionOrLine", serde_json::json!({}), cx);
    assert_eq!(clipboard_text(cx).as_deref(), Some("two\n"));
    cx.update(|_, cx| cx.write_to_clipboard(gpui::ClipboardItem::new_string("kept".into())));
    run_emacs("emacs::KillRegionOrLine", serde_json::json!({}), cx);
    run_emacs("emacs::KillLine", serde_json::json!({}), cx);
    assert_eq!(editor.update(cx, |editor, cx| editor.text(cx)), "one\ntwo");
    assert_eq!(clipboard_text(cx).as_deref(), Some("kept"));
}

/// C-w on the marker line of a sent block in a prompts buffer changes nothing: the prompts
/// guard reverts the kill, as the one transaction `apply::run` makes reaches it.
#[gpui::test]
async fn emacs_kill_on_a_sent_prompt_block_changes_nothing(cx: &mut TestAppContext) {
    use std::path::PathBuf;

    use gpui::{BorrowAppContext as _, VisualTestContext};
    use project::Project;
    use settings::SettingsStore;
    use workspace::{MultiWorkspace, OpenOptions};

    const PROMPTS: &str = "preamble\n=== prompt 2026-11-05 13:40 | sent 2026-11-05 14:02 ===\nfirst, sent\n=== prompt 2026-11-05 14:10 ===\nsecond\n";

    let app_state = init_keymap_test(cx);
    cx.update(|cx| {
        editor::init(cx);
        bongos_prompts::init(cx);
        bongos_emacs::init(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.prompts.get_or_insert_default().enabled = Some(true);
            });
        });
    });
    app_state
        .fs
        .as_fake()
        .insert_tree("/dir", serde_json::json!({ "prompts.txt": PROMPTS }))
        .await;
    let project = Project::test(app_state.fs.clone(), ["/dir".as_ref()], cx).await;
    bongos_prompts::register_language(
        &project.read_with(cx, |project, _| project.languages().clone()),
    );
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi, _| multi.workspace().clone())
        .unwrap();
    let cx = VisualTestContext::from_window(window.into(), cx).into_mut();
    workspace.update(cx, |workspace, _| bongos_prompts::register(workspace));
    let item = workspace
        .update_in(cx, |workspace, window, cx| {
            workspace.open_abs_path(
                PathBuf::from("/dir/prompts.txt"),
                OpenOptions::default(),
                window,
                cx,
            )
        })
        .await
        .unwrap();
    cx.run_until_parked();
    let editor = cx
        .update(|_, cx| item.act_as::<editor::Editor>(cx))
        .unwrap();
    editor.update_in(cx, |editor, window, cx| {
        use gpui::Focusable as _;
        editor.focus_handle(cx).focus(window, cx);
        let buffer = editor.buffer().read(cx).as_singleton().unwrap();
        buffer.update(cx, |buffer, _| {
            buffer.set_group_interval(std::time::Duration::ZERO)
        });
    });
    // C-w on the line above the sent block's marker, with a count that takes the marker line
    // too: the guard reverts the whole kill.
    select_offsets(&editor, &[3..3], cx);
    run_emacs(
        "emacs::KillRegionOrLine",
        serde_json::json!({ "count": 2 }),
        cx,
    );
    assert_eq!(editor.update(cx, |editor, cx| editor.text(cx)), PROMPTS);
}

#[gpui::test]
async fn prompts_commands_dispatch_by_name(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    cx.update(|cx| {
        for (name, humanized) in PROMPTS_ACTIONS {
            let action = cx
                .build_action(name, None)
                .unwrap_or_else(|_| panic!("{name} is registered"));
            assert_eq!(action.name(), name);
            assert_eq!(command_palette::humanize_action_name(name), humanized);
        }
        assert!(
            cx.build_action("prompts::Send", None)
                .unwrap()
                .partial_eq(&bongos_prompts::prompts::Send)
        );
        assert!(
            cx.build_action("prompts::Next", None)
                .unwrap()
                .partial_eq(&bongos_prompts::prompts::Next::default())
        );
    });
}

#[gpui::test]
async fn chat_commands_dispatch_by_name(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    cx.update(|cx| {
        for (name, humanized) in CHAT_ACTIONS {
            let action = cx
                .build_action(name, None)
                .unwrap_or_else(|_| panic!("{name} is registered"));
            assert_eq!(action.name(), name);
            assert_eq!(command_palette::humanize_action_name(name), humanized);
        }
        assert!(
            cx.build_action("chat::New", None)
                .unwrap()
                .partial_eq(&bongos_chat::chat::New)
        );
        assert!(
            cx.build_action("chat::OpenAny", None)
                .unwrap()
                .partial_eq(&bongos_chat::chat::OpenAny)
        );
    });
}

#[gpui::test]
async fn inbox_commands_dispatch_by_name(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    cx.update(|cx| {
        #[allow(unused_mut)]
        let mut names = vec![
            ("inbox::Open", "inbox: open"),
            ("inbox::Next", "inbox: next"),
            ("inbox::Previous", "inbox: previous"),
            ("inbox::Refresh", "inbox: refresh"),
            ("inbox::OpenItem", "inbox: open item"),
            ("inbox::MarkUnread", "inbox: mark unread"),
            ("inbox::FocusItem", "inbox: focus item"),
            ("inbox::FocusList", "inbox: focus list"),
            ("inbox::OpenFile", "inbox: open file"),
            ("inbox::Dismiss", "inbox: dismiss"),
            ("inbox::Accept", "inbox: accept"),
            ("inbox::OpenTarget", "inbox: open target"),
            ("inbox::Filter", "inbox: filter"),
        ];
        #[cfg(debug_assertions)]
        names.push(("inbox::DumpView", "inbox: dump view"));
        for (name, humanized) in names {
            let action = cx
                .build_action(name, None)
                .unwrap_or_else(|_| panic!("{name} is registered"));
            assert_eq!(action.name(), name);
            assert_eq!(command_palette::humanize_action_name(name), humanized);
        }
        assert!(
            cx.build_action("inbox::OpenItem", None)
                .unwrap()
                .partial_eq(&bongos_inbox::OpenItem)
        );
    });
}

/// `task: mode` -> Chat finds `chat::New` by name (the Work crate does not depend on chats) and
/// dispatches it: in the app that is the real command, which answers in its own toast (here that
/// chats are off), not the Work view's "arrives with feature 04".
#[gpui::test]
async fn task_mode_chat_reaches_the_real_chat_new(cx: &mut TestAppContext) {
    use std::sync::Arc;

    use gpui::{BorrowAppContext as _, VisualTestContext};
    use project::Project;
    use settings::SettingsStore;
    use workspace::MultiWorkspace;
    use workspace::notifications::NotificationId;

    let app_state = super::tests::init_test(cx);
    cx.executor().allow_parking();
    let dir = std::env::temp_dir().join(format!(
        "bongos-task-mode-chat-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    let root = dir.join("work");
    let project_dir = root.join("projects/invoicing");
    let write = |path: std::path::PathBuf, text: &str| {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    };
    write(
        project_dir.join("project.toml"),
        "schema = 1\ntitle = \"Invoicing\"\n",
    );
    write(
        project_dir.join("task.toml"),
        "schema = 1\nid = \"top\"\ngoal = \"Invoicing\"\nkind = \"other\"\nstatus = \"open\"\n\
         created = 2020-01-01T10:00:00Z\n",
    );
    write(
        project_dir.join("tasks/backfill/task.toml"),
        "schema = 1\nid = \"t1\"\ngoal = \"Backfill\"\nkind = \"pr-ship\"\nstatus = \"open\"\n\
         created = 2020-01-01T10:00:00Z\n",
    );

    // The task is focused, as the Work view leaves it in the key value store.
    let db = cx.update(|cx| db::kvp::KeyValueStore::global(cx));
    db.scoped(bongos_work::KVP_NAMESPACE)
        .write(bongos_work::FOCUS_KEY.to_string(), "\"t1\"".to_string())
        .await
        .unwrap();
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.work.get_or_insert_default().enabled = Some(true);
                content.project_repository.get_or_insert_default().enabled = Some(false);
                content.chats.get_or_insert_default().enabled = Some(false);
            });
        });
        let fs = Arc::new(fs::RealFs::new(None, cx.background_executor().clone()));
        bongos_work::init(fs, bongos_work::WorkDirs::for_test(root), cx);
        bongos_chat::init(
            bongos_chat::ChatDirs {
                types_root: dir.join("chat-types"),
                runtime: dir.join("runtime"),
            },
            bongos_chat::ChannelConfig {
                reporter: vec!["true".to_string()],
            },
            cx,
        );
    });
    let loaded = |cx: &mut TestAppContext| {
        cx.update(|cx| {
            let tree =
                bongos_work::WorkStore::global(cx).and_then(|store| store.read(cx).snapshot());
            let focused = bongos_work::Focus::global(cx)
                .and_then(|focus| focus.read(cx).task_id().map(str::to_string));
            tree.is_some_and(|tree| tree.task_by_id("t1").is_some())
                && focused.as_deref() == Some("t1")
        })
    };
    for _ in 0..200 {
        cx.run_until_parked();
        if loaded(cx) {
            break;
        }
        cx.executor()
            .timer(std::time::Duration::from_millis(50))
            .await;
    }
    assert!(loaded(cx), "the work tree loaded with t1 focused");

    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi, _| multi.workspace().clone())
        .unwrap();
    let cx = &mut VisualTestContext::from_window(window.into(), cx);
    workspace.update_in(cx, |workspace, window, cx| {
        window.focus(&gpui::Focusable::focus_handle(workspace, cx), cx)
    });
    cx.run_until_parked();
    let dispatch = |name: &str, cx: &mut VisualTestContext| {
        let action = cx.update(|_, cx| cx.build_action(name, None).unwrap());
        cx.update(|window, cx| window.dispatch_action(action, cx));
        cx.run_until_parked();
    };

    dispatch("task::Mode", cx);
    assert!(
        workspace.update_in(cx, |workspace, window, cx| workspace
            .has_active_modal(window, cx)),
        "the mode picker is open"
    );
    cx.simulate_input("Chat:");
    cx.run_until_parked();
    dispatch("menu::Confirm", cx);

    let toasts = workspace.read_with(cx, |workspace, _| workspace.notification_ids());
    assert!(
        toasts.contains(&NotificationId::unique::<bongos_chat::ChatToast>()),
        "the real chat::New answered: {toasts:?}"
    );
    assert!(
        !toasts.contains(&NotificationId::unique::<bongos_work::WorkToast>()),
        "the Work view did not say chats are missing"
    );
    std::fs::remove_dir_all(&dir).ok();
}

/// The Chats panel is gone: its toggle action no longer exists, so a keymap that names it binds
/// nothing, while the Chats list action stays.
#[gpui::test]
async fn chat_toggle_panel_action_is_not_registered(cx: &mut TestAppContext) {
    super::tests::init_test(cx);
    cx.update(|cx| {
        assert!(
            cx.build_action("chat::TogglePanel", None).is_err(),
            "chat::TogglePanel is not an action"
        );
        assert!(cx.build_action("chat::ShowList", None).is_ok());
    });
}

/// The Work panel is gone: its toggle action no longer exists, so a keymap that names it binds
/// nothing, while the Work view action stays.
#[gpui::test]
async fn work_toggle_panel_action_is_not_registered(cx: &mut TestAppContext) {
    super::tests::init_test(cx);
    cx.update(|cx| {
        assert!(
            cx.build_action("work::TogglePanel", None).is_err(),
            "work::TogglePanel is not an action"
        );
        assert!(cx.build_action("work::Show", None).is_ok());
    });
}

/// The inbox sidebar is gone: its action is not registered, while the inbox view actions stay.
#[gpui::test]
async fn inbox_open_as_sidebar_action_is_not_registered(cx: &mut TestAppContext) {
    super::tests::init_test(cx);
    cx.update(|cx| {
        assert!(
            cx.build_action("inbox::OpenAsSidebar", None).is_err(),
            "inbox::OpenAsSidebar is not an action"
        );
        assert!(cx.build_action("inbox::Open", None).is_ok());
    });
}

/// No keymap of the app names an action that was removed with a panel.
#[test]
fn no_keymap_names_a_removed_action() {
    const REMOVED: &[&str] = &[
        "inbox::OpenAsSidebar",
        "work::TogglePanel",
        "chat::TogglePanel",
        "navigation::FindInFiles",
        "navigation::ToggleRegex",
        "navigation::ToggleCaseSensitive",
        "navigation::ToggleWholeWord",
        "navigation::ScopeOpenBuffers",
        "navigation::ScopeDirectory",
        "navigation::ToggleReplace",
        "navigation::ReplaceAll",
        "navigation::ExportToMultibuffer",
    ];
    fn visit(dir: &std::path::Path, found: &mut usize) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                visit(&path, found);
            } else if path.extension().is_some_and(|ext| ext == "json") {
                *found += 1;
                let text = std::fs::read_to_string(&path).unwrap();
                for action in REMOVED {
                    assert!(
                        !text.contains(action),
                        "{} still names {action}",
                        path.display()
                    );
                }
            }
        }
    }
    let keymaps = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/keymaps");
    let mut found = 0;
    visit(&keymaps, &mut found);
    assert!(found >= 5, "the keymaps were read");
}

/// C-g in an idle full editor runs no other action: the quit propagates, and with Zed's
/// `go_to_line::Toggle` binding unbound (as the Emacs keymap does) nothing else is reached.
#[gpui::test]
async fn emacs_idle_quit_in_a_full_editor_runs_no_other_action(cx: &mut TestAppContext) {
    use gpui::KeyBinding;

    let (editor, cx) = emacs_editor("one two", cx).await;
    let actions = std::rc::Rc::new(std::cell::RefCell::new(Vec::<&'static str>::new()));
    let seen = actions.clone();
    cx.update(|_, cx| {
        let seen = seen.clone();
        cx.observe_keystrokes(move |event, _, _| {
            if let Some(action) = &event.action {
                seen.borrow_mut().push(action.name());
            }
        })
        .detach();
        cx.bind_keys([
            KeyBinding::new(
                "ctrl-g",
                editor::actions::ToggleGoToLine,
                Some("Editor && mode == full"),
            ),
            KeyBinding::new(
                "ctrl-g",
                gpui::Unbind("go_to_line::Toggle".into()),
                Some("Editor"),
            ),
            KeyBinding::new(
                "ctrl-g",
                bongos_emacs::actions::KeyboardQuit,
                Some("Editor"),
            ),
        ]);
    });
    let toggled = std::rc::Rc::new(std::cell::Cell::new(false));
    let flag = toggled.clone();
    editor.update(cx, |editor, _| {
        editor
            .register_action(move |_: &editor::actions::ToggleGoToLine, _, _| flag.set(true))
            .detach();
    });
    cx.simulate_keystrokes("ctrl-g");
    cx.run_until_parked();
    assert!(!toggled.get());
    assert!(
        !actions.borrow().contains(&"go_to_line::Toggle"),
        "ran {:?}",
        actions.borrow()
    );
    editor.update(cx, |editor, cx| assert_eq!(editor.text(cx), "one two"));
}

struct QuitPickerDelegate {
    dismissed: std::rc::Rc<std::cell::Cell<bool>>,
}

impl picker::PickerDelegate for QuitPickerDelegate {
    type ListItem = ui::ListItem;

    fn name() -> &'static str {
        "quit_test"
    }

    fn match_count(&self) -> usize {
        0
    }

    fn selected_index(&self) -> usize {
        0
    }

    fn set_selected_index(
        &mut self,
        _: usize,
        _: &mut gpui::Window,
        _: &mut gpui::Context<picker::Picker<Self>>,
    ) {
    }

    fn placeholder_text(&self, _: &mut gpui::Window, _: &mut gpui::App) -> std::sync::Arc<str> {
        "Test".into()
    }

    fn update_matches(
        &mut self,
        _: String,
        _: &mut gpui::Window,
        _: &mut gpui::Context<picker::Picker<Self>>,
    ) -> gpui::Task<()> {
        gpui::Task::ready(())
    }

    fn confirm(
        &mut self,
        _: bool,
        _: &mut gpui::Window,
        _: &mut gpui::Context<picker::Picker<Self>>,
    ) {
    }

    fn dismissed(&mut self, _: &mut gpui::Window, _: &mut gpui::Context<picker::Picker<Self>>) {
        self.dismissed.set(true);
    }

    fn render_match(
        &self,
        _: usize,
        _: bool,
        _: &mut gpui::Window,
        _: &mut gpui::Context<picker::Picker<Self>>,
    ) -> Option<Self::ListItem> {
        None
    }
}

struct QuitPickerModal {
    picker: gpui::Entity<picker::Picker<QuitPickerDelegate>>,
}

impl gpui::EventEmitter<gpui::DismissEvent> for QuitPickerModal {}
impl workspace::ModalView for QuitPickerModal {}
impl gpui::Focusable for QuitPickerModal {
    fn focus_handle(&self, cx: &gpui::App) -> gpui::FocusHandle {
        self.picker.focus_handle(cx)
    }
}
impl gpui::Render for QuitPickerModal {
    fn render(
        &mut self,
        _: &mut gpui::Window,
        _: &mut gpui::Context<Self>,
    ) -> impl gpui::IntoElement {
        self.picker.clone()
    }
}

/// C-g in a centered picker's query editor is not stolen by the quit handlers: it reaches
/// `menu::Cancel`, which runs the delegate's `dismissed` (a direct `hide_modal` would skip it).
#[gpui::test]
async fn emacs_quit_in_a_picker_query_editor_closes_it_through_cancel(cx: &mut TestAppContext) {
    use gpui::{AppContext as _, KeyBinding};
    use workspace::{AppState, MultiWorkspace};

    let app_state = init_keymap_test(cx);
    let _: &std::sync::Arc<AppState> = &app_state;
    cx.update(|cx| {
        editor::init(cx);
        bongos_emacs::init(cx);
        cx.bind_keys([
            KeyBinding::new(
                "ctrl-g",
                bongos_emacs::actions::KeyboardQuit,
                Some("Workspace"),
            ),
            KeyBinding::new("ctrl-g", menu::Cancel, None),
            KeyBinding::new(
                "ctrl-g",
                bongos_emacs::actions::KeyboardQuit,
                Some("Editor"),
            ),
        ]);
    });
    let project = project::Project::test(app_state.fs.clone(), [], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let cx = gpui::VisualTestContext::from_window(window.into(), cx).into_mut();
    let dismissed = std::rc::Rc::new(std::cell::Cell::new(false));
    let flag = dismissed.clone();
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.toggle_modal(window, cx, move |window, cx| {
            let picker = cx.new(|cx| {
                picker::Picker::uniform_list(QuitPickerDelegate { dismissed: flag }, window, cx)
            });
            cx.subscribe(&picker, |_, _, _: &gpui::DismissEvent, cx| {
                cx.emit(gpui::DismissEvent)
            })
            .detach();
            QuitPickerModal { picker }
        });
    });
    cx.run_until_parked();
    cx.update(|window, cx| {
        let _ = (window, cx);
    });
    workspace.update_in(cx, |workspace, window, cx| {
        assert!(workspace.has_active_modal(window, cx));
        assert!(workspace.focus_in_modal(window, cx));
    });
    cx.simulate_keystrokes("ctrl-g");
    cx.run_until_parked();
    assert!(dismissed.get());
    workspace.update_in(cx, |workspace, window, cx| {
        assert!(!workspace.has_active_modal(window, cx));
    });
}

/// The `task` commands of task checks, with the palette text of each.
const CHECKS_ACTIONS: [(&str, &str); 9] = [
    ("task::RunChecks", "task: run checks"),
    ("task::RunChecksClean", "task: run checks clean"),
    ("task::RunCheck", "task: run check"),
    ("task::ShowChecks", "task: show checks"),
    ("task::ShowCheckSources", "task: show check sources"),
    ("task::ShowCheckOutput", "task: show check output"),
    ("task::EditChecks", "task: edit checks"),
    ("task::CancelChecks", "task: cancel checks"),
    ("task::DumpChecks", "task: dump checks"),
];

#[gpui::test]
async fn task_checks_commands_dispatch_by_name(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    cx.update(|cx| {
        let names: Vec<&str> = cx.all_action_names().iter().copied().collect();
        for (name, humanized) in CHECKS_ACTIONS {
            let action = cx
                .build_action(name, None)
                .unwrap_or_else(|_| panic!("{name} is registered"));
            assert_eq!(action.name(), name);
            assert_eq!(command_palette::humanize_action_name(name), humanized);
            assert_eq!(
                names.iter().filter(|existing| **existing == name).count(),
                1,
                "{name} is taken by another action"
            );
        }
        assert!(
            cx.build_action("task::RunChecks", None)
                .unwrap()
                .partial_eq(&bongos_checks_ui::task::RunChecks)
        );
        assert_eq!(CHECKS_ACTIONS.len(), bongos_checks_ui::action_types().len());
        for kept in ["task::Spawn", "task::Rerun", "task::Close"] {
            assert!(names.contains(&kept), "{kept} is gone");
        }
    });
}

/// In the whole app with `task_checks.enabled` off, a checks command is hidden from the palette,
/// finds a handler by name and says task checks are off.
#[gpui::test]
async fn task_checks_commands_are_hidden_and_toast_in_the_app_while_off(cx: &mut TestAppContext) {
    use gpui::BorrowAppContext as _;
    use serde_json::json;
    use settings::SettingsStore;
    use util::path;
    use workspace::MultiWorkspace;
    use workspace::notifications::NotificationId;

    let app_state = super::tests::init_test(cx);
    cx.update(|cx| {
        bongos_checks::init(cx);
        bongos_checks_ui::init(cx);
        bongos_checks_ui::init_palette(cx);
    });
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.task_checks.get_or_insert_default().enabled = Some(false);
            });
        });
    });
    let palette_hidden = |name: &str, cx: &mut TestAppContext| {
        cx.update(|cx| {
            let action = cx.build_action(name, None).unwrap();
            command_palette_hooks::CommandPaletteFilter::try_global(cx)
                .expect("the palette filter exists")
                .is_hidden(&*action)
        })
    };
    for (name, _) in CHECKS_ACTIONS {
        assert!(palette_hidden(name, cx), "{name} is hidden while off");
    }
    // `task: close` is not one of them.
    assert!(!palette_hidden("task::Close", cx));

    app_state
        .fs
        .as_fake()
        .insert_tree(path!("/root"), json!({ "a": null }))
        .await;
    cx.update(|cx| {
        workspace::open_paths(
            &[path!("/root/a").into()],
            app_state.clone(),
            workspace::OpenOptions::default(),
            cx,
        )
    })
    .await
    .unwrap();
    let multi_workspace = cx.windows()[0].downcast::<MultiWorkspace>().unwrap();
    let workspace = multi_workspace
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let id = NotificationId::unique::<bongos_checks_ui::ChecksToast>();
    for (name, _) in CHECKS_ACTIONS {
        workspace.update(cx, |workspace, cx| workspace.dismiss_notification(&id, cx));
        assert!(!workspace.read_with(cx, |workspace, _| {
            workspace.notification_ids().contains(&id)
        }));
        let available = multi_workspace
            .update(cx, |_, window, cx| {
                let action = cx.build_action(name, None).unwrap();
                let available = window.is_action_available(action.as_ref(), cx);
                window.dispatch_action(action, cx);
                available
            })
            .unwrap();
        cx.run_until_parked();
        assert!(available, "{name} has a handler");
        assert!(
            workspace.read_with(cx, |workspace, _| workspace
                .notification_ids()
                .contains(&id)),
            "{name} says task checks are off"
        );
    }

    // Turned on, the commands show in the palette again.
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.task_checks.get_or_insert_default().enabled = Some(true);
            });
        });
    });
    for (name, _) in CHECKS_ACTIONS {
        assert!(!palette_hidden(name, cx), "{name} shows while on");
    }
}

#[gpui::test]
async fn app_menus_have_no_documentation_item(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    let mut names = Vec::new();
    cx.update(|cx| {
        for menu in super::app_menus(cx) {
            menu_item_names(&menu.items, &mut names);
        }
    });
    assert!(
        !names.iter().any(|name| name.contains("Documentation")),
        "a documentation menu item is back: {names:?}"
    );
}

/// Every starter file parses as JSONC and names no Zed link or Zed text. The `$ZED_` task variables
/// are real variable names and are not counted.
#[test]
fn starter_files_parse_and_name_no_zed() {
    let files = [
        (
            "initial_user_settings",
            settings::initial_user_settings_content(),
        ),
        (
            "initial_local_settings",
            settings::initial_project_settings_content(),
        ),
        (
            "initial_server_settings",
            settings::initial_server_settings_content(),
        ),
        ("initial_tasks", settings::initial_tasks_content()),
        (
            "initial_debug_tasks",
            settings::initial_debug_tasks_content(),
        ),
        (
            "initial_local_debug_tasks",
            settings::initial_local_debug_tasks_content(),
        ),
        ("initial keymap", settings::initial_keymap_content()),
    ];
    for (name, content) in files {
        settings::parse_json_with_comments::<serde_json::Value>(&content)
            .unwrap_or_else(|error| panic!("{name} does not parse: {error}"));
        let visible = content.replace("$ZED_", "");
        assert!(!visible.to_lowercase().contains("zed"), "{name} names zed");
    }
}

/// Every diagram action, by name: the `diagram` ones and the two of the `review` namespace.
fn diagram_action_names() -> Vec<&'static str> {
    bongos_diagram::actions::IGNORED
        .iter()
        .chain(bongos_diagram::actions::READS)
        .chain(bongos_diagram::actions::COUNTED)
        .chain(bongos_diagram::actions::review::NAMES)
        .copied()
        .collect()
}

#[gpui::test]
async fn diagram_commands_dispatch_by_name(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    cx.update(|cx| {
        let names: Vec<&str> = cx.all_action_names().iter().copied().collect();
        let all = diagram_action_names();
        for name in &all {
            let action = cx
                .build_action(name, None)
                .unwrap_or_else(|_| panic!("{name} is registered"));
            assert_eq!(action.name(), *name);
            assert_eq!(
                names.iter().filter(|existing| *existing == name).count(),
                1,
                "{name} is taken by another action"
            );
            assert_eq!(
                all.iter().filter(|other| *other == name).count(),
                1,
                "{name} is listed twice"
            );
        }
        assert_eq!(all.len(), bongos_diagram::action_types().len());
        for name in [
            "diagram::Open",
            "diagram::List",
            "diagram::RevealFiles",
            "diagram::SendToChat",
            "diagram::DumpState",
            "diagram::Generate",
            "diagram::Regenerate",
            "diagram::Fit",
            "diagram::PanLeft",
            "diagram::PanLargeDown",
            "diagram::ZoomIn",
            "diagram::ZoomOut",
            "diagram::SelectNextBox",
            "diagram::SelectPreviousBox",
            "diagram::SelectUp",
            "diagram::SelectDown",
            "diagram::SelectLeft",
            "diagram::SelectRight",
            "diagram::FollowEdgeOut",
            "diagram::FollowEdgeIn",
            "diagram::SelectParent",
            "diagram::SelectFirstChild",
            "diagram::Expand",
            "diagram::Collapse",
            "diagram::ExpandAll",
            "diagram::CollapseAll",
            "diagram::FitSelection",
            "diagram::AutoLayout",
            "diagram::ToggleDirection",
            "diagram::ClearSelection",
            "diagram::Close",
            "diagram::AddNote",
            "diagram::ShowNotes",
            "diagram::ListStale",
            "diagram::Rebind",
            "diagram::RebindAllMoved",
            "diagram::Focus",
            "diagram::FocusNext",
            "diagram::FocusPrevious",
            "diagram::FocusParent",
            "diagram::FocusChild",
            "diagram::ToggleStrip",
            "diagram::ExitFocus",
            "diagram::SearchBoxes",
            "diagram::SearchNext",
            "diagram::SearchPrevious",
            "diagram::ToggleSearchRegexp",
            "diagram::ToggleMinimap",
            "diagram::OpenCode",
            "diagram::OpenDiff",
            "review::SetNodeClick",
            "review::ShowInDiagram",
            "diagram::AcceptProposals",
        ] {
            assert!(all.contains(&name), "{name} is declared");
        }
        // The search and the minimap are dispatched by name, and no key is bound to them yet.
        for name in bongos_diagram::search::SEARCH_ACTIONS
            .iter()
            .chain(bongos_diagram::minimap::MINIMAP_ACTIONS)
        {
            assert!(all.contains(name), "{name} is declared");
            let action = cx
                .build_action(name, None)
                .unwrap_or_else(|_| panic!("{name} builds by name"));
            assert_eq!(action.name(), *name);
        }
        // Focus mode's actions are the workspace's, and dispatch by name.
        for name in bongos_diagram::focus::FOCUS_ACTIONS {
            assert!(all.contains(name), "{name} is declared");
            let action = cx
                .build_action(name, None)
                .unwrap_or_else(|_| panic!("{name} builds by name"));
            assert_eq!(action.name(), *name);
        }
        // Every action the diagram tab handles is declared, and dispatches by name.
        for name in bongos_diagram::view::CANVAS_ACTIONS {
            assert!(all.contains(name), "{name} is declared");
            let action = cx
                .build_action(name, None)
                .unwrap_or_else(|_| panic!("{name} builds by name"));
            assert_eq!(action.name(), *name);
        }
        assert!(
            !bongos_diagram::view::CANVAS_ACTIONS.contains(&"diagram::Open"),
            "opening is the workspace's"
        );
        for name in bongos_diagram::actions::COUNTED {
            let action = cx
                .build_action(name, Some(serde_json::json!({ "count": 3 })))
                .unwrap_or_else(|_| panic!("{name} takes a count"));
            assert_eq!(action.name(), *name);
        }
    });
}

#[gpui::test]
async fn diagram_commands_say_what_they_do_with_a_prefix_argument(cx: &mut TestAppContext) {
    use bongos_emacs::prefix_arg::{Meaning, meaning};

    init_keymap_test(cx);
    cx.update(|cx| {
        bongos_diagram::init(cx);
        for name in bongos_diagram::actions::COUNTED {
            assert!(
                matches!(meaning(cx, name), Some(Meaning::CountField)),
                "{name} reads the count"
            );
        }
        for name in [
            "diagram::SelectNextBox",
            "diagram::SelectPreviousBox",
            "diagram::SelectUp",
            "diagram::FollowEdgeOut",
            "diagram::PanLargeLeft",
            "diagram::ZoomIn",
        ] {
            assert!(bongos_diagram::actions::COUNTED.contains(&name), "{name}");
        }
        for name in [
            "diagram::Generate",
            "diagram::AutoLayout",
            "diagram::Rebind",
        ] {
            assert!(
                matches!(meaning(cx, name), Some(Meaning::Reads)),
                "{name} reads the prefix"
            );
            assert!(bongos_diagram::actions::READS.contains(&name), "{name}");
        }
        for name in bongos_diagram::actions::IGNORED
            .iter()
            .chain(bongos_diagram::actions::review::NAMES)
        {
            assert!(
                matches!(meaning(cx, name), Some(Meaning::Ignored)),
                "{name} ignores the prefix"
            );
        }
    });
}

/// In the whole app with `diagram.enabled` off (set by the test), a diagram command is hidden from the
/// palette, finds a handler by name and says diagrams are off; turned on, it shows again.
#[gpui::test]
async fn diagram_commands_are_hidden_and_toast_in_the_app_while_off(cx: &mut TestAppContext) {
    use gpui::BorrowAppContext as _;
    use serde_json::json;
    use settings::{Settings as _, SettingsStore};
    use util::path;
    use workspace::MultiWorkspace;
    use workspace::notifications::NotificationId;

    let app_state = super::tests::init_test(cx);
    cx.update(|cx| {
        bongos_diagram::init(cx);
        bongos_diagram::init_palette(cx);
        assert!(bongos_diagram::DiagramSettings::get_global(cx).enabled);
        cx.update_global::<settings::SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.diagram.get_or_insert_default().enabled = Some(false);
            });
        });
    });
    let palette_hidden = |name: &str, cx: &mut TestAppContext| {
        cx.update(|cx| {
            let action = cx.build_action(name, None).unwrap();
            command_palette_hooks::CommandPaletteFilter::try_global(cx)
                .expect("the palette filter exists")
                .is_hidden(&*action)
        })
    };
    let names = diagram_action_names();
    for name in &names {
        assert!(palette_hidden(name, cx), "{name} is hidden while off");
    }

    app_state
        .fs
        .as_fake()
        .insert_tree(path!("/root"), json!({ "a": null }))
        .await;
    cx.update(|cx| {
        workspace::open_paths(
            &[path!("/root/a").into()],
            app_state.clone(),
            workspace::OpenOptions::default(),
            cx,
        )
    })
    .await
    .unwrap();
    let multi_workspace = cx.windows()[0].downcast::<MultiWorkspace>().unwrap();
    let workspace = multi_workspace
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let id = NotificationId::unique::<bongos_diagram::DiagramToast>();
    for name in &names {
        workspace.update(cx, |workspace, cx| workspace.dismiss_notification(&id, cx));
        assert!(!workspace.read_with(cx, |workspace, _| {
            workspace.notification_ids().contains(&id)
        }));
        let available = multi_workspace
            .update(cx, |_, window, cx| {
                let action = cx.build_action(name, None).unwrap();
                let available = window.is_action_available(action.as_ref(), cx);
                window.dispatch_action(action, cx);
                available
            })
            .unwrap();
        cx.run_until_parked();
        assert!(available, "{name} has a handler");
        assert!(
            workspace.read_with(cx, |workspace, _| workspace
                .notification_ids()
                .contains(&id)),
            "{name} says diagrams are off"
        );
    }

    // Turned on, the commands show in the palette again and no longer toast.
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.diagram.get_or_insert_default().enabled = Some(true);
            });
        });
    });
    for name in &names {
        assert!(!palette_hidden(name, cx), "{name} shows while on");
    }
    workspace.update(cx, |workspace, cx| workspace.dismiss_notification(&id, cx));
    multi_workspace
        .update(cx, |_, window, cx| {
            // The canvas actions are the tab's: with no diagram tab in focus the workspace does
            // nothing.
            for name in bongos_diagram::view::CANVAS_ACTIONS {
                window.dispatch_action(cx.build_action(name, None).unwrap(), cx);
            }
        })
        .unwrap();
    cx.run_until_parked();
    assert!(!workspace.read_with(cx, |workspace, _| {
        workspace.notification_ids().contains(&id)
    }));

    // The stale actions work from anywhere; with no diagram open they say so.
    for name in [
        "diagram::ListStale",
        "diagram::Rebind",
        "diagram::RebindAllMoved",
    ] {
        workspace.update(cx, |workspace, cx| workspace.dismiss_notification(&id, cx));
        multi_workspace
            .update(cx, |_, window, cx| {
                window.dispatch_action(cx.build_action(name, None).unwrap(), cx);
            })
            .unwrap();
        cx.run_until_parked();
        assert!(
            workspace.read_with(cx, |workspace, _| workspace
                .notification_ids()
                .contains(&id)),
            "{name} says no diagram is open"
        );
    }
}

#[gpui::test]
async fn diagram_settings_default_to_on_with_the_documented_values(cx: &mut TestAppContext) {
    use settings::{DiagramDirection, DiagramReviewClickMode, Settings as _};

    super::tests::init_test(cx);
    cx.update(|cx| {
        let settings = bongos_diagram::DiagramSettings::get_global(cx);
        assert!(settings.enabled);
        assert_eq!(settings.direction, DiagramDirection::Right);
        assert!(!settings.minimap);
        assert_eq!(settings.review_click_mode, DiagramReviewClickMode::Diff);
        assert_eq!(settings.rebind_debounce_ms, 1000);
        assert_eq!(settings.max_boxes, 2000);
        assert_eq!(settings.generate_workflow, "diagram code");
        assert!(settings.freeform, "freeform diagrams start on");
        assert_eq!(settings.grid_size, 16);
        assert!(settings.snap);
        assert!(settings.palette);
        assert_eq!(
            settings.handoff_prompt,
            "Build this system. Create services as Kotlin modules, keep to the groups and arrows, ask me about anything ambiguous."
        );
        assert_eq!(settings.export_scale, 2);
        assert!(settings.publish, "publishing starts on");
        assert!(!settings.publish_permalinks);
        assert_eq!(settings.publish_hosts, vec!["claude.ai".to_string()]);
        assert_eq!(settings.publish_timeout_secs, 600);
        let suggestions = &settings.suggestions;
        assert!(suggestions.enabled, "suggestions start on");
        assert_eq!(suggestions.call_cap, 300);
        assert_eq!(suggestions.model, "claude-haiku-5-5");
        assert_eq!(suggestions.local_endpoint, None);
        assert_eq!(suggestions.idle_ms, 600);
        assert_eq!(suggestions.turns_per_process, 30);
        assert_eq!(suggestions.silence_after, 20);
        assert_eq!(suggestions.silence_min_accepted, 1);
    });
}

#[gpui::test]
async fn diagram_suggestion_settings_read_user_overrides(cx: &mut TestAppContext) {
    use gpui::BorrowAppContext as _;
    use settings::{Settings as _, SettingsStore};

    super::tests::init_test(cx);
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                let suggestions = content
                    .diagram
                    .get_or_insert_default()
                    .suggestions
                    .get_or_insert_default();
                suggestions.call_cap = Some(5);
                suggestions.local_endpoint = Some("http://localhost:11434".to_string());
            });
        });
        let suggestions = &bongos_diagram::DiagramSettings::get_global(cx).suggestions;
        assert_eq!(suggestions.call_cap, 5);
        assert_eq!(
            suggestions.local_endpoint.as_deref(),
            Some("http://localhost:11434")
        );
        assert_eq!(
            suggestions.model, "claude-haiku-5-5",
            "others keep defaults"
        );
    });
}

/// The publish commands resolve under the emacs, vim and VS Code profiles on Linux and macOS, and
/// the binding page, which is checked in, lists them.
#[gpui::test]
async fn the_publish_commands_resolve_in_every_profile(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    let (rendered, checked_in) = super::keybinding_page_tests::rendered_and_checked_in(cx);
    assert_eq!(rendered, checked_in, "docs/keybindings.md is out of date");
    for (action, tail) in [
        ("diagram::Publish", "d p"),
        ("diagram::OpenPublished", "d w"),
        ("diagram::Unpublish", "d u"),
    ] {
        let row = checked_in
            .lines()
            .find(|line| line.starts_with(&format!("| `{action}`")))
            .unwrap_or_else(|| panic!("the page has no row for {action}"));
        for chord in [
            format!("`ctrl-c {tail}`"),
            format!("`space {tail}`"),
            format!("`ctrl-k b {tail}`"),
            format!("`cmd-k b {tail}`"),
        ] {
            assert!(row.contains(&chord), "{chord} is not in {row}");
        }
    }
}

/// Every action of freeform diagrams, by name.
fn freeform_action_names() -> Vec<&'static str> {
    bongos_diagram::actions::FREEFORM_IGNORED
        .iter()
        .chain(bongos_diagram::actions::FREEFORM_COUNTED)
        .copied()
        .collect()
}

#[gpui::test]
async fn freeform_diagram_commands_dispatch_by_name(cx: &mut TestAppContext) {
    use bongos_emacs::prefix_arg::{Meaning, meaning};

    init_keymap_test(cx);
    cx.update(|cx| {
        bongos_diagram::init(cx);
        let registered: Vec<&str> = cx.all_action_names().iter().copied().collect();
        let all = freeform_action_names();
        let others = diagram_action_names();
        assert_eq!(all.len(), bongos_diagram::freeform_action_types().len());
        for name in [
            "diagram::NewFreeform",
            "diagram::DuplicateDiagram",
            "diagram::ConvertToReview",
            "diagram::Export",
            "diagram::SelectTool",
            "diagram::BoxTool",
            "diagram::TextTool",
            "diagram::ArrowTool",
            "diagram::NoteTool",
            "diagram::TogglePalette",
            "diagram::ToggleSnap",
            "diagram::NewBox",
            "diagram::NewConnectedBox",
            "diagram::NewBranchBox",
            "diagram::NewSiblingUp",
            "diagram::NewSiblingDown",
            "diagram::ReturnToSource",
            "diagram::EditTitle",
            "diagram::EditLabel",
            "diagram::SetKind",
            "diagram::ArrowStyle",
            "diagram::ReverseArrow",
            "diagram::Connect",
            "diagram::Disconnect",
            "diagram::Group",
            "diagram::DeleteSelection",
            "diagram::SelectAll",
            "diagram::CopySelection",
            "diagram::CutSelection",
            "diagram::PasteClipboard",
            "diagram::DuplicateSelection",
            "diagram::UndoEdit",
            "diagram::RedoEdit",
            "diagram::UndoTree",
            "diagram::AlignLeft",
            "diagram::AlignRight",
            "diagram::AlignTop",
            "diagram::AlignBottom",
            "diagram::AlignCenter",
            "diagram::DistributeHorizontal",
            "diagram::DistributeVertical",
            "diagram::ResizeUp",
            "diagram::ResizeDown",
            "diagram::ResizeLeft",
            "diagram::ResizeRight",
            "diagram::FineResizeUp",
            "diagram::FineResizeDown",
            "diagram::FineResizeLeft",
            "diagram::FineResizeRight",
        ] {
            assert!(all.contains(&name), "{name} is declared");
        }
        for name in &all {
            let action = cx
                .build_action(name, None)
                .unwrap_or_else(|_| panic!("{name} is registered"));
            assert_eq!(action.name(), *name);
            assert_eq!(
                registered
                    .iter()
                    .filter(|existing| *existing == name)
                    .count(),
                1,
                "{name} is taken by another action"
            );
            assert_eq!(
                all.iter().filter(|other| *other == name).count(),
                1,
                "{name}"
            );
            assert!(!others.contains(name), "{name} is in the other list too");
        }
        for name in bongos_diagram::actions::FREEFORM_COUNTED {
            let action = cx
                .build_action(name, Some(serde_json::json!({ "count": 3 })))
                .unwrap_or_else(|_| panic!("{name} takes a count"));
            assert_eq!(action.name(), *name);
            assert!(
                matches!(meaning(cx, name), Some(Meaning::CountField)),
                "{name} reads the count"
            );
        }
        for name in bongos_diagram::actions::FREEFORM_IGNORED {
            assert!(
                matches!(meaning(cx, name), Some(Meaning::Ignored)),
                "{name} ignores the prefix"
            );
        }
    });
}

/// With `diagram.freeform` off and `diagram.enabled` on, the freeform commands are
/// hidden from the palette, find a handler by name and say freeform diagrams are off; the other
/// diagram commands show. Turned on, they show and no longer toast.
#[gpui::test]
async fn freeform_diagram_commands_are_hidden_and_toast_while_off(cx: &mut TestAppContext) {
    use gpui::BorrowAppContext as _;
    use serde_json::json;
    use settings::{Settings as _, SettingsStore};
    use util::path;
    use workspace::MultiWorkspace;
    use workspace::notifications::NotificationId;

    let app_state = super::tests::init_test(cx);
    cx.update(|cx| {
        // Freeform diagrams are on by default; this test starts with them off.
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.diagram.get_or_insert_default().freeform = Some(false);
            });
        });
        bongos_diagram::init(cx);
        bongos_diagram::init_palette(cx);
        let settings = bongos_diagram::DiagramSettings::get_global(cx);
        assert!(settings.enabled);
        assert!(!settings.freeform);
    });
    let palette_hidden = |name: &str, cx: &mut TestAppContext| {
        cx.update(|cx| {
            let action = cx.build_action(name, None).unwrap();
            command_palette_hooks::CommandPaletteFilter::try_global(cx)
                .expect("the palette filter exists")
                .is_hidden(&*action)
        })
    };
    let names = freeform_action_names();
    for name in &names {
        assert!(palette_hidden(name, cx), "{name} is hidden while off");
    }
    for name in diagram_action_names() {
        assert!(
            !palette_hidden(name, cx),
            "{name} shows while diagrams are on"
        );
    }

    app_state
        .fs
        .as_fake()
        .insert_tree(path!("/root"), json!({ "a": null }))
        .await;
    cx.update(|cx| {
        workspace::open_paths(
            &[path!("/root/a").into()],
            app_state.clone(),
            workspace::OpenOptions::default(),
            cx,
        )
    })
    .await
    .unwrap();
    let multi_workspace = cx.windows()[0].downcast::<MultiWorkspace>().unwrap();
    let workspace = multi_workspace
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let id = NotificationId::unique::<bongos_diagram::DiagramToast>();
    let toasted = |cx: &mut TestAppContext| {
        workspace.read_with(cx, |workspace, _| {
            workspace.notification_ids().contains(&id)
        })
    };
    // Records the text of every toast and lets it show as usual.
    let seen = std::rc::Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
    cx.update(|cx| {
        let seen = seen.clone();
        cx.default_global::<workspace::MinibufferRouting>()
            .set_toast_hook(Some(std::rc::Rc::new(move |toast, _, _| {
                seen.borrow_mut().push(toast.message().to_string());
                false
            })));
    });
    let dispatch = |name: &str, cx: &mut TestAppContext| {
        seen.borrow_mut().clear();
        workspace.update(cx, |workspace, cx| workspace.dismiss_notification(&id, cx));
        assert!(!toasted(cx));
        let available = multi_workspace
            .update(cx, |_, window, cx| {
                let action = cx.build_action(name, None).unwrap();
                let available = window.is_action_available(action.as_ref(), cx);
                window.dispatch_action(action, cx);
                available
            })
            .unwrap();
        cx.run_until_parked();
        available
    };
    for name in &names {
        assert!(dispatch(name, cx), "{name} has a handler");
        assert!(toasted(cx), "{name} says freeform diagrams are off");
    }

    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.diagram.get_or_insert_default().freeform = Some(true);
            });
        });
    });
    for name in &names {
        assert!(!palette_hidden(name, cx), "{name} shows while on");
    }
    // The workspace commands of the lifecycle toast that there is no task or diagram to act on.
    let needs_a_target = [
        "diagram::NewFreeform",
        "diagram::DuplicateDiagram",
        "diagram::ConvertToReview",
        "diagram::Export",
    ];
    for name in &names {
        assert!(dispatch(name, cx), "{name} has a handler");
        assert_eq!(
            toasted(cx),
            needs_a_target.contains(name),
            "{name} no longer says freeform diagrams are off"
        );
        let messages = seen.borrow();
        assert!(
            messages
                .iter()
                .all(|message| message != bongos_diagram::actions::FREEFORM_OFF_MESSAGE),
            "{name} still says freeform diagrams are off: {messages:?}"
        );
    }

    // Diagrams off hides them again, whatever `diagram.freeform` says.
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.diagram.get_or_insert_default().enabled = Some(false);
            });
        });
    });
    for name in &names {
        assert!(
            palette_hidden(name, cx),
            "{name} is hidden while diagrams are off"
        );
    }
}

/// Only the Emacs base binds diagram actions; no other keymap of the app does.
#[test]
fn only_the_emacs_keymaps_bind_a_diagram_action() {
    fn visit(dir: &std::path::Path, found: &mut usize) {
        for entry in std::fs::read_dir(dir).unwrap() {
            let path = entry.unwrap().path();
            if path.is_dir() {
                visit(&path, found);
            } else if path.extension().is_some_and(|ext| ext == "json") {
                *found += 1;
                let text = std::fs::read_to_string(&path).unwrap();
                let emacs = path.file_name().is_some_and(|name| name == "emacs.json");
                assert_eq!(text.contains("diagram::"), emacs, "{}", path.display());
            }
        }
    }
    let keymaps = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/keymaps");
    let mut found = 0;
    visit(&keymaps, &mut found);
    assert!(found >= 5, "the keymaps were read");
}

/// With no `search.style` in the user's settings, C-s (`isearch::Forward`) opens the search bar
/// of the pane and no strip.
#[gpui::test]
async fn isearch_with_default_settings_opens_the_search_bar(cx: &mut TestAppContext) {
    use gpui::{AppContext as _, Focusable as _, VisualTestContext, WindowHandle};
    use search::BufferSearchBar;
    use workspace::{MultiWorkspace, Workspace};

    let app_state = init_keymap_test(cx);
    cx.update(|cx| {
        editor::init(cx);
        bongos_minibuffer::init(cx);
        bongos_emacs::init(cx);
        bongos_isearch::init(cx);
        bongos_query_replace::init(cx);
        bongos_search_face::init(cx);
    });
    let project = project::Project::test(app_state.fs.clone(), [], cx).await;
    let window: WindowHandle<MultiWorkspace> = {
        let project = project.clone();
        cx.add_window(|window, cx| MultiWorkspace::test_new(project, window, cx))
    };
    let workspace: gpui::Entity<Workspace> = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let mut cx = VisualTestContext::from_window(window.into(), cx);
    let (editor, bar) = workspace.update_in(&mut cx, |workspace, window, cx| {
        let bar = cx.new(|cx| BufferSearchBar::new(None, window, cx));
        workspace.active_pane().update(cx, |pane, cx| {
            pane.toolbar()
                .update(cx, |toolbar, cx| toolbar.add_item(bar.clone(), window, cx));
        });
        let buffer = project.update(cx, |project, cx| {
            project.create_local_buffer("fun main() {}", None, false, cx)
        });
        let editor =
            cx.new(|cx| editor::Editor::for_buffer(buffer, Some(project.clone()), window, cx));
        workspace.add_item_to_active_pane(Box::new(editor.clone()), None, true, window, cx);
        window.focus(&editor.focus_handle(cx), cx);
        (editor, bar)
    });
    cx.run_until_parked();
    assert!(bar.read_with(&cx, |bar, _| bar.is_dismissed()));

    cx.dispatch_action(bongos_isearch::actions::Forward);
    cx.run_until_parked();
    assert!(
        bar.read_with(&cx, |bar, _| !bar.is_dismissed()),
        "C-s did not open the search bar"
    );
    assert!(
        workspace.read_with(&cx, |workspace, cx| workspace
            .active_modal::<bongos_minibuffer::SessionView>(cx)
            .is_none()),
        "C-s opened the strip as well"
    );
    let _ = editor;
}

/// Asserts that `boxes`, given in drawing order, run left to right without overlapping and lie
/// inside a window `width` pixels wide.
fn assert_in_a_row(what: &str, boxes: &[(&str, gpui::Bounds<gpui::Pixels>)], width: gpui::Pixels) {
    for (name, bounds) in boxes {
        assert!(
            bounds.left() >= gpui::px(0.) && bounds.right() <= width,
            "{what} at {width:?}: {name} {bounds:?} is not inside the window"
        );
    }
    for pair in boxes.windows(2) {
        let [(left_name, left), (right_name, right)] = pair else {
            continue;
        };
        assert!(
            left.right() <= right.left(),
            "{what} at {width:?}: {left_name} {left:?} overlaps or follows {right_name} {right:?}"
        );
    }
}

/// With a Rust buffer open, at 800 and at 1,600 pixels wide, the status bar's slot boxes and the
/// editor toolbar's left and right groups keep their order, do not overlap and end inside the
/// window, now that the agent and sidebar items are gone.
#[gpui::test]
async fn status_bar_and_toolbar_fit_at_800_and_1600_pixels(cx: &mut TestAppContext) {
    use gpui::{VisualTestContext, px, size};
    use serde_json::json;
    use util::path;
    use workspace::{MultiWorkspace, StatusSlot};

    let app_state = super::tests::init_test(cx);
    app_state.languages.add(language::rust_lang());
    app_state
        .fs
        .as_fake()
        .insert_tree(
            path!("/root"),
            json!({ "main.rs": "fn main() {\n    println!(\"hello\");\n}\n" }),
        )
        .await;
    cx.update(|cx| {
        workspace::open_paths(
            &[path!("/root/main.rs").into()],
            app_state.clone(),
            workspace::OpenOptions::default(),
            cx,
        )
    })
    .await
    .unwrap();
    cx.run_until_parked();
    let multi_workspace = cx.windows()[0].downcast::<MultiWorkspace>().unwrap();
    let language = multi_workspace
        .read_with(cx, |multi_workspace, cx| {
            let editor = multi_workspace
                .workspace()
                .read(cx)
                .active_item_as::<editor::Editor>(cx)
                .expect("the Rust buffer is open");
            editor
                .read(cx)
                .buffer()
                .read(cx)
                .as_singleton()
                .and_then(|buffer| buffer.read(cx).language().map(|language| language.name()))
        })
        .unwrap();
    assert_eq!(language.as_ref().map(|name| name.as_ref()), Some("Rust"));

    let slot_selectors: Vec<&'static str> = StatusSlot::ALL
        .iter()
        .map(|slot| &*Box::leak(format!("status-slot-{}", slot.name()).into_boxed_str()))
        .collect();
    let cx = &mut VisualTestContext::from_window(multi_workspace.into(), cx);
    for width in [px(800.), px(1600.)] {
        cx.simulate_resize(size(width, px(900.)));
        cx.run_until_parked();

        let slots: Vec<_> = slot_selectors
            .iter()
            .filter_map(|selector| Some((*selector, cx.debug_bounds(selector)?)))
            .collect();
        assert!(
            slots.len() >= 3,
            "the status bar draws its items at {width:?}: {slots:?}"
        );
        assert_in_a_row("the status bar", &slots, width);

        let toolbar: Vec<_> = ["toolbar-left", "toolbar-right"]
            .into_iter()
            .filter_map(|selector| Some((selector, cx.debug_bounds(selector)?)))
            .collect();
        assert!(
            toolbar.iter().any(|(name, _)| *name == "toolbar-right"),
            "the editor toolbar draws its right group at {width:?}: {toolbar:?}"
        );
        assert_in_a_row("the editor toolbar", &toolbar, width);
    }
}

/// Every settings entry point opens the settings editor item: the keys of each profile, a user's
/// own binding, a `bongos://settings` link, `OpenSettingsAt` and the project settings file.
mod settings_entry {
    use std::path::Path;
    use std::rc::Rc;

    use bongos_settings_editor::SettingsEditorView;
    use editor::Editor;
    use gpui::{Entity, Focusable as _, TestAppContext, VisualTestContext};
    use serde_json::json;
    use settings::{BaseKeymap, KeymapFile, KeymapFileLoadResult, MetaModifier};
    use workspace::Workspace;

    use super::super::OpenRequest;
    use super::super::open_listener::{OpenRequestKind, RawOpenRequest, settings_link_action};
    use super::super::tests::{init_keymap_test, init_test};

    /// A small schema with the settings the entry points name: the editor builds the whole one
    /// only in the app, as it takes tens of seconds in a debug build.
    fn rows_schema() -> serde_json::Value {
        json!({
            "type": "object",
            "properties": {
                "minimum_split_diff_width": {
                    "type": "integer", "x-label": "Minimum split diff width",
                    "x-section": "Editor", "description": "Columns a split diff needs."
                },
                "emacs": {
                    "type": "object",
                    "properties": {
                        "macos_meta_key": {
                            "type": "string", "enum": ["command", "option"],
                            "x-label": "Meta key on macOS", "x-section": "Keymap"
                        }
                    }
                },
                "edit_predictions": {
                    "type": "object",
                    "properties": {
                        "provider": {
                            "type": "string", "enum": ["none", "copilot"],
                            "x-label": "Provider", "x-section": "Edit Predictions"
                        }
                    }
                }
            }
        })
    }

    /// A window with the settings editor's actions registered and `bindings` bound.
    async fn window_with(
        bindings: impl FnOnce(&gpui::App) -> Vec<gpui::KeyBinding>,
        cx: &mut TestAppContext,
    ) -> (Entity<Workspace>, VisualTestContext) {
        let app_state = init_keymap_test(cx);
        cx.update(|cx| {
            workspace::AppState::set_global(app_state.clone(), cx);
            command_palette_hooks::init(cx);
            editor::init(cx);
            bongos_settings_editor::init(cx);
            bongos_settings_editor::set_test_schema(rows_schema(), cx);
            edit_prediction_ui::init(cx);
            bongos_settings_editor::set_project_settings_opener(
                Rc::new(super::super::open_worktree_settings_file),
                cx,
            );
            let bindings = bindings(cx);
            cx.bind_keys(bindings);
        });
        window_in(&app_state, cx).await
    }

    /// A window on a project with `/root` open, with the workspace focused.
    async fn window_in(
        app_state: &workspace::AppState,
        cx: &mut TestAppContext,
    ) -> (Entity<Workspace>, VisualTestContext) {
        let (window, workspace, _) = super::super::surfaces_tests::open_window(app_state, cx).await;
        let mut cx = VisualTestContext::from_window(window.into(), cx);
        workspace.update_in(&mut cx, |workspace, window, cx| {
            window.focus(&workspace.focus_handle(cx), cx)
        });
        cx.run_until_parked();
        (workspace, cx)
    }

    fn editor_items(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> usize {
        workspace.read_with(cx, |workspace, cx| {
            workspace.items_of_type::<SettingsEditorView>(cx).count()
        })
    }

    /// The path in its folder of the active item, when it is an editor.
    fn active_file(
        workspace: &Entity<Workspace>,
        cx: &VisualTestContext,
    ) -> Option<std::path::PathBuf> {
        workspace.read_with(cx, |workspace, cx| {
            let item = workspace.active_item(cx)?;
            item.downcast::<Editor>()?;
            Some(item.project_path(cx)?.path.as_std_path().to_path_buf())
        })
    }

    /// Draws the window twice: the first frame scrolls to the row, the second draws it.
    fn draw(cx: &mut VisualTestContext) {
        for _ in 0..2 {
            cx.update(|window, _| window.refresh());
            cx.run_until_parked();
        }
    }

    /// The path of the row of the settings editor that has the focus.
    fn focused_row(workspace: &Entity<Workspace>, cx: &mut VisualTestContext) -> Option<String> {
        let view = workspace.read_with(cx, |workspace, cx| {
            workspace.item_of_type::<SettingsEditorView>(cx)
        })?;
        cx.update(|window, cx| view.read(cx).focused_row_path(window))
    }

    async fn ctrl_comma_opens_the_editor_item(
        base: BaseKeymap,
        vim: bool,
        cx: &mut TestAppContext,
    ) {
        let (workspace, mut cx) = window_with(
            |cx| super::super::profile_key_bindings(base, vim, false, MetaModifier::Alt, cx),
            cx,
        )
        .await;
        assert_eq!(editor_items(&workspace, &mut cx), 0);
        cx.simulate_keystrokes("ctrl-,");
        cx.run_until_parked();
        assert_eq!(editor_items(&workspace, &mut cx), 1, "{base:?} vim={vim}");
        cx.simulate_keystrokes("ctrl-,");
        cx.run_until_parked();
        assert_eq!(
            editor_items(&workspace, &mut cx),
            1,
            "the item is focused again"
        );
    }

    #[gpui::test]
    async fn ctrl_comma_opens_the_editor_item_in_the_emacs_profile(cx: &mut TestAppContext) {
        ctrl_comma_opens_the_editor_item(BaseKeymap::Emacs, false, cx).await;
    }

    #[gpui::test]
    async fn ctrl_comma_opens_the_editor_item_in_the_vim_profile(cx: &mut TestAppContext) {
        ctrl_comma_opens_the_editor_item(BaseKeymap::Vim, true, cx).await;
    }

    #[gpui::test]
    async fn ctrl_comma_opens_the_editor_item_in_the_vscode_profile(cx: &mut TestAppContext) {
        ctrl_comma_opens_the_editor_item(BaseKeymap::VSCode, false, cx).await;
    }

    #[gpui::test]
    async fn a_user_keymap_binding_of_bongos_open_settings_opens_the_editor_item(
        cx: &mut TestAppContext,
    ) {
        let (workspace, mut cx) = window_with(
            |cx| match KeymapFile::load(
                r#"[{ "bindings": { "ctrl-alt-shift-o": "bongos::OpenSettings" } }]"#,
                cx,
            ) {
                KeymapFileLoadResult::Success { key_bindings } => key_bindings,
                _ => panic!("the user keymap loads"),
            },
            cx,
        )
        .await;
        cx.simulate_keystrokes("ctrl-alt-shift-o");
        cx.run_until_parked();
        assert_eq!(editor_items(&workspace, &mut cx), 1);
    }

    #[gpui::test]
    async fn open_settings_at_focuses_each_row(cx: &mut TestAppContext) {
        let (workspace, mut cx) = window_with(|_| Vec::new(), cx).await;
        for path in [
            "emacs.macos_meta_key",
            "minimum_split_diff_width",
            "edit_predictions.providers",
        ] {
            cx.dispatch_action(zed_actions::OpenSettingsAt {
                path: path.into(),
                target: None,
            });
            draw(&mut cx);
            assert_eq!(editor_items(&workspace, &mut cx), 1, "{path}");
            assert_eq!(focused_row(&workspace, &mut cx).as_deref(), Some(path));
        }
    }

    #[gpui::test]
    async fn a_settings_link_lands_on_its_row(cx: &mut TestAppContext) {
        let (workspace, mut cx) = window_with(|_| Vec::new(), cx).await;
        let setting_path = |url: &str, cx: &mut VisualTestContext| {
            let request = cx.update(|_, cx| {
                OpenRequest::parse(
                    RawOpenRequest {
                        urls: vec![url.to_string()],
                        ..Default::default()
                    },
                    cx,
                )
                .unwrap()
            });
            match request.kind {
                Some(OpenRequestKind::Setting { setting_path }) => setting_path,
                _ => panic!("{url} is a settings link"),
            }
        };
        let action = settings_link_action(setting_path("bongos://settings", &mut cx));
        cx.update(|window, cx| window.dispatch_action(action, cx));
        draw(&mut cx);
        assert_eq!(editor_items(&workspace, &mut cx), 1, "a bare link opens it");

        for path in ["emacs.macos_meta_key", "minimum_split_diff_width"] {
            let action =
                settings_link_action(setting_path(&format!("bongos://settings/{path}"), &mut cx));
            cx.update(|window, cx| window.dispatch_action(action, cx));
            draw(&mut cx);
            assert_eq!(editor_items(&workspace, &mut cx), 1, "{path}");
            assert_eq!(focused_row(&workspace, &mut cx).as_deref(), Some(path));
        }
    }

    #[gpui::test]
    async fn open_project_settings_opens_the_project_file_and_no_surface(cx: &mut TestAppContext) {
        let app_state = init_test(cx);
        cx.update(|cx| {
            bongos_settings_editor::init(cx);
        });
        let (workspace, mut cx) = window_in(&app_state, cx).await;

        cx.dispatch_action(zed_actions::OpenProjectSettings);
        cx.run_until_parked();

        assert_eq!(
            active_file(&workspace, &cx),
            Some(Path::new(".bongos/settings.json").to_path_buf())
        );
        assert_eq!(
            editor_items(&workspace, &mut cx),
            0,
            "the editor stays closed"
        );
    }

    #[gpui::test]
    async fn a_project_settings_file_that_cannot_be_created_opens_nothing(cx: &mut TestAppContext) {
        let app_state = init_test(cx);
        cx.update(|cx| {
            bongos_settings_editor::init(cx);
        });
        let (workspace, mut cx) = window_in(&app_state, cx).await;
        // A file where the settings folder belongs, so the folder cannot be created.
        app_state
            .fs
            .as_fake()
            .insert_file("/root/.bongos", b"in the way".to_vec())
            .await;
        cx.run_until_parked();

        cx.dispatch_action(zed_actions::OpenProjectSettings);
        cx.run_until_parked();

        assert_eq!(active_file(&workspace, &cx), None, "no editor opened");
        assert_eq!(editor_items(&workspace, &mut cx), 0);
        assert!(
            !fs::Fs::is_file(
                app_state.fs.as_ref(),
                Path::new("/root/.bongos/settings.json")
            )
            .await,
            "no settings file was made"
        );
    }

    #[gpui::test]
    async fn open_settings_at_a_project_target_opens_that_worktrees_file(cx: &mut TestAppContext) {
        let (workspace, mut cx) = window_with(|_| Vec::new(), cx).await;
        let worktree_id = workspace.read_with(&cx, |workspace, cx| {
            workspace
                .project()
                .read(cx)
                .visible_worktrees(cx)
                .next()
                .expect("a folder is open")
                .read(cx)
                .id()
                .to_usize()
        });
        cx.dispatch_action(zed_actions::OpenSettingsAt {
            path: "theme".into(),
            target: Some(zed_actions::OpenSettingsAtTarget::Project { worktree_id }),
        });
        cx.run_until_parked();
        assert_eq!(
            active_file(&workspace, &cx),
            Some(Path::new(".bongos/settings.json").to_path_buf())
        );
        assert_eq!(editor_items(&workspace, &mut cx), 0);
    }
}

mod retired_settings_ui {
    use std::path::{Path, PathBuf};

    /// The name of the retired crate, built in two pieces so this file does not name it.
    fn retired_name() -> String {
        ["settings", "_ui"].concat()
    }

    fn visit(dir: &Path, hits: &mut Vec<String>, name: &str) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        let mut entries: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
        entries.sort();
        for path in entries {
            let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("");
            if path.is_dir() {
                if !matches!(file_name, "target" | ".git" | "node_modules") {
                    visit(&path, hits, name);
                }
                continue;
            }
            let extension = path.extension().and_then(|e| e.to_str()).unwrap_or("");
            let is_manifest = matches!(extension, "toml" | "lock");
            let in_script_dir = path.components().any(|part| part.as_os_str() == "script");
            let is_script_data = extension.is_empty() && in_script_dir;
            if !is_manifest
                && !is_script_data
                && !matches!(
                    extension,
                    "rs" | "sh" | "md" | "yml" | "yaml" | "json" | "py" | "txt"
                )
            {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(&path) else {
                continue;
            };
            let mut needles = vec![
                format!("{name}::"),
                format!("{name} ="),
                format!("{name}.workspace"),
                format!("crates/{name}"),
                format!("-p {name}"),
            ];
            if is_manifest {
                needles.push(format!("\"{name}\""));
            }
            for needle in &needles {
                if text.contains(needle.as_str()) {
                    hits.push(format!("{}: {needle}", path.display()));
                }
            }
            // The bare name as a whole word, except in the one guard that asserts it is gone.
            if !path.ends_with("src/zed/surfaces_tests.rs") && names_as_a_word(&text, name) {
                hits.push(format!("{}: {name}", path.display()));
            }
        }
    }

    /// Whether `text` holds `name` with no identifier character on either side.
    fn names_as_a_word(text: &str, name: &str) -> bool {
        let is_word = |c: char| c.is_alphanumeric() || c == '_';
        text.match_indices(name).any(|(start, _)| {
            let before = text[..start].chars().next_back();
            let after = text[start + name.len()..].chars().next();
            !before.is_some_and(is_word) && !after.is_some_and(is_word)
        })
    }

    #[test]
    fn no_file_names_the_retired_settings_ui_crate() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let mut hits = Vec::new();
        visit(&root, &mut hits, &retired_name());
        assert!(
            hits.is_empty(),
            "files still name the retired crate: {hits:#?}"
        );
    }
}
