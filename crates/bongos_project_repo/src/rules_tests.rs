use std::path::Path;
use std::sync::Arc;

use bongos_project_repo_model::{Diagnostic, Problem};
use bongos_workflow_model::definition::Node;
use bongos_workflow_model::{Definition, DefinitionSource, LayerDirs, NamedHook, NodeKeyRule};
use gpui::TestAppContext;
use serde_json::json;
use settings::SettingsStore;

use crate::{
    CheckSettings, DefinitionRuleSet, FolderValidator, OpenProject, OwnedTreeFiles, RuleContext,
};

fn first_hook(_: &Definition, _: &dyn DefinitionSource) -> Vec<bongos_workflow_model::Diagnostic> {
    Vec::new()
}

fn second_hook(_: &Definition, _: &dyn DefinitionSource) -> Vec<bongos_workflow_model::Diagnostic> {
    Vec::new()
}

fn named(name: &'static str) -> NamedHook {
    NamedHook::new(name, |_, _| Vec::new())
}

fn hook_names(set: &DefinitionRuleSet) -> Vec<&'static str> {
    set.hooks().iter().map(|hook| hook.name).collect()
}

#[test]
fn a_second_hook_of_a_name_is_not_added() {
    let mut set = DefinitionRuleSet::default();
    let first = named("a");
    assert!(set.add_hook(first.clone()));
    assert!(!set.add_hook(named("a")));
    assert!(set.add_hook(named("b")));
    assert_eq!(hook_names(&set), ["a", "b"]);
    let kept = set.hook("a").expect("a is in the set");
    assert!(Arc::ptr_eq(&kept.run, &first.run));
    assert!(set.hook("c").is_none());
}

#[test]
fn a_hook_is_removed_by_its_name() {
    let mut set = DefinitionRuleSet::default();
    set.add_hook(named("a"));
    set.add_hook(named("b"));
    assert!(set.remove_hook("a"));
    assert!(!set.remove_hook("a"));
    assert_eq!(hook_names(&set), ["b"]);
}

#[test]
fn a_function_hook_is_named_by_its_path() {
    let mut set = DefinitionRuleSet::default();
    assert!(set.add_fn_hook(first_hook));
    assert!(!set.add_fn_hook(first_hook));
    assert!(set.add_fn_hook(second_hook));
    let names = hook_names(&set);
    assert_eq!(names.len(), 2);
    assert!(
        names[0].ends_with("rules_tests::first_hook"),
        "{}",
        names[0]
    );
    assert!(
        names[1].ends_with("rules_tests::second_hook"),
        "{}",
        names[1]
    );
    assert!(set.remove_fn_hook(first_hook));
    assert!(!set.remove_fn_hook(first_hook));
    assert_eq!(hook_names(&set), [names[1]]);
}

#[test]
fn hooks_except_leaves_out_the_names_given() {
    let mut set = DefinitionRuleSet::default();
    for name in ["a", "b", "c"] {
        set.add_hook(named(name));
    }
    let names = |hooks: Vec<NamedHook>| hooks.iter().map(|hook| hook.name).collect::<Vec<_>>();
    assert_eq!(names(set.hooks_except(&["b"])), ["a", "c"]);
    assert_eq!(names(set.hooks_except(&["a", "c", "d"])), ["b"]);
    assert_eq!(names(set.hooks_except(&[])), ["a", "b", "c"]);
}

#[test]
fn accepted_keys_keep_the_declaration_order_once_each() {
    let mut set = DefinitionRuleSet::default();
    set.extends("lanes/table.toml", &["kind.pulls", "kind.binding.pools"]);
    set.extends("project.toml", &["pools"]);
    set.extends("lanes/table.toml", &["kind.binding.hooks", "kind.pulls"]);
    assert_eq!(
        set.accepted_keys("lanes/table.toml"),
        ["kind.pulls", "kind.binding.pools", "kind.binding.hooks"]
    );
    assert_eq!(set.accepted_keys("project.toml"), ["pools"]);
    assert!(set.accepted_keys("other.toml").is_empty());
}

fn problem(path: &str, reason: &str) -> Problem {
    Problem {
        path: path.to_string(),
        reason: reason.to_string(),
    }
}

fn legacy_problems() -> Vec<Problem> {
    vec![
        Problem {
            path: "notes/a.toml".to_string(),
            reason: "line 3: not a note".to_string(),
        },
        Problem {
            path: String::new(),
            reason: "notes: the folder is empty: of notes".to_string(),
        },
    ]
}

fn legacy_validator(_: &Path, _: &str) -> Vec<Problem> {
    legacy_problems()
}

#[test]
fn a_problem_survives_the_diagnostic_byte_for_byte() {
    for problem in legacy_problems() {
        let diagnostic = Diagnostic::from_problem(&problem);
        assert!(diagnostic.rule.is_empty());
        assert_eq!(diagnostic.to_problem(), problem);
    }
    let problem = legacy_problems()[0].clone();
    let machine = Diagnostic::from_problem(&problem).machine_dependent_on("flow");
    assert_eq!(machine.to_problem(), problem);
}

#[test]
fn a_legacy_folder_validator_gives_its_problems_under_the_folder() {
    let mut set = DefinitionRuleSet::default();
    set.add_folder_validator("notes", FolderValidator::from_problems(legacy_validator));
    set.add_folder_validator(
        "other",
        FolderValidator::from_problems(|_, _| vec![problem("other/x", "never")]),
    );
    assert_eq!(
        set.folder_file_problems("notes/a.toml", b"text"),
        legacy_problems()
    );
    let found = set.folder_file_diagnostics("notes/a.toml", b"text");
    assert_eq!(found.len(), 2);
    assert!(found.iter().all(|diagnostic| diagnostic.rule == "notes"));
    assert!(set.folder_file_problems("toplevel.toml", b"").is_empty());
    let validator = &set.folders()[0].1;
    assert!(
        validator.name.ends_with("rules_tests::legacy_validator"),
        "{}",
        validator.name
    );
}

#[test]
fn tree_checks_give_their_findings_in_order_and_keep_a_rule_they_set() {
    let expected: Vec<Diagnostic> = legacy_problems()
        .iter()
        .zip([false, true])
        .map(|(problem, machine_dependent)| {
            let mut diagnostic = Diagnostic::from_problem(problem);
            diagnostic.rule = "other-rule".to_string();
            if machine_dependent {
                diagnostic = diagnostic.machine_dependent_on("flow");
            }
            diagnostic
        })
        .collect();
    let mut set = DefinitionRuleSet::default();
    let given = expected.clone();
    set.add_tree_rule("first", move |_, _| given.clone());
    set.add_tree_rule("new", |_, _| {
        vec![Diagnostic::new("notes/b.toml", "unstamped").at(2)]
    });
    let files = OwnedTreeFiles::default();
    let mut all = expected;
    let mut stamped = Diagnostic::new("notes/b.toml", "unstamped").at(2);
    stamped.rule = "new".to_string();
    all.push(stamped);
    assert_eq!(set.tree_diagnostics(&files.view()), all);
    assert_eq!(
        all[2].to_problem(),
        problem("notes/b.toml", "line 2: unstamped")
    );
    let rules: Vec<String> = set
        .tree_diagnostics(&files.view())
        .into_iter()
        .map(|diagnostic| diagnostic.rule)
        .collect();
    assert_eq!(rules, ["other-rule", "other-rule", "new"]);
}

fn no_findings(_: &Node) -> Vec<bongos_workflow_model::Diagnostic> {
    Vec::new()
}

fn build(context: RuleContext) -> DefinitionRuleSet {
    let mut set = DefinitionRuleSet::new(context);
    set.add_folder_validator("notes", FolderValidator::from_problems(legacy_validator));
    set.add_tree_rule("legacy", |_, _| Vec::new());
    set.add_fn_hook(first_hook);
    set.add_hook(named("b"));
    set.extends("project.toml", &["pools"]);
    let rule: NodeKeyRule = Arc::new(no_findings);
    set.node_key("lane", rule);
    set.add_check_name("project-profile");
    set
}

fn context() -> RuleContext {
    RuleContext::new(CheckSettings::empty().with("pools.enabled", json!(true)))
        .with_open_projects(Arc::new(|| {
            vec![OpenProject {
                id: "p1".to_string(),
                title: "One".to_string(),
            }]
        }))
        .with_workflow_layers(LayerDirs::default())
        .with_workflow_resolver(Arc::new(|name| name == "build"))
}

#[test]
fn two_sets_built_from_one_context_are_equal() {
    let context = context();
    let one = build(context.clone());
    let two = build(context.clone());
    assert_eq!(one, two);
    assert_eq!(one.context(), &context);
    assert!(one.has_workflow_resolver());
    let open = one
        .context()
        .open_projects()
        .expect("open projects are set");
    assert_eq!(open()[0].id, "p1");

    let mut more = build(context.clone());
    more.add_hook(named("c"));
    assert_ne!(one, more);
    // Another resolver is another context, though it answers the same.
    let other = build(context.with_workflow_resolver(Arc::new(|name| name == "build")));
    assert_ne!(one, other);
    assert_eq!(one.snapshot(), other.snapshot());
}

#[gpui::test]
fn the_live_settings_lay_the_store_over_the_shipped_ones(cx: &mut TestAppContext) {
    let shipped = CheckSettings::shipped();
    assert_eq!(shipped.u64_at("tab_size", 0), 4);
    cx.update(|cx| {
        assert_eq!(CheckSettings::live(cx), shipped);
        let mut store = SettingsStore::test(cx);
        let _ = store.set_user_settings(r#"{"tab_size": 3}"#, cx);
        cx.set_global(store);
        let live = CheckSettings::live(cx);
        assert_eq!(live.u64_at("tab_size", 0), 3);
        assert_eq!(
            live.value_at("project_repository"),
            shipped.value_at("project_repository")
        );
    });
}
