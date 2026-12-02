//! Ghost keybindings under the Emacs profile: inherited rows (from `default-*.json`) that an
//! Emacs claim shadows. The profile drops the rows that are ghosts in every shipped focus path;
//! the guard here checks the result with gpui's real matcher, independently of the filter.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::PathBuf;

use gpui::{
    App, KeyBinding, KeyBindingContextPredicate, KeyBindingMetaIndex, KeyContext, Keymap,
    Keystroke, TestAppContext,
};
use serde_json::Value;
use settings::emacs_ghosts::{
    EMACS_GLOBAL_KEYS, EMACS_INHERITED_ALLOW, SHIPPED_CONTEXT_STACKS, UNSHIPPED_CONTEXTS,
    find_ghosts,
};
use settings::{
    BaseKeymap, GhostFilter, KeybindSource, KeymapFile, KeymapFileLoadResult, KeymapPart,
    MetaModifier, profile_keymap_for_platform,
};

use super::tests::init_keymap_test;

/// Set this variable to rewrite the checked-in drops snapshots.
const UPDATE_VARIABLE: &str = "BONGOS_UPDATE_GHOST_DROPS";

/// The marker line before the partial ghosts in a drops snapshot.
const PARTIAL_HEADER: &str = "# partial";

/// The shipped keymap assets whose rows the ghost model reads.
const MODELED_ASSETS: &[&str] = &[
    "keymaps/default-linux.json",
    "keymaps/default-macos.json",
    "keymaps/linux/emacs.json",
    "keymaps/macos/emacs.json",
    "keymaps/specific-overrides.json",
    "keymaps/specific-overrides-macos.json",
];

/// What a part of the Emacs profile is to the ghost model.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PartKind {
    /// The default keymap, which the Emacs profile inherits.
    Inherited,
    /// The Emacs keymap or the overrides, which bongos owns.
    Claim,
    /// Any other part (vim).
    Other,
}

fn part_kind(part: &KeymapPart) -> PartKind {
    match part {
        KeymapPart::Asset { path, .. } if path.starts_with("keymaps/default-") => {
            PartKind::Inherited
        }
        KeymapPart::Asset { path, .. }
            if path.ends_with("/emacs.json") || path.contains("specific-overrides") =>
        {
            PartKind::Claim
        }
        _ => PartKind::Other,
    }
}

fn without_ghost_filter(part: KeymapPart) -> KeymapPart {
    match part {
        KeymapPart::Asset {
            path,
            source,
            transform,
            ..
        } => KeymapPart::Asset {
            path,
            source,
            transform,
            ghosts: GhostFilter::None,
        },
        leader => leader,
    }
}

/// The first keystrokes the translated rows take under Command as Meta, as the app computes them.
fn taken_of(parts: &[KeymapPart], meta: MetaModifier) -> HashSet<String> {
    let mut taken = HashSet::new();
    if meta == MetaModifier::Command {
        for part in parts {
            taken.extend(part.translated_first_keystrokes().unwrap());
        }
    }
    taken
}

/// Each part of a profile loaded on its own, in load order, as the app loads it; with
/// `filtered` false the default part keeps its ghosts.
fn load_parts(
    base: BaseKeymap,
    vim_enabled: bool,
    macos: bool,
    meta: MetaModifier,
    filtered: bool,
    cx: &App,
) -> Vec<(PartKind, Vec<KeyBinding>)> {
    let parts = profile_keymap_for_platform(base, vim_enabled, macos, meta);
    let taken = taken_of(&parts, meta);
    parts
        .into_iter()
        .map(|part| {
            let part = if filtered {
                part
            } else {
                without_ghost_filter(part)
            };
            (part_kind(&part), part.load_with_taken(&taken, cx).unwrap())
        })
        .collect()
}

fn normalize_keys(keys: &str) -> String {
    keys.split_whitespace()
        .map(|key| match Keystroke::parse(key) {
            Ok(keystroke) => keystroke.unparse(),
            Err(_) => key.to_string(),
        })
        .collect::<Vec<_>>()
        .join(" ")
}

fn keys_of(binding: &KeyBinding) -> String {
    binding
        .keystrokes()
        .iter()
        .map(|keystroke| keystroke.inner().unparse())
        .collect::<Vec<_>>()
        .join(" ")
}

/// A binding as text, for comparing binding lists.
fn describe(binding: &KeyBinding) -> String {
    format!(
        "{} | {} | {} {} | {:?}",
        binding
            .predicate()
            .map(|predicate| predicate.to_string())
            .unwrap_or_default(),
        keys_of(binding),
        binding.action().name(),
        binding.action_input().unwrap_or_default(),
        binding.meta(),
    )
}

fn describe_all(bindings: &[KeyBinding]) -> Vec<String> {
    bindings.iter().map(describe).collect()
}

fn predicate_of(context: &str) -> Option<KeyBindingContextPredicate> {
    (!context.trim().is_empty()).then(|| KeyBindingContextPredicate::parse(context).unwrap())
}

fn action_name_of(action: &str) -> String {
    match serde_json::from_str::<Value>(action) {
        Ok(Value::String(name)) => name,
        Ok(Value::Array(items)) => items
            .first()
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        _ => action.to_string(),
    }
}

/// An inherited row the guard lets through: allow-listed everywhere, or a listed partial ghost
/// in the stacks the snapshot names.
struct Exemption {
    predicate: Option<KeyBindingContextPredicate>,
    keys: String,
    action: String,
    /// `None` for every stack.
    stacks: Option<BTreeSet<String>>,
}

impl Exemption {
    fn covers(&self, binding: &KeyBinding, stack: &str) -> bool {
        binding.predicate().as_deref() == self.predicate.as_ref()
            && keys_of(binding) == self.keys
            && binding.action().name() == self.action
            && self
                .stacks
                .as_ref()
                .is_none_or(|stacks| stacks.contains(stack))
    }
}

fn exemptions(partial_section: &str) -> Vec<Exemption> {
    let mut exemptions: Vec<Exemption> = EMACS_INHERITED_ALLOW
        .iter()
        .map(|allowed| Exemption {
            predicate: predicate_of(allowed.context),
            keys: normalize_keys(allowed.keystrokes),
            action: allowed.action.to_string(),
            stacks: None,
        })
        .collect();
    for line in partial_section.lines() {
        let fields: Vec<&str> = line.splitn(4, " | ").collect();
        let [context, keys, action, stacks] = fields[..] else {
            panic!("a partial line has four fields: {line}");
        };
        exemptions.push(Exemption {
            predicate: predicate_of(context),
            keys: normalize_keys(keys),
            action: action_name_of(action),
            stacks: Some(stacks.split("; ").map(str::to_string).collect()),
        });
    }
    exemptions
}

/// The inherited bindings an Emacs claim leaves reachable, one message per key, stack and
/// action: an inherited binding that resolves after a claim on the same keys, that resolves on
/// the single key of a claimed prefix (so it runs only on the prefix timeout), or that resolves
/// on an `EMACS_GLOBAL_KEYS` key. Allow-listed rows and the snapshot's partial ghosts, in the
/// stacks it lists for them, are exempt. Uses gpui's `Keymap` matcher only.
fn emacs_ghost_violations(
    parts: &[(PartKind, Vec<KeyBinding>)],
    stacks: &[&[&str]],
    partial_section: &str,
) -> Vec<String> {
    // The part kind rides on the binding's meta, so it survives the matcher; any value but the
    // user's keeps gpui's built-in binding rules.
    const KIND_META: u32 = 1000;
    let kind_meta = |kind: PartKind| KeyBindingMetaIndex(KIND_META + kind as u32);
    let mut tagged = Vec::new();
    for (kind, bindings) in parts {
        for binding in bindings {
            let mut binding = binding.clone();
            binding.set_meta(kind_meta(*kind));
            tagged.push(binding);
        }
    }
    let claims: Vec<&KeyBinding> = tagged
        .iter()
        .filter(|binding| binding.meta() == Some(kind_meta(PartKind::Claim)))
        .filter(|binding| !gpui::is_no_action(binding.action()))
        .filter(|binding| !gpui::is_unbind(binding.action()))
        .collect();

    // One keymap per first keystroke: a binding can only match input that starts with its own
    // first keystroke, so each smaller keymap resolves exactly like the whole one.
    let mut by_first: HashMap<String, Vec<KeyBinding>> = HashMap::new();
    for binding in &tagged {
        let first = binding.keystrokes()[0].inner().unparse();
        by_first.entry(first).or_default().push(binding.clone());
    }
    let keymaps: HashMap<String, Keymap> = by_first
        .into_iter()
        .map(|(first, bindings)| (first, Keymap::new(bindings)))
        .collect();
    let global_keys: Vec<String> = EMACS_GLOBAL_KEYS
        .iter()
        .map(|keys| normalize_keys(keys))
        .collect();
    let exemptions = exemptions(partial_section);

    let mut messages = BTreeSet::new();
    for stack in stacks {
        let description = stack.join(" > ");
        let contexts: Vec<KeyContext> = stack
            .iter()
            .map(|context| KeyContext::parse(context).unwrap())
            .collect();
        let enabled = |binding: &KeyBinding| match binding.predicate() {
            Some(predicate) => predicate.depth_of(&contexts).is_some(),
            None => true,
        };
        // Each claimed sequence, and the single first key of each claimed prefix.
        let mut exact_inputs = BTreeSet::new();
        let mut prefix_keys = BTreeSet::new();
        for claim in claims.iter().filter(|claim| enabled(claim)) {
            let keys: Vec<Keystroke> = claim
                .keystrokes()
                .iter()
                .map(|keystroke| keystroke.inner().clone())
                .collect();
            if keys.len() >= 2 {
                prefix_keys.insert(keys[0].unparse());
            }
            exact_inputs.insert(keys.iter().map(Keystroke::unparse).collect::<Vec<_>>());
        }
        for key in &global_keys {
            exact_inputs.insert(vec![key.clone()]);
        }
        for key in &prefix_keys {
            exact_inputs.insert(vec![key.clone()]);
        }

        for input in exact_inputs {
            let Some(keymap) = keymaps.get(&input[0]) else {
                continue;
            };
            let keystrokes: Vec<Keystroke> = input
                .iter()
                .map(|key| Keystroke::parse(key).unwrap())
                .collect();
            let (bindings, _) = keymap.bindings_for_input(&keystrokes, &contexts);
            let input = input.join(" ");
            let whole_key_is_claimed = global_keys.contains(&input) || prefix_keys.contains(&input);
            let mut after_claim = false;
            for binding in &bindings {
                if binding.meta() == Some(kind_meta(PartKind::Claim)) {
                    after_claim = true;
                    continue;
                }
                if binding.meta() != Some(kind_meta(PartKind::Inherited)) {
                    continue;
                }
                if !(after_claim || whole_key_is_claimed) {
                    continue;
                }
                if exemptions
                    .iter()
                    .any(|exemption| exemption.covers(binding, &description))
                {
                    continue;
                }
                messages.insert(format!(
                    "{input} in {description} resolves to inherited {}; drop it, bind the key \
                     in emacs.json, or allow-list it with a reason",
                    binding.action().name()
                ));
            }
        }
    }
    messages.into_iter().collect()
}

fn snapshot_path(macos: bool) -> PathBuf {
    let platform = if macos { "macos" } else { "linux" };
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join(format!("test_data/emacs_dropped_inherited_{platform}.txt"))
}

/// The drops snapshot for a platform (Option as Meta on macOS), rendered from the filter's report.
fn render_snapshot(macos: bool) -> String {
    let parts = profile_keymap_for_platform(BaseKeymap::Emacs, false, macos, MetaModifier::Alt);
    let taken = taken_of(&parts, MetaModifier::Alt);
    let (inherited, claims) = parts[0].ghost_filter_input(&taken).unwrap().unwrap();
    let report = find_ghosts(
        &inherited,
        &claims,
        SHIPPED_CONTEXT_STACKS,
        EMACS_INHERITED_ALLOW,
    );
    let platform = if macos { "macOS" } else { "Linux" };
    let mut text = format!(
        "# Inherited rows the Emacs keymap drops on {platform}, one per line: \
         context | keys | action.\n\
         # Regenerate with {UPDATE_VARIABLE}=1.\n"
    );
    for row in &report.dropped {
        text.push_str(&format!(
            "{} | {} | {}\n",
            row.context, row.keystrokes, row.action
        ));
    }
    text.push_str(&format!(
        "{PARTIAL_HEADER}: kept, ghosts only in the listed stacks: \
         context | keys | action | stacks\n"
    ));
    for row in &report.partial {
        text.push_str(&format!(
            "{} | {} | {} | {}\n",
            row.context,
            row.keystrokes,
            row.action,
            row.ghost_in.join("; ")
        ));
    }
    text
}

/// The partial ghost lines of a snapshot.
fn partial_section(snapshot: &str) -> String {
    let (_, partial) = snapshot
        .split_once(PARTIAL_HEADER)
        .expect("the snapshot has a partial section");
    partial.lines().skip(1).collect::<Vec<_>>().join("\n")
}

fn checked_in_partial(macos: bool) -> String {
    partial_section(&std::fs::read_to_string(snapshot_path(macos)).unwrap())
}

fn assert_no_ghosts(macos: bool, meta: MetaModifier, cx: &TestAppContext) {
    let (parts, app) = cx.update(|cx| {
        (
            load_parts(BaseKeymap::Emacs, false, macos, meta, true, cx),
            super::profile_key_bindings(BaseKeymap::Emacs, false, macos, meta, cx),
        )
    });
    // The parts, loaded one by one, are exactly what the app binds.
    let concatenated: Vec<KeyBinding> = parts
        .iter()
        .flat_map(|(_, bindings)| bindings.clone())
        .collect();
    assert_eq!(describe_all(&concatenated), describe_all(&app));
    let violations =
        emacs_ghost_violations(&parts, SHIPPED_CONTEXT_STACKS, &checked_in_partial(macos));
    assert!(
        violations.is_empty(),
        "macos={macos} meta={meta:?}:\n{}",
        violations.join("\n")
    );
}

#[gpui::test]
async fn no_inherited_ghost_on_linux(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    assert_no_ghosts(false, MetaModifier::Alt, cx);
}

#[gpui::test]
async fn no_inherited_ghost_on_macos_with_option_as_meta(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    assert_no_ghosts(true, MetaModifier::Alt, cx);
}

#[gpui::test]
async fn no_inherited_ghost_on_macos_with_command_as_meta(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    assert_no_ghosts(true, MetaModifier::Command, cx);
}

#[gpui::test]
async fn the_guard_reports_ghosts_it_is_given(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    let partial = checked_in_partial(false);
    let unfiltered = cx.update(|cx| {
        load_parts(
            BaseKeymap::Emacs,
            false,
            false,
            MetaModifier::Alt,
            false,
            cx,
        )
    });
    let violations = emacs_ghost_violations(&unfiltered, SHIPPED_CONTEXT_STACKS, &partial);
    let new_file = "ctrl-n in Workspace > Dock > Terminal resolves to inherited \
                    workspace::NewFile; drop it, bind the key in emacs.json, or allow-list it \
                    with a reason";
    assert!(
        violations.iter().any(|message| message == new_file),
        "{}",
        violations.join("\n")
    );

    let mut injected =
        cx.update(|cx| load_parts(BaseKeymap::Emacs, false, false, MetaModifier::Alt, true, cx));
    let cut = cx.update(|cx| {
        match KeymapFile::load(
            r#"[{"context": "Workspace", "bindings": {"ctrl-x": "editor::Cut"}}]"#,
            cx,
        ) {
            KeymapFileLoadResult::Success { key_bindings } => key_bindings,
            _ => panic!("the injected row does not load"),
        }
    });
    let (kind, inherited) = &mut injected[0];
    assert_eq!(*kind, PartKind::Inherited);
    inherited.extend(cut);
    let violations = emacs_ghost_violations(&injected, SHIPPED_CONTEXT_STACKS, &partial);
    let cut = "ctrl-x in Workspace > Pane > Editor mode=full extension=kt resolves to \
               inherited editor::Cut; drop it, bind the key in emacs.json, or allow-list it \
               with a reason";
    assert!(
        violations.iter().any(|message| message == cut),
        "{}",
        violations.join("\n")
    );
    assert!(
        violations
            .iter()
            .all(|message| message.contains("editor::Cut")),
        "{}",
        violations.join("\n")
    );
}

fn identifiers(predicate: &KeyBindingContextPredicate, out: &mut BTreeSet<String>) {
    match predicate {
        KeyBindingContextPredicate::Identifier(name) => {
            out.insert(name.to_string());
        }
        KeyBindingContextPredicate::Equal(..) | KeyBindingContextPredicate::NotEqual(..) => {}
        KeyBindingContextPredicate::Not(inner) => identifiers(inner, out),
        KeyBindingContextPredicate::Descendant(a, b)
        | KeyBindingContextPredicate::And(a, b)
        | KeyBindingContextPredicate::Or(a, b) => {
            identifiers(a, out);
            identifiers(b, out);
        }
    }
}

#[test]
fn every_context_in_the_keymaps_is_modeled() {
    let stacks: Vec<KeyContext> = SHIPPED_CONTEXT_STACKS
        .iter()
        .flat_map(|stack| stack.iter())
        .map(|context| KeyContext::parse(context).unwrap())
        .collect();
    let mut missing = Vec::new();
    for asset in MODELED_ASSETS {
        let mut names = BTreeSet::new();
        for section in KeymapFile::asset_sections(asset).unwrap() {
            let Some(context) = section.get("context").and_then(Value::as_str) else {
                continue;
            };
            if let Some(predicate) = predicate_of(context) {
                identifiers(&predicate, &mut names);
            }
        }
        for name in names {
            let modeled = stacks.iter().any(|context| context.contains(&name))
                || UNSHIPPED_CONTEXTS
                    .iter()
                    .any(|(unshipped, _)| *unshipped == name);
            if !modeled {
                missing.push(format!("{name} (in {asset})"));
            }
        }
    }
    assert!(
        missing.is_empty(),
        "add a stack to SHIPPED_CONTEXT_STACKS, or the context to UNSHIPPED_CONTEXTS with a \
         reason:\n{}",
        missing.join("\n")
    );
}

#[test]
fn the_drops_snapshots_match_the_keymaps() {
    for macos in [false, true] {
        let rendered = render_snapshot(macos);
        let path = snapshot_path(macos);
        if std::env::var_os(UPDATE_VARIABLE).is_some() {
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, &rendered).unwrap();
            continue;
        }
        let checked_in = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(
            checked_in == rendered,
            "{} is out of date with the keymaps: rerun this test with {UPDATE_VARIABLE}=1 to \
             rewrite it, review the dropped rows, then commit the file",
            path.display()
        );
    }
}

#[gpui::test]
async fn user_rows_bind_dropped_keys(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    let user_json = r#"[
        {"context": "Workspace", "bindings": {"ctrl-n": "workspace::NewFile"}},
        {"context": "Editor", "bindings": {"ctrl-x": "editor::Cut"}}
    ]"#;
    for macos in [false, true] {
        let (parts, user) = cx.update(|cx| {
            let parts = load_parts(BaseKeymap::Emacs, false, macos, MetaModifier::Alt, true, cx);
            let user = match KeymapFile::load(user_json, cx) {
                KeymapFileLoadResult::Success { key_bindings } => key_bindings,
                _ => panic!("the user keymap does not load"),
            };
            (parts, user)
        });
        // Both keys are dropped from the inherited part.
        let inherited = &parts[0].1;
        for (keys, action) in [("ctrl-n", "workspace::NewFile"), ("ctrl-x", "editor::Cut")] {
            assert!(
                !inherited
                    .iter()
                    .any(|binding| keys_of(binding) == keys && binding.action().name() == action),
                "macos={macos}: inherited {keys} {action} is still loaded"
            );
        }
        let mut bindings: Vec<KeyBinding> = parts
            .into_iter()
            .flat_map(|(_, bindings)| bindings)
            .collect();
        let empty_user = Keymap::new(bindings.clone());
        bindings.extend(user.into_iter().map(|mut binding| {
            binding.set_meta(KeybindSource::User.meta());
            binding
        }));
        let keymap = Keymap::new(bindings);
        for (keys, stack, action) in [
            ("ctrl-n", &["Workspace"][..], "workspace::NewFile"),
            (
                "ctrl-x",
                &["Workspace", "Pane", "Editor mode=full"][..],
                "editor::Cut",
            ),
        ] {
            let contexts: Vec<KeyContext> = stack
                .iter()
                .map(|context| KeyContext::parse(context).unwrap())
                .collect();
            let input = [Keystroke::parse(keys).unwrap()];
            let (resolved, _) = keymap.bindings_for_input(&input, &contexts);
            assert_eq!(
                resolved.first().map(|binding| binding.action().name()),
                Some(action),
                "macos={macos}: {keys}"
            );
            let (without_user, _) = empty_user.bindings_for_input(&input, &contexts);
            assert!(
                without_user
                    .iter()
                    .all(|binding| binding.action().name() != action),
                "macos={macos}: {keys} resolves to {action} without the user row"
            );
        }
    }
}

#[gpui::test]
async fn vscode_and_vim_load_their_parts_unfiltered(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for macos in [false, true] {
        for vim_enabled in [false, true] {
            for base in [BaseKeymap::VSCode, BaseKeymap::Vim, BaseKeymap::None] {
                let parts =
                    profile_keymap_for_platform(base, vim_enabled, macos, MetaModifier::Alt);
                let (loaded, unfiltered) = cx.update(|cx| {
                    let loaded = super::profile_key_bindings(
                        base,
                        vim_enabled,
                        macos,
                        MetaModifier::Alt,
                        cx,
                    );
                    let mut unfiltered = Vec::new();
                    for part in &parts {
                        unfiltered.extend(match *part {
                            KeymapPart::Asset {
                                path,
                                source,
                                transform,
                                ghosts,
                            } => {
                                assert_eq!(ghosts, GhostFilter::None, "{base:?} {path}");
                                assert_eq!(transform, settings::PartTransform::None);
                                KeymapFile::load_asset(path, Some(source), cx).unwrap()
                            }
                            leader => leader.load(cx).unwrap(),
                        });
                    }
                    (loaded, unfiltered)
                });
                assert_eq!(
                    describe_all(&loaded),
                    describe_all(&unfiltered),
                    "{base:?} vim={vim_enabled} macos={macos}"
                );
            }
        }
    }
}

struct Resolver(Keymap);

fn kind_of_meta(meta: Option<KeyBindingMetaIndex>) -> PartKind {
    match meta.map(|meta| meta.0) {
        Some(1000) => PartKind::Inherited,
        Some(1001) => PartKind::Claim,
        _ => PartKind::Other,
    }
}

impl Resolver {
    fn new(parts: &[(PartKind, Vec<KeyBinding>)]) -> Self {
        let tagged = parts
            .iter()
            .flat_map(|(kind, bindings)| {
                bindings.iter().map(move |binding| {
                    let mut binding = binding.clone();
                    binding.set_meta(KeyBindingMetaIndex(1000 + *kind as u32));
                    binding
                })
            })
            .collect();
        Self(Keymap::new(tagged))
    }

    /// The bindings that run for the keys in the stack, first match first.
    fn resolve(&self, keys: &str, stack: &[&str]) -> Vec<(PartKind, KeyBinding)> {
        let contexts: Vec<KeyContext> = stack
            .iter()
            .map(|context| KeyContext::parse(context).unwrap())
            .collect();
        let keystrokes: Vec<Keystroke> = keys
            .split_whitespace()
            .map(|key| Keystroke::parse(key).unwrap())
            .collect();
        let (bindings, _) = self.0.bindings_for_input(&keystrokes, &contexts);
        bindings
            .into_iter()
            .filter(|binding| !gpui::is_no_action(binding.action()))
            .filter(|binding| !gpui::is_unbind(binding.action()))
            .map(|binding| (kind_of_meta(binding.meta()), binding))
            .collect()
    }
}

fn shipped(stack: &[&str]) -> &'static [&'static str] {
    SHIPPED_CONTEXT_STACKS
        .iter()
        .find(|shipped| **shipped == stack)
        .unwrap_or_else(|| panic!("{stack:?} is not a shipped context stack"))
}

fn resolver(macos: bool, filtered: bool, cx: &TestAppContext) -> Resolver {
    let parts = cx.update(|cx| {
        load_parts(
            BaseKeymap::Emacs,
            false,
            macos,
            MetaModifier::Alt,
            filtered,
            cx,
        )
    });
    Resolver::new(&parts)
}

fn first_inherited(resolver: &Resolver, keys: &str, stack: &[&str]) -> Option<String> {
    resolver
        .resolve(keys, stack)
        .into_iter()
        .find(|(kind, _)| *kind == PartKind::Inherited)
        .map(|(_, binding)| binding.action().name().to_string())
}

fn first_of(resolver: &Resolver, keys: &str, stack: &[&str]) -> Option<String> {
    resolver
        .resolve(keys, stack)
        .into_iter()
        .next()
        .map(|(_, binding)| binding.action().name().to_string())
}

/// The inherited rows that resolve for the keys in the stack and match, minus the exempt ones.
fn ghosts_of(
    resolver: &Resolver,
    keys: &str,
    stack: &[&str],
    exemptions: &[Exemption],
    is_ghost: &dyn Fn(&KeyBinding) -> bool,
) -> Vec<String> {
    let description = stack.join(" > ");
    resolver
        .resolve(keys, stack)
        .into_iter()
        .filter(|(kind, _)| *kind == PartKind::Inherited)
        .filter(|(_, binding)| is_ghost(binding))
        .filter(|(_, binding)| {
            !exemptions
                .iter()
                .any(|exemption| exemption.covers(binding, &description))
        })
        .map(|(_, binding)| describe(&binding))
        .collect()
}

fn is_new_file_or_finder(binding: &KeyBinding) -> bool {
    ["workspace::NewFile", "file_finder::Toggle"].contains(&binding.action().name())
}

fn any_inherited(_: &KeyBinding) -> bool {
    true
}

fn in_workspace_context(binding: &KeyBinding) -> bool {
    binding
        .predicate()
        .is_some_and(|predicate| predicate.to_string().contains("Workspace"))
}

fn is_go_to_line(binding: &KeyBinding) -> bool {
    binding.action().name() == "go_to_line::Toggle"
}

fn is_paste(binding: &KeyBinding) -> bool {
    binding.action().name().ends_with("::Paste")
}

fn is_new_thread(binding: &KeyBinding) -> bool {
    binding.action().name().contains("NewThread")
}

const KOTLIN_EDITOR: &[&str] = &["Workspace", "Pane", "Editor mode=full extension=kt"];
const BUFFER_SEARCH: &[&str] = &[
    "Workspace",
    "Pane",
    "BufferSearchBar",
    "Editor mode=single_line",
];
const PROJECT_SEARCH: &[&str] = &[
    "Workspace",
    "Pane",
    "ProjectSearchView",
    "ProjectSearchBar",
    "Editor mode=single_line",
];
const FILE_FINDER: &[&str] = &[
    "Workspace",
    "FileFinder",
    "Picker",
    "Editor mode=single_line",
];
const MINIBUFFER_PICKER: &[&str] = &[
    "Workspace",
    "Minibuffer",
    "Picker",
    "Editor mode=single_line",
];

#[gpui::test]
async fn ghost_keys_resolve_to_no_inherited_row(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    let partial = checked_in_partial(false);
    let exemptions = exemptions(&partial);
    let thread_stacks: [&[&str]; 4] = [
        &["Workspace", "Dock", "ThreadsSidebar"],
        &["Workspace", "Dock", "AgentPanel"],
        &["Workspace", "Dock", "AgentPanel", "AcpThread"],
        &["Workspace", "Dock", "ThreadsSidebar not_searching"],
    ];
    let mut cases: Vec<(&[&str], &str, &dyn Fn(&KeyBinding) -> bool)> = vec![
        (KOTLIN_EDITOR, "ctrl-n", &is_new_file_or_finder),
        (KOTLIN_EDITOR, "ctrl-p", &is_new_file_or_finder),
        (
            &["Workspace", "Pane", "Terminal"],
            "ctrl-n",
            &in_workspace_context,
        ),
        (
            &["Workspace", "Pane", "Terminal"],
            "ctrl-p",
            &in_workspace_context,
        ),
        (
            &["Workspace", "Dock", "Terminal"],
            "ctrl-n",
            &in_workspace_context,
        ),
        (
            &["Workspace", "Dock", "Terminal"],
            "ctrl-p",
            &in_workspace_context,
        ),
        (
            &["Workspace", "Dock", "ProjectPanel not_editing"],
            "ctrl-x",
            &any_inherited,
        ),
        (KOTLIN_EDITOR, "ctrl-x", &any_inherited),
        (KOTLIN_EDITOR, "ctrl-g", &is_go_to_line),
        (KOTLIN_EDITOR, "ctrl-c", &any_inherited),
        (KOTLIN_EDITOR, "ctrl-h", &any_inherited),
        (BUFFER_SEARCH, "ctrl-c", &any_inherited),
        (BUFFER_SEARCH, "ctrl-h", &any_inherited),
        (BUFFER_SEARCH, "ctrl-v", &is_paste),
        (PROJECT_SEARCH, "ctrl-v", &is_paste),
    ];
    for stack in thread_stacks {
        cases.push((stack, "ctrl-n", &is_new_thread));
    }

    let filtered = [resolver(false, true, cx), resolver(true, true, cx)];
    let unfiltered = resolver(false, false, cx);
    for (stack, keys, is_ghost) in cases {
        let stack = shipped(stack);
        for (macos, filtered) in filtered.iter().enumerate() {
            let remaining = ghosts_of(filtered, keys, stack, &exemptions, is_ghost);
            assert!(
                remaining.is_empty(),
                "macos={} {keys} in {stack:?}: {remaining:?}",
                macos == 1
            );
        }
        let ghosts = ghosts_of(&unfiltered, keys, stack, &exemptions, is_ghost);
        assert!(
            !ghosts.is_empty(),
            "{keys} in {stack:?} has no ghost without the filter, so the case cannot fail"
        );
    }
}

#[gpui::test]
async fn file_finder_previous_is_the_menu_row(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    let stack = shipped(FILE_FINDER);
    for macos in [false, true] {
        assert_eq!(
            first_inherited(&resolver(macos, true, cx), "ctrl-p", stack).as_deref(),
            Some("menu::SelectPrevious"),
            "macos={macos}"
        );
    }
    assert_eq!(
        first_inherited(&resolver(false, false, cx), "ctrl-p", stack).as_deref(),
        Some("file_finder::Toggle")
    );
}

#[gpui::test]
async fn menus_and_pickers_resolve_to_menu_rows(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    let keys = [
        ("up", "menu::SelectPrevious"),
        ("down", "menu::SelectNext"),
        ("enter", "menu::Confirm"),
        ("escape", "menu::Cancel"),
        ("home", "menu::SelectFirst"),
        ("end", "menu::SelectLast"),
    ];
    for macos in [false, true] {
        let resolver = resolver(macos, true, cx);
        for stack in [&["Workspace", "Picker"][..], &["Workspace", "Pane", "menu"]] {
            let stack = shipped(stack);
            for (key, action) in keys {
                assert_eq!(
                    first_inherited(&resolver, key, stack).as_deref(),
                    Some(action),
                    "macos={macos} {key} in {stack:?}"
                );
            }
        }
    }
}

#[gpui::test]
async fn minibuffer_pickers_resolve_to_minibuffer_rows(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    let stack = shipped(MINIBUFFER_PICKER);
    for macos in [false, true] {
        let resolver = resolver(macos, true, cx);
        for key in ["up", "down", "enter", "escape", "tab"] {
            let first = first_of(&resolver, key, stack).unwrap_or_default();
            assert!(
                first.starts_with("minibuffer::"),
                "macos={macos} {key} resolves to {first}"
            );
        }
    }
}

#[gpui::test]
async fn completion_menu_and_tab_resolve_to_editor_rows(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    let completions = shipped(&["Workspace", "Pane", "Editor mode=full showing_completions"]);
    let kotlin = shipped(KOTLIN_EDITOR);
    for macos in [false, true] {
        let resolver = resolver(macos, true, cx);
        for (key, stack, action) in [
            ("up", completions, "editor::ContextMenuPrevious"),
            ("down", completions, "editor::ContextMenuNext"),
            ("tab", kotlin, "editor::Tab"),
        ] {
            assert_eq!(
                first_of(&resolver, key, stack).as_deref(),
                Some(action),
                "macos={macos} {key} in {stack:?}"
            );
        }
    }
}

/// The keys that run `editor::Copy` in the stack: bindings for it that win their own key.
fn copy_keys(
    parts: &[(PartKind, Vec<KeyBinding>)],
    resolver: &Resolver,
    stack: &[&str],
) -> Vec<String> {
    let contexts: Vec<KeyContext> = stack
        .iter()
        .map(|context| KeyContext::parse(context).unwrap())
        .collect();
    let mut keys = BTreeSet::new();
    for binding in parts.iter().flat_map(|(_, bindings)| bindings) {
        let enabled = binding
            .predicate()
            .is_none_or(|predicate| predicate.depth_of(&contexts).is_some());
        if binding.action().name() == "editor::Copy" && enabled {
            let key = keys_of(binding);
            if first_of(resolver, &key, stack).as_deref() == Some("editor::Copy") {
                keys.insert(key);
            }
        }
    }
    keys.into_iter().collect()
}

#[gpui::test]
async fn copy_is_not_hinted_as_ctrl_c(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    let stack = shipped(KOTLIN_EDITOR);
    for macos in [false, true] {
        let parts = cx
            .update(|cx| load_parts(BaseKeymap::Emacs, false, macos, MetaModifier::Alt, true, cx));
        let keys = copy_keys(&parts, &Resolver::new(&parts), stack);
        assert!(
            !keys.contains(&"ctrl-c".to_string()),
            "macos={macos}: {keys:?}"
        );
    }
    let parts = cx.update(|cx| {
        load_parts(
            BaseKeymap::Emacs,
            false,
            false,
            MetaModifier::Alt,
            false,
            cx,
        )
    });
    let keys = copy_keys(&parts, &Resolver::new(&parts), stack);
    assert!(keys.contains(&"ctrl-c".to_string()), "{keys:?}");
}

#[gpui::test]
async fn terminal_chords_send_control_bytes(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    let chords = [
        ("ctrl-x ctrl-c", "\u{18}\u{3}"),
        ("ctrl-x ctrl-f", "\u{18}\u{6}"),
        ("ctrl-x 4 ctrl-f", "\u{18}4\u{6}"),
        ("ctrl-x ctrl-s", "\u{18}\u{13}"),
        ("ctrl-x ctrl-w", "\u{18}\u{17}"),
        ("ctrl-x s", "\u{18}s"),
    ];
    let stack = shipped(&["Workspace", "Dock", "Terminal"]);
    for macos in [false, true] {
        let resolver = resolver(macos, true, cx);
        for (keys, bytes) in chords {
            let resolved = resolver.resolve(keys, stack);
            let (_, binding) = resolved
                .first()
                .unwrap_or_else(|| panic!("macos={macos} {keys} resolves to nothing"));
            assert_eq!(
                binding.action().name(),
                "terminal::SendText",
                "macos={macos} {keys}"
            );
            let input: Value = serde_json::from_str(&binding.action_input().unwrap()).unwrap();
            assert_eq!(
                input,
                Value::String(bytes.to_string()),
                "macos={macos} {keys}"
            );
        }
    }
}

#[gpui::test]
async fn find_file_in_an_editor_is_go_to_file(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    for macos in [false, true] {
        let resolver = resolver(macos, true, cx);
        assert_eq!(
            first_of(&resolver, "ctrl-x ctrl-f", shipped(KOTLIN_EDITOR)).as_deref(),
            Some("navigation::GoToFile"),
            "macos={macos}"
        );
    }
}

#[test]
fn the_emacs_keymaps_bind_no_null() {
    for asset in ["keymaps/linux/emacs.json", "keymaps/macos/emacs.json"] {
        for section in KeymapFile::asset_sections(asset).unwrap() {
            let Some(bindings) = section.get("bindings").and_then(Value::as_object) else {
                continue;
            };
            let nulls: Vec<&String> = bindings
                .iter()
                .filter(|(_, action)| action.is_null())
                .map(|(keys, _)| keys)
                .collect();
            assert!(nulls.is_empty(), "{asset} binds null: {nulls:?}");
        }
    }
}

/// Hints the Emacs profile shows whose keys, in some focus path, also start a longer chord, so the
/// key runs its action only after the pending-key timeout. Each entry is
/// `(platform, action, keys, stacks, reason)`: `stacks` is the number of shipped focus paths where
/// the mismatch shows on that platform (`"both"` is not used: the counts differ). The test fails when
/// the count of an entry changes (a new focus path regressing a listed action and key, or one
/// fixed), so the table cannot go stale.
const KNOWN_HINT_MISMATCHES: &[(&str, &str, &str, usize, &str)] = &[
    ("linux", "emacs::GotoLine", "alt-g", 58, PREFIX_KEPT),
    ("linux", "emacs::KillLine", "ctrl-k", 54, PREFIX_KEPT),
    (
        "linux",
        "keymap_editor::CopyAction",
        "ctrl-c",
        2,
        PREFIX_KEPT,
    ),
    (
        "linux",
        "keymap_editor::OpenCreateKeybindingModal",
        "ctrl-k",
        2,
        PREFIX_KEPT,
    ),
    ("linux", "query_replace::Help", "ctrl-h", 2, PREFIX_KEPT),
    ("linux", "terminal::SendKeystroke", "ctrl-c", 3, PREFIX_KEPT),
    (
        "linux",
        "variable_list::CopyVariableValue",
        "ctrl-c",
        1,
        PREFIX_KEPT,
    ),
    ("linux", "markdown::Copy", "ctrl-c", 1, PREFIX_KEPT),
    (
        "linux",
        "markdown::CopyAsMarkdown",
        "ctrl-c",
        1,
        PREFIX_KEPT,
    ),
    ("linux", "menu::Cancel", "ctrl-c", 3, PREFIX_KEPT),
    ("linux", "navigation::KillBuffer", "ctrl-k", 1, PREFIX_KEPT),
    (
        "linux",
        "notebook::InterruptKernel",
        "ctrl-c",
        2,
        PREFIX_KEPT,
    ),
    ("linux", "pane::SplitLeft", "ctrl-h", 4, PREFIX_KEPT),
    ("linux", "pane::SplitUp", "ctrl-k", 4, PREFIX_KEPT),
    ("linux", "project_panel::Copy", "ctrl-c", 3, PREFIX_KEPT),
    ("macos", "emacs::KeyboardQuit", "ctrl-g", 1, PREFIX_KEPT),
    (
        "macos",
        "keymap_editor::OpenCreateKeybindingModal",
        "super-k",
        2,
        PREFIX_KEPT,
    ),
    ("macos", "menu::Cancel", "ctrl-c", 4, PREFIX_KEPT),
    ("macos", "pane::SplitUp", "super-k", 4, PREFIX_KEPT),
    ("macos", "query_replace::Help", "ctrl-h", 2, PREFIX_KEPT),
    (
        "macos",
        "recent_projects::ToggleActionsMenu",
        "super-k",
        1,
        PREFIX_KEPT,
    ),
    ("macos", "terminal::Clear", "super-k", 4, PREFIX_KEPT),
    ("macos", "terminal::SendKeystroke", "ctrl-c", 3, PREFIX_KEPT),
];

/// The reason for the entries above: the key also starts an inherited chord that the drops
/// snapshot keeps (a partial ghost, a ghost only in some views), so in those views the key runs its
/// action only after the pending-key timeout. A follow-up should drop or rebind those chords.
const PREFIX_KEPT: &str = "the key also starts a kept inherited chord";

fn collect_menu_actions(items: &[gpui::MenuItem], out: &mut Vec<Box<dyn gpui::Action>>) {
    for item in items {
        match item {
            gpui::MenuItem::Action { action, .. } => out.push(action.boxed_clone()),
            gpui::MenuItem::Submenu(menu) => collect_menu_actions(&menu.items, out),
            gpui::MenuItem::Separator | gpui::MenuItem::SystemMenu(_) => {}
        }
    }
}

fn strokes_of(binding: &KeyBinding) -> Vec<Keystroke> {
    binding
        .keystrokes()
        .iter()
        .map(|keystroke| keystroke.inner().clone())
        .collect()
}

/// What the UI shows as the key of an action in a focus path, as menus and the palette compute it:
/// the last binding listed for the action that is enabled in the path and is the first binding to
/// run for its own keys (a shadowed binding is skipped, like gpui's shadow rule).
fn hint_for(
    resolver: &Resolver,
    action: &dyn gpui::Action,
    contexts: &[KeyContext],
) -> Option<KeyBinding> {
    resolver
        .0
        .bindings_for_action(action)
        .filter(|binding| {
            binding
                .predicate()
                .is_none_or(|predicate| predicate.depth_of(contexts).is_some())
        })
        .rfind(|binding| {
            let (bindings, _) = resolver
                .0
                .bindings_for_input(&strokes_of(binding), contexts);
            bindings
                .first()
                .is_some_and(|first| first.action().partial_eq(action))
        })
        .cloned()
}

/// Whether the action has any binding enabled in the path.
fn has_binding_in(resolver: &Resolver, action: &dyn gpui::Action, contexts: &[KeyContext]) -> bool {
    resolver.0.bindings_for_action(action).any(|binding| {
        binding
            .predicate()
            .is_none_or(|predicate| predicate.depth_of(contexts).is_some())
    })
}

/// What a mismatch is: `(action, stack, keys, what is wrong)`.
type HintMismatch = (String, String, String, String);

/// Checks every action of the menus, and every action the profile binds (so every command-palette
/// action that shows a key), in every shipped stack where it has a binding. A hint shown by the UI
/// already resolves to its action first (`hint_for` skips shadowed bindings), so what is left to
/// find is a hint whose keys also start a longer chord: the key then waits for the pending-key
/// timeout. A command whose every binding in a stack is shadowed shows no hint there and is not
/// checked. Returns the mismatches and how many hints were checked.
fn hint_mismatches(
    parts: &[(PartKind, Vec<KeyBinding>)],
    cx: &mut TestAppContext,
) -> (Vec<HintMismatch>, usize) {
    let resolver = Resolver::new(parts);
    let mut actions: Vec<Box<dyn gpui::Action>> = Vec::new();
    cx.update(|cx| {
        for menu in crate::zed::app_menus::app_menus(cx) {
            collect_menu_actions(&menu.items, &mut actions);
        }
    });
    let menu_count = actions.len();
    for binding in parts.iter().flat_map(|(_, bindings)| bindings) {
        if !gpui::is_no_action(binding.action()) && !gpui::is_unbind(binding.action()) {
            actions.push(binding.action().boxed_clone());
        }
    }
    assert!(menu_count > 20, "the menus yielded {menu_count} actions");

    let mut mismatches = BTreeSet::new();
    let mut checked = 0;
    let mut seen: Vec<&dyn gpui::Action> = Vec::new();
    for action in &actions {
        if seen.iter().any(|other| other.partial_eq(action.as_ref())) {
            continue;
        }
        seen.push(action.as_ref());
        for stack in SHIPPED_CONTEXT_STACKS {
            let contexts: Vec<KeyContext> = stack
                .iter()
                .map(|context| KeyContext::parse(context).unwrap())
                .collect();
            // The action does not apply in a stack where nothing binds it.
            if !has_binding_in(&resolver, action.as_ref(), &contexts) {
                continue;
            }
            // With every binding shadowed the UI shows no key, which is no false hint.
            let Some(hint) = hint_for(&resolver, action.as_ref(), &contexts) else {
                continue;
            };
            checked += 1;
            // The hinted keys must run the action at once, not wait for a longer chord.
            let continues = !resolver
                .0
                .possible_next_bindings_for_input(&strokes_of(&hint), &contexts)
                .is_empty();
            if continues {
                mismatches.insert((
                    action.name().to_string(),
                    stack.join(" > "),
                    keys_of(&hint),
                    "nothing until the chord's timeout: the keys are also a prefix".to_string(),
                ));
            }
        }
    }
    (mismatches.into_iter().collect(), checked)
}

fn covers_platform(entry: &str, platform: &str) -> bool {
    entry == "both" || entry == platform
}

fn known_mismatch(platform: &str, action: &str, keys: &str) -> bool {
    KNOWN_HINT_MISMATCHES
        .iter()
        .any(|known| covers_platform(known.0, platform) && known.1 == action && known.2 == keys)
}

fn assert_hints_resolve(macos: bool, meta: MetaModifier, cx: &mut TestAppContext) {
    init_keymap_test(cx);
    let platform = if macos { "macos" } else { "linux" };
    let parts = cx.update(|cx| load_parts(BaseKeymap::Emacs, false, macos, meta, true, cx));
    let (mismatches, checked) = hint_mismatches(&parts, cx);
    assert!(checked > 100, "only {checked} hints were checked");
    let unknown: Vec<String> = mismatches
        .iter()
        .filter(|(action, _, keys, _)| !known_mismatch(platform, action, keys))
        .map(|(action, stack, keys, runs)| {
            format!("{platform} {action} shows {keys:?} in {stack}, which runs: {runs}")
        })
        .collect();
    assert!(
        unknown.is_empty(),
        "a key hint waits for a longer chord; fix the keymap or the filter:\n{}",
        unknown.join("\n")
    );
    let mut stale = Vec::new();
    for known in KNOWN_HINT_MISMATCHES
        .iter()
        .filter(|known| covers_platform(known.0, platform))
    {
        let stacks = mismatches
            .iter()
            .filter(|(action, _, keys, _)| action == known.1 && keys == known.2)
            .count();
        if stacks != known.3 {
            stale.push(format!(
                "{platform}: {} shows {} in {stacks} stacks, KNOWN_HINT_MISMATCHES lists {}",
                known.1, known.2, known.3
            ));
        }
    }
    assert!(
        stale.is_empty(),
        "update the entries:\n{}",
        stale.join("\n")
    );
}

#[gpui::test]
async fn hints_run_their_action_on_linux(cx: &mut TestAppContext) {
    assert_hints_resolve(false, MetaModifier::Alt, cx);
}

#[gpui::test]
async fn hints_run_their_action_on_macos_with_option_as_meta(cx: &mut TestAppContext) {
    assert_hints_resolve(true, MetaModifier::Alt, cx);
}

#[gpui::test]
async fn the_hint_check_reports_a_partial_ghost(cx: &mut TestAppContext) {
    init_keymap_test(cx);
    let stack = "Workspace > Pane > Editor mode=full extension=kt";
    let parts =
        cx.update(|cx| load_parts(BaseKeymap::Emacs, false, false, MetaModifier::Alt, true, cx));
    let (clean, _) = hint_mismatches(&parts, cx);
    assert!(
        !clean
            .iter()
            .any(|(action, in_stack, keys, _)| action == "editor::MoveDown"
                && in_stack == stack
                && keys == "ctrl-n"),
        "MoveDown already mismatches without the injected row"
    );
    // An inherited chord that starts with C-n: the hint of MoveDown must now wait.
    let injected = cx.update(|cx| {
        match KeymapFile::load(
            r#"[{"context": "Editor", "bindings": {"ctrl-n x": "editor::Cut"}}]"#,
            cx,
        ) {
            KeymapFileLoadResult::Success { key_bindings } => key_bindings,
            _ => panic!("the injected row does not load"),
        }
    });
    let mut parts = parts;
    parts.push((PartKind::Inherited, injected));
    let (mismatches, _) = hint_mismatches(&parts, cx);
    let found = mismatches
        .iter()
        .find(|(action, in_stack, keys, _)| {
            action == "editor::MoveDown" && in_stack == stack && keys == "ctrl-n"
        })
        .unwrap_or_else(|| panic!("the injected chord was not reported: {mismatches:?}"));
    assert!(found.3.contains("also a prefix"), "{found:?}");
}
