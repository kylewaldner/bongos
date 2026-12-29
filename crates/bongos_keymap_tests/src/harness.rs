//! Keymap tables: rows of keys and contexts, each with what the loaded keymap must answer for them.
//!
//! A row names how its keymap is loaded (`Load`), the context stack and keys it asks about, and what
//! it expects (`Expect`). `check` loads each distinct keymap once, checks every row against it, and
//! fails with every failing row listed by table name and index.

use std::sync::Arc;

use gpui::{KeyBinding, KeyContext, Keymap, Keystroke, TestAppContext};
use settings::{BaseKeymap, KeybindSource, KeymapFile, MetaModifier};
use workspace::AppState;

/// The platforms a profile row is checked on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Platform {
    Linux,
    MacOs,
    /// One check on Linux and one on macOS.
    Both,
}

impl Platform {
    /// Whether each check runs as macOS.
    fn macos(self) -> &'static [bool] {
        match self {
            Platform::Linux => &[false],
            Platform::MacOs => &[true],
            Platform::Both => &[false, true],
        }
    }
}

/// How a row's keymap is loaded: exactly one of the two rules the keymap tests use.
#[derive(Clone, Copy, Debug)]
pub enum Load {
    /// The bindings a profile loads, through `settings::profile_key_bindings`, as the app loads
    /// them.
    Profile {
        base: BaseKeymap,
        vim: bool,
        platform: Platform,
        meta: MetaModifier,
    },
    /// Each asset loaded with `KeymapFile::load_asset` in order, with its source.
    Files(&'static [(&'static str, KeybindSource)]),
}

impl Load {
    /// One concrete load per platform the row is checked on.
    fn expand(self) -> Vec<Loaded> {
        match self {
            Load::Profile {
                base,
                vim,
                platform,
                meta,
            } => platform
                .macos()
                .iter()
                .map(|&macos| Loaded::Profile {
                    base,
                    vim,
                    macos,
                    meta,
                })
                .collect(),
            Load::Files(files) => vec![Loaded::Files(files)],
        }
    }
}

/// A load on one platform.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Loaded {
    Profile {
        base: BaseKeymap,
        vim: bool,
        macos: bool,
        meta: MetaModifier,
    },
    Files(&'static [(&'static str, KeybindSource)]),
}

impl Loaded {
    fn bindings(self, cx: &TestAppContext) -> Vec<KeyBinding> {
        match self {
            Loaded::Profile {
                base,
                vim,
                macos,
                meta,
            } => cx.update(|cx| settings::profile_key_bindings(base, vim, macos, meta, cx)),
            Loaded::Files(files) => cx.update(|cx| {
                let mut all = Vec::new();
                for &(path, source) in files {
                    all.extend(
                        KeymapFile::load_asset(path, Some(source), cx)
                            .unwrap_or_else(|error| panic!("{path}: {error}")),
                    );
                }
                all
            }),
        }
    }

    fn label(self) -> String {
        match self {
            Loaded::Profile {
                base,
                vim,
                macos,
                meta,
            } => format!("{base:?} vim={vim} macos={macos} meta={meta:?}"),
            Loaded::Files(files) => {
                let paths: Vec<&str> = files.iter().map(|(path, _)| *path).collect();
                paths.join(" + ")
            }
        }
    }
}

/// What a row expects of its keys in its contexts.
#[derive(Clone, Copy, Debug)]
pub enum Expect {
    /// The deepest binding runs this action and the keys do not wait for more.
    First(&'static str),
    /// The keys wait for more keys, whatever else they resolve to.
    Pending,
    /// The deepest binding runs this action and the keys also wait for more.
    FirstAndPending(&'static str),
    /// The deepest binding, if any, runs none of these actions.
    NotFirst(&'static [&'static str]),
    /// The keys resolve to nothing and do not wait for more.
    Unbound,
    /// One of the bindings the keys resolve to runs this action.
    Contains(&'static str),
    /// The reverse lookup of the action (built without arguments) through `bindings_for_action`
    /// shows these keys. The row's own keys and contexts are not used.
    KeyFor {
        action: &'static str,
        keys: &'static str,
    },
    /// The action is registered, so a keymap can name it. The row's keys and contexts are not used.
    Registered(&'static str),
}

/// One row of a keymap table.
#[derive(Clone, Copy, Debug)]
pub struct Row {
    pub load: Load,
    pub contexts: &'static [&'static str],
    pub keys: &'static str,
    pub expect: Expect,
}

/// What the keymap tests set up before loading keymaps: the test app state, the base theme and the
/// workspace, with the action crates and stand-ins of `link` in the binary.
pub fn init(cx: &mut TestAppContext) -> Arc<AppState> {
    crate::link::keep();
    cx.update(|cx| {
        let app_state = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        workspace::init(app_state.clone(), cx);
        app_state
    })
}

/// Checks every row of the table `name` and panics listing every failing row.
pub fn check(cx: &mut TestAppContext, name: &str, rows: &[Row]) {
    if let Err(report) = try_check(cx, name, rows) {
        panic!("{report}");
    }
}

/// Checks every row of the table `name`: the number of checks made (a row checked on both platforms
/// counts twice), or a report listing every failing row by table name and index.
pub fn try_check(cx: &mut TestAppContext, name: &str, rows: &[Row]) -> Result<usize, String> {
    let mut keymaps: Vec<(Loaded, Keymap)> = Vec::new();
    let mut failures = Vec::new();
    let mut checks = 0;
    for (index, row) in rows.iter().enumerate() {
        for loaded in row.load.expand() {
            let position = match keymaps.iter().position(|(seen, _)| *seen == loaded) {
                Some(position) => position,
                None => {
                    keymaps.push((loaded, Keymap::new(loaded.bindings(cx))));
                    keymaps.len() - 1
                }
            };
            checks += 1;
            if let Some(problem) = problem(&keymaps[position].1, row, cx) {
                failures.push(format!(
                    "{name}[{index}] {}: {:?} in {:?}: {problem}",
                    loaded.label(),
                    row.keys,
                    row.contexts
                ));
            }
        }
    }
    if failures.is_empty() {
        Ok(checks)
    } else {
        Err(format!(
            "{name}: {} failing rows\n{}",
            failures.len(),
            failures.join("\n")
        ))
    }
}

/// What is wrong with a row against a keymap, or `None` when it holds.
fn problem(keymap: &Keymap, row: &Row, cx: &TestAppContext) -> Option<String> {
    match row.expect {
        Expect::KeyFor { action, keys } => {
            let built = match cx.update(|cx| cx.build_action(action, None)) {
                Ok(built) => built,
                Err(error) => return Some(format!("{action} does not build: {error}")),
            };
            let shown: Vec<String> = keymap
                .bindings_for_action(built.as_ref())
                .map(|binding| keys_of(binding).join(" "))
                .collect();
            let wanted = normalize_keys(keys);
            (!shown.contains(&wanted)).then(|| format!("{action} shows {shown:?}, not {wanted}"))
        }
        Expect::Registered(action) => cx
            .update(|cx| cx.build_action(action, None))
            .err()
            .map(|error| format!("{action} is not registered: {error}")),
        expect => {
            let (names, pending) = resolve(keymap, row.keys, row.contexts);
            let first = names.first().copied();
            let holds = match expect {
                Expect::First(action) => first == Some(action) && !pending,
                Expect::Pending => pending,
                Expect::FirstAndPending(action) => first == Some(action) && pending,
                Expect::NotFirst(actions) => first.is_none_or(|first| !actions.contains(&first)),
                Expect::Unbound => names.is_empty() && !pending,
                Expect::Contains(action) => names.contains(&action),
                Expect::KeyFor { .. } | Expect::Registered(_) => unreachable!(),
            };
            (!holds).then(|| format!("expected {expect:?}, resolved {names:?} pending={pending}"))
        }
    }
}

/// The context stack, outermost first.
pub fn stack(contexts: &[&str]) -> Vec<KeyContext> {
    contexts
        .iter()
        .map(|context| {
            KeyContext::parse(context).unwrap_or_else(|error| panic!("{context}: {error}"))
        })
        .collect()
}

/// The names of the actions a key resolves to, deepest first, and whether it waits for more keys.
pub fn resolve(keymap: &Keymap, input: &str, contexts: &[&str]) -> (Vec<&'static str>, bool) {
    let keystrokes: Vec<Keystroke> = input
        .split(' ')
        .map(|key| Keystroke::parse(key).unwrap_or_else(|error| panic!("{key}: {error}")))
        .collect();
    let (bindings, pending) = keymap.bindings_for_input(&keystrokes, &stack(contexts));
    (
        bindings
            .iter()
            .map(|binding| binding.action().name())
            .collect(),
        pending,
    )
}

/// The bindings of the Emacs base keymap on macOS with `meta` as Meta.
pub fn mac_emacs(meta: MetaModifier, cx: &TestAppContext) -> Vec<KeyBinding> {
    cx.update(|cx| settings::profile_key_bindings(BaseKeymap::Emacs, false, true, meta, cx))
}

/// A binding's keystrokes, each spelled the way `Keystroke::unparse` spells it.
pub fn keys_of(binding: &KeyBinding) -> Vec<String> {
    binding
        .keystrokes()
        .iter()
        .map(|keystroke| keystroke.inner().unparse())
        .collect()
}

/// A binding's context predicate, or the empty string when it has none.
pub fn context_of(binding: &KeyBinding) -> String {
    binding
        .predicate()
        .map(|predicate| predicate.to_string())
        .unwrap_or_default()
}

/// A binding as `(context, keys, action)`.
pub fn row(binding: &KeyBinding) -> (String, String, String) {
    (
        context_of(binding),
        keys_of(binding).join(" "),
        binding.action().name().to_string(),
    )
}

pub fn rows(bindings: &[KeyBinding]) -> Vec<(String, String, String)> {
    bindings.iter().map(row).collect()
}

/// Keys spelled the way `keys_of` spells them.
pub fn normalize_keys(keys: &str) -> String {
    keys.split(' ')
        .map(|keystroke| Keystroke::parse(keystroke).unwrap().unparse())
        .collect::<Vec<_>>()
        .join(" ")
}

mod tests {
    use super::*;

    const EDITOR: &[&str] = &["Workspace", "Pane", "Editor mode=full"];

    /// The files `rectangle_keymap_tests.rs`'s `load_all` loads on Linux, in its order.
    const LINUX_EMACS_FILES: &[(&str, KeybindSource)] = &[
        ("keymaps/default-linux.json", KeybindSource::Default),
        ("keymaps/linux/emacs.json", KeybindSource::Base),
        ("keymaps/specific-overrides.json", KeybindSource::Default),
    ];

    const EMACS_ON_BOTH: Load = Load::Profile {
        base: BaseKeymap::Emacs,
        vim: false,
        platform: Platform::Both,
        meta: MetaModifier::Alt,
    };

    /// Rows and their sources, so a source change shows too.
    fn with_sources(bindings: &[KeyBinding]) -> Vec<(String, String, String, Option<u32>)> {
        bindings
            .iter()
            .map(|binding| {
                let (context, keys, action) = row(binding);
                (context, keys, action, binding.meta().map(|meta| meta.0))
            })
            .collect()
    }

    #[gpui::test]
    fn files_load_what_the_old_per_file_helper_loaded(cx: &mut TestAppContext) {
        init(cx);
        let old = cx.update(|cx| {
            let mut all = Vec::new();
            for (path, source) in [
                ("keymaps/default-linux.json", KeybindSource::Default),
                ("keymaps/linux/emacs.json", KeybindSource::Base),
                ("keymaps/specific-overrides.json", KeybindSource::Default),
            ] {
                all.extend(
                    KeymapFile::load_asset(path, Some(source), cx)
                        .unwrap_or_else(|error| panic!("{path}: {error}")),
                );
            }
            all
        });
        let loaded = Load::Files(LINUX_EMACS_FILES).expand();
        assert_eq!(loaded.len(), 1);
        let new = loaded[0].bindings(cx);
        assert!(!old.is_empty());
        assert_eq!(with_sources(&new), with_sources(&old));
    }

    #[gpui::test]
    fn a_profile_loads_what_the_old_profile_helper_loaded(cx: &mut TestAppContext) {
        init(cx);
        let loaded = EMACS_ON_BOTH.expand();
        assert_eq!(loaded.len(), 2, "Both is one load per platform");
        for (loaded, macos) in loaded.into_iter().zip([false, true]) {
            // `keybinding_profile_tests::load_profile` with Alt as Meta.
            let old = cx.update(|cx| {
                settings::profile_key_bindings(
                    BaseKeymap::Emacs,
                    false,
                    macos,
                    MetaModifier::Alt,
                    cx,
                )
            });
            let new = loaded.bindings(cx);
            assert!(!old.is_empty());
            assert_eq!(with_sources(&new), with_sources(&old), "macos={macos}");
        }
        let old = cx.update(|cx| {
            settings::profile_key_bindings(
                BaseKeymap::Emacs,
                false,
                true,
                MetaModifier::Command,
                cx,
            )
        });
        assert_eq!(
            with_sources(&mac_emacs(MetaModifier::Command, cx)),
            with_sources(&old)
        );
    }

    #[gpui::test]
    fn a_table_that_holds_passes_with_a_check_per_platform(cx: &mut TestAppContext) {
        init(cx);
        let rows = [
            Row {
                load: EMACS_ON_BOTH,
                contexts: EDITOR,
                keys: "ctrl-x r",
                expect: Expect::Pending,
            },
            Row {
                load: Load::Files(LINUX_EMACS_FILES),
                contexts: EDITOR,
                keys: "ctrl-x r k",
                expect: Expect::First("emacs::KillRectangle"),
            },
            Row {
                load: Load::Files(LINUX_EMACS_FILES),
                contexts: EDITOR,
                keys: "ctrl-x r k",
                expect: Expect::Contains("emacs::KillRectangle"),
            },
            Row {
                load: Load::Files(LINUX_EMACS_FILES),
                contexts: EDITOR,
                keys: "ctrl-x r k",
                expect: Expect::NotFirst(&["editor::Cut"]),
            },
            Row {
                load: EMACS_ON_BOTH,
                contexts: EDITOR,
                keys: "",
                expect: Expect::Registered("emacs::KillRectangle"),
            },
            Row {
                load: Load::Files(LINUX_EMACS_FILES),
                contexts: EDITOR,
                keys: "",
                expect: Expect::KeyFor {
                    action: "emacs::KillRectangle",
                    keys: "ctrl-x r k",
                },
            },
        ];
        assert_eq!(try_check(cx, "holds", &rows), Ok(8));
    }

    #[gpui::test]
    fn a_row_with_a_wrong_action_fails_naming_its_row(cx: &mut TestAppContext) {
        init(cx);
        let rows = [
            Row {
                load: Load::Files(LINUX_EMACS_FILES),
                contexts: EDITOR,
                keys: "ctrl-x r k",
                expect: Expect::First("emacs::KillRectangle"),
            },
            Row {
                load: EMACS_ON_BOTH,
                contexts: EDITOR,
                keys: "ctrl-x r k",
                expect: Expect::First("emacs::YankRectangle"),
            },
            Row {
                load: Load::Files(LINUX_EMACS_FILES),
                contexts: EDITOR,
                keys: "ctrl-x r",
                expect: Expect::Unbound,
            },
        ];
        let report = try_check(cx, "wrong", &rows).unwrap_err();
        assert!(report.starts_with("wrong: 3 failing rows\n"), "{report}");
        assert!(
            report.contains(
                "wrong[1] Emacs vim=false macos=false meta=Alt: \"ctrl-x r k\" in [\"Workspace\", \"Pane\", \"Editor mode=full\"]: expected First(\"emacs::YankRectangle\"), resolved [\"emacs::KillRectangle\""
            ),
            "{report}"
        );
        assert!(
            report.contains("wrong[1] Emacs vim=false macos=true meta=Alt:"),
            "{report}"
        );
        assert!(report.contains("wrong[2] keymaps/default-linux.json + keymaps/linux/emacs.json + keymaps/specific-overrides.json: \"ctrl-x r\""), "{report}");
        assert!(!report.contains("wrong[0]"), "{report}");
    }

    #[gpui::test]
    #[should_panic(expected = "panicking[0]")]
    fn check_panics_with_the_failing_row(cx: &mut TestAppContext) {
        init(cx);
        check(
            cx,
            "panicking",
            &[Row {
                load: Load::Files(LINUX_EMACS_FILES),
                contexts: EDITOR,
                keys: "ctrl-x r k",
                expect: Expect::KeyFor {
                    action: "emacs::KillRectangle",
                    keys: "ctrl-x r y",
                },
            }],
        );
    }
}
