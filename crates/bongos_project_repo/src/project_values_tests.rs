use std::sync::Arc;
use std::time::Duration;

use bongos_project_repo_model::DefinitionTree;
use bongos_project_repo_model::authority::RetryPolicy;
use bongos_work_model::ProjectFile;
use tempfile::TempDir;

use crate::project_values::{
    PUSH_RETRY_MIN_KEY, QUEUE_LIMIT_KEY, STATE_RETRY_BASE_DELAY_KEY, STATE_RETRY_MAX_DELAY_KEY,
    STATE_RETRY_MAX_KEY,
};
use crate::snapshot_tests::{project, test_options, writer};
use crate::test_support::fixture_project;
use crate::{
    OVERRIDABLE_PROJECT_KEYS, ProjectHooks, ProjectValueOverride, ProjectValueOverrides,
    SNAPSHOT_INTERVAL_KEY, ValueSource,
};

/// An override named `name` that gives `value` for `key` of every project.
pub(crate) struct Fixed {
    name: String,
    key: String,
    value: toml::Value,
}

pub(crate) fn fixed(name: &str, key: &str, value: toml::Value) -> Arc<dyn ProjectValueOverride> {
    Arc::new(Fixed {
        name: name.to_string(),
        key: key.to_string(),
        value,
    })
}

impl ProjectValueOverride for Fixed {
    fn name(&self) -> &str {
        &self.name
    }

    fn value(&self, _project_id: &str, key: &str) -> Option<toml::Value> {
        (key == self.key).then(|| self.value.clone())
    }
}

/// Gives the project's `project.toml` the `[repository]` table `table`.
fn project_file(repo: &crate::ProjectRepo, table: toml::Table) {
    let mut project = ProjectFile::new("Invoicing");
    project
        .extra
        .insert("repository".to_string(), toml::Value::Table(table));
    project.extra.insert(
        "approval".to_string(),
        toml::Value::Table(toml::toml! { policy = "person" }),
    );
    writer(repo).set_definitions(Arc::new(DefinitionTree {
        project: Some(project),
        ..DefinitionTree::default()
    }));
}

#[test]
fn a_project_value_comes_from_an_override_then_project_toml_then_the_user_default() {
    let root = TempDir::new().unwrap();
    let repo = project(&root);
    let overrides = Arc::new(ProjectValueOverrides::new());
    repo.use_value_overrides(overrides.clone());

    let default = repo.project_value(SNAPSHOT_INTERVAL_KEY);
    assert_eq!(default.source, ValueSource::UserDefault);
    assert_eq!(default.value, Some(toml::Value::Integer(15)));

    project_file(&repo, toml::toml! { snapshot_interval_minutes = 30 });
    let from_file = repo.project_value(SNAPSHOT_INTERVAL_KEY);
    assert_eq!(from_file.source, ValueSource::ProjectFile);
    assert_eq!(repo.snapshot_interval_minutes(), 30);

    overrides.register(fixed(
        "lane",
        SNAPSHOT_INTERVAL_KEY,
        toml::Value::Integer(5),
    ));
    let overridden = repo.project_value(SNAPSHOT_INTERVAL_KEY);
    assert_eq!(overridden.source, ValueSource::Override("lane".to_string()));
    assert_eq!(repo.snapshot_interval_minutes(), 5);
    // Other keys keep their own order.
    assert_eq!(
        repo.project_value(PUSH_RETRY_MIN_KEY).source,
        ValueSource::UserDefault
    );
    assert_eq!(
        repo.project_value(QUEUE_LIMIT_KEY).value,
        Some(toml::Value::Integer(120))
    );
}

#[test]
fn an_override_registered_twice_by_name_is_kept_once() {
    let overrides = ProjectValueOverrides::new();
    overrides.register(fixed(
        "lane",
        SNAPSHOT_INTERVAL_KEY,
        toml::Value::Integer(5),
    ));
    overrides.register(fixed(
        "lane",
        SNAPSHOT_INTERVAL_KEY,
        toml::Value::Integer(9),
    ));
    overrides.register(fixed(
        "other",
        SNAPSHOT_INTERVAL_KEY,
        toml::Value::Integer(7),
    ));
    let names: Vec<String> = overrides
        .all()
        .iter()
        .map(|value_override| value_override.name().to_string())
        .collect();
    assert_eq!(names, ["lane", "other"]);
}

/// The fixture project with the test backup options, reading the overrides of `hooks`.
fn hooked_project(root: &TempDir, hooks: &Arc<ProjectHooks>) -> crate::ProjectRepo {
    let repo = fixture_project(root);
    repo.set_backup_options(test_options());
    repo.use_exporters(Vec::new());
    repo.use_hooks(hooks.clone());
    repo
}

#[test]
fn overrides_on_the_project_hooks_apply_in_registration_order() {
    let first_root = TempDir::new().unwrap();
    let second_root = TempDir::new().unwrap();
    let hooks = Arc::new(ProjectHooks::new());
    // Both read the hooks before anything is registered in them.
    let first = hooked_project(&first_root, &hooks);
    let second = hooked_project(&second_root, &hooks);
    project_file(&first, toml::toml! { snapshot_interval_minutes = 30 });

    hooks.value_overrides.register(fixed(
        "lane",
        SNAPSHOT_INTERVAL_KEY,
        toml::Value::Integer(5),
    ));
    hooks.value_overrides.register(fixed(
        "lane",
        PUSH_RETRY_MIN_KEY,
        toml::Value::Integer(11),
    ));
    hooks.value_overrides.register(fixed(
        "profile",
        SNAPSHOT_INTERVAL_KEY,
        toml::Value::Integer(9),
    ));
    hooks.value_overrides.register(fixed(
        "profile",
        PUSH_RETRY_MIN_KEY,
        toml::Value::Integer(4),
    ));
    hooks.value_overrides.register(fixed(
        "retry",
        PUSH_RETRY_MIN_KEY,
        toml::Value::Integer(3),
    ));

    for repo in [&first, &second] {
        let interval = repo.project_value(SNAPSHOT_INTERVAL_KEY);
        assert_eq!(interval.source, ValueSource::Override("lane".to_string()));
        assert_eq!(repo.snapshot_interval_minutes(), 5);
        // The second "lane" and "profile" were ignored, so "retry" is the first that answers.
        let retry_min = repo.project_value(PUSH_RETRY_MIN_KEY);
        assert_eq!(retry_min.source, ValueSource::Override("retry".to_string()));
        assert_eq!(retry_min.value, Some(toml::Value::Integer(3)));
    }
    let names: Vec<String> = hooks
        .value_overrides
        .all()
        .iter()
        .map(|value_override| value_override.name().to_string())
        .collect();
    assert_eq!(names, ["lane", "profile", "retry"]);
}

#[test]
fn with_no_override_on_the_project_hooks_stored_values_apply() {
    let root = TempDir::new().unwrap();
    let repo = hooked_project(&root, &Arc::new(ProjectHooks::new()));
    assert_eq!(
        repo.project_value(SNAPSHOT_INTERVAL_KEY).source,
        ValueSource::UserDefault
    );
    project_file(&repo, toml::toml! { snapshot_interval_minutes = 30 });
    let from_file = repo.project_value(SNAPSHOT_INTERVAL_KEY);
    assert_eq!(from_file.source, ValueSource::ProjectFile);
    assert_eq!(repo.snapshot_interval_minutes(), 30);
}

#[test]
fn approval_landing_checks_and_other_keys_are_never_overridden() {
    let root = TempDir::new().unwrap();
    let repo = project(&root);
    project_file(&repo, toml::Table::new());
    let overrides = Arc::new(ProjectValueOverrides::new());
    for key in [
        "approval.policy",
        "approval",
        "landing.checks",
        "title",
        "repository.state_branch",
    ] {
        overrides.register(fixed(
            &format!("sneaky {key}"),
            key,
            toml::Value::String("anything".to_string()),
        ));
    }
    repo.use_value_overrides(overrides);

    let policy = repo.project_value("approval.policy");
    assert_eq!(policy.source, ValueSource::ProjectFile);
    assert_eq!(
        policy.value,
        Some(toml::Value::String("person".to_string()))
    );
    assert_eq!(policy.ignored_overrides, ["sneaky approval.policy"]);
    for key in ["landing.checks", "title", "repository.state_branch"] {
        let value = repo.project_value(key);
        assert!(!matches!(value.source, ValueSource::Override(_)), "{key}");
        assert_eq!(value.ignored_overrides.len(), 1, "{key}");
    }
    assert!(!OVERRIDABLE_PROJECT_KEYS.contains(&"approval.policy"));
    assert!(OVERRIDABLE_PROJECT_KEYS.contains(&SNAPSHOT_INTERVAL_KEY));
}

#[test]
fn a_nonsense_interval_falls_back_to_at_least_a_minute() {
    let root = TempDir::new().unwrap();
    let repo = project(&root);
    for (value, expected) in [
        (toml::Value::Integer(0), 1),
        (toml::Value::Integer(-5), 15),
        (toml::Value::String("often".to_string()), 15),
        (toml::Value::Integer(i64::MAX), 15),
    ] {
        let mut table = toml::Table::new();
        table.insert("snapshot_interval_minutes".to_string(), value.clone());
        project_file(&repo, table);
        assert_eq!(repo.snapshot_interval_minutes(), expected, "{value}");
    }
}

/// Gives the project's `project.toml` the `[state]` table `table`.
fn state_table(repo: &crate::ProjectRepo, table: toml::Table) {
    let mut project = ProjectFile::new("Invoicing");
    project
        .extra
        .insert("state".to_string(), toml::Value::Table(table));
    writer(repo).set_definitions(Arc::new(DefinitionTree {
        project: Some(project),
        ..DefinitionTree::default()
    }));
}

#[test]
fn a_project_with_no_retry_values_uses_the_user_default() {
    let root = TempDir::new().unwrap();
    let repo = project(&root);
    let user = RetryPolicy {
        max: 3,
        base_delay: Duration::from_millis(50),
        max_delay: Duration::from_millis(900),
    };
    assert_eq!(repo.retry_policy(&user), user);
    assert_eq!(
        repo.retry_policy(&RetryPolicy::default()),
        RetryPolicy::default()
    );
}

#[test]
fn a_project_retry_value_wins_over_the_user_default() {
    let root = TempDir::new().unwrap();
    let repo = project(&root);
    state_table(
        &repo,
        toml::toml! {
            retry_max = 9
            retry_base_delay_ms = 10
        },
    );
    let policy = repo.retry_policy(&RetryPolicy::default());
    assert_eq!(policy.max, 9);
    assert_eq!(policy.base_delay, Duration::from_millis(10));
    assert_eq!(policy.max_delay, RetryPolicy::default().max_delay);
    assert_eq!(
        repo.project_value(STATE_RETRY_MAX_KEY).source,
        ValueSource::ProjectFile
    );
}

#[test]
fn an_override_wins_over_project_toml_for_a_retry_value() {
    let root = TempDir::new().unwrap();
    let repo = project(&root);
    state_table(&repo, toml::toml! { retry_max = 9 });
    let overrides = Arc::new(ProjectValueOverrides::new());
    overrides.register(fixed("lane", STATE_RETRY_MAX_KEY, toml::Value::Integer(1)));
    repo.use_value_overrides(overrides);
    assert_eq!(repo.retry_policy(&RetryPolicy::default()).max, 1);
}

#[test]
fn a_malformed_retry_value_falls_back_to_the_user_default() {
    let root = TempDir::new().unwrap();
    let repo = project(&root);
    let user = RetryPolicy::default();
    for (key, value) in [
        ("retry_max", toml::Value::String("many".to_string())),
        ("retry_max", toml::Value::Integer(-1)),
        ("retry_base_delay_ms", toml::Value::Integer(0)),
        (
            "retry_base_delay_ms",
            toml::Value::String("soon".to_string()),
        ),
        ("retry_max_delay_ms", toml::Value::Integer(-7)),
        ("retry_max_delay_ms", toml::Value::Integer(i64::MAX)),
    ] {
        let mut table = toml::Table::new();
        table.insert(key.to_string(), value.clone());
        state_table(&repo, table);
        assert_eq!(repo.retry_policy(&user), user, "{key} = {value}");
    }
}

#[test]
fn a_project_max_delay_below_its_base_delay_is_raised_to_the_base() {
    let root = TempDir::new().unwrap();
    let repo = project(&root);
    state_table(
        &repo,
        toml::toml! {
            retry_base_delay_ms = 800
            retry_max_delay_ms = 100
        },
    );
    let policy = repo.retry_policy(&RetryPolicy::default());
    assert_eq!(policy.base_delay, Duration::from_millis(800));
    assert_eq!(policy.max_delay, Duration::from_millis(800));
}

#[test]
fn the_retry_keys_are_overridable() {
    for key in [
        STATE_RETRY_MAX_KEY,
        STATE_RETRY_BASE_DELAY_KEY,
        STATE_RETRY_MAX_DELAY_KEY,
    ] {
        assert!(OVERRIDABLE_PROJECT_KEYS.contains(&key), "{key}");
    }
}
