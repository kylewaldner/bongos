use std::sync::Arc;

use bongos_project_repo_model::{Author, ChangeMeta};
use bongos_workflow_model::{LayerDirs, NamedHook};
use futures::channel::oneshot;
use futures::executor::block_on;
use gpui::{BorrowAppContext as _, TestAppContext};
use serde_json::{Value, json};
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;

use crate::check_fakes::FakeCheck;
use crate::test_support::{add_task, fixture_project, land_as, new_copy, start};
use crate::{
    CheckPhase, CheckSettings, Contributor, DefinitionFolders, DefinitionRuleSet, InstalledRules,
    LEGACY_CONTRIBUTOR, LandMode, LandRequest, LandingChecks, LandingResult, OpenProject,
    ProjectRepositorySettings, RuleContext, install_contributor, installed_rules,
};

fn pools_hook(set: &mut DefinitionRuleSet, context: &RuleContext) {
    if context.settings().bool_at("pools.enabled", false) {
        set.add_hook(NamedHook::new("pools-on", |_, _| Vec::new()));
    }
}

fn notes_folder(set: &mut DefinitionRuleSet, _: &RuleContext) {
    set.add_folder("notes", |_, _| Vec::new());
}

fn other_notes_folder(set: &mut DefinitionRuleSet, _: &RuleContext) {
    set.add_folder("other-notes", |_, _| Vec::new());
}

/// Adds a folder per open project, and one per workflow layer set.
fn from_facts(set: &mut DefinitionRuleSet, context: &RuleContext) {
    if let Some(open) = context.open_projects() {
        for project in open() {
            set.add_folder(&format!("open-{}", project.id), |_, _| Vec::new());
        }
    }
    if context.workflow_layers().is_some() {
        set.add_check_name("layers");
    }
}

const POOLS: Contributor = Contributor {
    name: "pools",
    contribute: pools_hook,
};

const NOTES: Contributor = Contributor {
    name: "notes",
    contribute: notes_folder,
};

fn hook_names(set: &DefinitionRuleSet) -> Vec<&'static str> {
    set.hooks().iter().map(|hook| hook.name).collect()
}

fn empty_snapshot() -> crate::RuleSetSnapshot {
    DefinitionRuleSet::default().snapshot()
}

#[test]
fn no_contributor_gives_an_empty_set() {
    let rules = InstalledRules::default();
    assert_eq!(rules.contributor_names().count(), 0);
    assert_eq!(rules.set().snapshot(), empty_snapshot());
    assert_eq!(rules.settings(), &CheckSettings::shipped());
}

#[gpui::test]
fn installed_rules_without_the_global_is_an_empty_set(cx: &mut TestAppContext) {
    cx.update(|cx| {
        assert_eq!(installed_rules(cx).snapshot(), empty_snapshot());
        assert!(!cx.has_global::<InstalledRules>());
    });
}

/// A build reads only its context: with no app, no settings store, no facts and no keys it
/// gives the same set every time.
#[test]
fn a_build_over_an_empty_context_reads_nothing_else() {
    let mut rules = InstalledRules::new(CheckSettings::empty());
    rules.install(POOLS);
    rules.install(NOTES);
    rules.install(Contributor {
        name: "facts",
        contribute: from_facts,
    });
    let built = rules.build();
    assert_eq!(built, rules.build());
    assert_eq!(*rules.set(), built);
    assert_eq!(built.context(), &RuleContext::default());
    assert!(hook_names(&built).is_empty(), "pools are off with no keys");
    assert_eq!(built.folder_names().collect::<Vec<_>>(), ["notes"]);
    assert!(!built.has_check("layers"));
}

#[test]
fn a_contributor_of_a_known_name_is_replaced_in_place() {
    let mut rules = InstalledRules::new(CheckSettings::empty());
    rules.install(NOTES);
    rules.install(POOLS);
    rules.install(Contributor {
        name: "notes",
        contribute: other_notes_folder,
    });
    assert_eq!(
        rules.contributor_names().collect::<Vec<_>>(),
        ["notes", "pools"]
    );
    assert_eq!(
        rules.set().folder_names().collect::<Vec<_>>(),
        ["other-notes"]
    );
}

#[test]
fn a_fact_set_rebuilds_the_set() {
    let mut rules = InstalledRules::new(CheckSettings::empty());
    rules.install(Contributor {
        name: "facts",
        contribute: from_facts,
    });
    let before = rules.set();
    rules.set_open_projects(Arc::new(|| {
        vec![OpenProject {
            id: "p1".to_string(),
            title: "One".to_string(),
        }]
    }));
    rules.set_workflow_layers(LayerDirs::default());
    let after = rules.set();
    assert!(!Arc::ptr_eq(&before, &after));
    assert!(after.has_folder("open-p1"));
    assert!(after.has_check("layers"));
    assert!(after.context().open_projects().is_some());
    assert_eq!(
        after.context().workflow_layers(),
        Some(&LayerDirs::default())
    );
    // The set it replaced is whole.
    assert_eq!(before.folder_names().count(), 0);
}

#[test]
fn a_rebuild_with_settings_that_failed_keeps_the_last_settings_and_set() {
    let on = CheckSettings::empty().with("pools.enabled", json!(true));
    let mut rules = InstalledRules::new(on.clone());
    rules.install(POOLS);
    let before = rules.set();
    assert_eq!(hook_names(&before), ["pools-on"]);

    assert!(!rules.rebuild_with(Err(anyhow::anyhow!("the merged settings do not serialize"))));
    assert_eq!(rules.settings(), &on);
    assert!(Arc::ptr_eq(&before, &rules.set()));

    // The same settings again build nothing either.
    assert!(!rules.rebuild_with(Ok(on)));
    assert!(Arc::ptr_eq(&before, &rules.set()));

    let off = CheckSettings::empty().with("pools.enabled", json!(false));
    assert!(rules.rebuild_with(Ok(off.clone())));
    assert_eq!(rules.settings(), &off);
    assert!(hook_names(&rules.set()).is_empty());
    assert_eq!(
        hook_names(&before),
        ["pools-on"],
        "a held set never changes"
    );
}

#[gpui::test]
fn the_registration_functions_fill_the_legacy_contributor(cx: &mut TestAppContext) {
    cx.update(|cx| {
        install_contributor(NOTES, cx);
        DefinitionFolders::register("legacy-folder", |_, _| Vec::new(), cx);
        DefinitionFolders::register_named_hook(
            NamedHook::new("legacy-hook", |_, _| Vec::new()),
            cx,
        );
        install_contributor(POOLS, cx);
        let installed = cx.global::<InstalledRules>();
        assert_eq!(
            installed.contributor_names().collect::<Vec<_>>(),
            ["notes", LEGACY_CONTRIBUTOR, "pools"]
        );
        let set = installed_rules(cx);
        assert_eq!(
            set.folder_names().collect::<Vec<_>>(),
            ["notes", "legacy-folder"]
        );
        assert!(hook_names(&set).contains(&"legacy-hook"));
        // What the registry holds is in the installed set, by name.
        let registered = crate::registered_checks(cx).definition_rule_set();
        assert!(registered.has_folder("legacy-folder"));
        assert!(!registered.has_folder("notes"));
    });
}

fn user_settings(json: &str, cx: &mut gpui::App) {
    cx.update_global::<SettingsStore, _>(|store, cx| {
        store
            .set_user_settings(json, cx)
            .result()
            .expect("the user settings parse");
    });
}

fn init_with_store(cx: &mut gpui::App) {
    let store = SettingsStore::test(cx);
    cx.set_global(store);
    crate::init(cx);
}

#[gpui::test]
fn a_settings_change_rebuilds_the_installed_rules(cx: &mut TestAppContext) {
    cx.update(|cx| {
        init_with_store(cx);
        install_contributor(POOLS, cx);
        user_settings(r#"{"pools": {"enabled": true}}"#, cx);
    });
    let on = cx.update(|cx| installed_rules(cx));
    assert_eq!(hook_names(&on), ["pools-on"]);
    // Turning pools off builds a set without the hook; the same settings again build nothing.
    cx.update(|cx| user_settings(r#"{"pools": {"enabled": false}}"#, cx));
    let off = cx.update(|cx| installed_rules(cx));
    assert!(hook_names(&off).is_empty());
    cx.update(|cx| user_settings(r#"{"pools": {"enabled": false}}"#, cx));
    assert!(Arc::ptr_eq(&off, &cx.update(|cx| installed_rules(cx))));
    cx.update(|cx| {
        assert_eq!(
            cx.global::<InstalledRules>().settings(),
            &CheckSettings::live(cx)
        )
    });
}

/// Every key a contributor reads has, in the live settings, the value its typed setting reads
/// from the store.
#[gpui::test]
fn the_live_settings_hold_each_typed_key(cx: &mut TestAppContext) {
    cx.update(|cx| {
        init_with_store(cx);
        user_settings(
            r#"{
                "pools": {"enabled": false},
                "graph_edits": {"enabled": false},
                "project_profile": {"enabled": false},
                "supervision": {"enabled": false},
                "project_repository": {
                    "squash": false,
                    "branch_prefix": "mine/",
                    "text_file_limit_bytes": 7,
                    "secret_patterns": ["only-this"]
                },
                "workflows": {"enabled": false, "max_concurrent_runs": 9, "fan_beside": true}
            }"#,
            cx,
        );
        let live = CheckSettings::live(cx);
        let merged = cx.global::<SettingsStore>().merged_settings().clone();
        let typed = |value: Option<Value>| value.expect("the store holds the section");
        let pools = typed(merged.pools.map(|pools| json!({"enabled": pools.enabled})));
        let graph = typed(
            merged
                .graph_edits
                .map(|edits| json!({"enabled": edits.enabled})),
        );
        let profile = typed(
            merged
                .project_profile
                .map(|profile| json!({"enabled": profile.enabled})),
        );
        let supervision = typed(
            merged
                .supervision
                .map(|supervision| json!({"enabled": supervision.enabled})),
        );
        for (key, section) in [
            ("pools.enabled", &pools),
            ("graph_edits.enabled", &graph),
            ("project_profile.enabled", &profile),
            ("supervision.enabled", &supervision),
        ] {
            assert_eq!(live.value_at(key), section.get("enabled"), "{key}");
            assert_eq!(live.bool_at(key, true), false, "{key}");
        }
        // Every key of the two sections the store holds, leaf by leaf.
        let sections = [
            (
                "project_repository",
                serde_json::to_value(merged.project_repository).unwrap(),
            ),
            ("workflows", serde_json::to_value(merged.workflows).unwrap()),
        ];
        for (name, section) in &sections {
            let mut leaves = Vec::new();
            leaves_of(name, section, &mut leaves);
            assert!(leaves.len() > 3, "{name}: {leaves:?}");
            for (key, value) in leaves {
                assert_eq!(live.value_at(&key), Some(&value), "{key}");
            }
        }
        let repository = ProjectRepositorySettings::get_global(cx);
        assert!(!repository.squash);
        assert_eq!(
            live.bool_at("project_repository.squash", true),
            repository.squash
        );
        assert_eq!(
            live.str_at("project_repository.branch_prefix"),
            Some(repository.branch_prefix.as_str())
        );
        assert_eq!(
            live.u64_at("project_repository.text_file_limit_bytes", 0),
            repository.text_file_limit_bytes
        );
        assert_eq!(
            live.value_at("project_repository.secret_patterns"),
            Some(&json!(repository.secret_patterns))
        );
        assert_eq!(live.u64_at("workflows.max_concurrent_runs", 0), 9);
        assert!(!live.bool_at("workflows.enabled", true));
        assert!(live.bool_at("workflows.fan_beside", false));
    });
}

/// The non-null leaves of `value`, each under its dotted key below `prefix`.
fn leaves_of(prefix: &str, value: &Value, leaves: &mut Vec<(String, Value)>) {
    match value {
        Value::Object(map) => {
            for (key, value) in map {
                leaves_of(&format!("{prefix}.{key}"), value, leaves);
            }
        }
        Value::Null => {}
        other => leaves.push((prefix.to_string(), other.clone())),
    }
}

fn check_only() -> LandRequest {
    LandRequest {
        meta: ChangeMeta::new("check", Author::agent("chat 1")),
        mode: LandMode::CheckOnly,
    }
}

fn address(set: &Arc<DefinitionRuleSet>) -> usize {
    Arc::as_ptr(set) as usize
}

/// A settings change while a landing's check waits leaves that landing on the rules it started
/// with; the next landing reads the new ones.
#[gpui::test]
fn a_landing_keeps_the_rules_it_started_with(cx: &mut TestAppContext) {
    let gated = Arc::new(FakeCheck::new("gated", CheckPhase::BeforeQueue));
    let (started_tx, started_rx) = oneshot::channel();
    let (release_tx, release_rx) = oneshot::channel();
    *gated.gate.lock() = Some((started_tx, release_rx));
    cx.update(|cx| {
        init_with_store(cx);
        install_contributor(POOLS, cx);
        user_settings(r#"{"pools": {"enabled": true}}"#, cx);
        LandingChecks::register(gated.clone(), cx);
    });
    let root = TempDir::new().unwrap();
    let repo = fixture_project(&root);
    let old = cx.update(|cx| {
        repo.use_registered_checks(cx);
        installed_rules(cx)
    });
    assert_eq!(hook_names(&old), ["pools-on"]);
    let author = Author::agent("chat 1");
    let first = new_copy(&repo, "amber-otter-0001", &author);
    let second = new_copy(&repo, "calm-heron-0002", &author);
    add_task(&first, "alpha", "a1");
    add_task(&second, "beta", "b1");

    let checking = land_as(&repo, &first.change_id, check_only(), start());
    let change_settings = async {
        started_rx.await.unwrap();
        cx.update(|cx| user_settings(r#"{"pools": {"enabled": false}}"#, cx));
        let new = cx.update(|cx| installed_rules(cx));
        release_tx.send(()).unwrap();
        new
    };
    let (checked, new) = block_on(async { futures::join!(checking, change_settings) });
    assert!(
        matches!(checked.unwrap(), LandingResult::Checked { .. }),
        "the first landing finishes"
    );
    assert!(!Arc::ptr_eq(&old, &new));
    assert!(hook_names(&new).is_empty());
    let during = gated.seen.lock().clone();
    assert!(!during.is_empty());
    assert!(
        during.iter().all(|seen| seen.rules == address(&old)),
        "every check of the first landing read the old rules"
    );

    let next = cx.update(|cx| {
        repo.use_registered_checks(cx);
        installed_rules(cx)
    });
    assert!(Arc::ptr_eq(&next, &new));
    let checked = block_on(land_as(&repo, &second.change_id, check_only(), start())).unwrap();
    assert!(
        matches!(checked, LandingResult::Checked { .. }),
        "{checked:?}"
    );
    let seen = gated.seen.lock().clone();
    assert!(seen.len() > during.len());
    assert!(
        seen[during.len()..]
            .iter()
            .all(|seen| seen.rules == address(&new)),
        "the next landing read the new rules"
    );
    // The old set is still whole while held.
    assert_eq!(hook_names(&old), ["pools-on"]);
}
