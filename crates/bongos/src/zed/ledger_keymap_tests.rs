//! The keys of unattended runs in the Emacs base keymap: the commands under `C-c f S`, the keys
//! of the Ledger view (key context `LedgerView`), and no clash with any other binding.

use gpui::{KeyBinding, KeyContext, Keymap, Keystroke, TestAppContext};
use settings::KeymapFile;

use super::tests::init_keymap_test;

const PROFILES: [[&str; 3]; 2] = [
    [
        "keymaps/default-linux.json",
        "keymaps/linux/emacs.json",
        "keymaps/specific-overrides.json",
    ],
    [
        "keymaps/default-macos.json",
        "keymaps/macos/emacs.json",
        "keymaps/specific-overrides-macos.json",
    ],
];

const COMMAND_KEYS: &[(&str, &str)] = &[
    ("ctrl-c f S e", "wait::ProbeNow"),
    ("ctrl-c f S o", "workflow::ToolPolicy"),
    ("ctrl-c f S g", "ledger::Show"),
    ("ctrl-c f S T", "ledger::ThroughputReport"),
    ("ctrl-c f S y", "decision::Accept"),
    ("ctrl-c f S Y", "decision::Overturn"),
    ("ctrl-c f S i", "supervision::ProgressReport"),
];

/// The keys of the Ledger view and what each asks for.
const VIEW_KEYS: &[(&str, &str)] = &[
    ("tab", "ledger_view::NextTab"),
    ("shift-tab", "ledger_view::PreviousTab"),
    ("enter", "ledger_view::Open"),
    ("e", "ledger_view::ProbeNow"),
    ("a", "ledger_view::Answer"),
    ("y", "ledger_view::Accept"),
    ("Y", "ledger_view::Overturn"),
    ("g", "ledger_view::Refresh"),
];

/// The last keys of `C-c f S` that another feature takes.
const OTHER_S_KEYS: &str = "tlnpPcawkmurMUHSxdX";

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

fn resolve(keymap: &Keymap, input: &str, contexts: &[&str]) -> (Vec<&'static str>, bool) {
    let keys: Vec<Keystroke> = input
        .split(' ')
        .map(|key| Keystroke::parse(key).unwrap())
        .collect();
    let contexts: Vec<KeyContext> = contexts
        .iter()
        .map(|context| KeyContext::parse(context).unwrap())
        .collect();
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
async fn each_command_key_resolves_to_its_action_without_a_clash(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for paths in PROFILES {
        let bindings = load(&paths, cx);
        let keymap = Keymap::new(bindings.clone());
        for (input, action) in COMMAND_KEYS {
            let (names, pending) = resolve(&keymap, input, &["Workspace", "Pane"]);
            assert_eq!(names, [*action], "{}: {input}", paths[1]);
            assert!(!pending, "{}: {input}", paths[1]);
        }
        // The prefix itself binds nothing and waits for more keys.
        let (names, pending) = resolve(&keymap, "ctrl-c f S", &["Workspace", "Pane"]);
        assert!(names.is_empty() && pending, "{}: C-c f S", paths[1]);
        // The keys of the other features that sit beside these stay unclaimed here, and the keys
        // already bound stay as they were.
        for key in COMMAND_KEYS
            .iter()
            .map(|(input, _)| input.chars().last().unwrap())
        {
            assert!(!OTHER_S_KEYS.contains(key), "{}: {key} is taken", paths[1]);
        }
        let (names, _) = resolve(&keymap, "ctrl-c f s", &["Workspace", "Pane"]);
        assert_eq!(names, ["workflow::ShowRun"], "{}", paths[1]);
        let (names, _) = resolve(&keymap, "ctrl-c f L L", &["Workspace", "Pane"]);
        assert_eq!(names, ["lanes::Show"], "{}", paths[1]);
        // Every binding under the prefix is
        // either one of ours or of the other feature.
        for binding in &bindings {
            let keys: Vec<String> = binding
                .keystrokes()
                .iter()
                .map(|k| k.inner().unparse())
                .collect();
            let input = keys.join(" ");
            if input.starts_with("ctrl-c f S ") {
                let last = input.chars().last().unwrap();
                assert!(
                    COMMAND_KEYS.iter().any(|(key, _)| *key == input)
                        || OTHER_S_KEYS.contains(last),
                    "{}: {input} is bound but in no table",
                    paths[1]
                );
            }
        }
    }
}

#[gpui::test]
async fn each_ledger_view_key_resolves_to_its_action(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for paths in PROFILES {
        let keymap = Keymap::new(load(&paths, cx));
        for (input, action) in VIEW_KEYS {
            let (names, pending) = resolve(&keymap, input, &["Workspace", "Pane", "LedgerView"]);
            assert_eq!(names.first(), Some(action), "{}: {input}", paths[2]);
            assert!(!pending, "{}: {input}", paths[2]);
        }
        let declared: Vec<&'static str> = cx.update(|cx| {
            cx.all_action_names()
                .iter()
                .copied()
                .filter(|name| name.starts_with("ledger_view::"))
                .collect()
        });
        for name in declared {
            assert!(
                VIEW_KEYS.iter().any(|(_, action)| *action == name),
                "{}: {name} is declared but not bound",
                paths[2]
            );
        }
    }
}
