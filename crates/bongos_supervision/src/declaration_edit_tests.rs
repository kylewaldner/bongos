//! `watch: add`, `watch: stop` and the compatibility template.

use bongos_supervision_model::compat::{DECLARATION_FILE, Declaration};
use bongos_supervision_model::watchers;
use tempfile::TempDir;

use crate::declaration_edit::{
    FileEdit, WatcherSource, compatibility_template, compatibility_template_if_missing, watch_add,
    watch_stop, write_into_copy,
};

#[test]
fn watch_add_from_a_builtin_is_disabled_and_parses() {
    let edit = watch_add("my-stall", &WatcherSource::Builtin("stall".into())).unwrap();
    assert_eq!(edit.path, "watchers/my-stall.toml");
    let parsed = watchers::parse(&edit.path, &edit.text).unwrap();
    assert!(!parsed.enabled);
    assert_eq!(parsed.use_builtin.as_deref(), Some("stall"));
    assert!(watch_add("x", &WatcherSource::Builtin("nope".into())).is_err());
    assert!(watch_add("../x", &WatcherSource::Builtin("stall".into())).is_err());
}

#[test]
fn watch_add_from_a_script_names_a_script_under_watchers() {
    let edit = watch_add(
        "mine",
        &WatcherSource::Script("watchers/scripts/mine.py".into()),
    )
    .unwrap();
    let parsed = watchers::parse(&edit.path, &edit.text).unwrap();
    assert!(!parsed.enabled);
    assert_eq!(parsed.program.as_deref(), Some("watchers/scripts/mine.py"));
    assert!(watch_add("mine", &WatcherSource::Script("scripts/mine.py".into())).is_err());
    assert!(watch_add("mine", &WatcherSource::Script("watchers/../x.py".into())).is_err());
}

#[test]
fn watch_stop_turns_the_declaration_off() {
    let own = "enabled = true\nuse = \"stall\"\nwatches = \"run\"\nseverity = \"alert\"\nto = \"healer\"\n";
    let edit = watch_stop("stall", Some(own)).unwrap();
    assert!(edit.text.starts_with("enabled = false\nuse = \"stall\""));
    assert!(!watchers::parse(&edit.path, &edit.text).unwrap().enabled);

    let without = watch_stop("stall", Some("use = \"stall\"\nwatches = \"run\"\n")).unwrap();
    assert!(without.text.starts_with("enabled = false\n"));

    let shipped = watch_stop("heartbeat", None).unwrap();
    assert!(
        !watchers::parse(&shipped.path, &shipped.text)
            .unwrap()
            .enabled
    );
    assert!(watch_stop("not-shipped", None).is_err());
}

#[test]
fn the_compatibility_template_uses_generic_globs_and_parses() {
    let edit = compatibility_template();
    assert_eq!(edit.path, DECLARATION_FILE);
    let declaration = Declaration::parse(&edit.text).unwrap();
    assert_eq!(declaration.live, vec!["workflows/*/prompts/**".to_string()]);
    assert!(declaration.stop_first.is_empty() && declaration.shared.is_empty());
    assert!(compatibility_template_if_missing(None).is_some());
    assert!(compatibility_template_if_missing(Some("live = []")).is_none());
}

#[test]
fn write_into_copy_writes_under_definitions_and_refuses_escapes() {
    let root = TempDir::new().unwrap();
    let edit = compatibility_template();
    write_into_copy(root.path(), &edit).unwrap();
    let written = root.path().join("definitions").join(DECLARATION_FILE);
    assert_eq!(std::fs::read_to_string(written).unwrap(), edit.text);
    let escape = FileEdit {
        path: "../outside.toml".into(),
        text: String::new(),
    };
    assert!(write_into_copy(root.path(), &escape).is_err());
}
