//! The graph keys of the Emacs base keymap: `graph: rebalance`, `graph: show edits` and
//! `repository: show trees` bound under `C-c f L`, `graph: dump` bound to nothing, and no
//! `C-c f L <letter>` key bound twice.

use gpui::TestAppContext;
use settings::{KeybindSource, KeymapFile};

use crate::harness::{self, Expect, Load, Row};

const LINUX: Load = Load::Files(&[
    ("keymaps/default-linux.json", KeybindSource::Default),
    ("keymaps/linux/emacs.json", KeybindSource::Base),
]);
const MACOS: Load = Load::Files(&[
    ("keymaps/default-macos.json", KeybindSource::Default),
    ("keymaps/macos/emacs.json", KeybindSource::Base),
]);

const CONTEXTS: &[&str] = &["Workspace", "Pane"];

const GRAPH_KEYS: &[(&str, &str)] = &[
    ("ctrl-c f L b", "graph::Rebalance"),
    ("ctrl-c f L e", "graph::ShowEdits"),
    ("ctrl-c f L r", "repository::ShowTrees"),
];

/// The letters other features own under `C-c f L` (the lanes keys `L s S p c d j o a` and the
/// letters of the other tables), which the graph keys must not take.
const OTHER_LETTERS: &str = "LsSpcdjoaqQtfzh";

fn rows() -> Vec<Row> {
    let mut rows = Vec::new();
    for load in [LINUX, MACOS] {
        for &(keys, action) in GRAPH_KEYS {
            rows.push(Row {
                load,
                contexts: CONTEXTS,
                keys,
                expect: Expect::First(action),
            });
        }
    }
    rows
}

#[gpui::test]
fn the_graph_keys_hold(cx: &mut TestAppContext) {
    harness::init(cx);
    let rows = rows();
    harness::check(cx, "graph_keymap_tests", &rows);
    harness::check_census(cx, "graph_keymap_tests", &rows);
}

#[gpui::test]
async fn emacs_leaves_dump_unbound(cx: &mut TestAppContext) {
    harness::init(cx);
    for (default, emacs) in [
        ("keymaps/default-linux.json", "keymaps/linux/emacs.json"),
        ("keymaps/default-macos.json", "keymaps/macos/emacs.json"),
    ] {
        let bindings = cx.update(|cx| {
            let mut all = Vec::new();
            for path in [default, emacs] {
                all.extend(
                    KeymapFile::load_asset(path, None, cx)
                        .unwrap_or_else(|error| panic!("{path}: {error}")),
                );
            }
            all
        });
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
