//! The binding page is current with the keys of the buffers model.

use super::tests::init_keymap_test;

#[gpui::test]
async fn the_binding_page_is_current_with_the_buffers_model_keys(cx: &mut gpui::TestAppContext) {
    init_keymap_test(cx);
    let (rendered, checked_in) = super::keybinding_page_tests::rendered_and_checked_in(cx);
    assert!(
        rendered == checked_in,
        "docs/keybindings.md is out of date with the keymaps: rerun the keybindings page test \
         with BONGOS_UPDATE_KEYBINDINGS_PAGE=1 to rewrite it, then commit the file"
    );
}
