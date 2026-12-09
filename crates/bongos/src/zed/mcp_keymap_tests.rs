//! The `C-c m` chords of the IDE MCP server in the Emacs keymaps, and the notebook row of
//! `ctrl-c m` that would make `ctrl-c m` a chord of its own on macOS.

use serde_json::Value;
use settings::KeymapFile;

/// The action bound to `keys` in any section of `path` whose context is `context`.
fn action_of(path: &str, context: &str, keys: &str) -> Option<String> {
    KeymapFile::asset_sections(path)
        .unwrap()
        .iter()
        .filter(|section| section.get("context").and_then(Value::as_str) == Some(context))
        .find_map(|section| {
            section
                .get("bindings")?
                .get(keys)?
                .as_str()
                .map(str::to_string)
        })
}

#[test]
fn the_mcp_chords_resolve_in_both_emacs_keymaps() {
    for path in ["keymaps/linux/emacs.json", "keymaps/macos/emacs.json"] {
        assert_eq!(
            action_of(path, "Workspace", "ctrl-c m l").as_deref(),
            Some("mcp::ShowLog"),
            "{path}"
        );
        assert_eq!(
            action_of(path, "Workspace", "ctrl-c m t").as_deref(),
            Some("mcp::ToggleWriteTools"),
            "{path}"
        );
    }
}

#[test]
fn the_macos_notebook_ctrl_c_m_row_is_gone() {
    let meta = "keymaps/macos/emacs-command-meta.json";
    assert_eq!(action_of(meta, "NotebookEditor", "ctrl-c m"), None);
    assert_eq!(
        action_of(meta, "NotebookEditor", "ctrl-c b").as_deref(),
        Some("notebook::AddMarkdownBlock")
    );
    assert_eq!(
        action_of(meta, "NotebookEditor", "ctrl-c r").as_deref(),
        Some("notebook::RestartKernel")
    );
}
