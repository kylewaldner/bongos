//! The namespace alias: an unregistered `zed::X` name builds `bongos::X`.

use super::{ActionBuildError, ActionRegistry, action_name_refers_to};
use crate::{KeyBinding, KeyContext, Keymap, Keystroke, NoAction, Unbind};

mod current {
    use crate as gpui;

    gpui::actions!(bongos, [AliasProbe, AliasClash]);
}

mod old {
    use crate as gpui;

    gpui::actions!(zed, [AliasClash]);
}

#[test]
fn old_namespace_name_builds_the_current_action() {
    let registry = ActionRegistry::default();

    let action = registry.build_action("zed::AliasProbe", None).unwrap();

    assert!(action.partial_eq(&current::AliasProbe));
    assert_eq!(action.name(), "bongos::AliasProbe");
    assert!(
        registry
            .build_action("bongos::AliasProbe", None)
            .unwrap()
            .partial_eq(&current::AliasProbe)
    );
}

#[test]
fn alias_is_not_listed_and_not_deprecated() {
    let registry = ActionRegistry::default();

    assert!(!registry.all_action_names().contains(&"zed::AliasProbe"));
    assert!(
        !registry
            .deprecated_aliases()
            .contains_key("zed::AliasProbe")
    );
    let mut generator = schemars::SchemaGenerator::default();
    assert!(
        registry
            .action_schema_by_name("zed::AliasProbe", &mut generator)
            .is_some()
    );
}

#[test]
fn registered_old_namespace_name_wins_over_the_alias() {
    let registry = ActionRegistry::default();

    let action = registry.build_action("zed::AliasClash", None).unwrap();
    assert!(action.partial_eq(&old::AliasClash));
    assert!(!action.partial_eq(&current::AliasClash));

    assert!(
        registry
            .build_action("zed::NoAction", None)
            .unwrap()
            .partial_eq(&NoAction)
    );
    assert!(
        registry
            .build_action("zed::Unbind", Some(serde_json::json!("editor::NewLine")))
            .unwrap()
            .partial_eq(&Unbind("editor::NewLine".into()))
    );
}

#[test]
fn missing_names_are_not_found_under_the_written_name() {
    let registry = ActionRegistry::default();

    for name in ["zed::NoSuchAction", "bongos::NoSuchAction", "zed::", "zed"] {
        match registry.build_action(name, None) {
            Err(ActionBuildError::NotFound { name: missing }) => assert_eq!(missing, name),
            Err(error) => panic!("{name}: {error}"),
            Ok(action) => panic!("{name} built {}", action.name()),
        }
    }
    // The alias maps only the namespace prefix, never a namespace that merely ends in `zed`.
    assert!(registry.build_action("notzed::AliasProbe", None).is_err());
}

#[test]
fn written_names_refer_to_registered_names() {
    assert!(action_name_refers_to("bongos::Quit", "bongos::Quit"));
    assert!(action_name_refers_to("zed::Quit", "bongos::Quit"));
    assert!(action_name_refers_to("zed::NoAction", "zed::NoAction"));
    assert!(!action_name_refers_to("bongos::Quit", "zed::Quit"));
    assert!(!action_name_refers_to("zed::Quit", "bongos::Hide"));
    assert!(!action_name_refers_to("zed::Quit", "editor::Quit"));
}

#[test]
fn unbind_written_with_the_old_namespace_removes_the_current_binding() {
    let mut keymap = Keymap::default();
    keymap.add_bindings([
        KeyBinding::new("ctrl-a", current::AliasProbe, None),
        KeyBinding::new("ctrl-b", current::AliasProbe, None),
        KeyBinding::new("ctrl-a", Unbind("zed::AliasProbe".into()), None),
    ]);

    let (result, pending) = keymap.bindings_for_input(
        &[Keystroke::parse("ctrl-a").unwrap()],
        &[KeyContext::default()],
    );
    assert!(!pending);
    assert!(result.is_empty(), "{:?}", result.len());

    let (result, _) = keymap.bindings_for_input(
        &[Keystroke::parse("ctrl-b").unwrap()],
        &[KeyContext::default()],
    );
    assert_eq!(result.len(), 1);
    assert!(result[0].action.partial_eq(&current::AliasProbe));
}
