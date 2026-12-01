//! The graph keys of the Emacs base keymap: `graph: rebalance`, `graph: show edits` and
//! `repository: show trees` bound under `C-c f L`, `graph: dump` bound to nothing, and no
//! `C-c f L <letter>` key bound twice.

use gpui::{KeyBinding, KeyContext, Keymap, Keystroke, TestAppContext};
use settings::KeymapFile;

use super::tests::init_keymap_test;

const LINUX: (&str, &str) = ("keymaps/default-linux.json", "keymaps/linux/emacs.json");
const MACOS: (&str, &str) = ("keymaps/default-macos.json", "keymaps/macos/emacs.json");

const GRAPH_KEYS: &[(&str, &str)] = &[
    ("ctrl-c f L b", "graph::Rebalance"),
    ("ctrl-c f L e", "graph::ShowEdits"),
    ("ctrl-c f L r", "repository::ShowTrees"),
];

/// The letters other features own under `C-c f L` (the lanes keys `L s S p c d j o a` and the
/// letters of the other tables), which the graph keys must not take.
const OTHER_LETTERS: &str = "LsSpcdjoaqQtfzh";

fn load(paths: &[&str], cx: &TestAppContext) -> Vec<KeyBinding> {
    cx.update(|cx| {
        let mut all = Vec::new();
        for path in paths {
            all.extend(
                KeymapFile::load_asset(path, None, cx)
                    .unwrap_or_else(|error| panic!("{path}: {error}")),
            );
        }
        all
    })
}

fn resolve(keymap: &Keymap, input: &str) -> (Vec<&'static str>, bool) {
    let keys: Vec<Keystroke> = input
        .split(' ')
        .map(|key| Keystroke::parse(key).unwrap())
        .collect();
    let contexts = [
        KeyContext::parse("Workspace").unwrap(),
        KeyContext::parse("Pane").unwrap(),
    ];
    let (bindings, pending) = keymap.bindings_for_input(&keys, &contexts);
    (
        bindings
            .iter()
            .map(|binding| binding.action().name())
            .collect(),
        pending,
    )
}

#[gpui::test]
async fn emacs_binds_the_graph_keys_and_leaves_dump_unbound(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for (default, emacs) in [LINUX, MACOS] {
        let bindings = load(&[default, emacs], cx);
        let keymap = Keymap::new(bindings.clone());
        for (input, action) in GRAPH_KEYS {
            let (names, pending) = resolve(&keymap, input);
            assert_eq!(names, [*action], "{emacs}: {input}");
            assert!(!pending, "{emacs}: {input}");
        }
        for binding in &bindings {
            assert_ne!(binding.action().name(), "graph::Dump", "{emacs}: bound");
        }
    }
}

// No `ctrl-c f L <letter>` key appears twice in a keymap file, in any context, and the graph
// keys use none of the letters the other tables own.
#[test]
fn no_key_under_the_lanes_prefix_is_bound_twice() {
    for file in [
        include_str!("../../../../assets/keymaps/linux/emacs.json"),
        include_str!("../../../../assets/keymaps/macos/emacs.json"),
    ] {
        let mut seen: Vec<String> = Vec::new();
        for line in file.lines() {
            let Some(rest) = line.trim().strip_prefix("\"ctrl-c f L ") else {
                continue;
            };
            let key = rest.split('"').next().unwrap().to_string();
            assert!(!seen.contains(&key), "ctrl-c f L {key} is bound twice");
            seen.push(key);
        }
        for (input, _) in GRAPH_KEYS {
            let letter = input.rsplit(' ').next().unwrap();
            assert_eq!(
                seen.iter().filter(|key| key.as_str() == letter).count(),
                1,
                "{input}"
            );
            assert!(
                !OTHER_LETTERS.contains(letter),
                "{input} takes a letter of another table"
            );
        }
    }
}
