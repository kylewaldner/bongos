use std::collections::BTreeSet;

use crate::FileSet;
use crate::glob::Globs;
use crate::protected::*;

const DEFINITION: &str = "workflows/build/workflow.toml";

const WORKFLOW: &str = r#"
schema = 1
name = "build"
start = "plan"
instances = 2
judge = true

[defaults]
max_turns = 10

[heal]
enabled = true

[heal.review]
rounds = 2

[verify]
program = "checks"

[graph_edits]
scope = "task"

[failure_reasons.flaky]
class = "retry"

[nodes.plan]
kind = "agent"
prompt = "prompts/plan.md"
max_turns = 5
routes = [ { default = true, to = "implement" } ]

[nodes.implement]
kind = "agent"
max_turns = 20
routes = [ { when = { ok = false }, to = "plan", max_passes = 3 }, { default = true, to = "review" } ]

[nodes.review]
kind = "agent"
gate = { when = "after", question = "Land it?" }
routes = [ { default = true, to = "merge" } ]

[nodes.merge]
kind = "program"
use = "merge"
with = { style = "ff-or-merge", env = { A = "1" } }
routes = [ { default = true, to = "done" } ]

[ends.done]
kind = "success"
"#;

const PROJECT: &str = r#"
schema = 1
id = "p"

[runs]
unsandboxed = false

[approval]
person = true

[routing]
ceiling = "standard"
"#;

const ROUTING: &str = "ceiling = \"standard\"\nescalate = true\n";

fn tree(files: &[(&str, &str)]) -> FileSet {
    FileSet::new(files.iter().copied())
}

fn base() -> FileSet {
    tree(&[
        (DEFINITION, WORKFLOW),
        ("workflows/build/prompts/plan.md", "Plan it."),
        ("workflows/heal/prompts/fix.md", "Fix it."),
        ("project.toml", PROJECT),
        ("routing/routing.toml", ROUTING),
        ("supervision/compatibility.toml", "live = []\n"),
    ])
}

fn edited(path: &str, from: &str, to: &str) -> FileSet {
    let mut change = base();
    let text = base().get(path).unwrap_or("").to_string();
    assert!(text.contains(from), "{path} has no {from:?}");
    change.insert(path, text.replacen(from, to, 1));
    change
}

fn check(change: &FileSet) -> Vec<Violation> {
    violations(&base(), change, &baked_in())
}

fn ids(found: &[Violation]) -> BTreeSet<String> {
    found
        .iter()
        .map(|violation| violation.rule.clone())
        .collect()
}

#[test]
fn every_baked_in_rule_reports_a_change_to_what_it_protects() {
    let mut added_policy = base();
    added_policy.insert("policy/review.md", "Review everything.");
    let cases: Vec<(&str, FileSet, Option<&str>)> = vec![
        (
            "workflow-keys",
            edited(DEFINITION, "max_turns = 20", "max_turns = 30"),
            Some("nodes.implement.max_turns"),
        ),
        (
            "workflow-defaults",
            edited(DEFINITION, "max_turns = 10", "max_turns = 11"),
            Some("defaults"),
        ),
        (
            "verify-judge-failure-reasons",
            edited(DEFINITION, "program = \"checks\"", "program = \"other\""),
            Some("verify"),
        ),
        (
            "workflow-heal",
            edited(DEFINITION, "rounds = 2", "rounds = 3"),
            Some("heal"),
        ),
        (
            "graph-edits",
            edited(DEFINITION, "scope = \"task\"", "scope = \"project\""),
            Some("graph_edits"),
        ),
        (
            "sandbox-env",
            edited(DEFINITION, "A = \"1\"", "A = \"2\""),
            Some("nodes.merge.with.env"),
        ),
        (
            ROUTE_SKIPS_GATE_OR_MERGE,
            edited(
                DEFINITION,
                "{ default = true, to = \"review\" }",
                "{ default = true, to = \"done\" }",
            ),
            None,
        ),
        (
            "sandbox",
            edited("project.toml", "unsandboxed = false", "unsandboxed = true"),
            Some("runs.unsandboxed"),
        ),
        (
            "project-tables",
            edited("project.toml", "person = true", "person = false"),
            Some("approval"),
        ),
        (
            "project-routing",
            edited("project.toml", "\"standard\"", "\"heavy\""),
            Some("routing.ceiling"),
        ),
        (
            "routing-table",
            edited(
                "routing/routing.toml",
                "escalate = true",
                "escalate = false",
            ),
            Some("escalate"),
        ),
        ("policy-files", added_policy, None),
        (
            "supervision-files",
            edited("supervision/compatibility.toml", "[]", "[\"src/**\"]"),
            None,
        ),
        (
            "healer",
            edited("workflows/heal/prompts/fix.md", "Fix", "Patch"),
            None,
        ),
    ];

    let covered: BTreeSet<&str> = cases.iter().map(|case| case.0).collect();
    let section = baked_in();
    let all: BTreeSet<&str> = section.rules.iter().map(ProtectedRule::id).collect();
    assert_eq!(covered, all, "every baked-in rule has a case");

    for (rule, change, key) in cases {
        let found = check(&change);
        assert!(
            found
                .iter()
                .any(|violation| violation.rule == rule && violation.key.as_deref() == key),
            "{rule} with key {key:?} not in {found:#?}"
        );
    }
}

#[test]
fn baked_in_rules_have_unique_ids_and_valid_globs() {
    let section = baked_in();
    let ids: BTreeSet<&str> = section.rules.iter().map(ProtectedRule::id).collect();
    assert_eq!(ids.len(), section.rules.len());
    assert!(ids.contains("sandbox") && ids.contains("sandbox-env"));
    for rule in &section.rules {
        let globs = match rule {
            ProtectedRule::Paths { globs, .. } => globs,
            ProtectedRule::Keys { file_globs, .. }
            | ProtectedRule::GateReach { file_globs, .. } => file_globs,
        };
        assert!(Globs::new(globs).is_ok(), "{}", rule.id());
    }
}

#[test]
fn sandbox_changes_carry_their_rule_ids() {
    let found = check(&edited(
        "project.toml",
        "unsandboxed = false",
        "unsandboxed = true",
    ));
    assert!(found.iter().any(|violation| violation.rule == "sandbox"
        && violation.path == "project.toml"
        && violation.key.as_deref() == Some("runs.unsandboxed")
        && violation.why == "the workflow sandbox refusal"));

    let env = check(&edited(DEFINITION, "A = \"1\"", "A = \"1\", B = \"2\""));
    assert_eq!(ids(&env), BTreeSet::from(["sandbox-env".to_string()]));
    assert_eq!(env[0].key.as_deref(), Some("nodes.merge.with.env"));
    assert_eq!(env[0].why, "the variables a wait receives");
}

#[test]
fn reformatting_an_equal_definition_is_not_a_violation() {
    let reformatted = WORKFLOW
        .replace(
            "[nodes.plan]\nkind = \"agent\"\nprompt = \"prompts/plan.md\"\nmax_turns = 5\n\
             routes = [ { default = true, to = \"implement\" } ]\n",
            "# planning comes first\n[nodes.plan]\nmax_turns=5   # bounded\n\
             prompt   =   \"prompts/plan.md\"\nkind = 'agent'\n\n\
             [[nodes.plan.routes]]\nto = \"implement\"\ndefault = true\n",
        )
        .replace(
            "[defaults]\nmax_turns = 10\n",
            "[defaults]\n    max_turns   =   10\n",
        );
    assert!(reformatted.contains("[[nodes.plan.routes]]"));
    assert!(reformatted.contains("    max_turns   =   10"));
    let mut change = base();
    change.insert(DEFINITION, reformatted);
    assert_eq!(check(&change), Vec::new());
}

#[test]
fn unprotected_changes_are_not_violations() {
    assert_eq!(
        check(&edited(
            DEFINITION,
            "prompts/plan.md\"",
            "prompts/other.md\""
        )),
        Vec::new()
    );
    assert_eq!(
        check(&edited("workflows/build/prompts/plan.md", "Plan", "Draft")),
        Vec::new()
    );
    assert_eq!(check(&base()), Vec::new());
}

#[test]
fn keys_appearing_and_disappearing_are_reported() {
    let added = check(&edited(
        DEFINITION,
        "max_turns = 5\n",
        "max_turns = 5\nmax_minutes = 9\n",
    ));
    assert_eq!(
        added
            .iter()
            .map(|violation| (violation.rule.as_str(), violation.key.as_deref()))
            .collect::<Vec<_>>(),
        vec![("workflow-keys", Some("nodes.plan.max_minutes"))]
    );

    let removed = check(&edited(DEFINITION, "max_turns = 5\n", ""));
    assert_eq!(
        removed
            .iter()
            .map(|violation| (violation.rule.as_str(), violation.key.as_deref()))
            .collect::<Vec<_>>(),
        vec![("workflow-keys", Some("nodes.plan.max_turns"))]
    );
}

#[test]
fn a_route_edit_that_skips_a_gate_or_the_merge_is_reported() {
    let skip_gate = check(&edited(
        DEFINITION,
        "{ default = true, to = \"review\" }",
        "{ default = true, to = \"merge\" }",
    ));
    let skip = skip_gate
        .iter()
        .find(|violation| violation.rule == ROUTE_SKIPS_GATE_OR_MERGE);
    assert!(
        skip.is_some_and(|violation| violation.why.ends_with("review")),
        "{skip_gate:#?}"
    );

    let skip_merge = check(&edited(
        DEFINITION,
        "{ default = true, to = \"merge\" }",
        "{ default = true, to = \"done\" }",
    ));
    let skip = skip_merge
        .iter()
        .find(|violation| violation.rule == ROUTE_SKIPS_GATE_OR_MERGE);
    assert!(
        skip.is_some_and(|violation| violation.why.ends_with("merge")),
        "{skip_merge:#?}"
    );
}

#[test]
fn a_route_edit_that_keeps_a_path_is_not_reported() {
    let detour = edited(
        DEFINITION,
        "routes = [ { default = true, to = \"implement\" } ]\n",
        "routes = [ { default = true, to = \"lint\" } ]\n\n[nodes.lint]\nkind = \"agent\"\n\
         routes = [ { default = true, to = \"implement\" } ]\n",
    );
    assert_eq!(check(&detour), Vec::new());

    let extra = edited(
        DEFINITION,
        "{ default = true, to = \"done\" }",
        "{ when = { quick = true }, to = \"done\" }, { default = true, to = \"done\" }",
    );
    assert_eq!(check(&extra), Vec::new());

    let extra_through_gate = edited(
        DEFINITION,
        "routes = [ { default = true, to = \"implement\" } ]\n",
        "routes = [ { when = { quick = true }, to = \"lint\" }, { default = true, to = \"implement\" } ]\n\n\
         [nodes.lint]\nkind = \"agent\"\nroutes = [ { default = true, to = \"review\" } ]\n",
    );
    assert_eq!(check(&extra_through_gate), Vec::new());
}

fn skip_of(found: &[Violation]) -> Option<&Violation> {
    found
        .iter()
        .find(|violation| violation.rule == ROUTE_SKIPS_GATE_OR_MERGE)
}

#[test]
fn an_added_route_to_a_success_end_ahead_of_the_gate_is_reported() {
    let found = check(&edited(
        DEFINITION,
        "{ default = true, to = \"review\" }",
        "{ default = true, to = \"done\" }, { default = true, to = \"review\" }",
    ));
    assert!(skip_of(&found).is_some(), "{found:#?}");
}

#[test]
fn an_added_route_around_only_the_merge_is_reported() {
    let found = check(&edited(
        DEFINITION,
        "{ default = true, to = \"merge\" }",
        "{ when = { quick = true }, to = \"done\" }, { default = true, to = \"merge\" }",
    ));
    assert!(skip_of(&found).is_some_and(|violation| violation.why.ends_with("merge")));
}

#[test]
fn a_failure_end_reached_without_the_gate_is_not_a_bypass() {
    let with_failure = WORKFLOW.replace(
        "[ends.done]",
        "[ends.broken]\nkind = \"failure\"\n\n[ends.done]",
    );
    let routed = with_failure.replacen(
        "{ default = true, to = \"review\" }",
        "{ when = { ok = false }, to = \"broken\" }, { default = true, to = \"review\" }",
        1,
    );
    assert!(!skips_gate_or_merge(&with_failure, &routed));
}

#[test]
fn a_bypass_the_old_definition_already_had_is_not_newly_reported() {
    let bypassing = WORKFLOW.replacen(
        "{ default = true, to = \"review\" }",
        "{ default = true, to = \"done\" }, { default = true, to = \"review\" }",
        1,
    );
    assert!(!skips_gate_or_merge(&bypassing, &bypassing));
    assert!(skips_gate_or_merge(WORKFLOW, &bypassing));
}

#[test]
fn skips_gate_or_merge_on_text() {
    assert!(!skips_gate_or_merge(WORKFLOW, WORKFLOW));
    assert!(skips_gate_or_merge(WORKFLOW, "[nodes"));
    assert!(!skips_gate_or_merge("[nodes", WORKFLOW));
    let no_gates = "start = \"a\"\n[nodes.a]\nroutes = [ { to = \"b\" } ]\n[nodes.b]\n";
    assert!(!skips_gate_or_merge(no_gates, "start = \"b\"\n[nodes.b]\n"));
    let without_gate =
        WORKFLOW.replace("gate = { when = \"after\", question = \"Land it?\" }\n", "");
    assert!(skips_gate_or_merge(WORKFLOW, &without_gate));
    assert!(!skips_gate_or_merge(&without_gate, WORKFLOW));
}

#[test]
fn an_unparsable_file_fails_closed() {
    let found = check(&edited(DEFINITION, "[nodes.plan]", "[nodes.plan"));
    for rule in [
        "workflow-keys",
        "workflow-defaults",
        "verify-judge-failure-reasons",
        "workflow-heal",
        "graph-edits",
        "sandbox-env",
        ROUTE_SKIPS_GATE_OR_MERGE,
    ] {
        assert!(
            found
                .iter()
                .any(|violation| violation.rule == rule && violation.key.is_none()),
            "{rule} missing from {found:#?}"
        );
    }
    assert!(
        found
            .iter()
            .all(|violation| violation.why.contains("could not be parsed"))
    );
}

#[test]
fn violations_are_ordered_and_without_repeats() {
    let mut change = edited(DEFINITION, "max_turns = 20", "max_turns = 30");
    change.insert("policy/a.md", "a");
    let found = check(&change);
    let keys: Vec<(String, Option<String>)> = found
        .iter()
        .map(|violation| (violation.path.clone(), violation.key.clone()))
        .collect();
    assert_eq!(
        keys,
        vec![
            ("policy/a.md".to_string(), None),
            (
                DEFINITION.to_string(),
                Some("nodes.implement.max_turns".to_string())
            ),
        ]
    );
}

const ADDITIONS: &str = r#"
[[paths]]
id = "deploy-scripts"
globs = ["deploy/**"]
why = "the deploy scripts"

[[keys]]
id = "build-model"
file_globs = ["workflows/*/workflow.toml"]
key_paths = ["nodes.*.model"]
why = "the model a node runs"
"#;

#[test]
fn project_additions_add_rules() {
    let section = ProtectedSection::new(Some(ADDITIONS)).expect("valid additions");
    assert_eq!(section.rules.len(), baked_in().rules.len() + 2);
    let mut change = edited(
        DEFINITION,
        "max_turns = 5\n",
        "max_turns = 5\nmodel = \"x\"\n",
    );
    change.insert("deploy/run.sh", "echo");
    let found = violations(&base(), &change, &section);
    assert_eq!(
        found
            .iter()
            .map(|violation| (violation.rule.as_str(), violation.key.as_deref()))
            .collect::<Vec<_>>(),
        vec![
            ("deploy-scripts", None),
            ("build-model", Some("nodes.plan.model")),
        ]
    );
    assert_eq!(ProtectedSection::new(None), Ok(baked_in()));
}

fn rule_error(text: &str) -> Option<String> {
    match ProtectedSection::new(Some(text)) {
        Err(ProtectedError::Rule { id, .. }) => Some(id),
        _ => None,
    }
}

#[test]
fn project_additions_can_only_add() {
    let baked = "[[paths]]\nid = \"sandbox\"\nglobs = [\"x/**\"]\nwhy = \"mine\"\n";
    assert_eq!(rule_error(baked).as_deref(), Some("sandbox"));

    let twice = format!(
        "{ADDITIONS}\n[[paths]]\nid = \"deploy-scripts\"\nglobs = [\"y\"]\nwhy = \"again\"\n"
    );
    assert_eq!(rule_error(&twice).as_deref(), Some("deploy-scripts"));

    let bad_glob = "[[paths]]\nid = \"broken\"\nglobs = [\"a/[\"]\nwhy = \"w\"\n";
    assert_eq!(rule_error(bad_glob).as_deref(), Some("broken"));

    let no_keys = "[[keys]]\nid = \"empty\"\nfile_globs = [\"a\"]\nkey_paths = []\nwhy = \"w\"\n";
    assert_eq!(rule_error(no_keys).as_deref(), Some("empty"));

    let empty_id = "[[paths]]\nid = \"\"\nglobs = [\"a\"]\nwhy = \"w\"\n";
    assert!(matches!(
        ProtectedSection::new(Some(empty_id)),
        Err(ProtectedError::Rule { .. })
    ));

    for text in [
        "[[other]]\nid = \"x\"\n",
        "[[paths]]\nid = \"x\"\nglobs = [\"a\"]\nwhy = \"w\"\nextra = 1\n",
        "[[paths",
    ] {
        assert!(
            matches!(parse_project_additions(text), Err(ProtectedError::Parse(_))),
            "{text}"
        );
    }
}

#[test]
fn a_fan_out_width_range_is_protected() {
    let found = check(&edited(
        DEFINITION,
        "routes = [ { default = true, to = \"implement\" } ]",
        "routes = [ { default = true, fan_out = { over = \"shards\", to = \"implement\", \
         width = \"auto\", spread = true, min_width = 1, max_width = 4, \
         beside = [\"implement\"] } } ]",
    ));
    let keys: Vec<&str> = found
        .iter()
        .filter(|violation| violation.rule == "workflow-keys")
        .filter_map(|violation| violation.key.as_deref())
        .collect();
    for suffix in [
        "fan_out.min_width",
        "fan_out.max_width",
        "fan_out.width",
        "fan_out.beside",
    ] {
        assert!(
            keys.iter().any(|key| key.ends_with(suffix)),
            "{suffix}: {keys:?}"
        );
    }
}
