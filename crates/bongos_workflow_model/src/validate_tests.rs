use std::collections::{BTreeMap, BTreeSet};

use crate::definition::{AgentKind, parse};
use crate::validate::{
    Ceilings, Diagnostic, Severity, SpreadLimit, ValidationContext, has_errors, strongly_connected,
    validate,
};

const VALID: &str = include_str!("../test-fixtures/valid.toml");

/// `implement_item`'s output and routes.
const IMPLEMENT_ROUTES: &str =
    "output = { summary = { type = \"text\" } }\nroutes = [{ to = \"test\" }]";
/// `fix`'s output and routes.
const FIX_ROUTES: &str = "output = { notes = { type = \"text\" } }\nroutes = [{ to = \"test\" }]";

const FILES: &[&str] = &[
    "triage.md",
    "plan.md",
    "implement_item.md",
    "run_tests.py",
    "fix.md",
    "review.md",
];

fn context() -> ValidationContext {
    ValidationContext {
        files: FILES.iter().map(|file| file.to_string()).collect(),
        mcp_servers: BTreeMap::from([(AgentKind::Claude, BTreeSet::from(["github".to_string()]))]),
        spread_kinds: false,
        ..ValidationContext::default()
    }
}

fn line_of(text: &str, needle: &str) -> usize {
    let lines = text
        .lines()
        .enumerate()
        .filter(|(_, line)| line.contains(needle))
        .map(|(index, _)| index + 1)
        .collect::<Vec<_>>();
    assert_eq!(lines.len(), 1, "`{needle}` must be on exactly one line");
    lines[0]
}

/// The valid fixture with `from` replaced by `to` exactly once.
fn mutate(from: &str, to: &str) -> String {
    assert_eq!(VALID.matches(from).count(), 1, "`{from}` must occur once");
    VALID.replacen(from, to, 1)
}

fn diagnostics_with(text: &str, context: &ValidationContext) -> Vec<Diagnostic> {
    validate(&parse(text).unwrap(), context)
}

fn diagnostics(text: &str) -> Vec<Diagnostic> {
    diagnostics_with(text, &context())
}

fn render(diagnostics: &[Diagnostic]) -> String {
    diagnostics
        .iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join("\n")
}

/// Asserts a diagnostic of `severity` for `node` on the line holding `line_needle` whose message
/// contains `message`.
fn assert_found(
    diagnostics: &[Diagnostic],
    text: &str,
    severity: Severity,
    node: Option<&str>,
    line_needle: &str,
    message: &str,
) {
    let line = line_of(text, line_needle);
    assert!(
        diagnostics.iter().any(|diagnostic| {
            diagnostic.severity == severity
                && diagnostic.node.as_deref() == node
                && diagnostic.line == line
                && diagnostic.message.contains(message)
        }),
        "expected {severity:?} for {node:?} on line {line} containing `{message}`, got:\n{}",
        render(diagnostics)
    );
}

fn assert_error(text: &str, node: Option<&str>, line_needle: &str, message: &str) {
    assert_found(
        &diagnostics(text),
        text,
        Severity::Error,
        node,
        line_needle,
        message,
    );
}

fn assert_error_with(
    text: &str,
    context: &ValidationContext,
    node: Option<&str>,
    line_needle: &str,
    message: &str,
) {
    assert_found(
        &diagnostics_with(text, context),
        text,
        Severity::Error,
        node,
        line_needle,
        message,
    );
}

fn assert_no_errors(text: &str) {
    let diagnostics = diagnostics(text);
    assert!(!has_errors(&diagnostics), "{}", render(&diagnostics));
}

#[test]
fn the_valid_definition_has_no_diagnostics() {
    let diagnostics = diagnostics(VALID);
    assert!(diagnostics.is_empty(), "{}", render(&diagnostics));
}

#[test]
fn unknown_route_target() {
    let text = mutate(
        r#"{ when = { status = "pass" }, to = "review" }"#,
        r#"{ when = { status = "pass" }, to = "reviw" }"#,
    );
    assert_error(
        &text,
        Some("test"),
        r#"to = "reviw""#,
        "route names unknown node or end 'reviw'",
    );
}

#[test]
fn unknown_start() {
    let text = mutate(r#"start = "triage""#, r#"start = "triag""#);
    assert_error(&text, None, "start = ", "start names unknown node 'triag'");
}

#[test]
fn start_at_an_end() {
    let text = mutate(r#"start = "triage""#, r#"start = "done""#);
    assert_error(
        &text,
        None,
        "start = ",
        "start must be a node, not end 'done'",
    );
}

#[test]
fn unknown_on_bound() {
    let text = mutate(r#"on_bound = "stuck""#, r#"on_bound = "stuk""#);
    assert_error(
        &text,
        Some("test"),
        "on_bound = ",
        "on_bound names unknown node or end 'stuk'",
    );
}

#[test]
fn on_bound_without_max_passes() {
    let text = mutate(
        r#"to = "fix", max_passes = 3, on_bound = "stuck""#,
        r#"to = "fix", on_bound = "stuck""#,
    );
    assert_error(
        &text,
        Some("test"),
        "on_bound = ",
        "`on_bound` needs `max_passes`",
    );
}

#[test]
fn unknown_fan_out_target() {
    let text = mutate(
        r#"to = "implement_item", width"#,
        r#"to = "implement", width"#,
    );
    assert_error(
        &text,
        Some("plan"),
        "fan_out = ",
        "fan_out.to names unknown node 'implement'",
    );
}

#[test]
fn fan_out_to_an_end() {
    let text = mutate(r#"to = "implement_item", width"#, r#"to = "done", width"#);
    assert_error(
        &text,
        Some("plan"),
        "fan_out = ",
        "fan_out.to 'done' is an end",
    );
}

#[test]
fn route_without_target() {
    let text = mutate(
        FIX_ROUTES,
        "output = { notes = { type = \"text\" } }\nroutes = [{ max_passes = 2 }]",
    );
    assert_error(
        &text,
        Some("fix"),
        "routes = [{ max_passes",
        "a route needs `to` or `fan_out`",
    );
}

#[test]
fn missing_prompt_and_script_files() {
    let mut context = context();
    context.files.remove("plan.md");
    context.files.remove("run_tests.py");
    assert_error_with(
        VALID,
        &context,
        Some("plan"),
        r#"prompt = "plan.md""#,
        "prompt file 'plan.md' is missing",
    );
    assert_error_with(
        VALID,
        &context,
        Some("test"),
        "script = ",
        "script file 'run_tests.py' is missing",
    );
}

#[test]
fn prompt_files_are_matched_after_normalizing() {
    let text = mutate(r#"prompt = "plan.md""#, r#"prompt = "./plan.md""#);
    assert_no_errors(&text);
}

#[test]
fn prompt_outside_the_definition_dir() {
    let text = mutate(r#"prompt = "plan.md""#, r#"prompt = "../plan.md""#);
    assert_error(
        &text,
        Some("plan"),
        "prompt = \"../plan.md\"",
        "must be a relative path inside the definition directory",
    );
    let text = mutate(r#"prompt = "plan.md""#, r#"prompt = "/etc/plan.md""#);
    assert_error(
        &text,
        Some("plan"),
        "prompt = \"/etc/plan.md\"",
        "must be a relative path inside the definition directory",
    );
}

#[test]
fn missing_definition_dir() {
    let context = ValidationContext {
        dir_exists: false,
        ..context()
    };
    let text = VALID.to_string();
    assert_error_with(
        &text,
        &context,
        None,
        "schema = 1",
        "the definition directory is missing",
    );
}

#[test]
fn use_naming_no_shipped_program() {
    let text = mutate(r#"use = "merge""#, r#"use = "mrege""#);
    assert_error(
        &text,
        Some("merge"),
        "use = ",
        "'mrege' is not a shipped program node (shipped: checks, document-write, group-finish-guard, group-give-back, group-update, \
         heal-check, land-group, merge, publish, queue-push, rebalance-analyze, rebalance-verify, record-append, record-read, slack-post, \
         slack-read, wait)",
    );
}

#[test]
fn node_kinds_need_their_body() {
    let text = mutate(r#"prompt = "fix.md""#, "");
    assert_error(
        &text,
        Some("fix"),
        "[nodes.fix]",
        "an agent node needs a `prompt`",
    );

    let text = mutate(r#"use = "merge""#, "");
    assert_error(
        &text,
        Some("merge"),
        "[nodes.merge]",
        "a program node needs `script` or `use`",
    );

    let text = mutate(
        r#"use = "merge""#,
        "use = \"merge\"\nscript = \"run_tests.py\"",
    );
    assert_error(
        &text,
        Some("merge"),
        "use = ",
        "a program node takes `script` or `use`, not both",
    );
}

#[test]
fn undeclared_routed_field() {
    let text = mutate(r#"{ mode = "one-shot" }"#, r#"{ mood = "one-shot" }"#);
    assert_error(
        &text,
        Some("triage"),
        "mood = ",
        "route on undeclared field 'mood'",
    );
}

#[test]
fn when_value_outside_the_choice() {
    let text = mutate(r#"{ mode = "one-shot" }"#, r#"{ mode = "oneshot" }"#);
    assert_error(
        &text,
        Some("triage"),
        r#"mode = "oneshot""#,
        "'oneshot' is not a value of choice field 'mode' (one-shot, planned)",
    );
    // The real value now has no route either.
    assert_error(
        &text,
        Some("triage"),
        "output = { mode",
        "no route for 'one-shot'",
    );
}

#[test]
fn choice_value_without_route() {
    let text = mutate(
        "  { when = { mode = \"planned\" }, to = \"plan\" },\n",
        "  { when = { mode = \"one-shot\" }, to = \"plan\" },\n",
    );
    assert_error(
        &text,
        Some("triage"),
        "output = { mode",
        "no route for 'planned' (field 'mode') and no default route",
    );
}

#[test]
fn a_default_route_covers_every_value() {
    let text = mutate(
        "  { when = { mode = \"planned\" }, to = \"plan\" },\n",
        "  { default = true, to = \"plan\" },\n",
    );
    assert_no_errors(&text);
}

#[test]
fn coverage_over_two_routed_choices() {
    let text = mutate(
        r#"output = { status = { type = "choice", values = ["pass", "fail"] } }"#,
        r#"output = { status = { type = "choice", values = ["pass", "fail"] }, flaky = { type = "choice", values = ["yes", "no"] } }"#,
    );
    let text = text.replacen(
        r#"{ when = { status = "pass" }, to = "review" }"#,
        r#"{ when = { status = "pass", flaky = "no" }, to = "review" }"#,
        1,
    );
    assert_error(
        &text,
        Some("test"),
        "flaky = { type",
        "no route for status = 'pass', flaky = 'yes' and no default route",
    );
}

#[test]
fn fan_out_over_must_be_a_list() {
    let text = mutate(r#"over = "items""#, r#"over = "design""#);
    assert_error(
        &text,
        Some("plan"),
        "fan_out = ",
        "fan_out.over field 'design' is not a list",
    );
    let text = mutate(r#"over = "items""#, r#"over = "things""#);
    assert_error(
        &text,
        Some("plan"),
        "fan_out = ",
        "fan_out.over names undeclared field 'things'",
    );
}

#[test]
fn fan_out_width_within_the_setting() {
    let text = mutate("width = 8", "width = 9");
    assert_error(
        &text,
        Some("plan"),
        "fan_out = ",
        "fan_out.width 9 is above the limit 8",
    );
}

#[test]
fn unreachable_node() {
    let text = format!(
        "{VALID}\n[nodes.orphan]\nkind = \"program\"\nuse = \"wait\"\nroutes = [{{ to = \"done\" }}]\n"
    );
    assert_error(
        &text,
        Some("orphan"),
        "[nodes.orphan]",
        "node 'orphan' is unreachable from start 'triage'",
    );
}

#[test]
fn node_that_cannot_reach_an_end() {
    let text = mutate(IMPLEMENT_ROUTES, "routes = []");
    assert_error(
        &text,
        Some("implement_item"),
        "[nodes.implement_item]",
        "node 'implement_item' cannot reach any end",
    );
}

#[test]
fn no_success_end() {
    let text = mutate("kind = \"success\"", "kind = \"failure\"");
    assert_error(&text, None, "start = ", "no success end");
}

const STUCK_END: &str = "kind = \"failure\"\nreason = \"merge conflict needs a hand\"";

#[test]
fn a_give_back_end_with_a_reason_passes() {
    let text = mutate(
        STUCK_END,
        "kind = \"give_back\"\nreason = \"no hosted job is free\"",
    );
    assert_no_errors(&text);
}

#[test]
fn a_give_back_end_without_a_reason_is_an_error() {
    let text = mutate(STUCK_END, "kind = \"give_back\"");
    assert_error(&text, Some("stuck"), "[ends.stuck]", "reason");
}

#[test]
fn a_give_back_end_with_outcomes_is_an_error() {
    let text = mutate(
        STUCK_END,
        "kind = \"give_back\"\nreason = \"no hosted job is free\"\noutcomes = [\"pr\"]",
    );
    assert_error(&text, Some("stuck"), "[ends.stuck]", "outcomes");
}

#[test]
fn success_end_not_reachable() {
    let text = mutate(
        r#"{ when = { result = "merged" }, to = "done" }"#,
        r#"{ when = { result = "merged" }, to = "stuck" }"#,
    );
    assert_error(
        &text,
        None,
        "start = ",
        "no success end is reachable from start",
    );
}

#[test]
fn promised_outcome_no_path_declares() {
    let text = mutate(r#"outcomes = ["pr"]"#, r#"outcomes = ["pr", "tasks"]"#);
    assert_error(
        &text,
        Some("done"),
        "[ends.done]",
        "end 'done' promises outcome 'tasks' but no node on a path to it declares",
    );
    // `document` is declared by `plan`, which is on one path to `done`.
    let text = mutate(r#"outcomes = ["pr"]"#, r#"outcomes = ["pr", "document"]"#);
    assert_no_errors(&text);
}

#[test]
fn cycle_without_a_bounded_edge() {
    let text = mutate(
        r#"to = "fix", max_passes = 3, on_bound = "stuck""#,
        r#"to = "fix""#,
    );
    assert_error(
        &text,
        Some("test"),
        r#"{ when = { status = "fail" }, to = "fix" }"#,
        "cycle with no bounded edge through test, fix",
    );
}

#[test]
fn cycle_with_a_bounded_edge_is_valid() {
    // The fixture loops test -> fix -> test and review -> fix -> test -> review, each through a
    // bounded edge.
    assert_no_errors(VALID);
}

#[test]
fn self_loop_without_a_bound() {
    let text = mutate(IMPLEMENT_ROUTES, r#"routes = [{ to = "implement_item" }]"#);
    assert_error(
        &text,
        Some("implement_item"),
        r#"routes = [{ to = "implement_item" }]"#,
        "cycle with no bounded edge through implement_item",
    );
}

#[test]
fn max_passes_ceiling() {
    let text = mutate(
        r#"to = "fix", max_passes = 3, on_bound"#,
        r#"to = "fix", max_passes = 21, on_bound"#,
    );
    assert_error(
        &text,
        Some("test"),
        "max_passes = 21",
        "max_passes 21 is above the ceiling 20",
    );
    let text = mutate(
        r#"to = "fix", max_passes = 3, on_bound"#,
        r#"to = "fix", max_passes = 0, on_bound"#,
    );
    assert_error(
        &text,
        Some("test"),
        "max_passes = 0",
        "max_passes must be at least 1",
    );
}

#[test]
fn branch_that_neither_joins_nor_ends() {
    let text = mutate(IMPLEMENT_ROUTES, "routes = []");
    assert_error(
        &text,
        Some("implement_item"),
        "[nodes.implement_item]",
        "in a branch of fan-out 'plan', node 'implement_item' reaches no join or end",
    );
}

#[test]
fn branch_that_ends_without_a_join_is_valid() {
    let text = r#"schema = 1
name = "branches end"
start = "a"

[nodes.a]
kind = "agent"
prompt = "a.md"
output = { items = { type = "list", of = "path" } }
routes = [{ fan_out = { over = "items", to = "b" } }]

[nodes.b]
kind = "agent"
prompt = "b.md"
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;
    let context = ValidationContext {
        files: BTreeSet::from(["a.md".to_string(), "b.md".to_string()]),
        ..ValidationContext::default()
    };
    let diagnostics = diagnostics_with(text, &context);
    assert!(diagnostics.is_empty(), "{}", render(&diagnostics));
}

#[test]
fn join_no_fan_out_feeds() {
    let text = mutate(r#"use = "merge""#, "use = \"merge\"\njoin = {}");
    assert_error(
        &text,
        Some("merge"),
        "join = {}",
        "the join on 'merge' is fed by no fan-out",
    );
}

#[test]
fn nested_fan_out_is_refused() {
    let text = mutate(
        IMPLEMENT_ROUTES,
        "output = { parts = { type = \"list\", of = \"text\" } }\nroutes = [{ fan_out = { over = \"parts\", to = \"fix\" } }]",
    );
    assert_error(
        &text,
        Some("implement_item"),
        r#"over = "parts""#,
        "a fan-out inside a branch of fan-out 'plan' is not supported in v1",
    );
}

#[test]
fn bounded_edge_leaving_a_branch_is_refused() {
    let text = mutate(
        IMPLEMENT_ROUTES,
        "output = { again = { type = \"choice\", values = [\"yes\", \"no\"] } }\nroutes = [\n  { when = { again = \"yes\" }, to = \"plan\", max_passes = 2 },\n  { when = { again = \"no\" }, to = \"test\" },\n]",
    );
    assert_error(
        &text,
        Some("implement_item"),
        r#"to = "plan", max_passes = 2"#,
        "a bounded edge from a branch of fan-out 'plan' to 'plan' outside it is not supported in v1",
    );
}

#[test]
fn fixed_fan_out_feeds_a_join() {
    let text = mutate(
        r#"routes = [{ fan_out = { over = "items", to = "implement_item", width = 8 } }]"#,
        r#"routes = [{ to = ["implement_item", "fix"] }]"#,
    );
    assert_no_errors(&text);
    let text = mutate(
        r#"routes = [{ fan_out = { over = "items", to = "implement_item", width = 8 } }]"#,
        r#"routes = [{ to = ["implement_item", "done"] }]"#,
    );
    assert_error(
        &text,
        Some("plan"),
        "routes = [{ to = [",
        "fan-out branch 'done' is an end",
    );
}

#[test]
fn gate_with_an_empty_question() {
    let text = mutate(r#"question = "Ship this?""#, r#"question = "  ""#);
    assert_error(
        &text,
        Some("review"),
        "gate = ",
        "the gate has an empty question",
    );
}

#[test]
fn retries_ceiling() {
    let text = mutate("retries = 2", "retries = 6");
    assert_error(
        &text,
        Some("triage"),
        "retries = 6",
        "retries 6 (from [defaults]) is above the ceiling 5",
    );
    // Program nodes inherit retries too.
    assert_error(
        &text,
        Some("merge"),
        "retries = 6",
        "retries 6 (from [defaults]) is above the ceiling 5",
    );
    let text = mutate(r#"prompt = "fix.md""#, "prompt = \"fix.md\"\nretries = 9");
    assert_error(
        &text,
        Some("fix"),
        "retries = 9",
        "retries 9 is above the ceiling 5",
    );
}

#[test]
fn caps_ceilings() {
    let text = mutate("max_turns = 40", "max_turns = 201");
    assert_error(
        &text,
        Some("plan"),
        "max_turns = 201",
        "max_turns 201 (from [defaults]) is above the ceiling 200",
    );
    let text = mutate(
        r#"prompt = "fix.md""#,
        "prompt = \"fix.md\"\nmax_cost_usd = 25.5",
    );
    assert_error(
        &text,
        Some("fix"),
        "max_cost_usd = 25.5",
        "max_cost_usd 25.5 is above the ceiling 25",
    );
    let text = mutate(
        r#"prompt = "fix.md""#,
        "prompt = \"fix.md\"\nmax_minutes = 0",
    );
    assert_error(
        &text,
        Some("fix"),
        "max_minutes = 0",
        "max_minutes must be above zero",
    );
    // Program nodes have their own wall-time ceiling.
    let text = mutate(
        r#"script = "run_tests.py""#,
        "script = \"run_tests.py\"\nmax_minutes = 121",
    );
    assert_error(
        &text,
        Some("test"),
        "max_minutes = 121",
        "max_minutes 121 is above the ceiling 120 (workflows.ceilings.program_max_minutes)",
    );
    let raised = ValidationContext {
        ceilings: Ceilings {
            max_turns: 300,
            ..Ceilings::default()
        },
        ..context()
    };
    let text = mutate("max_turns = 40", "max_turns = 201");
    assert!(!has_errors(&diagnostics_with(&text, &raised)));
}

#[test]
fn permission_mode_ceiling() {
    let text = mutate(
        r#"permission_mode = "acceptEdits""#,
        r#"permission_mode = "bypassPermissions""#,
    );
    assert_error(
        &text,
        Some("triage"),
        "permission_mode = ",
        "permission mode 'bypassPermissions' (from [defaults]) is not allowed",
    );
    let allowed = ValidationContext {
        ceilings: Ceilings {
            allow_bypass_permissions: true,
            ..Ceilings::default()
        },
        ..context()
    };
    assert!(!has_errors(&diagnostics_with(&text, &allowed)));

    let text = mutate(
        r#"permission_mode = "acceptEdits""#,
        r#"permission_mode = "yolo""#,
    );
    assert_error(
        &text,
        Some("triage"),
        "permission_mode = ",
        "unknown permission mode 'yolo'",
    );
}

#[test]
fn mcp_servers_must_be_installed_for_the_agent() {
    let text = mutate(
        r#""mcp__github__*"]"#,
        r#""mcp__github__*", "mcp__sentry__issues"]"#,
    );
    assert_error(
        &text,
        Some("triage"),
        "allowed_tools = ",
        "MCP server 'sentry' (from [defaults]) is not installed for claude; install it with \
         `claude mcp add`, or remove it from allowed_tools",
    );

    let text = mutate(
        r#"prompt = "fix.md""#,
        "prompt = \"fix.md\"\nallowed_tools = [\n  \"Read\",\n  \"mcp__github__create_issue\",\n]",
    );
    assert_no_errors(&text);
}

#[test]
fn bare_mcp_server_is_refused() {
    let text = mutate(
        r#"prompt = "fix.md""#,
        "prompt = \"fix.md\"\nallowed_tools = [\n  \"Read\",\n  \"mcp__github\",\n]",
    );
    assert_error(
        &text,
        Some("fix"),
        "\"mcp__github\",",
        "'mcp__github' names a server, not a tool; use mcp__github__<tool> or mcp__github__*",
    );
}

#[test]
fn program_permissions_ceiling() {
    let text = mutate("network = []", r#"network = ["crates.io"]"#);
    assert_no_errors(&text);
    let closed = ValidationContext {
        allow_network: false,
        ..context()
    };
    assert_error_with(
        &text,
        &closed,
        Some("test"),
        "permissions = ",
        "network permission (crates.io) is not allowed: workflows.programs.allow_network is false",
    );

    let text = mutate("mcp = []", r#"mcp = ["github"]"#);
    assert_error(
        &text,
        Some("test"),
        "permissions = ",
        "MCP from program nodes needs the bongos MCP server (feature 21)",
    );
}

#[test]
fn the_remote_placeholder_is_a_network_entry_that_allow_network_governs() {
    let text = mutate("network = []", r#"network = ["@remote"]"#);
    assert_no_errors(&text);
    let closed = ValidationContext {
        allow_network: false,
        ..context()
    };
    assert_error_with(
        &text,
        &closed,
        Some("test"),
        "permissions = ",
        "network permission (@remote) is not allowed: workflows.programs.allow_network is false",
    );
    for bad in ["@remotes", "@", "@Remote", "@host"] {
        let text = mutate("network = []", &format!(r#"network = ["{bad}"]"#));
        assert_error(
            &text,
            Some("test"),
            "permissions = ",
            &format!("network entry '{bad}' is not known"),
        );
    }
}

#[test]
fn node_names_are_branch_and_path_safe() {
    for bad in ["Fix", "fix me", "fix/me", "-fix", "fix.me", "fïx"] {
        let header = format!("[nodes.\"{bad}\"]");
        let text = format!("{VALID}\n{header}\nkind = \"agent\"\nprompt = \"fix.md\"\n");
        assert_error(
            &text,
            Some(bad),
            &header,
            &format!("node name '{bad}' may use only lowercase letters, digits, '-' and '_'"),
        );
    }
    let diagnostics = diagnostics(VALID);
    assert!(
        !diagnostics
            .iter()
            .any(|diagnostic| diagnostic.message.contains("may use only")),
        "{}",
        render(&diagnostics)
    );
}

#[test]
fn node_and_end_share_a_name() {
    let text = format!("{VALID}\n[ends.fix]\nkind = \"failure\"\n");
    assert_error(
        &text,
        Some("fix"),
        "[ends.fix]",
        "'fix' is both a node and an end",
    );
}

#[test]
fn unknown_keys_stay_warnings() {
    let text = mutate(r#"prompt = "fix.md""#, "prompt = \"fix.md\"\nheal = true");
    let diagnostics = diagnostics(&text);
    assert!(!has_errors(&diagnostics), "{}", render(&diagnostics));
    assert_found(
        &diagnostics,
        &text,
        Severity::Warning,
        Some("fix"),
        "heal = true",
        "unknown key 'heal' in 'fix'",
    );
}

#[test]
fn every_diagnostic_names_a_line_and_sorts_by_it() {
    let text = mutate(r#"start = "triage""#, r#"start = "nowhere""#)
        .replacen(r#"to = "review" }"#, r#"to = "reviw" }"#, 1)
        .replacen(r#"question = "Ship this?""#, r#"question = """#, 1);
    let diagnostics = diagnostics(&text);
    assert!(diagnostics.len() >= 3, "{}", render(&diagnostics));
    assert!(diagnostics.iter().all(|diagnostic| diagnostic.line > 0));
    assert!(
        diagnostics
            .windows(2)
            .all(|pair| pair[0].line <= pair[1].line)
    );
}

#[test]
fn tarjan_finds_components() {
    // 0 -> 1 -> 2 -> 0, 2 -> 3, 3 -> 3, 4 alone.
    let adjacency = vec![vec![1], vec![2], vec![0, 3], vec![3], vec![]];
    let mut components = strongly_connected(&adjacency)
        .into_iter()
        .map(|mut component| {
            component.sort_unstable();
            component
        })
        .collect::<Vec<_>>();
    components.sort();
    assert_eq!(components, vec![vec![0, 1, 2], vec![3], vec![4]]);
}

#[test]
fn permission_modes_are_the_ones_claude_accepts() {
    assert_eq!(
        crate::validate::PERMISSION_MODES,
        [
            "acceptEdits",
            "auto",
            "bypassPermissions",
            "default",
            "manual",
            "dontAsk",
            "plan"
        ]
    );
    let text = mutate(
        r#"permission_mode = "acceptEdits""#,
        r#"permission_mode = "nonsense""#,
    );
    assert_error(
        &text,
        Some("triage"),
        "permission_mode = ",
        "unknown permission mode 'nonsense'",
    );
    // `default` stays accepted next to `manual`.
    for mode in ["auto", "default", "manual", "dontAsk", "plan"] {
        let text = mutate(
            r#"permission_mode = "acceptEdits""#,
            &format!("permission_mode = \"{mode}\""),
        );
        assert!(!has_errors(&diagnostics(&text)), "{mode}");
    }
}

const CHECKS: &str = r#"schema = 1
name = "checked"
start = "plan"

[nodes.plan]
kind = "agent"
prompt = "plan.md"
output = { items = { type = "list", of = "text" }, note = { type = "text" } }
routes = [{ to = "check" }]

[nodes.check]
kind = "program"
use = "checks"
with = { checks = ["tests", "lint"], items_from = "plan.items", repeat = 2, tree = "tip" }
routes = [
  { when = { verdict = "pass" }, to = "done" },
  { when = { verdict = "fail" }, to = "fix", max_passes = 3 },
]

[nodes.fix]
kind = "agent"
prompt = "fix.md"
output = { notes = { type = "text" } }
routes = [{ to = "check" }]

[ends.done]
kind = "success"
"#;

fn checks_with(with: &str) -> String {
    let from = r#"with = { checks = ["tests", "lint"], items_from = "plan.items", repeat = 2, tree = "tip" }"#;
    assert_eq!(CHECKS.matches(from).count(), 1);
    CHECKS.replacen(from, with, 1)
}

#[test]
fn a_checks_node_gets_its_fixed_output_and_needs_no_no_verdict_route() {
    assert_no_errors(CHECKS);
    let definition = parse(CHECKS).unwrap();
    let check = definition.node("check").unwrap();
    assert!(check.is_checks());
    assert_eq!(
        check
            .output
            .iter()
            .map(|field| field.name.as_str())
            .collect::<Vec<_>>(),
        [
            "verdict",
            "failing",
            "scope",
            "evidence",
            "summary",
            "cleared",
            "failing_tests",
            "failing_tests_more",
            "failing_output",
            "failing_output_file"
        ]
    );
    assert!(check.output[5..].iter().all(|field| field.optional));
}

#[test]
fn a_declared_five_field_checks_output_still_validates_and_gets_the_failing_tests_fields() {
    let output = r#"output = { summary = { type = "text" }, verdict = { type = "choice", values = ["pass", "fail", "no_verdict"] }, failing = { type = "list", of = "text" }, scope = { type = "text" }, evidence = { type = "list", of = "text" } }"#;
    let text = CHECKS.replace(r#"use = "checks""#, &format!("use = \"checks\"\n{output}"));
    assert_no_errors(&text);
    let definition = parse(&text).unwrap();
    let check = definition.node("check").unwrap();
    for name in [
        "failing_tests",
        "failing_tests_more",
        "failing_output",
        "failing_output_file",
    ] {
        assert!(
            check
                .output
                .iter()
                .any(|field| field.name == name && field.optional),
            "{name}"
        );
    }
}

#[test]
fn a_checks_node_may_declare_exactly_its_fixed_output() {
    let output = r#"output = { summary = { type = "text" }, verdict = { type = "choice", values = ["pass", "fail", "no_verdict"] }, failing = { type = "list", of = "text" }, scope = { type = "text" }, evidence = { type = "list", of = "text" } }"#;
    let text = CHECKS.replace(r#"use = "checks""#, &format!("use = \"checks\"\n{output}"));
    assert_no_errors(&text);
    // The five required fields alone still get the optional `cleared`.
    let definition = parse(&text).unwrap();
    let check = definition.node("check").unwrap();
    assert!(
        check
            .output
            .iter()
            .any(|field| field.name == "cleared" && field.optional)
    );
}

#[test]
fn a_checks_node_may_declare_its_optional_cleared_field() {
    let output = r#"output = { summary = { type = "text" }, verdict = { type = "choice", values = ["pass", "fail", "no_verdict"] }, failing = { type = "list", of = "text" }, scope = { type = "text" }, evidence = { type = "list", of = "text" }, cleared = { type = "list", of = "text", optional = true } }"#;
    assert_no_errors(&CHECKS.replace(r#"use = "checks""#, &format!("use = \"checks\"\n{output}")));
    let required = output.replace(", optional = true", "");
    assert_error(
        &CHECKS.replace(
            r#"use = "checks""#,
            &format!("use = \"checks\"\n{required}"),
        ),
        Some("check"),
        "output = { summary",
        "a checks node's output is fixed",
    );
}

#[test]
fn a_checks_node_with_another_output_is_refused() {
    let text = CHECKS.replace(
        r#"use = "checks""#,
        "use = \"checks\"\noutput = { verdict = { type = \"choice\", values = [\"pass\", \"fail\"] } }",
    );
    assert_error(
        &text,
        Some("check"),
        "output = { verdict",
        "a checks node's output is fixed",
    );
}

#[test]
fn a_checks_node_still_needs_routes_for_pass_and_fail() {
    let text = CHECKS.replace(
        r#"  { when = { verdict = "fail" }, to = "fix", max_passes = 3 },
"#,
        "",
    );
    let diagnostics = diagnostics(&text);
    let messages = render(&diagnostics);
    assert!(
        messages.contains("no route for 'fail' (field 'verdict')"),
        "{messages}"
    );
    assert!(!messages.contains("no_verdict"), "{messages}");
}

#[test]
fn checks_with_keys_are_checked() {
    assert_no_errors(&checks_with(
        r#"with = { checks = ["tests"], items = ["a", "b"], item = "{{item}}", repeat = 1, tree = "base" }"#,
    ));
    assert_no_errors(&checks_with(""));
    assert_no_errors(&checks_with(r#"with = { set = "merge" }"#));
    for (with, message) in [
        (
            r#"with = { flavor = "red" }"#,
            "unknown `with` key 'flavor' for a checks node",
        ),
        (
            r#"with = { checks = "tests" }"#,
            "`with.checks` must be a list of check names",
        ),
        (
            r#"with = { checks = [1] }"#,
            "`with.checks` must be a list of check names",
        ),
        (
            r#"with = { items = "a" }"#,
            "`with.items` must be a list of text",
        ),
        (r#"with = { item = 3 }"#, "`with.item` must be text"),
        (r#"with = { set = 3 }"#, "`with.set` must be text"),
        (
            r#"with = { repeat = 0 }"#,
            "`with.repeat` must be a positive integer",
        ),
        (
            r#"with = { repeat = "2" }"#,
            "`with.repeat` must be a positive integer",
        ),
        (
            r#"with = { tree = "trunk" }"#,
            "`with.tree` must be \"tip\" or \"base\"",
        ),
        (
            r#"with = { items_from = "plan" }"#,
            "`with.items_from` must be \"<node>.<list field>\"",
        ),
        (
            r#"with = { items = ["a"], items_from = "plan.items" }"#,
            "takes `with.items` or `with.items_from`, not both",
        ),
        (
            r#"with = { items_from = "nobody.items" }"#,
            "`with.items_from` names unknown node 'nobody'",
        ),
        (
            r#"with = { items_from = "plan.missing" }"#,
            "`with.items_from` names undeclared field 'missing' of 'plan'",
        ),
        (
            r#"with = { items_from = "plan.note" }"#,
            "`with.items_from` field 'note' of 'plan' is not a list",
        ),
    ] {
        let text = checks_with(with);
        assert_error(&text, Some("check"), r#"use = "checks""#, message);
    }
}

#[test]
fn checks_items_from_must_name_an_earlier_node() {
    // `fix` runs before the check (it routes back to it), so its list fields may feed it.
    let text = checks_with(r#"with = { items_from = "fix.notes" }"#).replace(
        r#"output = { notes = { type = "text" } }"#,
        r#"output = { notes = { type = "list", of = "text" } }"#,
    );
    assert_no_errors(&text);

    let text = checks_with(r#"with = { items_from = "check.failing" }"#);
    assert_error(
        &text,
        Some("check"),
        r#"use = "checks""#,
        "`with.items_from` names 'check', which does not run before 'check'",
    );

    let text = checks_with(r#"with = { items_from = "report.items" }"#)
        .replace(
            r#"{ when = { verdict = "pass" }, to = "done" },"#,
            r#"{ when = { verdict = "pass" }, to = "report" },"#,
        )
        .replace(
            "[ends.done]",
            "[nodes.report]\nkind = \"agent\"\nprompt = \"review.md\"\noutput = { items = { type = \"list\", of = \"text\" } }\nroutes = [{ to = \"done\" }]\n\n[ends.done]",
        );
    assert_error(
        &text,
        Some("check"),
        r#"use = "checks""#,
        "`with.items_from` names 'report', which does not run before 'check'",
    );
}

#[test]
fn a_loop_bound_stands_in_for_max_passes_on_a_cycle() {
    let text = mutate(
        r#"to = "fix", max_passes = 3, on_bound = "stuck""#,
        r#"to = "fix""#,
    );
    let definition = parse(&text).unwrap();
    let bounded = ValidationContext {
        loop_bound: Some(5),
        ..context()
    };
    let diagnostics = validate(&definition, &bounded);
    assert!(
        !diagnostics
            .iter()
            .any(|d| d.message.contains("cycle with no bounded edge")),
        "{diagnostics:?}"
    );
    let unset = validate(&definition, &context());
    assert!(
        unset
            .iter()
            .any(|d| d.message.contains("cycle with no bounded edge")),
        "{unset:?}"
    );
}

const DISPATCHER: &str =
    "schema = 1\nname = \"lanes\"\ndescription = \"Run the project's lanes\"\ndispatcher = true\n";

#[test]
fn a_dispatcher_with_no_start_nodes_or_ends_is_valid() {
    let definition = parse(DISPATCHER).unwrap();
    assert!(definition.dispatcher);
    assert_eq!(definition.start, None);
    assert_eq!(definition.instances, Some(1));
    assert_eq!(
        validate(&definition, &ValidationContext::default()),
        Vec::new()
    );
}

#[test]
fn a_dispatcher_refuses_nodes_and_ends() {
    let text = format!(
        "{DISPATCHER}[nodes.a]\nkind = \"agent\"\nprompt = \"a.md\"\n[ends.done]\nkind = \"success\"\n"
    );
    let diagnostics = validate(&parse(&text).unwrap(), &ValidationContext::default());
    let messages: Vec<_> = diagnostics.iter().map(|d| d.message.as_str()).collect();
    assert_eq!(
        messages,
        [
            "a dispatcher declares no nodes; remove node 'a'",
            "a dispatcher declares no ends; remove end 'done'",
        ]
    );
    assert!(has_errors(&diagnostics));
}

#[test]
fn a_dispatcher_is_limited_to_one_instance_whatever_is_written() {
    let definition = parse(&format!("{DISPATCHER}instances = 4\n")).unwrap();
    assert_eq!(definition.instances, Some(1));
    assert!(!has_errors(&validate(
        &definition,
        &ValidationContext::default()
    )));
}

#[test]
fn zero_instances_is_an_error() {
    let definition = parse(&format!("{DISPATCHER}instances = 0\n")).unwrap();
    let diagnostics = validate(&definition, &ValidationContext::default());
    assert_eq!(
        diagnostics,
        [Diagnostic {
            node: None,
            line: 5,
            severity: Severity::Error,
            message: "instances must be at least 1".to_string(),
        }]
    );
    let text = VALID.replacen("start = ", "instances = 0\nstart = ", 1);
    let diagnostics = validate(&parse(&text).unwrap(), &context());
    assert!(
        diagnostics
            .iter()
            .any(|d| d.is_error() && d.message == "instances must be at least 1"),
        "{diagnostics:?}"
    );
}

#[test]
fn a_definition_that_is_not_a_dispatcher_needs_a_start() {
    let error = parse("schema = 1\nname = \"d\"\n").unwrap_err();
    assert!(error.message.contains("start"), "{error}");
}

#[test]
fn project_subject_problems_name_every_task_or_todo_input() {
    let text = "schema = 1\nname = \"d\"\nstart = \"a\"\n[inputs]\ngoal = { type = \"text\", from = \"task.goal\" }\nmode = { type = \"text\", from = \"literal:x\" }\ntodo = { type = \"text\", from = \"todo.name\" }\n[nodes.a]\nkind = \"agent\"\nprompt = \"x\"\n";
    let problems = crate::validate::project_subject_problems(&parse(text).unwrap());
    let messages: Vec<_> = problems.iter().map(|d| d.message.as_str()).collect();
    assert_eq!(
        messages,
        [
            "input goal reads task.goal; a run with no task cannot use it",
            "input todo reads todo.name; a run with no task cannot use it",
        ]
    );
    assert_eq!(problems[0].line, 5);
    assert!(problems.iter().all(Diagnostic::is_error));
}

/// A read of a channel feeding a post of the summary to another.
const SLACK: &str = r##"
schema = 1
name = "slack"
start = "read"

[nodes.read]
kind = "program"
use = "slack-read"
with = { channel = "#incidents", count = 50 }
routes = [{ to = "post" }]

[nodes.post]
kind = "program"
use = "slack-post"
with = { channel = "#releases", text = "{{nodes.read.count}} messages" }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"##;

#[test]
fn slack_nodes_get_their_fixed_output_and_check_their_with_keys_and_count() {
    assert_no_errors(SLACK);
    let definition = parse(SLACK).unwrap();
    let names = |node: &str| {
        definition
            .node(node)
            .unwrap()
            .output
            .iter()
            .map(|field| field.name.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(names("read"), ["messages", "quoted", "count", "has_older"]);
    assert_eq!(names("post"), ["link", "channel", "ts"]);

    let read_with = r##"with = { channel = "#incidents", count = 50 }"##;
    assert_no_errors(&SLACK.replace(
        read_with,
        r##"with = { channel = "{{inputs.channel}}", count = 200, thread = "1730000000.000100" }"##,
    ));
    assert_no_errors(&SLACK.replace(read_with, r#"with = { channel = "C0123", count = 1 }"#));
    let cases = [
        (
            r##"with = { channel = "#a", count = 0 }"##,
            "`with.count` must be a whole number from 1 to 200",
        ),
        (
            r##"with = { channel = "#a", count = 201 }"##,
            "`with.count` must be a whole number from 1 to 200",
        ),
        (
            r##"with = { channel = "#a", count = "ten" }"##,
            "`with.count` must be a whole number from 1 to 200",
        ),
        (
            r##"with = { channel = "#a", text = "hi" }"##,
            "unknown `with` key 'text' for a slack-read node",
        ),
        (
            r#"with = { count = 5 }"#,
            "a slack-read node needs `with.channel`",
        ),
        (r#"with = { channel = 5 }"#, "`with.channel` must be text"),
        (
            r#"with = { channel = "{{inputs" }"#,
            "`with.channel` is not a valid template",
        ),
    ];
    for (with, message) in cases {
        let text = SLACK.replace(read_with, with);
        assert_error(&text, Some("read"), r#"use = "slack-read""#, message);
    }

    let post_with = r##"with = { channel = "#releases", text = "{{nodes.read.count}} messages" }"##;
    let cases = [
        (
            r##"with = { channel = "#releases" }"##,
            "a slack-post node needs `with.text`",
        ),
        (
            r##"with = { channel = "#releases", text = "hi", count = 3 }"##,
            "unknown `with` key 'count' for a slack-post node",
        ),
        (
            r##"with = { channel = "", text = "hi" }"##,
            "`with.channel` must not be empty",
        ),
    ];
    for (with, message) in cases {
        let text = SLACK.replace(post_with, with);
        assert_error(&text, Some("post"), r#"use = "slack-post""#, message);
    }

    let declared = SLACK.replace(
        r#"use = "slack-post""#,
        "use = \"slack-post\"\noutput = { link = { type = \"text\" } }",
    );
    assert_error(
        &declared,
        Some("post"),
        "output = { link",
        "a slack-post node's output is fixed",
    );
}

#[test]
fn a_route_on_a_schema_data_field_is_refused() {
    let mut definition = parse(&mutate(
        FIX_ROUTES,
        "output = { notes = { type = \"text\" } }\nroutes = [{ when = { notes = \"x\" }, to = \"test\" }, { default = true, to = \"test\" }]",
    ))
    .unwrap();
    let fix = definition
        .nodes
        .iter_mut()
        .find(|node| node.name == "fix")
        .unwrap();
    fix.output[0].field_type = crate::definition::FieldType::Data;
    let diagnostics = validate(&definition, &context());
    assert!(
        diagnostics.iter().any(|diagnostic| diagnostic.is_error()
            && diagnostic.message == "route on data field 'notes'"),
        "{diagnostics:?}"
    );
}

#[test]
fn graph_edits_output_needs_a_declaration() {
    let field = "output = { edits = { type = \"graph_edits\" } }";
    let text = mutate(
        IMPLEMENT_ROUTES,
        &format!("{field}\nroutes = [{{ to = \"test\" }}]"),
    );
    assert_error(
        &text,
        Some("implement_item"),
        "edits = { type = \"graph_edits\" }",
        "output edits is graph_edits but the workflow declares no graph edits",
    );

    let declared = format!("{text}\n[graph_edits]\nscope = \"own-subtree\"\n");
    assert_no_errors(&declared);

    let none = format!("{text}\n[graph_edits]\nscope = \"none\"\n");
    assert_error(
        &none,
        Some("implement_item"),
        "edits = { type = \"graph_edits\" }",
        "declares no graph edits",
    );
}

/// The diagnostics that report the retired agent kind.
fn retired_agent_problems(diagnostics: &[Diagnostic]) -> Vec<&Diagnostic> {
    diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.message.contains("agent kind was retired"))
        .collect()
}

#[test]
fn a_node_naming_the_retired_agent_is_an_error() {
    let text = mutate(
        r#"prompt = "fix.md""#,
        "prompt = \"fix.md\"\nagent = \"codex\"",
    );
    let diagnostics = diagnostics(&text);
    let problems = retired_agent_problems(&diagnostics);
    assert_eq!(problems.len(), 1, "{}", render(&diagnostics));
    assert_eq!(problems[0].node.as_deref(), Some("fix"));
    assert_eq!(problems[0].line, line_of(&text, "agent = \"codex\""));
    assert_eq!(problems[0].severity, Severity::Error);
    assert_eq!(
        problems[0].message,
        "the codex agent kind was retired; use claude"
    );
    assert_eq!(problems[0].message, crate::RETIRED_AGENT_TEXT);
}

#[test]
fn a_node_inheriting_the_retired_agent_is_an_error() {
    let text = mutate(r#"agent = "claude""#, r#"agent = "codex""#);
    let diagnostics = diagnostics(&text);
    let line = line_of(&text, "agent = \"codex\"");
    let mut nodes = retired_agent_problems(&diagnostics)
        .into_iter()
        .map(|diagnostic| {
            assert_eq!(diagnostic.line, line);
            assert_eq!(diagnostic.severity, Severity::Error);
            assert_eq!(diagnostic.message, crate::RETIRED_AGENT_TEXT);
            diagnostic.node.clone().unwrap()
        })
        .collect::<Vec<_>>();
    nodes.sort();
    assert_eq!(
        nodes,
        ["fix", "implement_item", "plan", "review", "triage"],
        "{}",
        render(&diagnostics)
    );
}

#[test]
fn a_retired_agent_in_defaults_that_every_node_overrides_is_one_problem() {
    let text = mutate(r#"agent = "claude""#, r#"agent = "codex""#)
        .replace("kind = \"agent\"", "kind = \"agent\"\nagent = \"claude\"");
    let diagnostics = diagnostics(&text);
    let problems = retired_agent_problems(&diagnostics);
    assert_eq!(problems.len(), 1, "{}", render(&diagnostics));
    assert_eq!(problems[0].node, None);
    assert_eq!(problems[0].severity, Severity::Error);
    assert_eq!(problems[0].line, line_of(&text, "agent = \"codex\""));
    assert_eq!(
        problems[0].message,
        "defaults: the codex agent kind was retired; use claude"
    );
}

#[test]
fn the_claude_agent_kind_is_unchanged() {
    let text = mutate(
        r#"prompt = "fix.md""#,
        "prompt = \"fix.md\"\nagent = \"claude\"",
    );
    let diagnostics = diagnostics(&text);
    assert!(diagnostics.is_empty(), "{}", render(&diagnostics));
    let definition = parse(&text).unwrap();
    let settings = &definition.node("fix").unwrap().settings;
    assert_eq!(settings.agent, Some(AgentKind::Claude));
    assert!(!settings.retired_agent);
    assert_eq!(definition.defaults.agent, Some(AgentKind::Claude));
    assert!(!definition.defaults.retired_agent);
}

#[test]
fn a_claude_node_can_return_graph_edits() {
    let field = "output = { edits = { type = \"graph_edits\" } }";
    let claude = mutate(
        IMPLEMENT_ROUTES,
        &format!("{field}\nagent = \"claude\"\nroutes = [{{ to = \"test\" }}]"),
    );
    let claude = format!("{claude}\n[graph_edits]\nscope = \"own-subtree\"\n");
    assert_no_errors(&claude);
}

fn with_failure_reasons(table: &str) -> String {
    format!("{VALID}\n[failure_reasons]\n{table}\n")
}

#[test]
fn declared_failure_reasons_parse_and_validate() {
    let text = with_failure_reasons(
        "flaky_vpn = { class = \"environment\", wait = \"wait\" }\nbad_data = { class = \"task\" }",
    );
    let definition = parse(&text).unwrap();
    assert_eq!(definition.failure_reasons.len(), 2);
    assert_eq!(
        definition.failure_reasons[0].class,
        crate::failure::FailureClass::Environment
    );
    assert_eq!(
        definition.failure_reasons[0].wait,
        Some(crate::failure::FailureWait::Wait)
    );
    assert!(
        !has_errors(&diagnostics(&text)),
        "{}",
        render(&diagnostics(&text))
    );
}

#[test]
fn reclassifying_a_built_in_failure_reason_is_an_error() {
    for name in ["disk below floor", "disk_below_floor"] {
        let text = with_failure_reasons(&format!("\"{name}\" = {{ class = \"task\" }}"));
        assert_error(
            &text,
            None,
            name,
            "reclassifying a built-in reason is not allowed",
        );
    }
}

#[test]
fn a_wait_needs_the_environment_class() {
    let text = with_failure_reasons("bad_data = { class = \"task\", wait = \"ask\" }");
    assert_error(
        &text,
        None,
        "bad_data",
        "only valid for the environment class",
    );
}

#[test]
fn a_declared_engine_field_in_a_result_is_an_error() {
    let text = mutate(
        "output = { notes = { type = \"text\" } }",
        "output = { notes = { type = \"text\" }, bongos_x = { type = \"text\", optional = true } }",
    );
    assert_error(
        &text,
        Some("fix"),
        "bongos_x",
        "names starting with `bongos_` belong to the engine",
    );
}

#[test]
fn zero_heal_bounds_are_errors_with_lines() {
    let text = format!(
        "{VALID}\n[heal]\nmax_per_job = 0\nsame_key_limit = 1\nfix_rounds = 0\ntimeout_minutes = 0\n\n[heal.review]\nrounds = 0\ntier = \"nothing\"\n"
    );
    let found = diagnostics(&text)
        .into_iter()
        .filter(|d| d.is_error())
        .map(|d| (d.line, d.message))
        .collect::<Vec<_>>();
    assert_eq!(
        found,
        [
            (
                line_of(&text, "max_per_job"),
                "heal max_per_job must be at least 1".to_string()
            ),
            (
                line_of(&text, "fix_rounds"),
                "heal fix_rounds must be at least 1".to_string()
            ),
            (
                line_of(&text, "timeout_minutes"),
                "heal timeout_minutes must be at least 1".to_string()
            ),
            (
                text.lines().position(|line| line == "rounds = 0").unwrap() + 1,
                "heal review.rounds must be at least 1".to_string()
            ),
        ]
    );
}

const SPREAD_BRANCH: &str = "kind = \"agent\"\nprompt = \"implement_item.md\"\noutput = { summary = { type = \"text\" } }\nroutes = [{ to = \"test\" }]";

/// The valid fixture with the fan-out of `plan` carrying `keys` and `implement_item` replaced by
/// `branch` (its lines after the `[nodes.implement_item]` header).
fn spread_text(keys: &str, branch: &str) -> String {
    let text = mutate("width = 8", &format!("width = 8, {keys}"));
    assert_eq!(text.matches(SPREAD_BRANCH).count(), 1);
    text.replacen(SPREAD_BRANCH, branch, 1)
}

fn spread_context(max_branches: u32) -> ValidationContext {
    ValidationContext {
        spread_limit: Some(SpreadLimit {
            max_branches,
            setting: "workflows.spread_max_branches".to_string(),
            work_minutes: None,
        }),
        ..context()
    }
}

#[test]
fn spread_of_one_node_routed_to_the_join_validates() {
    let text = spread_text("spread = true", SPREAD_BRANCH);
    assert_no_errors(&text);
    let text = spread_text("spread = true, over_limit = \"inside\"", SPREAD_BRANCH);
    assert_no_errors(&text);
}

fn auto_text(keys: &str) -> String {
    mutate("width = 8", &format!("width = \"auto\", {keys}"))
}

#[test]
fn auto_width_validates_and_is_refused_when_incomplete() {
    assert_no_errors(&auto_text("spread = true, max_width = 4"));
    assert_no_errors(&auto_text("spread = true, min_width = 2, max_width = 4"));
    let refused = [
        ("max_width = 4", "width = \"auto\" needs spread = true"),
        ("spread = true", "width = \"auto\" needs fan_out.max_width"),
        (
            "spread = true, min_width = 5, max_width = 4",
            "fan_out.min_width 5 is above fan_out.max_width 4",
        ),
        (
            "spread = true, min_width = 0, max_width = 4",
            "fan_out.min_width must be at least 1",
        ),
    ];
    for (keys, message) in refused {
        assert_error(&auto_text(keys), Some("plan"), "fan_out = ", message);
    }
}

#[test]
fn auto_max_width_is_checked_against_the_spread_limit() {
    let text = auto_text("spread = true, max_width = 9");
    assert_error_with(
        &text,
        &spread_context(4),
        Some("plan"),
        "fan_out = ",
        "spread: max_width 9 is above the limit 4 (workflows.spread_max_branches)",
    );
}

#[test]
fn width_range_with_a_fixed_width_is_refused() {
    let text = spread_text("spread = true, max_width = 4", SPREAD_BRANCH);
    assert_error(
        &text,
        Some("plan"),
        "fan_out = ",
        "fan_out.min_width and fan_out.max_width mean nothing without width = \"auto\"",
    );
}

#[test]
fn spread_refusals() {
    let two_routes = "kind = \"agent\"\nprompt = \"implement_item.md\"\noutput = { again = { type = \"choice\", values = [\"yes\", \"no\"] } }\nroutes = [\n  { when = { again = \"yes\" }, to = \"test\" },\n  { when = { again = \"no\" }, to = \"test\" },\n]";
    let two_nodes = "kind = \"agent\"\nprompt = \"implement_item.md\"\noutput = { summary = { type = \"text\" } }\nroutes = [{ to = \"fix\" }]";
    let nested = "kind = \"agent\"\nprompt = \"implement_item.md\"\noutput = { parts = { type = \"list\", of = \"text\" } }\nroutes = [{ fan_out = { over = \"parts\", to = \"fix\" } }]";
    let gate = "kind = \"agent\"\nprompt = \"implement_item.md\"\ngate = { when = \"after\", question = \"Ok?\" }\noutput = { summary = { type = \"text\" } }\nroutes = [{ to = \"test\" }]";
    let checks = "kind = \"program\"\nuse = \"checks\"\nroutes = [{ to = \"test\" }]";
    let builtin = "kind = \"program\"\nuse = \"merge\"\nwith = { style = \"ff-or-merge\" }\noutput = { summary = { type = \"text\" } }\nroutes = [{ to = \"test\" }]";
    let bounded = "kind = \"agent\"\nprompt = \"implement_item.md\"\noutput = { summary = { type = \"text\" } }\nroutes = [{ to = \"test\", max_passes = 2 }]";
    let rows: [(&str, &str, &str); 8] = [
        (
            "spread = true",
            two_nodes,
            "spread: branch 'implement_item' has more than one node",
        ),
        (
            "spread = true",
            two_routes,
            "spread: branch 'implement_item' has more than one route out",
        ),
        (
            "spread = true",
            nested,
            "spread: branch 'implement_item' has a fan-out of its own",
        ),
        (
            "spread = true",
            gate,
            "spread: branch 'implement_item' is a gate",
        ),
        (
            "spread = true",
            checks,
            "spread: branch 'implement_item' is a checks node",
        ),
        (
            "spread = true",
            builtin,
            "spread: branch 'implement_item' is a builtin node",
        ),
        (
            "spread = true",
            bounded,
            "spread: branch 'implement_item' has a route with max_passes",
        ),
        (
            "over_limit = \"inside\"",
            SPREAD_BRANCH,
            "over_limit needs spread = true",
        ),
    ];
    for (keys, branch, message) in rows {
        let text = spread_text(keys, branch);
        let found = diagnostics(&text);
        assert!(
            found
                .iter()
                .any(|diagnostic| diagnostic.severity == Severity::Error
                    && diagnostic.node.as_deref() == Some("plan")
                    && diagnostic.line == line_of(&text, "fan_out = { over = \"items\"")
                    && diagnostic.line != 0
                    && diagnostic.message.contains(message)),
            "expected `{message}` on the fan-out route, got:\n{}",
            render(&found)
        );
    }
}

#[test]
fn spread_width_above_the_limit() {
    let text = spread_text("spread = true", SPREAD_BRANCH);
    let found = diagnostics_with(&text, &spread_context(4));
    assert_found(
        &found,
        &text,
        Severity::Error,
        Some("plan"),
        "fan_out = { over = \"items\"",
        "spread: width 8 is above the limit 4 (workflows.spread_max_branches)",
    );
    // At the limit it validates.
    let found = diagnostics_with(&text, &spread_context(8));
    assert!(!has_errors(&found), "{}", render(&found));
}

#[test]
fn spread_width_above_the_limit_with_over_limit_inside() {
    let text = spread_text("spread = true, over_limit = \"inside\"", SPREAD_BRANCH);
    let found = diagnostics_with(&text, &spread_context(4));
    assert!(!has_errors(&found), "{}", render(&found));
}

#[test]
fn spread_without_a_limit_takes_any_width() {
    let text = spread_text("spread = true", SPREAD_BRANCH);
    let context = ValidationContext {
        fan_out_width: 100,
        ..context()
    };
    let text = text.replacen("width = 8", "width = 50", 1);
    let found = diagnostics_with(&text, &context);
    assert!(!has_errors(&found), "{}", render(&found));
}

#[test]
fn a_fan_out_without_spread_keys_validates_as_before() {
    assert_no_errors(VALID);
    let found = diagnostics_with(VALID, &spread_context(1));
    assert!(!has_errors(&found), "{}", render(&found));
}

const PLAN_FAN_OUT: &str =
    "routes = [{ fan_out = { over = \"items\", to = \"implement_item\", width = 8 } }]";
const LIST_PROGRAM: &str = "\n[nodes.lint]\nkind = \"program\"\nscript = \"run_tests.py\"\nlanguage = \"python\"\npermissions = { commands = [\"cargo\"], network = [], mcp = [] }\noutput = { status = { type = \"choice\", values = [\"pass\", \"fail\"] } }\nroutes = [{ to = \"test\" }]\n";
const LIST_CHECKS: &str =
    "\n[nodes.unit]\nkind = \"program\"\nuse = \"checks\"\nroutes = [{ to = \"test\" }]\n";
const LIST_MERGE: &str = "\n[nodes.sync]\nkind = \"program\"\nuse = \"merge\"\nwith = { style = \"ff-or-merge\" }\noutput = { result = { type = \"choice\", values = [\"merged\", \"conflict\"] } }\nroutes = [{ to = \"test\" }]\n";

/// The valid fixture with the `plan` route replaced by `route` and `extra` nodes appended.
fn list_text(route: &str, extra: &[&str]) -> String {
    let mut text = mutate(PLAN_FAN_OUT, &format!("routes = [{route}]"));
    for node in extra {
        text.push_str(node);
    }
    text
}

fn kinds_context(work_minutes: Option<(u32, &str)>) -> ValidationContext {
    ValidationContext {
        spread_kinds: true,
        spread_limit: Some(SpreadLimit {
            max_branches: 64,
            setting: "workflows.spread_max_branches".to_string(),
            work_minutes: work_minutes.map(|(minutes, setting)| (minutes, setting.to_string())),
        }),
        ..context()
    }
}

#[test]
fn spread_kinds_validate_when_on() {
    let rows: [(&str, &[&str]); 2] = [
        // A checks branch.
        ("[\"unit\"]", &[LIST_CHECKS]),
        // A mixed list: agent, program and checks.
        (
            "[\"implement_item\", \"lint\", \"unit\"]",
            &[LIST_PROGRAM, LIST_CHECKS],
        ),
    ];
    for (targets, nodes) in rows {
        let text = list_text(&format!("{{ to = {targets}, spread = true }}"), nodes);
        let found = diagnostics_with(&text, &kinds_context(None));
        assert!(!has_errors(&found), "{targets}:\n{}", render(&found));
    }
    // A per-item fan-out spread takes a checks branch too.
    let text = spread_text(
        "spread = true",
        "kind = \"program\"\nuse = \"checks\"\nroutes = [{ to = \"test\" }]",
    );
    let found = diagnostics_with(&text, &kinds_context(None));
    assert!(!has_errors(&found), "{}", render(&found));
}

#[test]
fn the_default_context_lets_a_checks_node_spread() {
    assert!(ValidationContext::default().spread_kinds);
    let context = ValidationContext {
        spread_kinds: ValidationContext::default().spread_kinds,
        ..context()
    };
    let text = list_text("{ to = [\"unit\"], spread = true }", &[LIST_CHECKS]);
    let found = diagnostics_with(&text, &context);
    assert!(!has_errors(&found), "{}", render(&found));
}

#[test]
fn spread_kinds_off_refuses_as_before() {
    let text = list_text("{ to = [\"unit\"], spread = true }", &[LIST_CHECKS]);
    assert_error(
        &text,
        Some("plan"),
        "to = [\"unit\"]",
        "cannot spread; spread kinds are off",
    );
    let text = spread_text(
        "spread = true",
        "kind = \"program\"\nuse = \"checks\"\nroutes = [{ to = \"test\" }]",
    );
    assert_error(
        &text,
        Some("plan"),
        "fan_out = { over = \"items\"",
        "spread: branch 'implement_item' is a checks node",
    );
}

#[test]
fn spread_branch_builtin_other_than_checks_is_refused() {
    let text = list_text("{ to = [\"sync\"], spread = true }", &[LIST_MERGE]);
    assert_error_with(
        &text,
        &kinds_context(None),
        Some("plan"),
        "to = [\"sync\"]",
        "spread: branch 'sync' is the builtin 'merge', which cannot write to the project in a spread branch",
    );
}

#[test]
fn a_spread_list_route_naming_a_join_or_an_end_is_refused() {
    for (target, line_needle) in [
        ("test", "to = [\"unit\", \"test\"]"),
        ("done", "to = [\"unit\", \"done\"]"),
    ] {
        let text = list_text(
            &format!("{{ to = [\"unit\", \"{target}\"], spread = true }}"),
            &[LIST_CHECKS],
        );
        assert_error_with(
            &text,
            &kinds_context(None),
            Some("plan"),
            line_needle,
            &format!("spread: target '{target}' is a join/end, not a branch"),
        );
    }
    // A plain list route may still name a join.
    let text = list_text("{ to = [\"unit\", \"test\"] }", &[LIST_CHECKS]);
    let found = diagnostics_with(&text, &kinds_context(None));
    assert!(
        !found.iter().any(|d| d.message.contains("join/end")),
        "{}",
        render(&found)
    );
}

#[test]
fn spread_route_shape_refusals() {
    let rows = [
        (
            "{ to = \"unit\", spread = true }",
            "`spread` on a route needs a `to` list",
        ),
        (
            "{ to = [\"unit\"], spread = true, fan_out = { over = \"items\", to = \"unit\" } }",
            "not with `fan_out`",
        ),
        (
            "{ fan_out = { over = \"items\", to = \"unit\" }, spread = true }",
            "not with `fan_out`",
        ),
    ];
    for (route, message) in rows {
        let text = list_text(route, &[LIST_CHECKS]);
        let found = diagnostics_with(&text, &kinds_context(None));
        assert!(
            found
                .iter()
                .any(|d| d.severity == Severity::Error && d.message.contains(message)),
            "expected `{message}` for {route}, got:\n{}",
            render(&found)
        );
    }
}

#[test]
fn spread_branch_max_minutes_ceilings() {
    let program = |minutes: u32| {
        format!(
            "\n[nodes.lint]\nkind = \"program\"\nscript = \"run_tests.py\"\nlanguage = \"python\"\nmax_minutes = {minutes}\npermissions = {{ commands = [\"cargo\"], network = [], mcp = [] }}\noutput = {{ status = {{ type = \"choice\", values = [\"pass\", \"fail\"] }} }}\nroutes = [{{ to = \"test\" }}]\n"
        )
    };
    let route = "{ to = [\"lint\"], spread = true }";
    // (minutes, work limit, expected error naming the ceiling; None validates)
    let rows: [(u32, Option<(u32, &str)>, Option<&str>); 4] = [
        (150, None, None),
        (150, Some((180, "fan.job_minutes")), None),
        (
            400,
            Some((180, "fan.job_minutes")),
            Some("max_minutes 400 is above the ceiling 180 (fan.job_minutes)"),
        ),
        (
            400,
            None,
            Some("is above the ceiling 360 (workflows.ceilings.spread_max_minutes)"),
        ),
    ];
    for (minutes, work, expected) in rows {
        let text = list_text(route, &[&program(minutes)]);
        let found = diagnostics_with(&text, &kinds_context(work));
        match expected {
            None => assert!(!has_errors(&found), "{minutes}:\n{}", render(&found)),
            Some(message) => assert_found(
                &found,
                &text,
                Severity::Error,
                Some("lint"),
                &format!("max_minutes = {minutes}"),
                message,
            ),
        }
    }
    // A plain program node keeps program_max_minutes.
    let text = list_text(
        "{ to = [\"lint\", \"unit\"] }",
        &[&program(121), LIST_CHECKS],
    );
    assert_found(
        &diagnostics_with(&text, &kinds_context(None)),
        &text,
        Severity::Error,
        Some("lint"),
        "max_minutes = 121",
        "(workflows.ceilings.program_max_minutes)",
    );
}

// A `document-write` or `queue-push` node that declares no output gets its fixed one, so the
// result the built-in answers validates.
#[test]
fn project_write_nodes_get_their_fixed_output() {
    let text = r#"
schema = 1
name = "writes"
start = "doc"

[nodes.doc]
kind = "program"
use = "document-write"
with = { path = "requirements.md", text = "the requirements" }
routes = [{ to = "push" }]

[nodes.push]
kind = "program"
use = "queue-push"
with = { queue = "requests", fields = { key = "k" } }
routes = [{ to = "done" }]

[ends.done]
kind = "success"
"#;
    assert_no_errors(text);
    let definition = parse(text).unwrap();
    let names = |node: &str| {
        definition
            .node(node)
            .unwrap()
            .output
            .iter()
            .map(|field| field.name.clone())
            .collect::<Vec<_>>()
    };
    assert_eq!(names("doc"), ["document"]);
    assert_eq!(names("push"), ["item", "duplicate"]);
}

#[test]
fn fan_out_size_and_min_per_branch_parse_and_default_to_none() {
    let old = parse(&mutate("width = 8", "width = 8")).unwrap();
    let fan_out = old.node("plan").unwrap().routes[0]
        .fan_out
        .as_ref()
        .unwrap();
    assert_eq!(
        (fan_out.size.as_ref(), fan_out.min_per_branch),
        (None, None)
    );

    let sized = parse(&auto_text(
        "spread = true, max_width = 4, size = \"items\", min_per_branch = 2",
    ))
    .unwrap();
    let fan_out = sized.node("plan").unwrap().routes[0]
        .fan_out
        .as_ref()
        .unwrap();
    assert_eq!(fan_out.size.as_deref(), Some("items"));
    assert_eq!(fan_out.min_per_branch, Some(2));
}

#[test]
fn fan_out_size_refusals() {
    let fixed = mutate("width = 8", "width = 8, size = \"items\"");
    assert_error(&fixed, Some("plan"), "fan_out = ", "needs width = \"auto\"");
    let text_field = auto_text("spread = true, max_width = 4, size = \"design\"");
    assert_error(
        &text_field,
        Some("plan"),
        "fan_out = ",
        "fan_out.size field 'design' is not a number or a list",
    );
    let unknown = auto_text("spread = true, max_width = 4, size = \"nope\"");
    assert_error(
        &unknown,
        Some("plan"),
        "fan_out = ",
        "fan_out.size names undeclared field 'nope'",
    );
    let orphan = auto_text("spread = true, max_width = 4, min_per_branch = 2");
    assert_error(
        &orphan,
        Some("plan"),
        "fan_out = ",
        "fan_out.min_per_branch needs fan_out.size",
    );
    let zero = auto_text("spread = true, max_width = 4, size = \"items\", min_per_branch = 0");
    assert_error(
        &zero,
        Some("plan"),
        "fan_out = ",
        "fan_out.min_per_branch must be at least 1",
    );
    let sized = auto_text("spread = true, max_width = 4, size = \"items\", min_per_branch = 2");
    assert_no_errors(&sized);
}

const BESIDE_NODE: &str = "\n[nodes.perf]\nkind = \"agent\"\nprompt = \"review.md\"\noutput = { summary = { type = \"text\" } }\nroutes = [{ to = \"test\" }]\n";

fn beside_context() -> ValidationContext {
    ValidationContext {
        fan_beside: true,
        ..context()
    }
}

/// The valid fixture with a spread fan beside `keys` and the `perf` node appended with `perf`.
fn beside_text(keys: &str, perf: &str) -> String {
    let text = mutate("width = 8", &format!("width = 8, spread = true, {keys}"));
    format!("{text}{perf}")
}

#[test]
fn fan_out_beside_parses_and_defaults_empty() {
    let old = parse(&mutate("width = 8", "width = 8")).unwrap();
    let fan_out = old.node("plan").unwrap().routes[0]
        .fan_out
        .as_ref()
        .unwrap();
    assert!(fan_out.beside.is_empty());

    let sided = parse(&beside_text("beside = [\"perf\"]", BESIDE_NODE)).unwrap();
    let fan_out = sided.node("plan").unwrap().routes[0]
        .fan_out
        .as_ref()
        .unwrap();
    assert_eq!(fan_out.beside, ["perf"]);
    let text = beside_text("beside = [\"perf\"]", BESIDE_NODE);
    let found = diagnostics_with(&text, &beside_context());
    assert!(!has_errors(&found), "{}", render(&found));
}

#[test]
fn an_old_definition_without_beside_validates_the_same_with_the_default_on_or_off() {
    let off = ValidationContext {
        fan_beside: false,
        ..context()
    };
    let on = ValidationContext {
        fan_beside: true,
        ..context()
    };
    let old = parse(VALID).unwrap();
    assert!(old.nodes.iter().all(|node| {
        node.routes
            .iter()
            .filter_map(|route| route.fan_out.as_ref())
            .all(|fan_out| fan_out.beside.is_empty())
    }));
    let found = validate(&old, &on);
    assert!(!has_errors(&found), "{}", render(&found));
    assert_eq!(found, validate(&old, &off));
}

#[test]
fn fan_out_beside_is_refused_when_the_setting_is_off() {
    let off = ValidationContext {
        fan_beside: false,
        ..context()
    };
    let text = beside_text("beside = [\"perf\"]", BESIDE_NODE);
    assert_error_with(
        &text,
        &off,
        Some("plan"),
        "fan_out = { over = \"items\"",
        "fan_out.beside is not turned on (workflows.fan_beside)",
    );
}

#[test]
fn fan_out_beside_needs_a_spread_fan() {
    let text = mutate("width = 8", "width = 8, beside = [\"perf\"]") + BESIDE_NODE;
    assert_error_with(
        &text,
        &beside_context(),
        Some("plan"),
        "fan_out = { over = \"items\"",
        "fan_out.beside needs a spread fan",
    );
}

#[test]
fn fan_out_beside_refuses_the_fans_own_target() {
    let text = beside_text("beside = [\"implement_item\"]", "");
    assert_error_with(
        &text,
        &beside_context(),
        Some("plan"),
        "fan_out = { over = \"items\"",
        "is the fan's own `to`",
    );
}

#[test]
fn fan_out_beside_refuses_a_different_join() {
    let perf = BESIDE_NODE.replace("to = \"test\"", "to = \"gather\"");
    let gather = "\n[nodes.gather]\nkind = \"program\"\njoin = { wait = \"all\" }\nscript = \"run_tests.py\"\nlanguage = \"python\"\npermissions = { commands = [\"cargo\"], network = [], mcp = [] }\noutput = { status = { type = \"text\" } }\nroutes = [{ to = \"review\" }]\n";
    let text = beside_text("beside = [\"perf\"]", &format!("{perf}{gather}"));
    assert_error_with(
        &text,
        &beside_context(),
        Some("plan"),
        "fan_out = { over = \"items\"",
        "side node 'perf' joins 'gather', the fan joins 'test'",
    );
}

#[test]
fn a_fan_out_inside_a_side_branch_is_refused() {
    let perf = "\n[nodes.perf]\nkind = \"agent\"\nprompt = \"review.md\"\noutput = { items = { type = \"list\", of = \"text\" } }\nroutes = [{ fan_out = { over = \"items\", to = \"implement_item\", width = 2 } }]\n";
    let text = beside_text("beside = [\"perf\"]", perf);
    assert_error_with(
        &text,
        &beside_context(),
        Some("perf"),
        "width = 2",
        "a fan-out inside a branch of fan-out 'plan' is not supported in v1",
    );
}

const COLLECT_NODE: &str = "\n[nodes.collect]\nkind = \"program\"\nscript = \"run_tests.py\"\nlanguage = \"python\"\npermissions = { commands = [\"cargo\"], network = [], mcp = [] }\noutput = { status = { type = \"text\" } }\nroutes = [{ to = \"test\" }]\n";
const POST_NODE: &str = "\n[nodes.post]\nkind = \"program\"\nuse = \"slack-post\"\nwith = { channel = \"#a\", text = \"{{files.collect.timings}}\" }\nroutes = [{ to = \"review\" }]\n";
const TIMINGS: &str = "{ name = \"timings\", path = \"out/timings.json\" }";

fn files_context() -> ValidationContext {
    ValidationContext {
        branch_files: true,
        fan_beside: true,
        ..context()
    }
}

/// The valid fixture with a spread fan beside a `collect` node declaring `files` (it runs once
/// for the fan), and a `post` node after the join.
fn files_text(files: &str) -> String {
    let text = mutate(
        "width = 8",
        "width = 8, spread = true, beside = [\"collect\"]",
    );
    let text = text.replace(
        "{ when = { status = \"pass\" }, to = \"review\" }",
        "{ when = { status = \"pass\" }, to = \"post\" }",
    );
    format!("{text}{COLLECT_NODE}files = {files}\n{POST_NODE}")
}

/// `files_text` with `collect`'s `files` array holding `entries`, one per line.
fn files_entries(entries: &[&str]) -> String {
    let body: String = entries
        .iter()
        .map(|entry| format!("  {entry},\n"))
        .collect();
    files_text(&format!("[\n{body}]"))
}

fn files_errors(text: &str) -> Vec<Diagnostic> {
    diagnostics_with(text, &files_context())
}

#[test]
fn files_valid_declaration_and_reference_after_the_join_validate() {
    let text = files_entries(&[TIMINGS]);
    let found = files_errors(&text);
    assert!(!has_errors(&found), "{}", render(&found));
}

#[test]
fn files_same_name_on_two_nodes_validates() {
    let text = files_entries(&[TIMINGS]);
    let text = text.replace(
        "beside = [\"collect\"]",
        "beside = [\"collect\", \"other\"]",
    ) + &COLLECT_NODE.replace("collect", "other")
        + &format!("files = [{TIMINGS}]\n");
    let found = files_errors(&text);
    assert!(!has_errors(&found), "{}", render(&found));
}

#[test]
fn files_rules_report_the_node_and_line() {
    let off = ValidationContext {
        branch_files: false,
        ..context()
    };
    let text = files_entries(&[TIMINGS]);
    let found = diagnostics_with(&text, &off);
    assert_found(
        &found,
        &text,
        Severity::Error,
        Some("collect"),
        "files = [",
        "files is not turned on",
    );
    assert!(
        found
            .iter()
            .all(|d| !d.message.contains("files:") && !d.message.contains("{{files")),
        "{}",
        render(&found)
    );

    // (files value, needle of the line, node, message)
    let nine: Vec<String> = (0..9)
        .map(|n| format!("{{ name = \"f{n}\", path = \"out/{n}\" }}"))
        .collect();
    let nine: Vec<&str> = nine.iter().map(String::as_str).collect();
    let rows: Vec<(String, &str, &str, &str)> = vec![
        (files_entries(&nine), "files = [", "collect", "files: 9 entries"),
        (files_entries(&["{ path = \"a\" }"]), "path = \"a\"", "collect", "needs a `name`"),
        (
            files_entries(&[TIMINGS, "{ name = \"timings\", path = \"b\" }"]),
            "path = \"b\"",
            "collect",
            "name 'timings' is declared more than once",
        ),
        (
            files_entries(&["{ name = \"Bad.Name\", path = \"a\" }"]),
            "Bad.Name",
            "collect",
            "name 'Bad.Name' may use only",
        ),
        (files_entries(&["{ name = \"a\" }"]), "name = \"a\"", "collect", "needs a `path`"),
        (
            files_entries(&["{ name = \"a\", path = \"/etc/x\" }"]),
            "/etc/x",
            "collect",
            "must be relative",
        ),
        (
            files_entries(&["{ name = \"a\", path = \"out/../x\" }"]),
            "out/../x",
            "collect",
            "must not contain `..`",
        ),
        (
            files_entries(&["{ name = \"a\", path = \"x\", max_bytes = 0 }"]),
            "max_bytes = 0",
            "collect",
            "max_bytes 0 must be from 1 to 1048576",
        ),
        (
            files_entries(&["{ name = \"a\", path = \"x\", max_bytes = 1048577 }"]),
            "max_bytes = 1048577",
            "collect",
            "max_bytes 1048577 must be from 1 to 1048576",
        ),
        (
            files_entries(&["{ name = \"a\", path = \"x\", color = 1 }"]),
            "color = 1",
            "collect",
            "unknown key 'color'",
        ),
        (
            files_text("[]").replace("files = []", "files = [3]"),
            "files = [3]",
            "collect",
            "needs a `name`",
        ),
        (
            mutate(IMPLEMENT_ROUTES, &format!("{IMPLEMENT_ROUTES}\nfiles = [{TIMINGS}]")),
            "files = [",
            "implement_item",
            "an agent node cannot declare files; an agent returns its work by committing",
        ),
        (
            mutate("[nodes.merge]\n", &format!("[nodes.merge]\nfiles = [{TIMINGS}]\n")),
            "files = [",
            "merge",
            "node 'merge' is not in a fan branch",
        ),
        (
            files_entries(&[TIMINGS]).replace(
                "beside = [\"collect\"] } }]",
                "beside = [\"collect\"] } }, { fan_out = { over = \"items\", to = \"collect\", width = 2 } }]",
            ),
            "files = [",
            "collect",
            "node 'collect' is not in a fan branch",
        ),
    ];
    for (text, needle, node, message) in rows {
        assert_found(
            &files_errors(&text),
            &text,
            Severity::Error,
            Some(node),
            needle,
            message,
        );
    }
}

#[test]
fn files_references_are_checked_against_the_declarations() {
    let base = files_entries(&[TIMINGS]);
    let post = |text: &str| base.replace("{{files.collect.timings}}", text);
    let cases = [
        (post("{{files.nope.timings}}"), "undeclared node 'nope'"),
        (post("{{files.collect.nope}}"), "declares no file 'nope'"),
        (post("{{files.collect}}"), "must be files.<node>.<name>"),
        (
            base.replace(
                TIMINGS,
                "{ name = \"timings\", path = \"out/t\", optional = true }",
            ),
            "file 'timings' is optional",
        ),
    ];
    for (text, message) in cases {
        assert_found(
            &files_errors(&text),
            &text,
            Severity::Error,
            Some("post"),
            "[nodes.post]",
            message,
        );
    }
}

#[test]
fn files_reference_to_an_item_node_and_a_reader_before_the_join_are_refused() {
    // `collect` is the fan's target here, so it runs once per item.
    let item = files_entries(&[TIMINGS])
        .replace("beside = [\"collect\"]", "beside = []")
        .replace(
            "to = \"implement_item\", width = 8",
            "to = \"collect\", width = 8",
        );
    assert_error_with(
        &item,
        &files_context(),
        Some("post"),
        "[nodes.post]",
        "runs once per item",
    );
    // a reader inside the branch, before the join
    let early = files_entries(&[TIMINGS]).replace(
        "beside = [\"collect\"]",
        "beside = [\"collect\", \"early\"]",
    ) + "\n[nodes.early]\nkind = \"program\"\nuse = \"slack-post\"\nwith = { channel = \"#a\", text = \"{{files.collect.timings}}\" }\nroutes = [{ to = \"test\" }]\n";
    let found = files_errors(&early);
    assert!(
        found.iter().any(|d| d.node.as_deref() == Some("early")
            && d.message
                .contains("does not run after the join of fan 'plan'")),
        "{}",
        render(&found)
    );
}

/// `files_context` reading prompt files from `dir`, which holds `review.md` with `body`.
fn prompt_text_context(dir: &tempfile::TempDir, body: &str) -> ValidationContext {
    std::fs::write(dir.path().join("review.md"), body).unwrap();
    ValidationContext {
        prompt_dir: Some(dir.path().to_path_buf()),
        ..files_context()
    }
}

#[test]
fn a_bad_files_reference_inside_a_prompt_file_is_reported() {
    let dir = tempfile::tempdir().unwrap();
    let context = prompt_text_context(&dir, "Read {{files.collect.nope}} first.\n");
    let text = files_entries(&[TIMINGS]);
    let found = diagnostics_with(&text, &context);
    assert_found(
        &found,
        &text,
        Severity::Error,
        Some("review"),
        "prompt = \"review.md\"",
        "node 'collect' declares no file 'nope'",
    );
}

#[test]
fn a_good_files_reference_inside_a_prompt_file_passes() {
    let dir = tempfile::tempdir().unwrap();
    let context = prompt_text_context(&dir, "Read {{files.collect.timings}} first.\n");
    let text = files_entries(&[TIMINGS]);
    let found = diagnostics_with(&text, &context);
    assert!(!has_errors(&found), "{}", render(&found));
}

#[test]
fn an_unreadable_prompt_file_adds_no_diagnostic() {
    let dir = tempfile::tempdir().unwrap();
    let context = ValidationContext {
        prompt_dir: Some(dir.path().to_path_buf()),
        ..files_context()
    };
    let text = files_entries(&[TIMINGS]);
    let found = diagnostics_with(&text, &context);
    assert!(!has_errors(&found), "{}", render(&found));
}

#[test]
fn token_names_must_be_lowercase_words() {
    let good = mutate("start = \"triage\"", "start = \"triage\"\ntoken = \"ship\"").replacen(
        "purpose = \"Decide one-shot or planned\"",
        "purpose = \"Decide one-shot or planned\"\ntoken = \"work-1_a\"",
        1,
    );
    assert_no_errors(&good);

    let text = mutate(
        "start = \"triage\"",
        "start = \"triage\"\ntoken = \"Ship!\"",
    );
    assert_error(
        &text,
        None,
        "token = \"Ship!\"",
        "token name 'Ship!' is not valid",
    );

    let text = mutate(
        "purpose = \"Decide one-shot or planned\"",
        "purpose = \"Decide one-shot or planned\"\ntoken = \"1work\"",
    );
    assert_error(
        &text,
        Some("triage"),
        "token = \"1work\"",
        "token name '1work' is not valid",
    );

    let text = mutate("start = \"triage\"", "start = \"triage\"\ntoken = \"\"");
    assert_error(&text, None, "token = \"\"", "token name '' is not valid");
}
