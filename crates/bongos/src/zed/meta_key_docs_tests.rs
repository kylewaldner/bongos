//! `docs/macos-meta-key.md` lists every chord Command takes as Meta. The list between the two
//! marker lines is generated from the macOS Emacs keymap and its overrides, so the page cannot
//! drift from the keymaps.

use settings::{BaseKeymap, MetaModifier, profile_keymap_for_platform};

const PAGE: &str = include_str!("../../../../docs/macos-meta-key.md");
const BEGIN: &str = "<!-- chords:begin -->\n";
const END: &str = "<!-- chords:end -->\n";

/// The chord list as the page prints it: one line per first keystroke of every binding that uses Meta.
fn generated_block() -> String {
    let mut chords = std::collections::BTreeSet::new();
    for part in profile_keymap_for_platform(BaseKeymap::Emacs, false, true, MetaModifier::Command) {
        chords.extend(part.translated_first_keystrokes().unwrap());
    }
    let mut block = String::new();
    for chord in chords {
        block.push_str(&format!("- `{chord}`\n"));
    }
    block
}

fn page_block() -> &'static str {
    let start = PAGE.find(BEGIN).expect("the begin marker") + BEGIN.len();
    let end = PAGE.find(END).expect("the end marker");
    &PAGE[start..end]
}

#[test]
fn the_page_lists_the_generated_chords() {
    let generated = generated_block();
    assert!(generated.lines().count() > 20, "{generated}");
    assert!(
        generated == page_block(),
        "docs/macos-meta-key.md is out of date with the keymaps: replace the block between the \
         chords markers with:\n{generated}"
    );
}
