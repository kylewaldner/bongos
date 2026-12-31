use crate::definition::{
    AgentKind, Condition, EndKind, FieldType, GateWhen, ItemType, JoinWait, LandAt, McpScope,
    NodeKind, Outcome, OutcomeChannel, Scope, Target, parse,
};

const FULL: &str = include_str!("../test-fixtures/full.toml");
const UNKNOWN: &str = include_str!("../test-fixtures/unknown_keys.toml");
const MINIMAL: &str = include_str!("../test-fixtures/minimal.toml");

fn line_of(text: &str, needle: &str) -> usize {
    text.lines()
        .position(|line| line.contains(needle))
        .map(|index| index + 1)
        .unwrap_or_else(|| panic!("`{needle}` is not in the text"))
}

#[test]
fn every_top_level_key_parses() {
    let definition = parse(FULL).unwrap();
    assert_eq!(definition.schema, 1);
    assert_eq!(definition.name, "implement PR");
    assert_eq!(
        definition.description.as_deref(),
        Some("Triage, plan, fan out over work items, test and review")
    );
    assert_eq!(definition.start_node(), "triage");
    assert_eq!(definition.start_line(), line_of(FULL, "start = "));
    assert!(definition.unknown_keys.is_empty());
    assert!(definition.warnings().is_empty());
}

#[test]
fn inputs_and_defaults_parse() {
    let definition = parse(FULL).unwrap();
    assert_eq!(definition.inputs.len(), 2);
    let goal = &definition.inputs[0];
    assert_eq!(goal.name, "goal");
    assert_eq!(goal.from, "task.goal");
    assert!(goal.required);
    assert_eq!(goal.line, line_of(FULL, "goal = { type"));
    let plan = &definition.inputs[1];
    assert_eq!(plan.name, "plan");
    assert!(!plan.required);

    let defaults = &definition.defaults;
    assert_eq!(defaults.agent, Some(AgentKind::Claude));
    assert_eq!(defaults.model.as_deref(), Some("sonnet"));
    assert_eq!(defaults.permission_mode.as_deref(), Some("acceptEdits"));
    assert_eq!(defaults.allowed_tools.as_ref().map(Vec::len), Some(6));
    assert_eq!(defaults.max_turns, Some(40));
    assert_eq!(defaults.max_cost_usd, Some(5.0));
    assert_eq!(defaults.max_minutes, Some(30));
    assert_eq!(defaults.retries, Some(2));
}

#[test]
fn nodes_keep_file_order_and_lines() {
    let definition = parse(FULL).unwrap();
    let names = definition
        .nodes
        .iter()
        .map(|node| node.name.as_str())
        .collect::<Vec<_>>();
    assert_eq!(
        names,
        [
            "triage",
            "plan",
            "implement_item",
            "test",
            "fix",
            "review",
            "merge"
        ]
    );
    for node in &definition.nodes {
        assert_eq!(
            node.line,
            line_of(FULL, &format!("[nodes.{}]", node.name)),
            "{}",
            node.name
        );
    }
}

#[test]
fn agent_node_keys_parse() {
    let definition = parse(FULL).unwrap();
    let plan = definition.node("plan").unwrap();
    assert_eq!(plan.kind.value, NodeKind::Agent);
    assert_eq!(plan.kind.line, line_of(FULL, "[nodes.plan]") + 1);
    assert_eq!(plan.prompt.as_ref().unwrap().value, "plan.md");
    assert_eq!(plan.settings.agent, None);
    assert!(plan.settings.retired_agent);
    assert_eq!(plan.settings.model.as_deref(), Some("gpt"));
    assert_eq!(plan.settings.permission_mode.as_deref(), Some("plan"));
    assert_eq!(plan.settings.allowed_tools, Some(vec!["Read".to_string()]));
    assert_eq!(plan.settings.max_turns, Some(10));
    assert_eq!(plan.settings.max_cost_usd, Some(1.5));
    assert_eq!(plan.settings.max_minutes, Some(5));
    assert_eq!(plan.settings.retries, Some(0));

    let triage = definition.node("triage").unwrap();
    assert_eq!(
        triage.purpose.as_deref(),
        Some("Decide one-shot or planned")
    );
    assert_eq!(triage.settings, Default::default());
}

#[test]
fn program_node_keys_parse() {
    let definition = parse(FULL).unwrap();
    let test = definition.node("test").unwrap();
    assert_eq!(test.kind.value, NodeKind::Program);
    assert_eq!(test.join.as_ref().unwrap().wait, JoinWait::Any);
    assert_eq!(test.script.as_ref().unwrap().value, "run_tests.py");
    assert_eq!(
        test.script.as_ref().unwrap().line,
        line_of(FULL, "script = ")
    );
    assert_eq!(test.language.as_deref(), Some("python"));
    let permissions = test.permissions.as_ref().unwrap();
    assert_eq!(permissions.commands, ["cargo"]);
    assert_eq!(permissions.network, ["github.com"]);
    assert_eq!(permissions.mcp, ["github"]);
    let polls = test.polls.as_ref().unwrap();
    assert_eq!(polls.value, "waiting");
    assert_eq!(polls.interval_minutes, Some(5));
    assert_eq!(polls.give_up_days, Some(7));

    let merge = definition.node("merge").unwrap();
    assert_eq!(merge.use_node.as_ref().unwrap().value, "merge");
    assert_eq!(merge.with["style"].as_str(), Some("ff-or-merge"));
    let gate = merge.gate.as_ref().unwrap();
    assert_eq!(gate.when, GateWhen::Before);
    assert_eq!(gate.question, "Merge now?");
    assert_eq!(gate.line, line_of(FULL, "Merge now?"));
}

#[test]
fn join_defaults_to_all() {
    let definition = parse(
        "schema = 1\nname = \"j\"\nstart = \"a\"\n[nodes.a]\nkind = \"program\"\njoin = {}\n",
    )
    .unwrap();
    assert_eq!(
        definition.node("a").unwrap().join.as_ref().unwrap().wait,
        JoinWait::All
    );
}

#[test]
fn output_fields_parse_with_types_and_lines() {
    let definition = parse(FULL).unwrap();
    let triage = definition.node("triage").unwrap();
    assert_eq!(triage.output.len(), 2);
    assert_eq!(triage.output[0].name, "mode");
    assert_eq!(
        triage.output[0].field_type,
        FieldType::Choice(vec!["one-shot".to_string(), "planned".to_string()])
    );
    assert_eq!(triage.output[0].line, line_of(FULL, "output = { mode"));
    assert_eq!(triage.output[1].field_type, FieldType::Text);
    assert!(!triage.output[1].optional);

    let plan = definition.node("plan").unwrap();
    assert_eq!(plan.output[0].field_type, FieldType::List(ItemType::Text));
    assert_eq!(plan.output[1].field_type, FieldType::Path);
    assert_eq!(plan.output[1].outcome, Some(Outcome::Document));
    assert_eq!(plan.output[2].field_type, FieldType::Number);
    assert!(plan.output[2].optional);

    let review = definition.node("review").unwrap();
    assert_eq!(review.output[1].outcome, Some(Outcome::Pr));
    assert_eq!(review.output[2].field_type, FieldType::List(ItemType::Path));
    assert_eq!(review.output[2].outcome, Some(Outcome::Tasks));
    let gate = review.gate.as_ref().unwrap();
    assert_eq!(gate.when, GateWhen::After);
    assert_eq!(gate.question, "Ship this?");
}

#[test]
fn routes_parse_every_shape() {
    let definition = parse(FULL).unwrap();

    let triage = definition.node("triage").unwrap();
    assert_eq!(triage.routes.len(), 2);
    assert_eq!(
        triage.routes[1].when,
        [Condition {
            field: "mode".to_string(),
            value: "planned".to_string()
        }]
    );
    assert_eq!(triage.routes[1].to, Some(Target::One("plan".to_string())));
    assert_eq!(triage.routes[0].line, line_of(FULL, "\"one-shot\" }"));
    assert_eq!(triage.routes[1].line, line_of(FULL, "\"planned\" }"));

    let plan = definition.node("plan").unwrap();
    let fan_out = plan.routes[0].fan_out.as_ref().unwrap();
    assert_eq!(fan_out.over, "items");
    assert_eq!(fan_out.to, "implement_item");
    assert_eq!(fan_out.width, Some(crate::definition::Width::Fixed(8)));
    assert_eq!(plan.routes[0].to, None);

    let test = definition.node("test").unwrap();
    assert_eq!(test.routes[1].max_passes, Some(3));
    assert_eq!(test.routes[1].on_bound.as_deref(), Some("stuck"));
    assert_eq!(test.routes[0].max_passes, None);

    let fix = definition.node("fix").unwrap();
    assert_eq!(
        fix.routes[0].to,
        Some(Target::Many(vec!["test".to_string(), "review".to_string()]))
    );
    assert!(fix.routes[1].default);
    assert!(fix.routes[1].when.is_empty());

    let implement = definition.node("implement_item").unwrap();
    assert_eq!(
        implement.routes[0].to,
        Some(Target::One("test".to_string()))
    );
}

#[test]
fn ends_parse() {
    let definition = parse(FULL).unwrap();
    assert_eq!(definition.ends.len(), 2);
    let done = definition.end("done").unwrap();
    assert_eq!(done.kind, EndKind::Success);
    assert_eq!(
        done.outcomes,
        [Outcome::Pr, Outcome::Document, Outcome::Tasks]
    );
    assert_eq!(done.line, line_of(FULL, "[ends.done]"));
    let stuck = definition.end("stuck").unwrap();
    assert_eq!(stuck.kind, EndKind::Failure);
    assert_eq!(stuck.reason.as_deref(), Some("merge conflict needs a hand"));
    assert_eq!(definition.ends[1].name, "stuck");
}

#[test]
fn a_give_back_end_parses() {
    let text = FULL.replacen(
        "kind = \"failure\"\nreason = \"merge conflict needs a hand\"",
        "kind = \"give_back\"\nreason = \"no hosted job is free\"",
        1,
    );
    let definition = parse(&text).unwrap();
    let stuck = definition.end("stuck").unwrap();
    assert_eq!(stuck.kind, EndKind::GiveBack);
    assert_eq!(stuck.reason.as_deref(), Some("no hosted job is free"));
}

#[test]
fn minimal_definition_parses() {
    let definition = parse(MINIMAL).unwrap();
    assert_eq!(definition.name, "tiny");
    assert!(definition.inputs.is_empty());
    assert_eq!(definition.defaults, Default::default());
    assert_eq!(definition.nodes.len(), 1);
    assert!(definition.nodes[0].output.is_empty());
    assert_eq!(definition.ends[0].outcomes, []);
}

#[test]
fn unknown_keys_are_warnings_with_lines() {
    let definition = parse(UNKNOWN).unwrap();
    let warnings = definition.warnings();
    let found = warnings
        .iter()
        .map(|warning| {
            (
                warning.node.as_deref(),
                warning.line,
                warning.message.as_str(),
            )
        })
        .collect::<Vec<_>>();
    assert_eq!(
        found,
        [
            (
                None,
                line_of(UNKNOWN, "healing = true"),
                "unknown key 'healing'"
            ),
            (None, line_of(UNKNOWN, "[extras]"), "unknown key 'extras'"),
            (
                Some("work"),
                line_of(UNKNOWN, "sandbox = "),
                "unknown key 'sandbox' in 'work'"
            ),
            (
                Some("finish"),
                line_of(UNKNOWN, "flavor = "),
                "unknown key 'flavor' in 'finish'"
            ),
        ]
    );
}

#[test]
fn unknown_keys_keep_their_values() {
    let definition = parse(UNKNOWN).unwrap();
    assert_eq!(definition.unknown_keys[0].value, toml::Value::Boolean(true));
    assert_eq!(
        definition.unknown_keys[2].value,
        toml::Value::String("strict".to_string())
    );
    assert_eq!(definition.nodes.len(), 1);
}

#[test]
fn syntax_errors_carry_the_line() {
    let text = "schema = 1\nname = \"x\"\nstart = \n";
    let error = parse(text).unwrap_err();
    assert_eq!(error.line, 3);
}

#[test]
fn wrong_types_carry_the_line() {
    let text = "schema = 1\nname = \"x\"\nstart = \"a\"\n\n[nodes.a]\nkind = \"robot\"\n";
    let error = parse(text).unwrap_err();
    assert_eq!(error.line, 6);
    assert!(error.message.contains("robot"), "{}", error.message);
}

#[test]
fn unsupported_schema_is_an_error() {
    let text = "schema = 2\nname = \"x\"\nstart = \"a\"\n";
    let error = parse(text).unwrap_err();
    assert_eq!(error.line, 1);
    assert!(error.message.contains("unsupported schema 2"));
}

#[test]
fn choice_without_values_and_list_without_of_are_errors() {
    let choice = "schema = 1\nname = \"x\"\nstart = \"a\"\n\n[nodes.a]\nkind = \"agent\"\noutput = { m = { type = \"choice\" } }\n";
    let error = parse(choice).unwrap_err();
    assert_eq!(error.line, 7);
    assert!(error.message.contains("values"));

    let list = "schema = 1\nname = \"x\"\nstart = \"a\"\n\n[nodes.a]\nkind = \"agent\"\noutput = { m = { type = \"list\" } }\n";
    let error = parse(list).unwrap_err();
    assert_eq!(error.line, 7);
    assert!(error.message.contains("of"));
}

const BASE_TEXT: &str = "schema = 1\nname = \"x\"\nstart = \"a\"\n";

fn with_graph_edits(table: &str) -> String {
    format!("{BASE_TEXT}\n{table}\n[nodes.a]\nkind = \"agent\"\n")
}

#[test]
fn definitions_without_graph_edits_have_none() {
    assert_eq!(parse(FULL).unwrap().graph_edits, None);
    assert_eq!(parse(MINIMAL).unwrap().graph_edits, None);
}

#[test]
fn every_graph_edits_scope_parses() {
    for (written, scope) in [
        ("none", Scope::None),
        ("own-subtree", Scope::OwnSubtree),
        ("own-project", Scope::OwnProject),
        ("projects", Scope::Projects),
    ] {
        let projects = if scope == Scope::Projects {
            "projects = [\"website\", \"app\"]\n"
        } else {
            ""
        };
        let text = with_graph_edits(&format!("[graph_edits]\nscope = \"{written}\"\n{projects}"));
        let decl = parse(&text).unwrap().graph_edits.unwrap();
        assert_eq!(decl.scope.value, scope);
        assert_eq!(decl.scope.line, line_of(&text, "scope = "));
        assert_eq!(decl.line, line_of(&text, "[graph_edits]"));
        assert_eq!(decl.land_at, LandAt::Step);
        assert_eq!(decl.projects.len(), if projects.is_empty() { 0 } else { 2 });
    }
}

#[test]
fn graph_edits_projects_and_land_at_parse_with_lines() {
    let text = with_graph_edits(
        "[graph_edits]\nscope = \"projects\"\nprojects = [\"website\"]\nland_at = \"run-end\"\n",
    );
    let decl = parse(&text).unwrap().graph_edits.unwrap();
    assert_eq!(decl.land_at, LandAt::RunEnd);
    assert_eq!(decl.projects[0].value, "website");
    assert_eq!(decl.projects[0].line, line_of(&text, "projects = "));
}

#[test]
fn graph_edits_default_scope_is_none() {
    let decl = parse(&with_graph_edits("[graph_edits]\n"))
        .unwrap()
        .graph_edits
        .unwrap();
    assert_eq!(decl.scope.value, Scope::None);
}

#[test]
fn graph_edits_digest_ignores_layout_and_tracks_content() {
    let a = parse(&with_graph_edits(
        "[graph_edits]\nscope = \"own-subtree\"\nland_at = \"step\"\n",
    ))
    .unwrap()
    .graph_edits
    .unwrap();
    let b = parse(&with_graph_edits(
        "# note\n[graph_edits]\nscope   = \"own-subtree\"\n",
    ))
    .unwrap()
    .graph_edits
    .unwrap();
    let c = parse(&with_graph_edits(
        "[graph_edits]\nscope = \"own-project\"\n",
    ))
    .unwrap()
    .graph_edits
    .unwrap();
    assert_eq!(a.digest(), b.digest());
    assert_ne!(a.digest(), c.digest());
    assert_eq!(a.digest().len(), 64);
}

#[test]
fn graph_edits_errors_name_their_line() {
    let text = with_graph_edits("[graph_edits]\nscope = \"everything\"\n");
    let error = parse(&text).unwrap_err();
    assert_eq!(error.line, line_of(&text, "scope = "));
    assert!(error.message.contains("everything"), "{}", error.message);

    let text = with_graph_edits("[graph_edits]\nscope = \"own-project\"\nprojects = [\"web\"]\n");
    let error = parse(&text).unwrap_err();
    assert_eq!(error.line, line_of(&text, "projects = "));
    assert!(error.message.contains("projects"), "{}", error.message);

    let text = with_graph_edits("[graph_edits]\nscope = \"projects\"\nprojects = []\n");
    let error = parse(&text).unwrap_err();
    assert_eq!(error.line, line_of(&text, "scope = "));
    assert!(error.message.contains("non-empty"), "{}", error.message);

    let text = with_graph_edits("[graph_edits]\nscope = \"own-subtree\"\nland_at = \"later\"\n");
    let error = parse(&text).unwrap_err();
    assert_eq!(error.line, line_of(&text, "land_at = "));
}

#[test]
fn graph_edits_is_a_known_top_level_key() {
    let definition = parse(&with_graph_edits(
        "[graph_edits]\nscope = \"own-subtree\"\n",
    ))
    .unwrap();
    assert!(definition.unknown_keys.is_empty());
}

#[test]
fn outcome_channel_parses_and_an_unknown_value_is_an_error() {
    let text =
        format!("{BASE_TEXT}\n[nodes.a]\nkind = \"agent\"\noutcome_channel = \"report_outcome\"\n");
    let definition = parse(&text).unwrap();
    let channel = definition
        .node("a")
        .unwrap()
        .outcome_channel
        .as_ref()
        .unwrap();
    assert_eq!(channel.value, OutcomeChannel::ReportOutcome);
    assert_eq!(channel.line, line_of(&text, "outcome_channel"));

    let text = format!("{BASE_TEXT}\n[nodes.a]\nkind = \"agent\"\noutcome_channel = \"smoke\"\n");
    let error = parse(&text).unwrap_err();
    assert_eq!(error.line, line_of(&text, "outcome_channel"));
    assert!(error.message.contains("'a'"), "{}", error.message);
    assert!(error.message.contains("smoke"), "{}", error.message);
}

#[test]
fn mcp_scope_defaults_to_task_and_parses_project() {
    let text = format!("{BASE_TEXT}\n[nodes.a]\nkind = \"agent\"\n");
    assert_eq!(parse(&text).unwrap().mcp_scope, McpScope::Task);

    let text = format!("{BASE_TEXT}mcp_scope = \"project\"\n\n[nodes.a]\nkind = \"agent\"\n");
    assert_eq!(parse(&text).unwrap().mcp_scope, McpScope::Project);

    let text = format!("{BASE_TEXT}mcp_scope = \"world\"\n\n[nodes.a]\nkind = \"agent\"\n");
    assert!(parse(&text).unwrap_err().message.contains("world"));
}

#[test]
fn result_defaults_to_structured_and_parses_fenced() {
    use crate::definition::ResultMode;
    assert_eq!(parse(MINIMAL).unwrap().result, ResultMode::Structured);
    let fenced = format!("result = \"fenced\"\n{MINIMAL}");
    assert_eq!(parse(&fenced).unwrap().result, ResultMode::Fenced);
    let unknown = format!("result = \"loose\"\n{MINIMAL}");
    let error = parse(&unknown).unwrap_err();
    assert!(
        error.message.contains("unknown result 'loose'"),
        "{error:?}"
    );
}

const HEAL: &str =
    "[heal]\nmax_per_job = 1\nenabled = true\n\n[heal.review]\nrounds = 2\ntier = \"review\"\n";

fn with_heal(extra: &str) -> String {
    format!("{MINIMAL}\n{extra}")
}

#[test]
fn heal_values_carry_their_lines() {
    let text = with_heal(HEAL);
    let definition = parse(&text).unwrap();
    let heal = definition.heal.unwrap();
    let max = heal.max_per_job.unwrap();
    assert_eq!(max.value, 1);
    assert_eq!(max.line, line_of(&text, "max_per_job"));
    assert_eq!(heal.enabled.unwrap().value, true);
    assert_eq!(heal.same_key_limit, None);
    let review = heal.review.unwrap();
    assert_eq!(review.line, line_of(&text, "[heal.review]"));
    assert_eq!(review.value.rounds.unwrap().value, 2);
    assert_eq!(review.value.tier.unwrap().value, "review");
}

#[test]
fn unknown_heal_keys_are_warnings_with_lines() {
    let text = with_heal("[heal]\nmax_per_job = 1\nbogus = 1\n\n[heal.review]\nodd = 2\n");
    let definition = parse(&text).unwrap();
    let found = definition
        .warnings()
        .into_iter()
        .map(|warning| (warning.line, warning.message))
        .collect::<Vec<_>>();
    assert_eq!(
        found,
        [
            (
                line_of(&text, "bogus"),
                "unknown key 'bogus' in 'heal'".to_string()
            ),
            (
                line_of(&text, "odd"),
                "unknown key 'odd' in 'heal.review'".to_string()
            ),
        ]
    );
}

#[test]
fn a_definition_without_heal_has_none() {
    assert!(parse(MINIMAL).unwrap().heal.is_none());
    assert!(parse(FULL).unwrap().heal.is_none());
}

#[test]
fn spread_keys_parse_and_default() {
    use crate::definition::OverLimit;
    let fan_out = |text: &str| {
        let definition = parse(&FULL.replacen("width = 8", text, 1)).unwrap();
        definition.node("plan").unwrap().routes[0]
            .fan_out
            .clone()
            .unwrap()
    };
    let plain = fan_out("width = 8");
    assert!(!plain.spread);
    assert_eq!(plain.over_limit, OverLimit::Refuse);
    let spread = fan_out("width = 8, spread = true");
    assert!(spread.spread);
    assert_eq!(spread.over_limit, OverLimit::Refuse);
    let inside = fan_out("width = 8, spread = true, over_limit = \"inside\"");
    assert!(inside.spread);
    assert_eq!(inside.over_limit, OverLimit::Inside);
}

#[test]
fn width_reads_as_a_number_or_auto() {
    use crate::definition::Width;
    let fan_out = |text: &str| {
        let definition = parse(&FULL.replacen("width = 8", text, 1)).unwrap();
        definition.node("plan").unwrap().routes[0]
            .fan_out
            .clone()
            .unwrap()
    };
    let fixed = fan_out("width = 8");
    assert_eq!(fixed.width, Some(Width::Fixed(8)));
    assert_eq!((fixed.min_width, fixed.max_width), (None, None));
    assert_eq!(serde_json::to_string(&Width::Fixed(8)).unwrap(), "8");
    let auto = fan_out("width = \"auto\", spread = true, min_width = 2, max_width = 6");
    assert_eq!(auto.width, Some(Width::Auto));
    assert_eq!((auto.min_width, auto.max_width), (Some(2), Some(6)));
    assert_eq!(serde_json::to_string(&Width::Auto).unwrap(), "\"auto\"");
    assert_eq!(Width::Auto.fixed(), None);
    assert_eq!(Width::Fixed(3).fixed(), Some(3));
    assert!(parse(&FULL.replacen("width = 8", "width = \"wide\"", 1)).is_err());
}

#[test]
fn workflow_and_node_tokens_parse_with_their_lines() {
    let text = "schema = 1\nname = \"x\"\nstart = \"a\"\ntoken = \"ship\"\n\n[nodes.a]\nkind = \"agent\"\ntoken = \"work\"\n";
    let definition = parse(text).unwrap();
    assert!(definition.unknown_keys.is_empty());
    let token = definition.token.as_ref().unwrap();
    assert_eq!(token.value, "ship");
    assert_eq!(token.line, 4);
    let node_token = definition.node("a").unwrap().token.as_ref().unwrap();
    assert_eq!(node_token.value, "work");
    assert_eq!(node_token.line, 8);
    assert!(parse(MINIMAL).unwrap().token.is_none());
}
