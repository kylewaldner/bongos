//! Keymap tables: rows of keys and contexts, each with what the loaded keymap must answer for them.
//!
//! A row names how its keymap is loaded (`Load`), the context stack and keys it asks about, and what
//! it expects (`Expect`). `check` loads each distinct keymap once, checks every row against it, and
//! fails with every failing row listed by table name and index.

use std::collections::{BTreeMap, HashSet};
use std::sync::Arc;

use gpui::{KeyBinding, KeyContext, Keymap, Keystroke, TestAppContext};
use settings::{BaseKeymap, KeybindSource, KeymapFile, KeymapFileLoadResult, MetaModifier};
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
    /// The bindings of a profile without those whose action name starts with `without`.
    ProfileWithout {
        base: BaseKeymap,
        vim: bool,
        platform: Platform,
        meta: MetaModifier,
        without: &'static str,
    },
    /// Each asset loaded with `KeymapFile::load_asset` in order, with its source.
    Files(&'static [(&'static str, KeybindSource)]),
    /// Each asset loaded as in `Files`, then a keymap file given as JSON text, as a host loads its
    /// own blocks after the shipped keymaps.
    FilesWithHost(&'static [(&'static str, KeybindSource)], &'static str),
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
            Load::ProfileWithout {
                base,
                vim,
                platform,
                meta,
                without,
            } => platform
                .macos()
                .iter()
                .map(|&macos| Loaded::ProfileWithout {
                    base,
                    vim,
                    macos,
                    meta,
                    without,
                })
                .collect(),
            Load::Files(files) => vec![Loaded::Files(files)],
            Load::FilesWithHost(files, host) => vec![Loaded::FilesWithHost(files, host)],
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
    ProfileWithout {
        base: BaseKeymap,
        vim: bool,
        macos: bool,
        meta: MetaModifier,
        without: &'static str,
    },
    Files(&'static [(&'static str, KeybindSource)]),
    FilesWithHost(&'static [(&'static str, KeybindSource)], &'static str),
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
            Loaded::ProfileWithout {
                base,
                vim,
                macos,
                meta,
                without,
            } => {
                let mut all =
                    cx.update(|cx| settings::profile_key_bindings(base, vim, macos, meta, cx));
                all.retain(|binding| !binding.action().name().starts_with(without));
                all
            }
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
            Loaded::FilesWithHost(files, host) => {
                let mut all = Loaded::Files(files).bindings(cx);
                all.extend(cx.update(|cx| match KeymapFile::load(host, cx) {
                    KeymapFileLoadResult::Success { key_bindings } => key_bindings,
                    _ => panic!("the host block does not load"),
                }));
                all
            }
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
            Loaded::ProfileWithout {
                base,
                vim,
                macos,
                meta,
                without,
            } => format!("{base:?} vim={vim} macos={macos} meta={meta:?} without {without}"),
            Loaded::Files(files) => {
                let paths: Vec<&str> = files.iter().map(|(path, _)| *path).collect();
                paths.join(" + ")
            }
            Loaded::FilesWithHost(files, _) => format!("{} + host", Loaded::Files(files).label()),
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
    /// The keys resolve to nothing and wait for more keys.
    PendingAlone,
    /// The deepest binding runs this action and the keys also wait for more.
    FirstAndPending(&'static str),
    /// The deepest binding, if any, runs none of these actions.
    NotFirst(&'static [&'static str]),
    /// None of the bindings the keys resolve to, at any depth, runs one of these actions.
    NoneOf(&'static [&'static str]),
    /// The keys resolve to exactly one binding, running this action, and do not wait for more.
    Only(&'static str),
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
                Expect::Only(action) => names == [action] && !pending,
                Expect::Pending => pending,
                Expect::PendingAlone => names.is_empty() && pending,
                Expect::FirstAndPending(action) => first == Some(action) && pending,
                Expect::NotFirst(actions) => first.is_none_or(|first| !actions.contains(&first)),
                Expect::NoneOf(actions) => names.iter().all(|name| !actions.contains(name)),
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

/// The census: for each old keymap test file, how many distinct queries it made to the keymap, read
/// from `census.toml`. A table of the same name must make at least as many.
const CENSUS: &str = include_str!("../census.toml");

/// The `name = integer` entries of a census file; blank lines and `#` comments are skipped.
pub fn census_entries(text: &str) -> BTreeMap<String, usize> {
    let mut entries = BTreeMap::new();
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (name, value) = line
            .split_once('=')
            .unwrap_or_else(|| panic!("census line is not `name = count`: {line:?}"));
        let value = value
            .trim()
            .parse::<usize>()
            .unwrap_or_else(|error| panic!("census line {line:?}: {error}"));
        if entries.insert(name.trim().to_string(), value).is_some() {
            panic!("census names {} twice", name.trim());
        }
    }
    entries
}

/// How many queries the table `name` must make, from the census text, if it has an entry.
pub fn census_minimum_in(text: &str, name: &str) -> Option<usize> {
    census_entries(text).get(name).copied()
}

/// How many tests of the old file `name` move to the window tests unchanged: 0 when none do.
pub fn moved_tests_in(text: &str, name: &str) -> usize {
    census_minimum_in(text, &format!("{name}_moved")).unwrap_or(0)
}

/// `moved_tests_in` for the checked-in census.
pub fn moved_tests(name: &str) -> usize {
    moved_tests_in(CENSUS, name)
}

/// The number of distinct queries a table makes to its keymaps: each row expands per platform, a
/// forward row counts once per distinct `(binding count of its keymap, keys, contexts)`, a
/// `KeyFor` row once per distinct `(binding count, action)`, and a `Registered` row makes none.
pub fn census_count(cx: &TestAppContext, rows: &[Row]) -> usize {
    let mut sizes: Vec<(Loaded, usize)> = Vec::new();
    let mut forward: HashSet<(usize, String, String)> = HashSet::new();
    let mut reverse: HashSet<(usize, &str)> = HashSet::new();
    for row in rows {
        for loaded in row.load.expand() {
            let size = match sizes.iter().find(|(seen, _)| *seen == loaded) {
                Some(&(_, size)) => size,
                None => {
                    let size = Keymap::new(loaded.bindings(cx)).bindings().len();
                    sizes.push((loaded, size));
                    size
                }
            };
            match row.expect {
                Expect::Registered(_) => {}
                Expect::KeyFor { action, .. } => {
                    reverse.insert((size, action));
                }
                _ => {
                    forward.insert((
                        size,
                        normalize_keys(row.keys),
                        format!("{:?}", stack(row.contexts)),
                    ));
                }
            }
        }
    }
    forward.len() + reverse.len()
}

/// The table's census count, or a report naming the table when it is below `minimum`.
pub fn try_census(
    cx: &TestAppContext,
    name: &str,
    rows: &[Row],
    minimum: usize,
) -> Result<usize, String> {
    let count = census_count(cx, rows);
    eprintln!("census {name}: table {count}, old file {minimum}");
    if count >= minimum {
        Ok(count)
    } else {
        Err(format!(
            "{name}: the table makes {count} distinct keymap queries, fewer than the {minimum} the old file made"
        ))
    }
}

/// Checks the table `name` makes at least as many distinct queries as `census.toml` says the old
/// file of that name made, and panics naming the table when it does not.
pub fn check_census(cx: &TestAppContext, name: &str, rows: &[Row]) {
    let minimum = census_minimum_in(CENSUS, name)
        .unwrap_or_else(|| panic!("{name}: census.toml has no entry for this table"));
    if let Err(report) = try_census(cx, name, rows, minimum) {
        panic!("{report}");
    }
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
    fn a_profile_without_a_prefix_drops_those_actions(cx: &mut TestAppContext) {
        init(cx);
        let profile = |base, vim| {
            Load::Profile {
                base,
                vim,
                platform: Platform::Linux,
                meta: MetaModifier::Alt,
            }
            .expand()[0]
                .bindings(cx)
        };
        let without = Load::ProfileWithout {
            base: BaseKeymap::Emacs,
            vim: false,
            platform: Platform::Linux,
            meta: MetaModifier::Alt,
            without: "emacs::",
        }
        .expand();
        assert_eq!(without.len(), 1);
        let kept = without[0].bindings(cx);
        let all = profile(BaseKeymap::Emacs, false);
        assert!(all.iter().any(|b| b.action().name().starts_with("emacs::")));
        assert!(
            kept.iter()
                .all(|b| !b.action().name().starts_with("emacs::"))
        );
        assert_eq!(
            kept.len(),
            all.iter()
                .filter(|b| !b.action().name().starts_with("emacs::"))
                .count()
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
    fn only_and_pending_alone_hold_exactly(cx: &mut TestAppContext) {
        init(cx);
        let load = Load::Files(LINUX_EMACS_FILES);
        let row = |keys, expect| Row {
            load,
            contexts: EDITOR,
            keys,
            expect,
        };
        let rows = [
            row("ctrl-x r k", Expect::Only("emacs::KillRectangle")),
            row("ctrl-x r", Expect::PendingAlone),
        ];
        assert_eq!(try_check(cx, "exact", &rows), Ok(2));
        let rows = [
            row("ctrl-x r", Expect::Only("emacs::KillRectangle")),
            row("ctrl-x r k", Expect::PendingAlone),
        ];
        let report = try_check(cx, "exact", &rows).unwrap_err();
        assert!(report.starts_with("exact: 2 failing rows\n"), "{report}");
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
    fn none_of_looks_at_every_binding_not_only_the_first(cx: &mut TestAppContext) {
        init(cx);
        let load = Load::Files(LINUX_EMACS_FILES);
        let (names, _) = resolve(
            &Keymap::new(load.expand()[0].bindings(cx)),
            "ctrl-w",
            EDITOR,
        );
        assert!(names.len() > 1, "{names:?}");
        let below: &'static [&'static str] = Box::leak(Box::new([names[1]]));
        assert_ne!(names[0], names[1]);
        let row = |expect| Row {
            expect,
            ..pending_row(load, "ctrl-w")
        };
        let rows = [
            row(Expect::NotFirst(below)),
            row(Expect::NoneOf(&["editor::Cut", "emacs::Yank"])),
            row(Expect::NoneOf(&[])),
        ];
        assert_eq!(try_check(cx, "none_of", &rows), Ok(3));
        let report = try_check(cx, "none_of", &[row(Expect::NoneOf(below))]).unwrap_err();
        assert!(report.contains("none_of[0]"), "{report}");
    }

    #[gpui::test]
    fn only_needs_exactly_one_binding(cx: &mut TestAppContext) {
        init(cx);
        let load = Load::Files(LINUX_EMACS_FILES);
        let (names, _) = resolve(
            &Keymap::new(load.expand()[0].bindings(cx)),
            "ctrl-w",
            EDITOR,
        );
        assert!(names.len() > 1, "{names:?}");
        let row = |keys, expect| Row {
            keys,
            expect,
            ..pending_row(load, "")
        };
        let only_first = Expect::Only(names[0]);
        let report = try_check(cx, "only", &[row("ctrl-w", only_first)]).unwrap_err();
        assert!(report.contains("only[0]"), "{report}");
        assert_eq!(
            try_check(cx, "only", &[row("ctrl-w", Expect::First(names[0]))]),
            Ok(1)
        );
        let single = Row {
            contexts: &["Workspace", "Pane"],
            ..row("ctrl-c f L b", Expect::Only("graph::Rebalance"))
        };
        assert_eq!(try_check(cx, "only", &[single]), Ok(1));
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

    fn pending_row(load: Load, keys: &'static str) -> Row {
        Row {
            load,
            contexts: EDITOR,
            keys,
            expect: Expect::Pending,
        }
    }

    /// The binding counts of a load, one per platform it is checked on.
    fn sizes_of(load: Load, cx: &TestAppContext) -> Vec<usize> {
        load.expand()
            .into_iter()
            .map(|loaded| Keymap::new(loaded.bindings(cx)).bindings().len())
            .collect()
    }

    #[gpui::test]
    fn a_table_at_its_census_minimum_passes_and_one_below_fails_naming_the_table(
        cx: &mut TestAppContext,
    ) {
        init(cx);
        let load = Load::Files(LINUX_EMACS_FILES);
        let rows = [
            pending_row(load, "ctrl-x r"),
            pending_row(load, "ctrl-x"),
            Row {
                load,
                contexts: EDITOR,
                keys: "",
                expect: Expect::KeyFor {
                    action: "emacs::KillRectangle",
                    keys: "ctrl-x r k",
                },
            },
        ];
        assert_eq!(census_count(cx, &rows), 3);
        assert_eq!(try_census(cx, "enough", &rows, 3), Ok(3));
        assert_eq!(try_census(cx, "enough", &rows, 1), Ok(3));
        let report = try_census(cx, "short", &rows, 4).unwrap_err();
        assert!(report.starts_with("short:"), "{report}");
        assert!(report.contains("3 distinct"), "{report}");
        assert!(report.contains("the 4 the old file"), "{report}");
    }

    #[gpui::test]
    #[should_panic(expected = "no_such_table: census.toml has no entry")]
    fn check_census_panics_for_a_table_with_no_entry(cx: &mut TestAppContext) {
        init(cx);
        check_census(cx, "no_such_table", &[]);
    }

    #[gpui::test]
    fn the_same_row_twice_counts_once_and_registered_rows_count_none(cx: &mut TestAppContext) {
        init(cx);
        let load = Load::Files(LINUX_EMACS_FILES);
        let row = pending_row(load, "ctrl-x r");
        assert_eq!(census_count(cx, &[row]), 1);
        assert_eq!(census_count(cx, &[row, row]), 1);
        // The expectation does not matter, only what is asked of the keymap.
        let other = Row {
            expect: Expect::First("emacs::KillRectangle"),
            ..row
        };
        assert_eq!(census_count(cx, &[row, other]), 1);
        assert_eq!(census_count(cx, &[row, pending_row(load, "ctrl-x")]), 2);
        let other_context = Row {
            contexts: &["Workspace"],
            ..row
        };
        assert_eq!(census_count(cx, &[row, other_context]), 2);
        let registered = Row {
            expect: Expect::Registered("emacs::KillRectangle"),
            ..row
        };
        assert_eq!(census_count(cx, &[registered]), 0);
        let key_for = |action| Row {
            expect: Expect::KeyFor {
                action,
                keys: "ctrl-x r k",
            },
            ..row
        };
        let kill = key_for("emacs::KillRectangle");
        assert_eq!(census_count(cx, &[kill, kill, registered]), 1);
        assert_eq!(
            census_count(cx, &[kill, key_for("emacs::YankRectangle")]),
            2
        );
    }

    #[gpui::test]
    fn two_spellings_of_the_same_query_count_once(cx: &mut TestAppContext) {
        init(cx);
        let load = Load::Files(LINUX_EMACS_FILES);
        let row = Row {
            keys: "shift-cmd-x",
            ..pending_row(load, "ctrl-x")
        };
        let respelled = Row {
            keys: "cmd-shift-x",
            ..row
        };
        assert_eq!(census_count(cx, &[row, respelled]), 1);
        let spaced = Row {
            contexts: &["Editor   mode  =  full"],
            ..row
        };
        let tight = Row {
            contexts: &["Editor mode=full"],
            ..row
        };
        assert_eq!(census_count(cx, &[spaced, tight]), 1);
    }

    #[gpui::test]
    fn a_row_on_both_platforms_counts_per_platform_only_when_the_keymaps_differ(
        cx: &mut TestAppContext,
    ) {
        init(cx);
        let sizes = sizes_of(EMACS_ON_BOTH, cx);
        assert_eq!(sizes.len(), 2);
        let distinct = if sizes[0] == sizes[1] { 1 } else { 2 };
        let row = pending_row(EMACS_ON_BOTH, "ctrl-x r");
        assert_eq!(census_count(cx, &[row]), distinct);
        assert_eq!(census_count(cx, &[row, row]), distinct);
    }

    const SAMPLE: &str = "# a comment\n\nfirst_keymap_tests = 12\n  second_keymap_tests=3  \nsecond_keymap_tests_moved = 2\n";

    #[test]
    fn census_text_is_read_with_comments_and_blank_lines_skipped() {
        let entries = census_entries(SAMPLE);
        assert_eq!(entries.len(), 3);
        assert_eq!(census_minimum_in(SAMPLE, "first_keymap_tests"), Some(12));
        assert_eq!(census_minimum_in(SAMPLE, "second_keymap_tests"), Some(3));
        assert_eq!(census_minimum_in(SAMPLE, "third_keymap_tests"), None);
        assert_eq!(moved_tests_in(SAMPLE, "second_keymap_tests"), 2);
        assert_eq!(moved_tests_in(SAMPLE, "first_keymap_tests"), 0);
        assert_eq!(moved_tests_in(SAMPLE, "third_keymap_tests"), 0);
    }

    #[test]
    #[should_panic(expected = "names first_keymap_tests twice")]
    fn a_census_naming_a_table_twice_is_refused() {
        census_entries("first_keymap_tests = 1\nfirst_keymap_tests = 2\n");
    }

    #[test]
    fn the_checked_in_census_has_every_old_file_and_only_real_moved_entries() {
        let entries = census_entries(CENSUS);
        let counted: Vec<&String> = entries
            .keys()
            .filter(|key| !key.ends_with("_moved"))
            .collect();
        assert_eq!(counted.len(), 44, "{counted:?}");
        // These three files read the keymap assets directly and never query a loaded keymap.
        const NO_QUERIES: [&str; 3] = [
            "mcp_keymap_tests",
            "shell_env_keymap_tests",
            "slack_keymap_tests",
        ];
        for key in &counted {
            assert!(key.ends_with("_keymap_tests"), "{key}");
            if !NO_QUERIES.contains(&key.as_str()) {
                assert!(entries[*key] > 0, "{key} has no queries");
            }
        }
        for (key, moved) in &entries {
            if let Some(file) = key.strip_suffix("_moved") {
                assert!(entries.contains_key(file), "{key} names no counted file");
                assert!(*moved > 0, "{key} is zero");
                assert_eq!(moved_tests(file), *moved);
            }
        }
    }
}
