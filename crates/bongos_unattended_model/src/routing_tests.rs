//! Model routing on synthetic tables: tier and model names are made up here, and the source scan
//! checks the crate itself names no real model.

use crate::routing::{
    History, Risk, RouteInput, RoutingTable, Settings, StepKind, effective, resolve,
    validate_routing_table,
};

const TABLE: &str = r#"
ceiling = "heavy"
escalate = true

[tiers.light]
runner = "r-one"
model = "m-light"
effort = "low"

[tiers.mid]
runner = "r-one"
model = "m-mid"
price = { input_per_mtok = 1.0, output_per_mtok = 5 }

[tiers.heavy]
runner = "r-two"
model = ""

[[rules]]
id = "docs"
when = { step_kind = "edit_docs", risk = "low" }
tier = "light"

[[rules]]
id = "risky-code"
when = { step_kind = "edit_code", risk = "high" }
tier = "mid"

[[rules]]
id = "from-triage"
when = { step_kind = "judge" }
tier_from = "triage.tier"
"#;

fn table() -> RoutingTable {
    RoutingTable::parse(TABLE).unwrap()
}

fn input(step_kind: StepKind, risk: Risk) -> RouteInput {
    RouteInput {
        node: "work".to_string(),
        step_kind: Some(step_kind),
        risk: Some(risk),
        runner: "r-default".to_string(),
        node_model: Some("m-node".to_string()),
        ..Default::default()
    }
}

fn none(_: &str) -> Option<String> {
    None
}

#[test]
fn step_kinds_and_risk_route_to_different_tiers() {
    let table = table();
    let docs = resolve(
        Some(&table),
        &input(StepKind::EditDocs, Risk::Low),
        &none,
        &Settings::default(),
    );
    assert_eq!(
        (
            docs.tier.as_str(),
            docs.model.as_deref(),
            docs.rule.as_str()
        ),
        ("light", Some("m-light"), "docs")
    );
    assert_eq!(docs.effort.as_deref(), Some("low"));
    let code = resolve(
        Some(&table),
        &input(StepKind::EditCode, Risk::High),
        &none,
        &Settings::default(),
    );
    assert_eq!(
        (
            code.tier.as_str(),
            code.model.as_deref(),
            code.rule.as_str()
        ),
        ("mid", Some("m-mid"), "risky-code")
    );
    // The same step kind at another risk matches no rule.
    let other = resolve(
        Some(&table),
        &input(StepKind::EditCode, Risk::Low),
        &none,
        &Settings::default(),
    );
    assert_eq!(other.tier, "");
    assert_eq!(other.rule, "no matching rule");
    assert_eq!(other.model.as_deref(), Some("m-node"));
    assert_eq!(other.runner, "r-default");
}

#[test]
fn no_table_gives_the_node_model() {
    let route = resolve(
        None,
        &input(StepKind::Review, Risk::Normal),
        &none,
        &Settings::default(),
    );
    assert_eq!(route.tier, "");
    assert_eq!(route.model.as_deref(), Some("m-node"));
    assert_eq!(route.rule, "no routing table");
    let empty = RoutingTable::parse("").unwrap();
    let route = resolve(
        Some(&empty),
        &input(StepKind::Review, Risk::Normal),
        &none,
        &Settings::default(),
    );
    assert_eq!(route.rule, "no routing table");
}

#[test]
fn failed_fix_rounds_move_up_to_the_ceiling() {
    let table = table();
    let mut docs = input(StepKind::EditDocs, Risk::Low);
    docs.fix_round = 1;
    let route = resolve(Some(&table), &docs, &none, &Settings::default());
    assert_eq!(route.tier, "mid");
    assert_eq!(route.escalated_from.as_deref(), Some("light"));
    docs.fix_round = 2;
    let route = resolve(Some(&table), &docs, &none, &Settings::default());
    assert_eq!(route.tier, "heavy");
    // Heavy has an empty model: the runner's default.
    assert_eq!(route.model, None);
    assert_eq!(route.runner, "r-two");
    docs.fix_round = 9;
    assert_eq!(
        resolve(Some(&table), &docs, &none, &Settings::default()).tier,
        "heavy"
    );

    let capped =
        RoutingTable::parse(&TABLE.replace("ceiling = \"heavy\"", "ceiling = \"mid\"")).unwrap();
    docs.fix_round = 5;
    let route = resolve(Some(&capped), &docs, &none, &Settings::default());
    assert_eq!(route.tier, "mid");
    assert_eq!(route.escalated_from.as_deref(), Some("light"));
    let mut code = input(StepKind::EditCode, Risk::High);
    code.fix_round = 1;
    let route = resolve(Some(&capped), &code, &none, &Settings::default());
    assert_eq!((route.tier.as_str(), route.escalated_from), ("mid", None));
}

#[test]
fn absent_ceiling_means_heaviest_and_escalate_can_be_off() {
    let open = RoutingTable::parse(&TABLE.replace("ceiling = \"heavy\"\n", "")).unwrap();
    assert_eq!(open.settings.ceiling, None);
    let mut docs = input(StepKind::EditDocs, Risk::Low);
    docs.fix_round = 7;
    assert_eq!(
        resolve(Some(&open), &docs, &none, &Settings::default()).tier,
        "heavy"
    );
    let off = RoutingTable::parse(&TABLE.replace("escalate = true", "escalate = false")).unwrap();
    assert_eq!(
        resolve(Some(&off), &docs, &none, &Settings::default()).tier,
        "light"
    );
}

#[test]
fn settings_layers_table_then_project_then_app() {
    let layer = |ceiling: Option<&str>, escalate: Option<bool>| Settings {
        ceiling: ceiling.map(str::to_string),
        escalate,
    };
    let result = effective(
        &layer(Some("a"), None),
        &layer(Some("b"), Some(false)),
        &layer(Some("c"), Some(true)),
    );
    assert_eq!(result, layer(Some("a"), Some(false)));
    let result = effective(
        &layer(None, None),
        &layer(None, None),
        &layer(Some("c"), Some(true)),
    );
    assert_eq!(result, layer(Some("c"), Some(true)));

    // A table that sets nothing takes the defaults handed to resolve.
    let bare = RoutingTable::parse(
        "[tiers.a]\nrunner = \"r\"\n[tiers.b]\nrunner = \"r\"\n[[rules]]\nid = \"x\"\ntier = \"a\"\n",
    )
    .unwrap();
    let mut docs = input(StepKind::Triage, Risk::Low);
    docs.fix_round = 1;
    let defaults = layer(None, Some(true));
    assert_eq!(resolve(Some(&bare), &docs, &none, &defaults).tier, "b");
}

#[test]
fn tiers_keep_declaration_order() {
    let reordered = RoutingTable::parse(
        "[tiers.zeta]\nrunner = \"r\"\n[tiers.alpha]\nrunner = \"r\"\n[tiers.mid]\nrunner = \"r\"\n",
    )
    .unwrap();
    let names: Vec<_> = reordered
        .tiers
        .iter()
        .map(|tier| tier.name.as_str())
        .collect();
    assert_eq!(names, ["zeta", "alpha", "mid"]);
}

#[test]
fn explicit_tier_and_tier_from_and_auto() {
    let table = table();
    let mut work = input(StepKind::Judge, Risk::Normal);
    // tier_from reads the run.
    let route = resolve(
        Some(&table),
        &work,
        &|path: &str| (path == "triage.tier").then(|| "mid".to_string()),
        &Settings::default(),
    );
    assert_eq!(
        (route.tier.as_str(), route.rule.as_str()),
        ("mid", "from-triage")
    );
    // A value naming no tier, or none, skips the rule.
    let route = resolve(Some(&table), &work, &none, &Settings::default());
    assert_eq!(route.rule, "no matching rule");
    // A node's own tier wins over the rules; auto lets them choose.
    work.tier_hint = Some("heavy".to_string());
    assert_eq!(
        resolve(Some(&table), &work, &none, &Settings::default()).rule,
        "node tier"
    );
    work.tier_hint = Some("auto".to_string());
    assert_eq!(
        resolve(Some(&table), &work, &none, &Settings::default()).rule,
        "no matching rule"
    );
}

#[test]
fn pass_rate_below_needs_history() {
    let text = "[tiers.a]\nrunner = \"r\"\n[tiers.b]\nrunner = \"r\"\n\
                [[rules]]\nid = \"weak\"\nwhen = { step_kind = \"edit_code\", pass_rate_below = 0.5 }\ntier = \"b\"\n";
    let table = RoutingTable::parse(text).unwrap();
    let mut work = input(StepKind::EditCode, Risk::Normal);
    let route = resolve(Some(&table), &work, &none, &Settings::default());
    assert_eq!(route.rule, "no matching rule");
    let mut history = History::default();
    history.set("a", "edit_code", 0.4);
    work.history = history;
    let route = resolve(Some(&table), &work, &none, &Settings::default());
    assert_eq!((route.tier.as_str(), route.rule.as_str()), ("b", "weak"));
    work.history.set("a", "edit_code", 0.9);
    assert_eq!(
        resolve(Some(&table), &work, &none, &Settings::default()).rule,
        "no matching rule"
    );
}

#[test]
fn problems_name_their_lines() {
    assert!(validate_routing_table(TABLE).is_empty());
    let problems = validate_routing_table(
        "ceiling = \"nope\"\nmystery = 1\n[tiers.a]\nrunner = \"r\"\n\
         [[rules]]\nid = \"x\"\ntier = \"zzz\"\n\
         [[rules]]\nid = \"x\"\ntier = \"a\"\n",
    );
    let messages: Vec<_> = problems
        .iter()
        .map(|problem| problem.message.as_str())
        .collect();
    assert!(
        messages.iter().any(|m| m.contains("unknown key 'mystery'")),
        "{messages:?}"
    );
    assert!(
        messages.iter().any(|m| m.contains("ceiling names no tier")),
        "{messages:?}"
    );
    assert!(
        messages.iter().any(|m| m.contains("unknown tier 'zzz'")),
        "{messages:?}"
    );
    assert!(
        messages.iter().any(|m| m.contains("duplicate rule id 'x'")),
        "{messages:?}"
    );
    let mystery = problems
        .iter()
        .find(|p| p.message.contains("mystery"))
        .unwrap();
    assert_eq!(mystery.line, 2);
    let duplicate = problems
        .iter()
        .find(|p| p.message.contains("duplicate"))
        .unwrap();
    assert_eq!(duplicate.line, 8);
    assert!(!validate_routing_table("tiers = [").is_empty());
}

#[test]
fn no_model_name_in_this_crates_source() {
    // The patterns are built from fragments so this file does not match itself.
    let patterns = [
        ["clau", "de-"].concat(),
        ["op", "us"].concat(),
        ["son", "net"].concat(),
        ["hai", "ku"].concat(),
        ["gp", "t-"].concat(),
    ];
    let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path
            .file_name()
            .is_some_and(|name| name == "routing_tests.rs")
        {
            continue;
        }
        let text = std::fs::read_to_string(&path).unwrap().to_lowercase();
        for pattern in &patterns {
            assert!(
                !text.contains(pattern.as_str()),
                "{} names '{pattern}'",
                path.display()
            );
        }
    }
}

#[test]
fn context_tokens_is_optional_and_read_per_tier() {
    let text = "[tiers.a]\nrunner = \"r\"\ncontext_tokens = 200000\n\n[tiers.b]\nrunner = \"r\"\n";
    let table = RoutingTable::parse(text).unwrap();
    assert_eq!(table.context_tokens_for("a"), Some(200_000));
    assert_eq!(table.context_tokens_for("b"), None);
    assert_eq!(table.context_tokens_for("missing"), None);
}

#[test]
fn context_tokens_must_be_a_positive_whole_number() {
    for bad in ["0", "-5", "\"big\"", "1.5"] {
        let text = format!("[tiers.a]\nrunner = \"r\"\ncontext_tokens = {bad}\n");
        assert!(!validate_routing_table(&text).is_empty(), "{bad}");
    }
}
