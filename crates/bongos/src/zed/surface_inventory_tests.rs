//! The surface inventory guard. It reads the workspace sources and fails when a new item or panel
//! shows up that the buffer model does not know about:
//!
//! 1. Every `impl Item for <Type>` outside tests has its type in `SURFACES` (with its major mode
//!    and show rule) or in `EXCEPTIONS`.
//! 2. Every named mode in `SURFACES` is registered in the sources.
//! 3. A violation names the file it is in.
//! 4. No `impl Panel for` appears outside tests, with no allowance table: every panel is a surface
//!    buffer. The dock's `Panel` trait itself is gone: no source, test code included, defines,
//!    implements or names it (see `the_dock_panel_trait_is_gone_everywhere`). No `bongos_*` crate
//!    uses the dock API at all, in tests too (see
//!    `no_bongos_crate_uses_the_dock_api_in_its_tests`).
//! 5. A by-type dock lookup (`panel::<T>`, `focus_panel::<T>`, ...) of a migrated panel type fails
//!    outside the panel's own file.

use std::{
    fs,
    path::{Path, PathBuf},
};

/// `(type, major mode or "derived", show rule)`. `derived` is an item that takes the default major
/// mode, made from its type name. The show rule of an `impl Item` buffer is `twice` when the item
/// can split and `moves` when it cannot, unless the row says otherwise.
const SURFACES: &[(&str, &str, &str)] = &[
    ("ReviewView", "review-mode", "item-default"),
    ("DiagramView", "diagram-mode", "item-default"),
    ("FocusBanner", "focus-banner-mode", "item-default"),
    ("LedgerView", "ledger-mode", "item-default"),
    ("SupervisionView", "supervision-mode", "item-default"),
    ("McpLogView", "mcp-log-mode", "item-default"),
    // Not on this branch yet: listed so the guard holds them when they land.
    ("SetupFlowView", "derived", "item-default"),
    ("GeneralSettingsView", "derived", "item-default"),
    ("SettingsEditorView", "derived", "item-default"),
    ("FlakyTestsView", "derived", "item-default"),
    ("TaskDetailView", "task-detail-mode", "item-default"),
    ("TreesView", "graph-mode", "item-default"),
    ("EditsView", "graph-edits-mode", "item-default"),
    ("RunView", "run-mode", "item-default"),
    ("ProjectSearchView", "search-results-mode", "item-default"),
    ("LanesView", "lanes-mode", "item-default"),
    ("QueueView", "derived", "item-default"),
    ("ProfileInstallView", "profile-install-mode", "item-default"),
    ("ProjectProfileView", "project-profile-mode", "item-default"),
    ("ProblemsView", "profile-problems-mode", "item-default"),
    (
        "ProfileInstalledView",
        "profile-installed-mode",
        "item-default",
    ),
    ("HelpView", "help-mode", "twice"),
    ("InboxView", "inbox-mode", "item-default"),
    ("TerminalView", "terminal-mode", "moves"),
    ("ProposalView", "builder-proposal-mode", "item-default"),
    ("ChatBufferView", "chat-mode", "moves"),
    ("NoteView", "notes-mode", "item-default"),
    ("ScratchListView", "scratch-list-mode", "item-default"),
    ("UndoTreePanel", "undo-tree-mode", "item-default"),
    // The surface wrapper: its mode and show rule come from its `SurfaceSpec`.
    ("SurfaceItem", "derived", "spec"),
    ("Editor", "derived", "item-default"),
    ("SplittableEditor", "derived", "item-default"),
    ("KeymapEditor", "derived", "item-default"),
    ("AgentRegistryPage", "derived", "item-default"),
    ("CsvPreviewView", "derived", "item-default"),
    ("ThemePreview", "derived", "item-default"),
    ("InvalidItemView", "derived", "item-default"),
    ("DebugSession", "derived", "item-default"),
    ("SubView", "derived", "item-default"),
    ("ComponentPreview", "derived", "item-default"),
    ("EditPredictionContextView", "derived", "item-default"),
    ("KeyContextView", "derived", "item-default"),
    ("SyntaxTreeView", "derived", "item-default"),
    ("HighlightsTreeView", "derived", "item-default"),
    ("LspLogView", "derived", "item-default"),
    ("DapLogView", "derived", "item-default"),
    ("ImageView", "derived", "item-default"),
    ("ExtensionsPage", "derived", "item-default"),
    ("FailedToSpawnTerminal", "derived", "item-default"),
    ("SvgPreviewView", "derived", "item-default"),
    ("MarkdownPreviewView", "derived", "item-default"),
    ("MultiDiffView", "derived", "item-default"),
    ("FileDiffView", "derived", "item-default"),
    ("SoloDiffView", "derived", "item-default"),
    ("TextDiffView", "derived", "item-default"),
    ("ProjectDiff", "derived", "item-default"),
    ("CommitView", "derived", "item-default"),
    ("GitGraph", "derived", "item-default"),
    ("BufferDiagnosticsEditor", "derived", "item-default"),
    ("ProjectDiagnosticsEditor", "derived", "item-default"),
    ("ReplSessionsPage", "derived", "item-default"),
    ("NotebookEditor", "derived", "item-default"),
];

/// `(type, reason)`: item types that are not surfaces. Test items are skipped by the scan, so this
/// holds only helper types that sit outside test files and modules.
const EXCEPTIONS: &[(&str, &str)] = &[];

/// `(panel type, file that defines it)`: the types whose by-type dock lookup is gone outside the
/// file of the panel itself. Callers go through `workspace::buffers::surface`.
const MIGRATED_PANELS: &[(&str, &str)] = &[
    ("GitPanel", "git_ui/src/git_panel.rs"),
    ("ProjectPanel", "project_panel/src/project_panel.rs"),
    ("OutlinePanel", "outline_panel/src/outline_panel.rs"),
    ("DebugPanel", "debugger_ui/src/debugger_panel.rs"),
];

const LOOKUP_FUNCTIONS: &[&str] = &[
    "toggle_panel_focus",
    "focus_panel",
    "open_panel",
    "close_panel",
    "panel",
];

/// A source with every `#[cfg(...test...)]` item and every line comment blanked out.
fn strip_tests(source: &str) -> String {
    let source: String = source
        .lines()
        .map(|line| match line.find("//") {
            Some(at) => &line[..at],
            None => line,
        })
        .collect::<Vec<_>>()
        .join("\n");
    let mut out = String::with_capacity(source.len());
    let mut rest = source.as_str();
    while let Some(at) = rest.find("#[cfg(") {
        let after = &rest[at..];
        let Some(close) = after.find(']') else { break };
        let attribute = &after[..close];
        out.push_str(&rest[..at]);
        if !attribute.contains("test") || attribute.contains("not(") {
            out.push_str(&after[..=close]);
            rest = &after[close + 1..];
            continue;
        }
        let item = &after[close + 1..];
        let brace = item.find('{');
        let semicolon = item.find(';');
        let end = match (brace, semicolon) {
            (Some(open), Some(semi)) if semi < open => semi + 1,
            (None, Some(semi)) => semi + 1,
            (Some(open), _) => {
                let mut depth = 0usize;
                let mut end = item.len();
                for (index, ch) in item[open..].char_indices() {
                    match ch {
                        '{' => depth += 1,
                        '}' => {
                            depth -= 1;
                            if depth == 0 {
                                end = open + index + 1;
                                break;
                            }
                        }
                        _ => {}
                    }
                }
                end
            }
            (None, None) => item.len(),
        };
        rest = &item[end..];
    }
    out.push_str(rest);
    out
}

/// Whether the file is a test file by name or place.
fn is_test_file(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    name.ends_with("_tests.rs")
        || name == "tests.rs"
        || name == "test_support.rs"
        || path.split('/').any(|part| part == "tests")
}

/// One `impl <Trait> for <Type>` found in a source: the trait path, then the type's bare name.
struct Impl {
    trait_path: String,
    type_name: String,
}

/// Every `impl Trait for Type` in `source`, with or without generics and path prefixes.
fn impls(source: &str) -> Vec<Impl> {
    let mut found = Vec::new();
    for line in source.lines() {
        let line = line.trim_start();
        let Some(mut rest) = line.strip_prefix("impl") else {
            continue;
        };
        if !rest.starts_with(|c: char| c == '<' || c.is_whitespace()) {
            continue;
        }
        rest = rest.trim_start();
        if rest.starts_with('<') {
            let mut depth = 0usize;
            let mut end = None;
            for (index, ch) in rest.char_indices() {
                match ch {
                    '<' => depth += 1,
                    '>' => {
                        depth -= 1;
                        if depth == 0 {
                            end = Some(index + 1);
                            break;
                        }
                    }
                    _ => {}
                }
            }
            let Some(end) = end else { continue };
            rest = rest[end..].trim_start();
        }
        let Some((trait_path, type_part)) = rest.split_once(" for ") else {
            continue;
        };
        let type_part = type_part.trim_start();
        let type_name: String = type_part
            .chars()
            .take_while(|c| c.is_alphanumeric() || *c == '_' || *c == ':')
            .collect();
        let type_name = type_name.rsplit("::").next().unwrap_or("").to_string();
        if type_name.is_empty() || trait_path.contains(' ') {
            continue;
        }
        found.push(Impl {
            trait_path: trait_path.trim().to_string(),
            type_name,
        });
    }
    found
}

/// Whether the source imports `Item` from `sum_tree`, so a bare `impl Item for` is its trait.
fn imports_sum_tree_item(source: &str) -> bool {
    source.split(';').any(|statement| {
        let statement = statement.trim_start();
        statement.contains("use sum_tree")
            && statement
                .split(|c: char| !(c.is_alphanumeric() || c == '_'))
                .any(|word| word == "Item")
    })
}

/// The by-type dock lookups in `source`: `(function, type name)`.
fn lookups(source: &str) -> Vec<(&'static str, String)> {
    let mut found = Vec::new();
    for function in LOOKUP_FUNCTIONS {
        let needle = format!("{function}::<");
        let mut from = 0;
        while let Some(at) = source[from..].find(&needle) {
            let start = from + at;
            from = start + needle.len();
            let boundary = source[..start]
                .chars()
                .next_back()
                .is_none_or(|c| !(c.is_alphanumeric() || c == '_'));
            if !boundary {
                continue;
            }
            let name: String = source[from..]
                .chars()
                .take_while(|c| c.is_alphanumeric() || *c == '_' || *c == ':')
                .collect();
            let name = name.rsplit("::").next().unwrap_or("").to_string();
            found.push((*function, name));
        }
    }
    found
}

/// The violations in `sources`, `(path, text)` pairs, each naming its file.
fn scan(sources: &[(String, String)]) -> Vec<String> {
    let mut violations = Vec::new();
    for (path, text) in sources {
        if is_test_file(path) {
            continue;
        }
        let source = strip_tests(text);
        let sum_tree_item = imports_sum_tree_item(&source) || path.contains("crates/sum_tree/");
        for found in impls(&source) {
            let last = found.trait_path.rsplit("::").next().unwrap_or("");
            let is_item = matches!(last, "Item" | "WorkspaceItem")
                && !found.trait_path.starts_with("sum_tree::")
                && !(found.trait_path == "Item" && sum_tree_item);
            if is_item {
                let listed = SURFACES.iter().any(|row| row.0 == found.type_name)
                    || EXCEPTIONS.iter().any(|row| row.0 == found.type_name);
                if !listed {
                    violations.push(format!(
                        "{path}: `impl Item for {}` is not in SURFACES or EXCEPTIONS of surface_inventory_tests.rs",
                        found.type_name
                    ));
                }
            } else if last == "Panel" && found.trait_path != "sum_tree::Panel" {
                violations.push(format!(
                    "{path}: `impl Panel for {}`: docked panels are not allowed, make it a surface buffer",
                    found.type_name
                ));
            }
        }
        for (function, name) in lookups(&source) {
            let Some((_, own_file)) = MIGRATED_PANELS.iter().find(|row| row.0 == name) else {
                continue;
            };
            if !path.ends_with(own_file) {
                violations.push(format!(
                    "{path}: `{function}::<{name}>` looks a migrated panel up by type, use workspace::buffers::surface"
                ));
            }
        }
    }
    violations
}

fn collect(dir: &Path, root: &Path, out: &mut Vec<(String, String)>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = entries.flatten().map(|entry| entry.path()).collect();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            if path.file_name().is_some_and(|name| name == "target") {
                continue;
            }
            collect(&path, root, out);
        } else if path.extension().is_some_and(|ext| ext == "rs") {
            let Ok(text) = fs::read_to_string(&path) else {
                continue;
            };
            let relative = path.strip_prefix(root).unwrap_or(&path);
            out.push((relative.to_string_lossy().replace('\\', "/"), text));
        }
    }
}

/// Every Rust source under the workspace's `crates/`, as `(path from the root, text)`.
fn workspace_sources() -> Vec<(String, String)> {
    let root = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .and_then(Path::parent)
        .expect("the crate sits two levels under the workspace root");
    let mut out = Vec::new();
    collect(&root.join("crates"), root, &mut out);
    assert!(!out.is_empty(), "no sources found under {root:?}");
    out
}

#[test]
fn every_item_impl_is_listed() {
    let violations = scan(&workspace_sources());
    assert!(
        violations.is_empty(),
        "surface inventory violations:\n{}",
        violations.join("\n")
    );
    for name in [
        "ReviewView",
        "DiagramView",
        "FocusBanner",
        "LedgerView",
        "SupervisionView",
        "McpLogView",
        "SetupFlowView",
        "GeneralSettingsView",
    ] {
        assert!(
            SURFACES.iter().any(|row| row.0 == name),
            "{name} is missing from SURFACES"
        );
    }
    for (name, reason) in EXCEPTIONS {
        assert!(!reason.is_empty(), "exception {name} has no reason");
    }
}

/// Dock API uses in a `bongos_*` source, test code included; comments are ignored.
fn dock_api_uses(text: &str) -> Vec<&'static str> {
    let code: String = text
        .lines()
        .map(|line| match line.find("//") {
            Some(at) => &line[..at],
            None => line,
        })
        .collect::<Vec<_>>()
        .join("\n");
    let mut found = Vec::new();
    for needle in [
        "workspace::dock",
        "impl Panel for",
        ".add_panel(",
        "toggle_panel_focus",
        "focus_panel::<",
        ".toggle_dock(",
        ".bottom_dock(",
        ".left_dock(",
        ".right_dock(",
        "DockPosition",
    ] {
        if code.contains(needle) {
            found.push(needle);
        }
    }
    found
}

/// No `bongos_*` crate uses the dock API, in tests or out of them: their tests host what they test
/// in center panes, so a dock is not needed to build a window.
#[test]
fn no_bongos_crate_uses_the_dock_api_in_its_tests() {
    let mut violations = Vec::new();
    for (path, text) in workspace_sources() {
        if !path.starts_with("crates/bongos_") {
            continue;
        }
        for needle in dock_api_uses(&text) {
            violations.push(format!("{path}: uses the dock API (`{needle}`)"));
        }
    }
    assert!(
        violations.is_empty(),
        "the dock API is used by bongos crates:\n{}",
        violations.join("\n")
    );
}

/// Sources of Zed's crates moved off the dock API: whole crates end in `/`.
const MOVED_OFF_DOCKS: &[&str] = &[
    "crates/tab_switcher/",
    "crates/settings_ui/",
    "crates/git_ui/",
    "crates/agent_ui/src/agent_ui.rs",
    "crates/agent/src/tool_permissions.rs",
    "crates/editor/src/edit_prediction_tests.rs",
];

/// Uses of the workspace's dock API in `text`; comments are ignored. A settings `DockPosition` is
/// a settings type, so only the dock module's is matched.
fn workspace_dock_api_uses(text: &str) -> Vec<&'static str> {
    let code: String = text
        .lines()
        .map(|line| match line.find("//") {
            Some(at) => &line[..at],
            None => line,
        })
        .collect::<Vec<_>>()
        .join("\n");
    [
        ".left_dock(",
        ".right_dock(",
        ".bottom_dock(",
        "dock_at_position",
        "focused_dock_position",
        "workspace::dock",
        "dock::DockPosition",
        "dock::{",
    ]
    .into_iter()
    .filter(|needle| code.contains(needle))
    .collect()
}

/// The tab switcher, the settings, git, agent and edit-prediction sources name no dock API: they
/// reach panes through the center group and surfaces through `workspace::buffers`.
#[test]
fn moved_zed_crates_name_no_dock_api() {
    let mut scanned = 0;
    let mut violations = Vec::new();
    for (path, text) in workspace_sources() {
        if !MOVED_OFF_DOCKS
            .iter()
            .any(|prefix| path.starts_with(prefix))
        {
            continue;
        }
        scanned += 1;
        for needle in workspace_dock_api_uses(&text) {
            violations.push(format!("{path}: uses the dock API (`{needle}`)"));
        }
    }
    assert!(
        scanned >= MOVED_OFF_DOCKS.len(),
        "only {scanned} sources scanned"
    );
    assert!(
        violations.is_empty(),
        "the dock API is used by sources moved off docks:\n{}",
        violations.join("\n")
    );
    assert!(
        workspace_dock_api_uses("workspace.left_dock().update(cx, f)").contains(&".left_dock(")
    );
    assert!(
        workspace_dock_api_uses("use workspace::{dock::DockPosition};")
            .contains(&"dock::DockPosition")
    );
    assert!(workspace_dock_api_uses("use settings::DockPosition; // workspace::dock").is_empty());
    assert!(workspace_dock_api_uses("json_path: Some(\"bottom_dock_layout\")").is_empty());
}

/// The Runs panel and the inbox sidebar are gone: no source implements `Panel` for them or names
/// them, and they are in no list of the guard. The Runs buffer keeps its view type, which is no
/// panel.
#[test]
fn the_runs_panel_and_the_inbox_sidebar_are_gone() {
    for gone in ["RunsPanel", "InboxSidebar"] {
        assert!(
            !MIGRATED_PANELS.iter().any(|row| row.0 == gone),
            "{gone} is still a listed migrated panel"
        );
    }
    let sources = workspace_sources();
    for (path, text) in &sources {
        if is_test_file(path) {
            continue;
        }
        let source = strip_tests(text);
        for found in impls(&source) {
            let last = found.trait_path.rsplit("::").next().unwrap_or("");
            let is_gone_panel =
                last == "Panel" && matches!(found.type_name.as_str(), "RunsPanel" | "InboxSidebar");
            assert!(
                !is_gone_panel,
                "{path}: `impl Panel for {}` is back",
                found.type_name
            );
        }
        assert!(
            !source.contains("InboxSidebar"),
            "{path} still names InboxSidebar"
        );
    }
}

#[test]
fn listed_modes_are_registered() {
    let sources: Vec<String> = workspace_sources()
        .into_iter()
        .filter(|(path, _)| !is_test_file(path))
        .map(|(_, text)| strip_tests(&text))
        .collect();
    for (name, mode, _) in SURFACES {
        if *mode == "derived" {
            continue;
        }
        let literal = format!("\"{mode}\"");
        assert!(
            sources.iter().any(|source| source.contains(&literal)),
            "{name}: mode {mode} is not named in any source"
        );
    }
}

#[test]
fn unlisted_item_type_fails_with_its_file() {
    let sources = vec![
        (
            "crates/demo/src/new_view.rs".to_string(),
            "impl Item for BrandNewView {\n}\nimpl<'a> workspace::Item for GenericView<'a> {\n}\n"
                .to_string(),
        ),
        (
            "crates/demo/src/listed.rs".to_string(),
            "impl Item for ReviewView {\n}\n".to_string(),
        ),
        (
            "crates/demo/src/tree.rs".to_string(),
            "use sum_tree::Item;\nimpl Item for Chunk {\n}\nimpl sum_tree::Item for Other {\n}\n"
                .to_string(),
        ),
        (
            "crates/demo/src/inline.rs".to_string(),
            "#[cfg(test)]\nmod tests {\n    impl Item for TestOnly {\n    }\n}\n".to_string(),
        ),
        (
            "crates/demo/src/x_tests.rs".to_string(),
            "impl Item for InTestFile {\n}\n".to_string(),
        ),
    ];
    let violations = scan(&sources);
    assert_eq!(violations.len(), 2, "{violations:#?}");
    assert!(
        violations[0].contains("crates/demo/src/new_view.rs")
            && violations[0].contains("BrandNewView"),
        "{violations:#?}"
    );
    assert!(
        violations[1].contains("crates/demo/src/new_view.rs")
            && violations[1].contains("GenericView"),
        "{violations:#?}"
    );
}

#[test]
fn new_panel_impl_fails() {
    let sources = vec![
        (
            "crates/demo/src/fresh_panel.rs".to_string(),
            "impl Panel for FreshPanel {\n}\n".to_string(),
        ),
        (
            "crates/demo/src/old.rs".to_string(),
            "impl workspace::dock::Panel for DebugPanel {\n}\n".to_string(),
        ),
    ];
    let violations = scan(&sources);
    assert_eq!(violations.len(), 2, "{violations:#?}");
    assert!(
        violations[0].contains("crates/demo/src/fresh_panel.rs")
            && violations[0].contains("FreshPanel"),
        "{violations:#?}"
    );
    assert!(
        violations[1].contains("crates/demo/src/old.rs") && violations[1].contains("DebugPanel"),
        "{violations:#?}"
    );
    // A panel impl inside test code is ignored.
    let test_only = vec![(
        "crates/demo/src/dock.rs".to_string(),
        "#[cfg(test)]\nmod test_dock {\n    impl Panel for Stand {\n    }\n}\n".to_string(),
    )];
    assert!(scan(&test_only).is_empty());
}

/// No source outside tests implements `Panel`, and no table of the guard allows one.
#[test]
fn no_panel_impl_outside_tests_in_the_workspace() {
    let violations: Vec<String> = scan(&workspace_sources())
        .into_iter()
        .filter(|line| line.contains("`impl Panel for"))
        .collect();
    assert!(violations.is_empty(), "{violations:#?}");
}

/// Names of the dock's panel trait and its handle in `text`, test code included; comments are
/// ignored.
fn panel_trait_uses(text: &str) -> Vec<&'static str> {
    let code: String = text
        .lines()
        .map(|line| match line.find("//") {
            Some(at) => &line[..at],
            None => line,
        })
        .collect::<Vec<_>>()
        .join("\n");
    let mut found: Vec<&'static str> = [
        "trait Panel",
        "workspace::Panel",
        "dock::Panel",
        "PanelHandle",
        "workspace::dock",
        "mod dock;",
    ]
    .into_iter()
    .filter(|needle| code.contains(needle))
    .collect();
    let implements = impls(&code)
        .iter()
        .any(|found| found.trait_path.rsplit("::").next() == Some("Panel"));
    if implements {
        found.push("impl Panel for");
    }
    found
}

/// The dock's `Panel` trait is gone: no source anywhere under `crates/`, tests and test files
/// included, defines it, implements it or names it or its handle.
#[test]
fn the_dock_panel_trait_is_gone_everywhere() {
    let this_file = "crates/bongos/src/zed/surface_inventory_tests.rs";
    let mut violations = Vec::new();
    for (path, text) in workspace_sources() {
        if path == this_file {
            continue;
        }
        for needle in panel_trait_uses(&text) {
            violations.push(format!("{path}: names the dock panel trait (`{needle}`)"));
        }
    }
    assert!(
        violations.is_empty(),
        "the dock panel trait is still used:\n{}",
        violations.join("\n")
    );
}

/// The scan of the test above sees the trait in test code and ignores comments and other panels.
#[test]
fn the_panel_trait_scan_sees_test_code() {
    let in_test = "#[cfg(test)]\nmod test_dock {\n    impl Panel for Stand {\n    }\n}\n";
    assert_eq!(panel_trait_uses(in_test), vec!["impl Panel for"]);
    assert!(
        panel_trait_uses("impl workspace::dock::Panel for DebugPanel {\n}\n")
            .contains(&"workspace::dock")
    );
    assert!(panel_trait_uses("use workspace::Panel;").contains(&"workspace::Panel"));
    assert!(panel_trait_uses("// impl Panel for Old {}\nstruct GitPanel;").is_empty());
    assert!(panel_trait_uses("impl Render for DebugPanel {\n}\n").is_empty());
}

#[test]
fn by_type_lookup_of_migrated_panel_fails() {
    let sources = vec![
        (
            "crates/demo/src/other.rs".to_string(),
            "let p = workspace.panel::<GitPanel>(cx);\nworkspace.focus_panel::<crate::git_panel::GitPanel>(window, cx);\nlet q = workspace.panel::<TestPanel>(cx);\n"
                .to_string(),
        ),
        (
            "crates/git_ui/src/git_panel.rs".to_string(),
            "let p = workspace.panel::<GitPanel>(cx);\n".to_string(),
        ),
    ];
    let violations = scan(&sources);
    assert_eq!(violations.len(), 2, "{violations:#?}");
    assert!(
        violations
            .iter()
            .all(|line| line.contains("crates/demo/src/other.rs") && line.contains("GitPanel")),
        "{violations:#?}"
    );
}

/// The type name of the terminal panel appears in no source: terminals are buffers, and the panel
/// is gone. A keymap context string (`"TerminalPanel"`
/// in quotes) is no use of the type, and this file names the type to scan for it.
#[test]
fn no_source_names_the_terminal_panel_type() {
    let this_file = "crates/bongos/src/zed/surface_inventory_tests.rs";
    let needle = ["Terminal", "Panel"].concat();
    let quoted = format!("\"{needle}\"");
    let violations: Vec<String> = workspace_sources()
        .into_iter()
        .filter(|(path, _)| path != this_file)
        .filter(|(_, text)| text.replace(&quoted, "").contains(&needle))
        .map(|(path, _)| path)
        .collect();
    assert!(
        violations.is_empty(),
        "these sources name the terminal panel type:\n{}",
        violations.join("\n")
    );
}

/// The terminal panel is in no list of the guard: it is neither a former nor a migrated panel.
#[test]
fn the_terminal_panel_is_in_no_list_of_the_guard() {
    let name = ["Terminal", "Panel"].concat();
    assert!(!MIGRATED_PANELS.iter().any(|row| row.0 == name));
}

/// The scan of the test above sees a use of the type and ignores a keymap context string.
#[test]
fn the_terminal_panel_scan_tells_a_type_from_a_context_string() {
    let needle = ["Terminal", "Panel"].concat();
    let quoted = format!("\"{needle}\"");
    let context = format!("const TERMINAL: [&str; 2] = [{quoted}, \"Terminal\"];");
    let usage = format!("let panel = workspace.panel::<{needle}>(cx);");
    assert!(!context.replace(&quoted, "").contains(&needle));
    assert!(usage.replace(&quoted, "").contains(&needle));
}

/// The names of the actions that toggle a panel dock, and the removed dock settings.
const DOCK_SETUP_NEEDLES: [&str; 6] = [
    "ToggleLeftDock",
    "ToggleRightDock",
    "ToggleBottomDock",
    "ToggleAllDocks",
    "bottom_dock_layout",
    "resize_all_panels_in_dock",
];

/// Uses of the workspace dock API or of a panel dock action or setting in `text`; comments are
/// ignored. The operating system's dock menu is no panel dock and matches nothing here.
fn dock_setup_uses(text: &str) -> Vec<&'static str> {
    let mut found = workspace_dock_api_uses(text);
    let code: String = text
        .lines()
        .map(|line| match line.find("//") {
            Some(at) => &line[..at],
            None => line,
        })
        .collect::<Vec<_>>()
        .join("\n");
    found.extend(
        DOCK_SETUP_NEEDLES
            .into_iter()
            .filter(|needle| code.contains(needle)),
    );
    found
}

/// The app setup (`main`, the visual test runner, the app menus and the action inventory test) sets
/// up no panel dock: it names no dock action, no dock setting and no dock API of the workspace.
#[test]
fn app_setup_and_the_visual_test_runner_set_up_no_docks() {
    let setup = [
        "crates/bongos/src/main.rs",
        "crates/bongos/src/visual_test_runner.rs",
        "crates/bongos/src/zed/app_menus.rs",
        "crates/bongos/src/zed/bongos_tests.rs",
    ];
    let sources = workspace_sources();
    let mut violations = Vec::new();
    for path in setup {
        let (_, text) = sources
            .iter()
            .find(|(name, _)| name == path)
            .unwrap_or_else(|| panic!("{path} is not among the workspace sources"));
        for needle in dock_setup_uses(text) {
            violations.push(format!("{path}: sets up a dock (`{needle}`)"));
        }
    }
    assert!(
        violations.is_empty(),
        "the app setup sets up docks:\n{}",
        violations.join("\n")
    );
}

/// The scan of the test above sees a dock action or setting and ignores the operating system's
/// dock menu.
#[test]
fn the_dock_setup_scan_tells_a_panel_dock_from_the_os_dock_menu() {
    assert!(
        dock_setup_uses("MenuItem::action(\"x\", workspace::ToggleLeftDock)")
            .contains(&"ToggleLeftDock")
    );
    assert!(dock_setup_uses("content.bottom_dock_layout = None;").contains(&"bottom_dock_layout"));
    assert!(dock_setup_uses("workspace.bottom_dock().update(cx, f)").contains(&".bottom_dock("));
    assert!(dock_setup_uses("cx.perform_dock_menu_action(index); // ToggleLeftDock").is_empty());
    assert!(dock_setup_uses("OpenRequestKind::DockMenuAction { dock_action: Some(1) }").is_empty());
}

/// CLAUDE.md states the rule that every new surface is a buffer, and names this guard.
#[test]
fn claude_md_states_the_every_surface_is_a_buffer_rule() {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../CLAUDE.md");
    let text = fs::read_to_string(&path).unwrap_or_else(|error| panic!("read {path:?}: {error}"));
    for needle in [
        "## Every surface is a buffer",
        "bongos_buffers_core::modes",
        "LiveBuffers",
        "workspace::buffers::surface",
        "surface_inventory_tests.rs",
        "claude_md_states_the_every_surface_is_a_buffer_rule",
    ] {
        assert!(
            text.contains(needle),
            "CLAUDE.md no longer names `{needle}`"
        );
    }
}
