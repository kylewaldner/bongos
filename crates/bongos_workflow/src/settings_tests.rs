//! Tests of the `workflows` settings: the shipped defaults, the user overrides and the validation
//! context they give.

use bongos_unattended_model::stop_list::{self, StopList};
use bongos_workflow_model::Ceilings;
use bongos_workflow_model::unsandboxed::Mode;
use gpui::{App, TestAppContext};
use settings::{Settings, SettingsStore};
use std::path::PathBuf;

use crate::WorkflowsSettings;

/// The settings read from the shipped defaults under `user` (the text of a user settings file).
fn read(user: &str, cx: &mut App) -> WorkflowsSettings {
    release_channel::init(semver::Version::new(0, 0, 0), cx);
    let mut store = SettingsStore::new(cx, &settings::default_settings());
    store.set_user_settings(user, cx).unwrap();
    WorkflowsSettings::from_settings(store.merged_settings())
}

fn workflows(body: &str) -> String {
    format!(r#"{{ "workflows": {{ {body} }} }}"#)
}

#[gpui::test]
fn defaults_are_the_documented_values(cx: &mut TestAppContext) {
    let settings = cx.update(|cx| read("{}", cx));
    assert!(settings.enabled);
    assert!(settings.project_writes);
    assert!(settings.records);
    assert_eq!(settings.limits.run_max_cost_usd, None);
    assert_eq!(settings.limits.loop_bound, 5);
    assert_eq!(settings.definitions_dir, None);
    assert!(settings.mcp_exclude.is_empty());
    assert_eq!(settings.agents.max_turns, 40);
    assert_eq!(settings.agents.max_cost_usd, 5.0);
    assert_eq!(settings.agents.max_minutes, 30);
    assert_eq!(settings.agents.model, "sonnet");
    assert!(settings.programs.allow_network);
    assert_eq!(settings.programs.unsandboxed, Mode::Ask);
    assert_eq!(settings.ceilings, Ceilings::default());
    assert!(!settings.agent_confinement.agent_steps);
    assert_eq!(settings.agent_confinement.claude_state_paths, ["~/.claude"]);
    assert_eq!(settings, WorkflowsSettings::default());
}

#[gpui::test]
fn project_writes_is_on_unless_the_user_turns_it_off(cx: &mut TestAppContext) {
    let off = cx.update(|cx| read(&workflows(r#""project_writes": false"#), cx));
    assert!(!off.project_writes);
    let on = cx.update(|cx| read(&workflows(r#""project_writes": true"#), cx));
    assert!(on.project_writes);
}

#[gpui::test]
fn branch_files_is_on_unless_the_user_turns_it_off(cx: &mut TestAppContext) {
    let default = cx.update(|cx| read("{}", cx));
    assert!(default.branch_files);
    assert!(default.validation_context_with(None).branch_files);
    let off = cx.update(|cx| read(&workflows(r#""branch_files": false"#), cx));
    assert!(!off.branch_files);
    assert!(!off.validation_context_with(None).branch_files);
}

#[gpui::test]
fn scoped_tokens_is_on_unless_the_user_turns_it_off(cx: &mut TestAppContext) {
    let default = cx.update(|cx| read("{}", cx));
    assert!(default.scoped_tokens);
    let off = cx.update(|cx| read(&workflows(r#""scoped_tokens": false"#), cx));
    assert!(!off.scoped_tokens);
}

#[gpui::test]
fn records_is_on_unless_the_user_turns_it_off(cx: &mut TestAppContext) {
    let default = cx.update(|cx| read("{}", cx));
    assert!(default.records);
    let off = cx.update(|cx| read(&workflows(r#""records": false"#), cx));
    assert!(!off.records);
}

#[gpui::test]
fn run_cost_cap_reads_a_positive_number_and_nothing_else(cx: &mut TestAppContext) {
    let capped = cx.update(|cx| read(&workflows(r#""run_max_cost_usd": 5.0"#), cx));
    assert_eq!(capped.limits.run_max_cost_usd, Some(5.0));
    let zero = cx.update(|cx| read(&workflows(r#""run_max_cost_usd": 0"#), cx));
    assert_eq!(zero.limits.run_max_cost_usd, None);
    let negative = cx.update(|cx| read(&workflows(r#""run_max_cost_usd": -3"#), cx));
    assert_eq!(negative.limits.run_max_cost_usd, None);
    let null = cx.update(|cx| read(&workflows(r#""run_max_cost_usd": null"#), cx));
    assert_eq!(null.limits.run_max_cost_usd, None);
}

#[gpui::test]
fn a_user_value_overrides_each_key(cx: &mut TestAppContext) {
    let user = workflows(
        r#"
        "loop_bound": 9,
        "definitions_dir": "/srv/flows",
        "mcp_exclude": ["slack", "jira"],
        "agents": {
            "max_turns": 10,
            "max_cost_usd": 1.5,
            "max_minutes": 7,
            "claude": { "model": "opus" }
        },
        "ceilings": {
            "max_turns": 11,
            "max_cost_usd": 12.5,
            "max_minutes": 13,
            "max_passes": 14,
            "retries": 15,
            "program_max_minutes": 16,
            "allow_bypass_permissions": true
        },
        "programs": { "allow_network": false }
        "#,
    );
    let settings = cx.update(|cx| read(&user, cx));
    assert_eq!(settings.limits.loop_bound, 9);
    assert_eq!(settings.definitions_dir, Some(PathBuf::from("/srv/flows")));
    assert_eq!(settings.mcp_exclude, ["slack", "jira"]);
    assert_eq!(settings.agents.max_turns, 10);
    assert_eq!(settings.agents.max_cost_usd, 1.5);
    assert_eq!(settings.agents.max_minutes, 7);
    assert_eq!(settings.agents.model, "opus");
    assert!(!settings.programs.allow_network);
    assert_eq!(
        settings.ceilings,
        Ceilings {
            max_turns: 11,
            max_cost_usd: 12.5,
            max_minutes: 13,
            max_passes: 14,
            retries: 15,
            program_max_minutes: 16,
            spread_max_minutes: 360,
            allow_bypass_permissions: true,
        }
    );
}

#[gpui::test]
fn a_partial_user_value_keeps_the_other_defaults(cx: &mut TestAppContext) {
    let settings = cx.update(|cx| read(&workflows(r#""ceilings": { "max_turns": 50 }"#), cx));
    assert_eq!(settings.ceilings.max_turns, 50);
    assert_eq!(settings.ceilings.max_cost_usd, 25.0);
    assert_eq!(settings.ceilings.retries, 5);
}

#[gpui::test]
fn the_validation_context_carries_the_ceilings_and_allow_network(cx: &mut TestAppContext) {
    let user = workflows(
        r#""fan_out_width": 4,
        "ceilings": { "max_passes": 3 },
        "programs": { "allow_network": false }"#,
    );
    let settings = cx.update(|cx| read(&user, cx));
    let context = settings.validation_context(&crate::extensions::EngineWiring::new());
    assert_eq!(context.ceilings.max_passes, 3);
    assert_eq!(context.ceilings, settings.ceilings);
    assert!(!context.allow_network);
    assert_eq!(context.fan_out_width, 4);

    let default =
        WorkflowsSettings::default().validation_context(&crate::extensions::EngineWiring::new());
    assert_eq!(default.ceilings, Ceilings::default());
    assert!(default.allow_network);
}

#[gpui::test]
fn the_validation_context_carries_spread_kinds_and_the_spread_ceiling(cx: &mut TestAppContext) {
    let user = r#"{
        "github_lanes": { "fan_out_checks": false },
        "workflows": { "ceilings": { "spread_max_minutes": 77 } }
    }"#;
    let settings = cx.update(|cx| read(user, cx));
    assert!(!settings.fan_out_checks);
    let context = settings.validation_context_with(None);
    assert!(!context.spread_kinds);
    assert_eq!(context.ceilings.spread_max_minutes, 77);

    let default = cx.update(|cx| read("{}", cx));
    assert!(default.fan_out_checks);
    assert!(WorkflowsSettings::default().fan_out_checks);
    let context = default.validation_context_with(None);
    assert!(context.spread_kinds);
    assert_eq!(context.ceilings.spread_max_minutes, 360);
}

#[test]
fn the_validation_context_with_carries_the_spread_limit_and_nothing_else() {
    use bongos_workflow_model::{SpreadLimit, ValidationContext};
    let settings = WorkflowsSettings::default();
    let limit = SpreadLimit {
        max_branches: 4,
        setting: "caps.fan_out".to_string(),
        work_minutes: None,
    };
    let with = settings.validation_context_with(Some(limit.clone()));
    assert_eq!(with.spread_limit, Some(limit));
    let without = settings.validation_context_with(None);
    assert_eq!(without.spread_limit, None);
    assert_eq!(without.ceilings, settings.ceilings);
    assert_eq!(without.fan_out_width, settings.limits.fan_out_width);
    assert_eq!(without.loop_bound, Some(settings.limits.loop_bound));
    assert_eq!(without.allow_network, settings.programs.allow_network);
    assert_eq!(without.programs, ValidationContext::default().programs);
}

#[test]
fn a_spread_fan_wider_than_the_limit_fails_validation_only_with_a_limit() {
    use bongos_workflow_model::SpreadLimit;
    use bongos_workflow_model::definition::parse;
    use bongos_workflow_model::validate;

    let fixture = include_str!("../../bongos_workflow_model/test-fixtures/valid.toml");
    assert_eq!(fixture.matches("width = 8").count(), 1);
    let text = fixture.replacen("width = 8", "width = 8, spread = true", 1);
    let definition = parse(&text).unwrap();
    let expected = "spread: width 8 is above the limit 4 (workflows.spread_max_branches)";
    let settings = WorkflowsSettings::default();

    let limit = SpreadLimit {
        max_branches: 4,
        setting: "workflows.spread_max_branches".to_string(),
        work_minutes: None,
    };
    let found = validate(&definition, &settings.validation_context_with(Some(limit)));
    assert!(
        found
            .iter()
            .any(|diagnostic| diagnostic.message.contains(expected)),
        "expected `{expected}`, got {found:?}"
    );

    let found = validate(&definition, &settings.validation_context_with(None));
    assert!(
        !found
            .iter()
            .any(|diagnostic| diagnostic.message.contains("spread")),
        "no spread diagnostic without a limit, got {found:?}"
    );
}

#[gpui::test]
fn an_unknown_unsandboxed_value_reads_as_ask_and_the_rest_still_loads(cx: &mut TestAppContext) {
    let user = workflows(
        r#""loop_bound": 9,
        "programs": { "unsandboxed": "sometimes", "allow_network": false, "max_minutes": 3 }"#,
    );
    let settings = cx.update(|cx| read(&user, cx));
    assert_eq!(settings.programs.unsandboxed, Mode::Ask);
    assert!(!settings.programs.allow_network);
    assert_eq!(settings.programs.max_minutes, 3);
    assert_eq!(settings.limits.loop_bound, 9);

    for (value, mode) in [
        ("fallback", Mode::Ask),
        ("ask", Mode::Ask),
        ("refuse", Mode::Refuse),
        ("allow", Mode::Allow),
    ] {
        let user = workflows(&format!(r#""programs": {{ "unsandboxed": "{value}" }}"#));
        let settings = cx.update(|cx| read(&user, cx));
        assert_eq!(settings.programs.unsandboxed, mode, "{value}");
    }
}

#[gpui::test]
fn the_stop_list_adds_items_and_drops_only_editable_ones(cx: &mut TestAppContext) {
    let shipped = cx.update(|cx| read("{}", cx));
    assert_eq!(shipped.unattended_rules.stop_list, StopList::shipped());

    let user = r#"{ "unattended_runs": { "unattended": { "stop_list": {
        "items": [
            { "id": "schema-change", "text": "a schema change" },
            { "id": "merge-unresolved", "text": "any merge conflict" },
            { "id": "secret", "text": "nothing" }
        ],
        "drop": ["permission-no-route", "secret", "fix-rounds", "deletions"]
    } } } }"#;
    let settings = cx.update(|cx| read(user, cx));
    let list = &settings.unattended_rules.stop_list;
    let ids: Vec<&str> = list.items().iter().map(|item| item.id.as_str()).collect();
    assert_eq!(
        ids,
        [
            stop_list::SECRET,
            stop_list::FIX_ROUNDS,
            stop_list::DELETIONS,
            stop_list::MERGE_UNRESOLVED,
            "schema-change",
        ]
    );
    assert!(!list.contains(stop_list::PERMISSION_NO_ROUTE));
    assert_eq!(list.get("schema-change").unwrap().text, "a schema change");
    assert_eq!(
        list.get(stop_list::MERGE_UNRESOLVED).unwrap().text,
        "any merge conflict"
    );
    assert_eq!(
        list.get(stop_list::SECRET).unwrap().text,
        "a secret or a purchase"
    );
    // The other unattended rules keep their defaults.
    assert_eq!(settings.unattended_rules.max_fix_rounds, 2);
}
