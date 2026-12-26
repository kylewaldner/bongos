//! The old terminal open path is gone: no source or asset names a removed action or function, and
//! the status bar has no terminal item.

use std::path::{Path, PathBuf};

use gpui::TestAppContext;
use workspace::MultiWorkspace;

use super::tests::init_test;

/// The names the old open path used, built in pieces so this file does not name them itself.
fn removed_names() -> Vec<String> {
    vec![
        ["workspace", "::", "New", "Terminal"].concat(),
        ["workspace", "::", "NewCenter", "Terminal"].concat(),
        ["terminal", "::", "Tog", "gle"].concat(),
        ["show", "_or_", "open"].concat(),
        ["default", "_working", "_directory"].concat(),
        ["open_terminal", "_buffer"].concat(),
    ]
}

/// The quoted names `terminal::Open` keeps as its deprecated aliases, in `bongos_terminal`.
fn allowed_aliases() -> Vec<String> {
    removed_names()
        .into_iter()
        .take(3)
        .map(|name| format!("\"{name}\""))
        .collect()
}

fn source_files(dir: &Path, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            source_files(&path, out);
        } else if path
            .extension()
            .is_some_and(|ext| ext == "rs" || ext == "json" || ext == "toml")
        {
            out.push(path);
        }
    }
}

/// Whether `line` holds `name` as a whole word, so a longer name that starts with a removed one
/// is not a hit.
fn mentions(line: &str, name: &str) -> bool {
    line.match_indices(name).any(|(start, _)| {
        line[start + name.len()..]
            .chars()
            .next()
            .is_none_or(|next| !(next.is_alphanumeric() || next == '_'))
    })
}

#[test]
fn no_source_or_asset_names_a_removed_open_path_name() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let mut files = Vec::new();
    source_files(&root.join("crates"), &mut files);
    source_files(&root.join("assets"), &mut files);
    assert!(files.len() > 500, "only {} files found", files.len());
    let names = removed_names();
    let aliases = allowed_aliases();
    let alias_file = Path::new("bongos_terminal")
        .join("src")
        .join("bongos_terminal.rs");
    let mut found_aliases = 0;
    let mut offenders = Vec::new();
    for file in files {
        let text = std::fs::read_to_string(&file).unwrap_or_default();
        let is_alias_file = file.ends_with(&alias_file);
        for (number, line) in text.lines().enumerate() {
            if is_alias_file && aliases.iter().any(|alias| line.contains(alias.as_str())) {
                found_aliases += 1;
                continue;
            }
            for name in &names {
                if mentions(line, name) {
                    offenders.push(format!("{}:{}: {name}", file.display(), number + 1));
                }
            }
        }
    }
    assert_eq!(found_aliases, 3, "`terminal::Open` lists its three aliases");
    assert!(offenders.is_empty(), "removed names remain: {offenders:#?}");
}

#[test]
fn no_terminal_setting_names_a_working_directory() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let key = ["working", "_directory"].concat();
    for file in [
        "crates/settings_content/src/terminal.rs",
        "crates/terminal/src/terminal_settings.rs",
        "assets/settings/default.json",
    ] {
        let text = std::fs::read_to_string(root.join(file)).unwrap();
        for (number, line) in text.lines().enumerate() {
            // The terminal settings test keeps an old file's key to show it is ignored.
            if file.ends_with("terminal_settings.rs") && line.contains("always") {
                continue;
            }
            assert!(
                !line.contains(&key),
                "{file}:{} names the removed setting",
                number + 1
            );
        }
    }
}

#[gpui::test]
async fn the_status_bar_has_no_terminal_item(cx: &mut TestAppContext) {
    let app_state = init_test(cx);
    cx.update(|cx| workspace::open_new(Default::default(), app_state.clone(), cx, |_, _, _| {}))
        .await
        .unwrap();
    cx.run_until_parked();
    let multi_workspace = cx
        .update(|cx| cx.windows().first().unwrap().downcast::<MultiWorkspace>())
        .unwrap();
    multi_workspace
        .update(cx, |multi_workspace, _, cx| {
            let workspace = multi_workspace.workspace().clone();
            let status_bar = workspace.read(cx).status_bar().read(cx);
            assert_eq!(status_bar.unplaced_item_count(), 0);
            let placed = status_bar.placed_slots();
            assert!(placed.len() > 10, "the bar placed {} slots", placed.len());
            for slot in placed {
                assert!(
                    !slot.name().to_lowercase().contains("terminal"),
                    "the status bar has a terminal slot: {}",
                    slot.name()
                );
            }
        })
        .unwrap();
}
