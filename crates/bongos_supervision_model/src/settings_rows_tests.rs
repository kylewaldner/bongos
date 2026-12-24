use bongos_workflow_model::definition::{HealDecl, Located};
use serde_json::{Value, json};

use crate::settings_rows::{FIX_ROUNDS_CAP, RowLayer, RowsInput, SettingRow, rows};

fn defaults() -> Value {
    json!({
        "enabled": false,
        "heal": {
            "enabled": false, "max_per_job": 3, "same_key_limit": 2, "fix_rounds": 2,
            "timeout_minutes": 60, "rerun": true, "context_limit_percent": 60,
            "notes_path": "healing/{workflow}.md", "notes_max_lines": 200,
            "recurrence_runs": 3, "recurrence_days": 7, "triage_tier": "light",
            "fix_tier": "standard", "overrun_cancel": false,
            "review": { "rounds": 2, "tier": "standard" }
        },
        "watch": { "interval_seconds": 60, "wake": "alerts", "disk_floor": { "min_bytes": 100, "min_percent": 5 } },
        "roll": { "canary_jobs": 1, "automatic": true }
    })
}

fn decl(max_per_job: Option<u32>) -> HealDecl {
    HealDecl {
        enabled: None,
        max_per_job: max_per_job.map(|value| Located { value, line: 1 }),
        same_key_limit: None,
        fix_rounds: None,
        timeout_minutes: None,
        rerun: None,
        review: None,
    }
}

fn find<'a>(rows: &'a [SettingRow], workflow: Option<&str>, key: &str) -> &'a SettingRow {
    rows.iter()
        .find(|row| row.workflow.as_deref() == workflow && row.key == key)
        .unwrap_or_else(|| panic!("no row {workflow:?} {key}"))
}

fn no_project(_: &str) -> Option<toml::Value> {
    None
}

#[test]
fn every_key_shows_its_value_and_the_layer_it_comes_from() {
    let defaults = defaults();
    let user = json!({ "heal": { "max_per_job": 5 }, "watch": { "interval_seconds": 10 } });
    let project = |key: &str| -> Option<toml::Value> {
        match key {
            "heal.same_key_limit" => Some(toml::Value::Integer(9)),
            "roll.automatic" => Some(toml::Value::Boolean(false)),
            // A value of the wrong kind is ignored.
            "watch.wake" => Some(toml::Value::Integer(4)),
            _ => None,
        }
    };
    let shown = rows(&RowsInput {
        defaults: &defaults,
        user: &user,
        project: &project,
        workflows: &[],
        fix_rounds_cap: None,
    });
    let line = |key: &str| find(&shown, None, key).line();
    assert_eq!(
        line("supervision.enabled"),
        "supervision.enabled: false (default)"
    );
    assert_eq!(line("heal.max_per_job"), "heal.max_per_job: 5 (user)");
    assert_eq!(
        line("heal.same_key_limit"),
        "heal.same_key_limit: 9 (project)"
    );
    assert_eq!(
        line("heal.review.tier"),
        "heal.review.tier: standard (default)"
    );
    assert_eq!(
        line("watch.interval_seconds"),
        "watch.interval_seconds: 10 (user)"
    );
    assert_eq!(line("watch.wake"), "watch.wake: alerts (default)");
    assert_eq!(
        line("watch.disk_floor.min_bytes"),
        "watch.disk_floor.min_bytes: 100 (default)"
    );
    assert_eq!(line("roll.automatic"), "roll.automatic: false (project)");
    assert_eq!(line("roll.canary_jobs"), "roll.canary_jobs: 1 (default)");
}

#[test]
fn a_workflow_definition_shows_the_workflow_layer_for_that_workflow_only() {
    let defaults = defaults();
    let workflows = [
        ("tight".to_string(), Some(decl(Some(1)))),
        ("loose".to_string(), Some(decl(None))),
        ("bare".to_string(), None),
    ];
    let shown = rows(&RowsInput {
        defaults: &defaults,
        user: &Value::Null,
        project: &no_project,
        workflows: &workflows,
        fix_rounds_cap: None,
    });
    let tight = find(&shown, Some("tight"), "heal.max_per_job");
    assert_eq!(
        (tight.value.as_str(), tight.layer),
        ("1", RowLayer::Workflow)
    );
    for other in ["loose", "bare"] {
        let row = find(&shown, Some(other), "heal.max_per_job");
        assert_eq!(
            (row.value.as_str(), row.layer),
            ("3", RowLayer::Default),
            "{other}"
        );
    }
    assert_eq!(
        find(&shown, None, "heal.max_per_job").layer,
        RowLayer::Default
    );
}

#[test]
fn a_project_workflow_table_wins_over_the_project_table_and_loses_to_the_definition() {
    let defaults = defaults();
    let project = |key: &str| -> Option<toml::Value> {
        match key {
            "heal.max_per_job" => Some(toml::Value::Integer(4)),
            "heal.workflow.a.max_per_job" => Some(toml::Value::Integer(2)),
            "heal.workflow.b.max_per_job" => Some(toml::Value::Integer(2)),
            _ => None,
        }
    };
    let workflows = [
        ("a".to_string(), None),
        ("b".to_string(), Some(decl(Some(1)))),
        ("c".to_string(), None),
    ];
    let shown = rows(&RowsInput {
        defaults: &defaults,
        user: &Value::Null,
        project: &project,
        workflows: &workflows,
        fix_rounds_cap: None,
    });
    let value = |workflow: Option<&str>| {
        let row = find(&shown, workflow, "heal.max_per_job");
        (row.value.clone(), row.layer)
    };
    assert_eq!(value(None), ("4".to_string(), RowLayer::Project));
    assert_eq!(value(Some("a")), ("2".to_string(), RowLayer::Project));
    assert_eq!(value(Some("b")), ("1".to_string(), RowLayer::Workflow));
    assert_eq!(value(Some("c")), ("4".to_string(), RowLayer::Project));
}

#[test]
fn the_unattended_cap_lowers_the_heal_rounds_and_says_so() {
    let defaults = defaults();
    let user = json!({ "heal": { "fix_rounds": 5 } });
    let shown = rows(&RowsInput {
        defaults: &defaults,
        user: &user,
        project: &no_project,
        workflows: &[],
        fix_rounds_cap: Some(2),
    });
    let capped = find(&shown, None, "heal.fix_rounds");
    assert_eq!(capped.value, "2");
    assert_eq!(capped.capped_by, Some(FIX_ROUNDS_CAP));
    assert!(
        capped
            .line()
            .contains("capped by unattended.max_fix_rounds")
    );
    // A value already within the cap is not lowered.
    let within = find(&shown, None, "heal.review.rounds");
    assert_eq!((within.value.as_str(), within.capped_by), ("2", None));
    assert!(
        !find(&shown, None, "heal.max_per_job")
            .line()
            .contains("capped")
    );
}
