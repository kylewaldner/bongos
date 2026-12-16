//! The engine modules name no UI crate and no view module of this crate, so they can move to a
//! crate that does not depend on the UI.

/// Every engine module, with its source.
const ENGINE_MODULES: &[(&str, &str)] = &[
    ("changes_engine", include_str!("changes_engine.rs")),
    ("engine", include_str!("engine.rs")),
    ("overview", include_str!("overview.rs")),
    ("rebase_engine", include_str!("rebase_engine.rs")),
    ("registry_engine", include_str!("registry_engine.rs")),
    (
        "repositories_engine",
        include_str!("repositories_engine.rs"),
    ),
];

/// Crates the engine may not depend on, besides any `bongos_*_ui` crate.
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
    "changes",
    "commands",
    "focus",
    "modals",
    "panel",
    "rebase",
    "registry",
    "repositories",
    "view",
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

/// The modules of this crate `line` names through `crate::name` or `crate::{name, ...}`.
fn crate_modules(line: &str) -> Vec<&str> {
    let mut modules = Vec::new();
    for (index, _) in line.match_indices("crate::") {
        let rest = &line[index + "crate::".len()..];
        if let Some(group) = rest.strip_prefix('{') {
            let group = group.split('}').next().unwrap_or_default();
            modules.extend(
                group
                    .split(',')
                    .map(|item| item.trim().split("::").next().unwrap_or_default().trim()),
            );
        } else {
            let end = rest
                .find(|character: char| !is_ident_char(character))
                .unwrap_or(rest.len());
            modules.push(&rest[..end]);
        }
    }
    modules
}

/// What `source` names that the engine may not, as `line: text` entries.
fn violations(source: &str) -> Vec<String> {
    let mut found = Vec::new();
    for (number, line) in source.lines().enumerate() {
        let code = line.trim();
        if code.starts_with("//") {
            continue;
        }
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
    ];
    for (line, expected) in cases {
        let found: Vec<String> = violations(line)
            .into_iter()
            .map(|entry| entry.split(": ").nth(1).unwrap_or_default().to_string())
            .collect();
        assert_eq!(&found, expected, "{line}");
    }
}
