use std::collections::BTreeMap;

use bongos_project_repo::OwnedTreeFiles;
use bongos_project_repo_model::FileChange;
use gpui::{BorrowAppContext as _, TestAppContext};
use settings::SettingsStore;

use crate::heal::heal_tiers::{FilesTree, HealTiers, heal_tier_problems};

const TABLE: &str = "routing/routing.toml";

const ROUTING: &str = r#"
[tiers.light]
runner = "claude"
model = ""

[tiers.standard]
runner = "claude"
model = ""
"#;

/// The files of a test tree, relative to `definitions/`, read through the real [`FilesTree`].
#[derive(Default)]
struct MapTree(BTreeMap<String, String>);

impl MapTree {
    fn with(mut self, path: &str, text: &str) -> Self {
        self.0.insert(path.to_string(), text.to_string());
        self
    }

    /// The tree's files as a landing check holds them.
    fn files(&self) -> OwnedTreeFiles {
        OwnedTreeFiles::from_files(
            self.0
                .iter()
                .map(|(path, text)| (path.clone(), text.as_bytes().to_vec())),
        )
    }
}

fn tier_problems(
    tree: &MapTree,
    files: &[(String, FileChange)],
    table: &str,
    enabled: bool,
) -> Vec<String> {
    let owned = tree.files();
    let view = owned.view();
    heal_tier_problems(&FilesTree(&view), files, table, enabled)
}

fn definition(tier: &str) -> String {
    format!(
        "schema = 1\nname = \"build\"\nstart = \"only\"\n\n[heal]\nenabled = true\n\n[heal.review]\ntier = \"{tier}\"\n\n[nodes.only]\nkind = \"program\"\nuse = \"wait\"\nroutes = [{{ to = \"done\" }}]\n\n[ends.done]\nkind = \"success\"\n"
    )
}

fn changed(paths: &[&str]) -> Vec<(String, FileChange)> {
    paths
        .iter()
        .map(|path| (path.to_string(), FileChange::Modified))
        .collect()
}

fn problems(tree: &MapTree, paths: &[&str], enabled: bool) -> Vec<String> {
    tier_problems(tree, &changed(paths), TABLE, enabled)
}

#[test]
fn a_definition_review_tier_the_table_lacks_fails() {
    let tree = MapTree::default()
        .with(TABLE, ROUTING)
        .with("workflows/build/workflow.toml", &definition("heavy"));
    assert_eq!(
        problems(&tree, &["workflows/build/workflow.toml"], true),
        vec!["heal tier heavy is not in routing/routing.toml".to_string()]
    );
}

#[test]
fn a_declared_tier_passes() {
    let tree = MapTree::default()
        .with(TABLE, ROUTING)
        .with("workflows/build/workflow.toml", &definition("standard"))
        .with(
            "project.toml",
            "[heal]\nenabled = true\ntriage_tier = \"light\"\nfix_tier = \"standard\"\n\n[heal.review]\ntier = \"light\"\n",
        );
    assert!(
        problems(
            &tree,
            &["workflows/build/workflow.toml", "project.toml"],
            true
        )
        .is_empty()
    );
}

#[test]
fn the_declared_tier_fixture_is_valid_toml_and_is_read() {
    let valid = "[heal]\nenabled = true\ntriage_tier = \"light\"\nfix_tier = \"standard\"\n\n[heal.review]\ntier = \"light\"\n";
    assert!(valid.parse::<toml::Table>().is_ok());
    let tree = MapTree::default().with(TABLE, ROUTING);
    for (key, line) in [
        (
            "triage",
            "triage_tier = \"nope\"\nfix_tier = \"standard\"\n\n[heal.review]\ntier = \"light\"\n",
        ),
        (
            "fix",
            "triage_tier = \"light\"\nfix_tier = \"nope\"\n\n[heal.review]\ntier = \"light\"\n",
        ),
        (
            "review",
            "triage_tier = \"light\"\nfix_tier = \"standard\"\n\n[heal.review]\ntier = \"nope\"\n",
        ),
    ] {
        let tree = MapTree(tree.0.clone())
            .with("project.toml", &format!("[heal]\nenabled = true\n{line}"));
        assert_eq!(
            problems(&tree, &["project.toml"], true),
            vec!["heal tier nope is not in routing/routing.toml".to_string()],
            "{key}"
        );
    }
}

#[test]
fn a_project_review_tier_the_table_lacks_fails() {
    let tree = MapTree::default().with(TABLE, ROUTING).with(
        "project.toml",
        "[heal]\ntriage_tier = \"light\"\n\n[heal.review]\ntier = \"undeclared\"\n",
    );
    assert_eq!(
        problems(&tree, &["project.toml"], true),
        vec!["heal tier undeclared is not in routing/routing.toml".to_string()]
    );
}

#[test]
fn a_declared_per_workflow_tier_passes_and_each_workflow_is_checked_alone() {
    let declared = MapTree::default().with(TABLE, ROUTING).with(
        "project.toml",
        "[heal.workflow.build]\nfix_tier = \"standard\"\n[heal.workflow.other]\ntriage_tier = \"light\"\n",
    );
    assert!(problems(&declared, &["project.toml"], true).is_empty());
    let other_bad = MapTree::default().with(TABLE, ROUTING).with(
        "project.toml",
        "[heal.workflow.build]\nfix_tier = \"standard\"\n[heal.workflow.other]\ntriage_tier = \"tiny\"\n",
    );
    assert_eq!(
        problems(&other_bad, &["project.toml"], true),
        vec!["heal tier tiny is not in routing/routing.toml".to_string()]
    );
}

#[test]
fn the_check_is_named_and_runs_in_the_queue() {
    use bongos_project_repo::{CheckPhase, LandingCheck as _};
    let check = HealTiers::new();
    assert_eq!(check.name(), crate::heal::heal_tiers::HEAL_TIERS_CHECK);
    assert!(matches!(check.phase(), CheckPhase::InQueue));
}

#[test]
fn a_project_heal_tier_the_table_lacks_fails() {
    let tree = MapTree::default()
        .with(TABLE, ROUTING)
        .with("project.toml", "[heal]\ntriage_tier = \"tiny\"\n");
    assert_eq!(
        problems(&tree, &["project.toml"], true),
        vec!["heal tier tiny is not in routing/routing.toml".to_string()]
    );
}

#[test]
fn a_per_workflow_heal_tier_the_table_lacks_fails() {
    let tree = MapTree::default().with(TABLE, ROUTING).with(
        "project.toml",
        "[heal.workflow.build]\nfix_tier = \"huge\"\n[heal.workflow.build.review]\ntier = \"giant\"\n[heal.workflow.other]\ntriage_tier = \"light\"\n",
    );
    assert_eq!(
        problems(&tree, &["project.toml"], true),
        vec![
            "heal tier huge is not in routing/routing.toml".to_string(),
            "heal tier giant is not in routing/routing.toml".to_string(),
        ]
    );
}

#[test]
fn a_change_to_the_table_checks_every_definition() {
    let tree = MapTree::default()
        .with(TABLE, ROUTING)
        .with("workflows/build/workflow.toml", &definition("gone"));
    assert_eq!(problems(&tree, &[TABLE], true).len(), 1);
}

#[test]
fn no_table_at_the_path_passes() {
    let tree = MapTree::default().with("project.toml", "[heal]\ntriage_tier = \"tiny\"\n");
    assert!(problems(&tree, &["project.toml"], true).is_empty());
}

#[test]
fn any_change_passes_while_supervision_is_off() {
    let tree = MapTree::default()
        .with(TABLE, ROUTING)
        .with("project.toml", "[heal]\ntriage_tier = \"tiny\"\n");
    assert!(problems(&tree, &["project.toml"], false).is_empty());
}

#[test]
fn the_table_path_set_at_run_time_is_the_one_read_next() {
    let check = HealTiers::new();
    assert_eq!(check.table(), TABLE);
    check.set_table("other/table.toml");
    check.set_enabled(true);
    let tree = MapTree::default()
        .with("other/table.toml", ROUTING)
        .with("project.toml", "[heal]\ntriage_tier = \"tiny\"\n");
    assert_eq!(
        tier_problems(
            &tree,
            &changed(&["project.toml"]),
            &check.table(),
            check.enabled()
        ),
        vec!["heal tier tiny is not in other/table.toml".to_string()]
    );
}

#[gpui::test]
fn the_settings_observer_updates_the_shared_values(cx: &mut TestAppContext) {
    let check = cx.update(|cx| {
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        crate::install(cx)
    });
    assert!(check.enabled());
    assert_eq!(check.table(), TABLE);
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.supervision.get_or_insert_default().enabled = Some(false);
                content
                    .unattended_runs
                    .get_or_insert_default()
                    .routing
                    .get_or_insert_default()
                    .table = Some("tiers.toml".to_string());
            });
        });
    });
    assert!(!check.enabled());
    assert_eq!(check.table(), "tiers.toml");
}

#[gpui::test]
fn the_default_settings_turn_supervision_on_and_healing_off(cx: &mut TestAppContext) {
    use settings::Settings as _;

    cx.update(|cx| {
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        crate::init(cx);
        let settings = crate::SupervisionSettings::get_global(cx);
        assert!(settings.enabled);
        assert!(!settings.heal.overrun_cancel);
        assert!(!settings.heal.enabled);
        assert_eq!(settings.heal.max_per_job, 3);
        assert_eq!(settings.heal.notes_path, "healing/{workflow}.md");
        assert_eq!(settings.watch.disk_floor.min_bytes, 5_368_709_120);
        assert_eq!(
            settings.watch.wake,
            crate::supervision_settings::Wake::Alerts
        );
        assert_eq!(settings.roll.canary_jobs, 1);
    });
}

#[gpui::test]
fn the_model_thresholds_default_to_the_settings_defaults(cx: &mut TestAppContext) {
    use bongos_supervision_model::pass::Thresholds;
    use settings::Settings as _;

    cx.update(|cx| {
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        crate::init(cx);
        let watch = &crate::SupervisionSettings::get_global(cx).watch;
        let th = Thresholds::default();
        assert_eq!(th.interval_seconds, watch.interval.as_secs());
        assert_eq!(th.stall_minutes, watch.stall_minutes);
        assert_eq!(th.heartbeat_minutes, watch.heartbeat_minutes);
        assert_eq!(th.repeat_minutes, watch.repeat_minutes);
        assert_eq!(th.debounce_seconds, watch.debounce.as_secs());
        assert_eq!(th.linger_minutes, watch.linger_minutes);
        assert_eq!(th.starved_minutes, watch.starved_minutes);
        assert_eq!(watch.starved_minutes, 60);
        assert_eq!(th.disk_min_bytes, watch.disk_floor.min_bytes);
        assert_eq!(th.disk_min_percent, u64::from(watch.disk_floor.min_percent));
        assert_eq!(th.disk_rearm_percent, u64::from(watch.disk_rearm_percent));
        assert_eq!(th.overrun_cold_minutes, watch.overrun_cold_minutes);
        assert_eq!(th.overrun_extend_factor, watch.overrun_extend_factor);
        assert_eq!(th.overrun_wait_extra, watch.overrun_wait_extra);
        assert_eq!(th.overrun_silence_minutes, watch.overrun_silence_minutes);
        assert_eq!(th.overrun_stale_minutes, watch.overrun_stale_minutes);
        assert_eq!(
            th.overrun_limit_guard_minutes,
            watch.overrun_limit_guard_minutes
        );
    });
}

#[test]
fn the_rule_set_judges_the_heal_tiers_of_a_tree_as_heal_tiers_does() {
    use bongos_project_repo::{CheckSettings, DefinitionRuleSet, OwnedTreeFiles, RuleContext};

    let files = OwnedTreeFiles::from_files(
        [
            (
                "project.toml",
                "schema = 1\nid = \"project-1\"\ntitle = \"Invoicing\"\n",
            ),
            (TABLE, ROUTING),
            ("workflows/build/workflow.toml", &definition("heavy")),
        ]
        .map(|(path, text)| (path.to_string(), text.as_bytes().to_vec())),
    );
    let tree = MapTree::default()
        .with(TABLE, ROUTING)
        .with("workflows/build/workflow.toml", &definition("heavy"));
    let landing = problems(&tree, &["workflows/build/workflow.toml"], true);
    assert_eq!(landing.len(), 1);

    let mut on = DefinitionRuleSet::default();
    crate::contribute(
        &mut on,
        &RuleContext::new(CheckSettings::empty().with("supervision.enabled", true.into())),
    );
    let found = on.tree_diagnostics(&files.view());
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].rule, crate::heal::heal_tiers::HEAL_TIERS_CHECK);
    assert_eq!(found[0].to_problem().reason, landing[0]);
    assert!(found[0].machine.is_none());

    // Supervision off in the settings: the check judges nothing, whatever the tree holds.
    let mut off = DefinitionRuleSet::default();
    crate::contribute(&mut off, &RuleContext::new(CheckSettings::empty()));
    assert!(off.tree_diagnostics(&files.view()).is_empty());

    // The table's path is the setting's.
    let mut moved = DefinitionRuleSet::default();
    crate::contribute(
        &mut moved,
        &RuleContext::new(
            CheckSettings::empty()
                .with("supervision.enabled", true.into())
                .with("unattended_runs.routing.table", "other/table.toml".into()),
        ),
    );
    assert!(moved.tree_diagnostics(&files.view()).is_empty());
}

/// What the `heal-tiers` tree check prints for tiers of the project file and of a definition.
#[test]
fn the_heal_tiers_tree_check_prints_the_text_it_always_did() {
    use bongos_project_repo::{CheckSettings, DefinitionRuleSet, OwnedTreeFiles, RuleContext};

    let project = "schema = 1\nid = \"project-1\"\ntitle = \"Invoicing\"\n[heal]\ntriage_tier = \"zzz\"\nfix_tier = \"light\"\n[heal.workflow.build]\nfix_tier = \"qqq\"\n";
    let files = OwnedTreeFiles::from_files(
        [
            ("project.toml", project),
            (TABLE, ROUTING),
            ("workflows/build/workflow.toml", &definition("heavy")),
        ]
        .map(|(path, text)| (path.to_string(), text.as_bytes().to_vec())),
    );
    let mut on = DefinitionRuleSet::default();
    crate::contribute(
        &mut on,
        &RuleContext::new(CheckSettings::empty().with("supervision.enabled", true.into())),
    );
    let printed: Vec<String> = on
        .tree_diagnostics(&files.view())
        .iter()
        .map(|found| {
            let problem = found.to_problem();
            format!(
                "{}|{}|{}|{}",
                found.rule,
                problem.path,
                problem.reason,
                found.machine.is_some()
            )
        })
        .collect();
    assert_eq!(
        printed,
        [
            "heal-tiers||heal tier zzz is not in routing/routing.toml|false",
            "heal-tiers||heal tier qqq is not in routing/routing.toml|false",
            "heal-tiers||heal tier heavy is not in routing/routing.toml|false",
        ]
    );
}
