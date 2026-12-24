use std::{collections::HashMap, path::Path, sync::Arc};

use anyhow::{Result, bail};
use bongos_buffers_model::ModeName;
use gpui::{App, Global, KeyContext, SharedString};

/// Whether a mode is the one major mode of a buffer or one of its minor modes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ModeKind {
    Major,
    Minor,
}

/// A registered mode.
#[derive(Clone, Debug)]
pub struct Mode {
    pub name: ModeName,
    pub kind: ModeKind,
    pub description: SharedString,
    /// The key context identifier the mode contributes: the name itself for a
    /// major mode (the value of `major_mode`), `minor_<name>` for a minor mode.
    pub key_context: SharedString,
}

impl Mode {
    pub fn new(name: ModeName, kind: ModeKind, description: impl Into<SharedString>) -> Self {
        let key_context = match kind {
            ModeKind::Major => name.as_str().to_string(),
            ModeKind::Minor => minor_identifier(&name),
        };
        Self {
            name,
            kind,
            description: description.into(),
            key_context: key_context.into(),
        }
    }
}

fn minor_identifier(name: &ModeName) -> String {
    format!("minor_{name}")
}

/// What an editor resolver knows about a buffer when picking its major mode.
#[derive(Clone, Debug, Default)]
pub struct ModeQuery {
    pub language: Option<SharedString>,
    pub path: Option<Arc<Path>>,
    pub tags: Vec<SharedString>,
}

type EditorResolver = Box<dyn Fn(&ModeQuery) -> Option<ModeName>>;

/// All registered modes and the ordered editor mode resolvers.
#[derive(Default)]
pub struct ModeRegistry {
    modes: HashMap<ModeName, Mode>,
    resolvers: Vec<EditorResolver>,
}

impl Global for ModeRegistry {}

impl ModeRegistry {
    /// Adds a mode; registering a name twice is an error.
    pub fn register(&mut self, mode: Mode) -> Result<()> {
        if self.modes.contains_key(&mode.name) {
            bail!("mode {} is already registered", mode.name);
        }
        self.modes.insert(mode.name.clone(), mode);
        Ok(())
    }

    pub fn get(&self, name: &ModeName) -> Option<&Mode> {
        self.modes.get(name)
    }

    pub fn contains(&self, name: &ModeName) -> bool {
        self.modes.contains_key(name)
    }

    /// Registered modes of one kind, sorted by name.
    pub fn modes_of_kind(&self, kind: ModeKind) -> Vec<&Mode> {
        let mut modes: Vec<&Mode> = self.modes.values().filter(|m| m.kind == kind).collect();
        modes.sort_by(|a, b| a.name.as_str().cmp(b.name.as_str()));
        modes
    }
}

/// Sets `major_mode` to the major mode name, unchanged, and adds
/// `minor_<name>` for each minor mode.
pub fn apply(key_context: &mut KeyContext, major: &ModeName, minors: &[ModeName]) {
    key_context.set("major_mode", major.as_str().to_string());
    for minor in minors {
        key_context.add(minor_identifier(minor));
    }
}

/// Appends an editor mode resolver; resolvers run in registration order.
pub fn register_editor_resolver(
    cx: &mut App,
    resolver: impl Fn(&ModeQuery) -> Option<ModeName> + 'static,
) {
    cx.default_global::<ModeRegistry>()
        .resolvers
        .push(Box::new(resolver));
}

/// The first resolver answer wins; otherwise the language decides:
/// `rust-mode`, `text-mode` for Plain Text, `<lowercase name>-mode` for the
/// rest and `fundamental-mode` without a language.
pub fn resolve_editor_mode(query: &ModeQuery, cx: &App) -> ModeName {
    let resolved = cx
        .try_global::<ModeRegistry>()
        .and_then(|registry| registry.resolvers.iter().find_map(|r| r(query)));
    if let Some(name) = resolved {
        return name;
    }
    match query.language.as_deref() {
        None => ModeName::new("fundamental-mode"),
        Some("Plain Text") => ModeName::new("text-mode"),
        Some(language) => ModeName::new(format!(
            "{}-mode",
            language.to_lowercase().replace(' ', "-")
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::{KeyBindingContextPredicate, TestAppContext};

    fn query(language: &str) -> ModeQuery {
        ModeQuery {
            language: Some(language.to_string().into()),
            ..Default::default()
        }
    }

    #[test]
    fn registering_twice_is_an_error() {
        let mut registry = ModeRegistry::default();
        let mode = Mode::new(ModeName::new("terminal-mode"), ModeKind::Major, "terminal");
        registry.register(mode.clone()).unwrap();
        assert!(registry.register(mode).is_err());
    }

    #[test]
    fn apply_sets_major_and_minor_identifiers() {
        let mut ctx = KeyContext::default();
        apply(
            &mut ctx,
            &ModeName::new("terminal-mode"),
            &[ModeName::new("auto-save")],
        );
        assert!(ctx.contains("minor_auto-save"));
        assert_eq!(ctx.get("major_mode"), Some(&"terminal-mode".into()));
    }

    #[test]
    fn predicate_matches_only_the_major_mode() {
        let predicate = KeyBindingContextPredicate::parse("major_mode == terminal-mode").unwrap();
        let mut terminal = KeyContext::default();
        apply(&mut terminal, &ModeName::new("terminal-mode"), &[]);
        let mut rust = KeyContext::default();
        apply(&mut rust, &ModeName::new("rust-mode"), &[]);
        assert!(predicate.eval(&[terminal]));
        assert!(!predicate.eval(&[rust]));
    }

    #[gpui::test]
    fn first_resolver_answer_wins(cx: &mut TestAppContext) {
        cx.update(|cx| {
            crate::init(cx);
            register_editor_resolver(cx, |_| None);
            register_editor_resolver(cx, |_| Some(ModeName::new("first-mode")));
            register_editor_resolver(cx, |_| Some(ModeName::new("second-mode")));
            assert_eq!(
                resolve_editor_mode(&query("Rust"), cx).as_str(),
                "first-mode"
            );
        });
    }

    #[gpui::test]
    fn rust_and_plain_text_resolve_to_their_modes(cx: &mut TestAppContext) {
        cx.update(|cx| {
            crate::init(cx);
            assert_eq!(
                resolve_editor_mode(&query("Rust"), cx).as_str(),
                "rust-mode"
            );
            assert_eq!(
                resolve_editor_mode(&query("Plain Text"), cx).as_str(),
                "text-mode"
            );
            assert_eq!(
                resolve_editor_mode(&ModeQuery::default(), cx).as_str(),
                "fundamental-mode"
            );
        });
    }

    #[gpui::test]
    fn unknown_language_gets_a_lowercase_mode(cx: &mut TestAppContext) {
        cx.update(|cx| {
            crate::init(cx);
            assert_eq!(
                resolve_editor_mode(&query("Kotlin"), cx).as_str(),
                "kotlin-mode"
            );
            assert_eq!(
                resolve_editor_mode(&query("Objective C"), cx).as_str(),
                "objective-c-mode"
            );
        });
    }
}
