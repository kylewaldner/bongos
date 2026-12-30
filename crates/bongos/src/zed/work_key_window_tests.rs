//! The keybindings page names no panel contexts.

#[test]
fn the_keybindings_page_names_no_panel_contexts() {
    let page = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../docs/keybindings.md");
    let text = std::fs::read_to_string(page).expect("read docs/keybindings.md");
    assert!(!text.contains("WorkPanel") && !text.contains("RunsPanel"));
}
