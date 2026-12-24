//! The engine modules name no UI crate and no view module of this crate, so they can move to a
//! crate that does not depend on the UI.

/// Every engine module, with its source.
const ENGINE_MODULES: &[(&str, &str)] = &[
    (
        "changes_engine",
        include_str!("../../bongos_work_engine/src/changes_engine.rs"),
    ),
    (
        "code_root",
        include_str!("../../bongos_work_engine/src/code_root.rs"),
    ),
    (
        "engine",
        include_str!("../../bongos_work_engine/src/engine.rs"),
    ),
    (
        "move_commands_engine",
        include_str!("../../bongos_work_engine/src/move_commands_engine.rs"),
    ),
    (
        "oneoffs_engine",
        include_str!("../../bongos_work_engine/src/oneoffs_engine.rs"),
    ),
    (
        "opening",
        include_str!("../../bongos_work_engine/src/opening.rs"),
    ),
    (
        "overview",
        include_str!("../../bongos_work_engine/src/overview.rs"),
    ),
    (
        "project_repos",
        include_str!("../../bongos_work_engine/src/project_repos.rs"),
    ),
    (
        "projects_engine",
        include_str!("../../bongos_work_engine/src/projects_engine.rs"),
    ),
    (
        "rebase_engine",
        include_str!("../../bongos_work_engine/src/rebase_engine.rs"),
    ),
    (
        "ref_watch",
        include_str!("../../bongos_work_engine/src/ref_watch.rs"),
    ),
    (
        "registry_engine",
        include_str!("../../bongos_work_engine/src/registry_engine.rs"),
    ),
    (
        "repositories_engine",
        include_str!("../../bongos_work_engine/src/repositories_engine.rs"),
    ),
    (
        "root_engine",
        include_str!("../../bongos_work_engine/src/root_engine.rs"),
    ),
    (
        "root_resolvers",
        include_str!("../../bongos_work_engine/src/root_resolvers.rs"),
    ),
    (
        "seams",
        include_str!("../../bongos_work_engine/src/seams.rs"),
    ),
    (
        "settings",
        include_str!("../../bongos_work_engine/src/settings.rs"),
    ),
    (
        "start_hooks",
        include_str!("../../bongos_work_engine/src/start_hooks.rs"),
    ),
    (
        "store",
        include_str!("../../bongos_work_engine/src/store.rs"),
    ),
    (
        "worktrees_engine",
        include_str!("../../bongos_work_engine/src/worktrees_engine.rs"),
    ),
];

/// Crates the engine may not depend on, besides any `bongos_*_ui` crate. `gpui` is allowed: the
/// engine keeps its state in entities and globals.
const DENIED_CRATES: &[&str] = &[
    "workspace",
    "ui",
    "editor",
    "language",
    "project",
    "terminal",
    "menu",
];

/// Modules of this crate that name a UI crate.
const VIEW_MODULES: &[&str] = &[
    "actions",
    "approval_key_commands",
    "artifacts",
    "attention",
    "authority_commands",
    "backup_commands",
    "changes",
    "commands",
    "convert_commands",
    "detail",
    "filters",
    "focus",
    "landing_commands",
    "links",
    "master_files",
    "modals",
    "modes",
    "move_commands",
    "oneoffs",
    "open",
    "panel",
    "projects",
    "rebase",
    "registry",
    "repositories",
    "restore_commands",
    "status",
    "structure",
    "text_views",
    "verify_commands",
    "view",
    "wait_explain",
    "working_copy_commands",
    "worktrees",
];

fn is_denied_crate(name: &str) -> bool {
    DENIED_CRATES.contains(&name) || (name.starts_with("bongos_") && name.ends_with("_ui"))
}

fn is_ident_char(character: char) -> bool {
    character.is_alphanumeric() || character == '_'
}

/// The identifiers that start a path (`name::`) in `line`, without the ones after another `::`.
fn path_roots(line: &str) -> Vec<&str> {
    let mut roots = Vec::new();
    for (index, _) in line.match_indices("::") {
        let before = &line[..index];
        let start = before
            .rfind(|character: char| !is_ident_char(character))
            .map_or(0, |position| position + 1);
        let name = &before[start..];
        if !name.is_empty() && !before[..start].ends_with("::") {
            roots.push(name);
        }
    }
    roots
}

/// The first path segment of each top-level item of the `use` group `group` (the text after
/// `{`), up to its closing `}`: `a::b, c::{d, e}, f}` gives `a`, `c` and `f`.
fn group_roots(group: &str) -> Vec<&str> {
    let mut roots = Vec::new();
    let mut depth = 0;
    let mut start = 0;
    for (index, character) in group.char_indices() {
        match character {
            '{' => depth += 1,
            '}' if depth == 0 => {
                roots.push(&group[start..index]);
                break;
            }
            '}' => depth -= 1,
            ',' if depth == 0 => {
                roots.push(&group[start..index]);
                start = index + 1;
            }
            _ => {}
        }
    }
    roots
        .into_iter()
        .map(|item| item.trim().split("::").next().unwrap_or_default().trim())
        .filter(|item| !item.is_empty())
        .collect()
}

/// The modules of this crate `line` names through `crate::name` or `crate::{name, ...}`.
fn crate_modules(line: &str) -> Vec<&str> {
    let mut modules = Vec::new();
    for (index, _) in line.match_indices("crate::") {
        let rest = &line[index + "crate::".len()..];
        if let Some(group) = rest.strip_prefix('{') {
            modules.extend(group_roots(group));
        } else {
            let end = rest
                .find(|character: char| !is_ident_char(character))
                .unwrap_or(rest.len());
            modules.push(&rest[..end]);
        }
    }
    modules
}

/// The code of `source` with comment lines left out, each `crate::{ ... }` group that spans
/// lines joined onto its first line, with the number of that line.
fn statements(source: &str) -> Vec<(usize, String)> {
    let mut found: Vec<(usize, String)> = Vec::new();
    let mut open = 0usize;
    for (number, line) in source.lines().enumerate() {
        let code = line.trim();
        if code.starts_with("//") {
            continue;
        }
        let opened = code.matches('{').count();
        let closed = code.matches('}').count();
        match found.last_mut() {
            Some((_, statement)) if open > 0 => {
                statement.push(' ');
                statement.push_str(code);
                open = (open + opened).saturating_sub(closed);
            }
            _ => {
                found.push((number, code.to_string()));
                open = if code.contains("crate::{") {
                    opened.saturating_sub(closed)
                } else {
                    0
                };
            }
        }
    }
    found
}

/// What `source` names that the engine may not, as `line: text` entries.
fn violations(source: &str) -> Vec<String> {
    let mut found = Vec::new();
    for (number, code) in statements(source) {
        let code = code.as_str();
        let used_crate = code
            .strip_prefix("use ")
            .or_else(|| code.strip_prefix("pub use "))
            .or_else(|| code.strip_prefix("pub(crate) use "))
            .map(|path| {
                path.split(|character: char| !is_ident_char(character))
                    .next()
                    .unwrap_or_default()
            });
        let denied_crate = used_crate
            .into_iter()
            .chain(path_roots(code))
            .find(|name| is_denied_crate(name));
        let view_module = crate_modules(code)
            .into_iter()
            .find(|name| VIEW_MODULES.contains(name));
        if let Some(name) = denied_crate.or(view_module) {
            found.push(format!("{}: {name}: {code}", number + 1));
        }
    }
    found
}

#[test]
fn engine_modules_name_no_ui_crate_or_view_module() {
    for (module, source) in ENGINE_MODULES {
        assert_eq!(violations(source), Vec::<String>::new(), "{module}");
    }
}

#[test]
fn the_check_finds_every_kind_of_reference() {
    let cases: &[(&str, &[&str])] = &[
        ("use workspace::Workspace;", &["workspace"]),
        ("use ui;", &["ui"]),
        ("pub use editor::{Editor, MultiBuffer};", &["editor"]),
        ("use bongos_chat_ui::ChatView;", &["bongos_chat_ui"]),
        ("    let x: Vec<ui::Badge> = Vec::new();", &["ui"]),
        ("    language::Point::new(0, 0)", &["language"]),
        ("use crate::commands::show_toast;", &["commands"]),
        ("use crate::{WorkStore, modals};", &["modals"]),
        ("pub(crate) use crate::focus::KVP_NAMESPACE;", &["focus"]),
        ("    crate::panel::WorkPanel::refresh(cx);", &["panel"]),
        ("use bongos_work_model::commands::Change;", &[]),
        ("use gpui::{App, Context};", &[]),
        ("use crate::ref_watch::GitDirInfo;", &[]),
        ("use crate::{WorkSettings, WorkStore};", &[]),
        ("/// Returns `ui::Badge` from `crate::view`.", &[]),
        ("use project_repo_model::Thing;", &[]),
        ("use crate::{\n    WorkStore,\n    modals,\n};", &["modals"]),
        (
            "use crate::{\n    settings::Repository,\n    worktrees::{Layout, expand_home},\n};",
            &["worktrees"],
        ),
        ("use crate::{seams::{A, B}, store::C};", &[]),
        ("use crate::{seams::{A, B}, focus::C};", &["focus"]),
        ("let crate_group = {\n    commands();\n};", &[]),
    ];
    for (line, expected) in cases {
        let found: Vec<String> = violations(line)
            .into_iter()
            .map(|entry| entry.split(": ").nth(1).unwrap_or_default().to_string())
            .collect();
        assert_eq!(&found, expected, "{line}");
    }
}
