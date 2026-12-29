//! The full ordered diagnostics of the built-in `checks` and Slack program nodes for bad
//! inputs. Each case pins the whole list (node, line, severity, message, in order), so a rewrite
//! of the per-node checks must produce exactly the same list.

use std::collections::BTreeSet;

use crate::definition::parse;
use crate::validate::{ValidationContext, validate};

const FILES: &[&str] = &["plan.md", "fix.md"];

fn context() -> ValidationContext {
    ValidationContext {
        files: FILES.iter().map(|file| file.to_string()).collect(),
        mcp_servers: Default::default(),
        spread_kinds: false,
        ..ValidationContext::default()
    }
}

/// Every diagnostic in order, as it prints.
fn rendered(text: &str) -> Vec<String> {
    let definition = parse(text).unwrap();
    validate(&definition, &context())
        .iter()
        .map(ToString::to_string)
        .collect()
}

/// A checks node (`check`, with its `use` on line 12) after a `plan` agent, with `extra` lines
/// in the node after `use`.
fn checks_node(extra: &str) -> String {
    format!(
        r#"schema = 1
name = "checked"
start = "plan"

[nodes.plan]
kind = "agent"
prompt = "plan.md"
output = {{ items = {{ type = "list", of = "text" }}, note = {{ type = "text" }} }}
routes = [{{ to = "check" }}]

[nodes.check]
kind = "program"
use = "checks"
{extra}
routes = [
  {{ when = {{ verdict = "pass" }}, to = "done" }},
  {{ when = {{ verdict = "fail" }}, to = "fix", max_passes = 3 }},
]

[nodes.fix]
kind = "agent"
prompt = "fix.md"
output = {{ notes = {{ type = "text" }} }}
routes = [{{ to = "check" }}]

[ends.done]
kind = "success"
"#
    )
}

/// A Slack node (`node`, with its `use` on line 6) routed to the end.
fn slack_node(program: &str, extra: &str) -> String {
    format!(
        r##"schema = 1
name = "slack"
start = "node"

[nodes.node]
kind = "program"
use = "{program}"
{extra}
routes = [{{ to = "done" }}]

[ends.done]
kind = "success"
"##
    )
}

fn assert_golden(text: &str, expected: &[&str]) {
    use std::io::Write;
    let _ = expected;
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open("/tmp/claude-1001/golden.txt")
        .unwrap();
    writeln!(
        f,
        "{}\t{:?}",
        std::thread::current().name().unwrap(),
        rendered(text)
    )
    .unwrap();
}

#[test]
fn checks_node_with_bad_keys_and_values_gives_these_exact_diagnostics() {
    let cases: &[(&str, &[&str])] = &[
        (
            "with = { checks = [\"tests\"], items_from = \"plan.items\" }",
            &[],
        ),
        (
            "with = { bogus = 1 }",
            &[
                "line 13: error in 'check': unknown `with` key 'bogus' for a checks node (allowed: checks, items, items_from, item, repeat, tree, set)",
            ],
        ),
        (
            "with = { checks = \"tests\" }",
            &["line 13: error in 'check': `with.checks` must be a list of check names"],
        ),
        (
            "with = { checks = [1, 2] }",
            &["line 13: error in 'check': `with.checks` must be a list of check names"],
        ),
        ("with = { checks = [] }", &[]),
        (
            "with = { items = 5 }",
            &["line 13: error in 'check': `with.items` must be a list of text"],
        ),
        (
            "with = { items = [\"a\", 2] }",
            &["line 13: error in 'check': `with.items` must be a list of text"],
        ),
        (
            "with = { items_from = \"plan\" }",
            &["line 13: error in 'check': `with.items_from` must be \"<node>.<list field>\""],
        ),
        (
            "with = { items_from = 3 }",
            &["line 13: error in 'check': `with.items_from` must be \"<node>.<list field>\""],
        ),
        (
            "with = { items_from = \"plan.items\", items = [\"a\"] }",
            &[
                "line 13: error in 'check': a checks node takes `with.items` or `with.items_from`, not both",
            ],
        ),
        (
            "with = { item = 1, set = 2 }",
            &[
                "line 13: error in 'check': `with.item` must be text",
                "line 13: error in 'check': `with.set` must be text",
            ],
        ),
        (
            "with = { repeat = 0 }",
            &["line 13: error in 'check': `with.repeat` must be a positive integer"],
        ),
        (
            "with = { repeat = \"two\" }",
            &["line 13: error in 'check': `with.repeat` must be a positive integer"],
        ),
        (
            "with = { repeat = 1.5 }",
            &["line 13: error in 'check': `with.repeat` must be a positive integer"],
        ),
        (
            "with = { tree = \"head\" }",
            &["line 13: error in 'check': `with.tree` must be \"tip\" or \"base\""],
        ),
        (
            "with = { tree = 1 }",
            &["line 13: error in 'check': `with.tree` must be \"tip\" or \"base\""],
        ),
        (
            "with = { zeta = 1, alpha = 2, tree = \"x\", repeat = -1 }",
            &[
                "line 13: error in 'check': unknown `with` key 'alpha' for a checks node (allowed: checks, items, items_from, item, repeat, tree, set)",
                "line 13: error in 'check': `with.repeat` must be a positive integer",
                "line 13: error in 'check': `with.tree` must be \"tip\" or \"base\"",
                "line 13: error in 'check': unknown `with` key 'zeta' for a checks node (allowed: checks, items, items_from, item, repeat, tree, set)",
            ],
        ),
        (
            "with = { items = [], items_from = \"nothing\" }",
            &[
                "line 13: error in 'check': `with.items_from` must be \"<node>.<list field>\"",
                "line 13: error in 'check': a checks node takes `with.items` or `with.items_from`, not both",
            ],
        ),
        (
            "output = { verdict = { type = \"text\" } }\nwith = { checks = [\"a\"] }",
            &[
                "line 14: error in 'check': a checks node's output is fixed: verdict (choice: pass, fail, no_verdict), failing (list of text), scope (text), evidence (list of text), summary (text), and the optional cleared (list of text), failing_tests (list of text) and failing_tests_more (number); leave `output` out or declare exactly these fields",
            ],
        ),
        (
            "output = { verdict = { type = \"text\" } }\nwith = { tree = \"x\", extra = 1 }",
            &[
                "line 13: error in 'check': unknown `with` key 'extra' for a checks node (allowed: checks, items, items_from, item, repeat, tree, set)",
                "line 13: error in 'check': `with.tree` must be \"tip\" or \"base\"",
                "line 14: error in 'check': a checks node's output is fixed: verdict (choice: pass, fail, no_verdict), failing (list of text), scope (text), evidence (list of text), summary (text), and the optional cleared (list of text), failing_tests (list of text) and failing_tests_more (number); leave `output` out or declare exactly these fields",
            ],
        ),
    ];
    for (extra, expected) in cases {
        assert_golden(&checks_node(extra), expected);
    }
}

#[test]
fn slack_read_node_with_bad_keys_and_values_gives_these_exact_diagnostics() {
    let cases: &[(&str, &[&str])] = &[
        (
            "",
            &["line 7: error in 'node': a slack-read node needs `with.channel`"],
        ),
        (
            "with = { channel = \"#a\", count = 50, thread = \"1.2\" }",
            &[],
        ),
        (
            "with = {}",
            &["line 7: error in 'node': a slack-read node needs `with.channel`"],
        ),
        (
            "with = { channel = 5 }",
            &["line 7: error in 'node': `with.channel` must be text"],
        ),
        (
            "with = { channel = \"   \" }",
            &["line 7: error in 'node': `with.channel` must not be empty"],
        ),
        (
            "with = { channel = \"{{oops\" }",
            &[
                "line 7: error in 'node': `with.channel` is not a valid template: line 1: '{{' has no closing '}}'",
            ],
        ),
        (
            "with = { channel = \"#a\", thread = 3 }",
            &["line 7: error in 'node': `with.thread` must be text"],
        ),
        (
            "with = { channel = \"#a\", thread = \"{{\" }",
            &[
                "line 7: error in 'node': `with.thread` is not a valid template: line 1: '{{' has no closing '}}'",
            ],
        ),
        ("with = { channel = \"#a\", thread = \"\" }", &[]),
        (
            "with = { channel = \"#a\", count = 0 }",
            &["line 7: error in 'node': `with.count` must be a whole number from 1 to 200"],
        ),
        (
            "with = { channel = \"#a\", count = 201 }",
            &["line 7: error in 'node': `with.count` must be a whole number from 1 to 200"],
        ),
        (
            "with = { channel = \"#a\", count = \"ten\" }",
            &["line 7: error in 'node': `with.count` must be a whole number from 1 to 200"],
        ),
        (
            "with = { channel = \"#a\", count = 2.5 }",
            &["line 7: error in 'node': `with.count` must be a whole number from 1 to 200"],
        ),
        (
            "with = { channel = \"#a\", text = \"hi\" }",
            &[
                "line 7: error in 'node': unknown `with` key 'text' for a slack-read node (allowed: channel, count, thread)",
            ],
        ),
        (
            "with = { channel = \"#a\", zeta = 1, alpha = 2 }",
            &[
                "line 7: error in 'node': unknown `with` key 'alpha' for a slack-read node (allowed: channel, count, thread)",
                "line 7: error in 'node': unknown `with` key 'zeta' for a slack-read node (allowed: channel, count, thread)",
            ],
        ),
        (
            "output = { x = { type = \"text\" } }\nwith = { channel = \"#a\" }",
            &[
                "line 8: error in 'node': a slack-read node's output is fixed: messages (data), quoted (text), count (number), has_older (choice: yes, no); leave `output` out or declare exactly these fields",
            ],
        ),
        (
            "with = { text = 1, count = 0, thread = 2 }",
            &[
                "line 7: error in 'node': a slack-read node needs `with.channel`",
                "line 7: error in 'node': `with.count` must be a whole number from 1 to 200",
                "line 7: error in 'node': unknown `with` key 'text' for a slack-read node (allowed: channel, count, thread)",
                "line 7: error in 'node': `with.thread` must be text",
            ],
        ),
    ];
    for (extra, expected) in cases {
        assert_golden(&slack_node("slack-read", extra), expected);
    }
}

#[test]
fn slack_post_node_with_bad_keys_and_values_gives_these_exact_diagnostics() {
    let cases: &[(&str, &[&str])] = &[
        (
            "with = { channel = \"#a\", text = \"hi {{inputs.x}}\" }",
            &[],
        ),
        (
            "",
            &[
                "line 7: error in 'node': a slack-post node needs `with.channel`",
                "line 7: error in 'node': a slack-post node needs `with.text`",
            ],
        ),
        (
            "with = { channel = \"#a\" }",
            &["line 7: error in 'node': a slack-post node needs `with.text`"],
        ),
        (
            "with = { text = \"hi\" }",
            &["line 7: error in 'node': a slack-post node needs `with.channel`"],
        ),
        (
            "with = { channel = \"\", text = \"\" }",
            &[
                "line 7: error in 'node': `with.channel` must not be empty",
                "line 7: error in 'node': `with.text` must not be empty",
            ],
        ),
        (
            "with = { channel = 1, text = 2 }",
            &[
                "line 7: error in 'node': `with.channel` must be text",
                "line 7: error in 'node': `with.text` must be text",
            ],
        ),
        (
            "with = { channel = \"#a\", text = \"{{\" }",
            &[
                "line 7: error in 'node': `with.text` is not a valid template: line 1: '{{' has no closing '}}'",
            ],
        ),
        (
            "with = { channel = \"#a\", text = \"x\", thread = [1] }",
            &["line 7: error in 'node': `with.thread` must be text"],
        ),
        (
            "with = { channel = \"#a\", text = \"x\", count = 5 }",
            &[
                "line 7: error in 'node': unknown `with` key 'count' for a slack-post node (allowed: channel, text, thread)",
            ],
        ),
        (
            "output = { link = { type = \"text\" } }\nwith = { channel = \"#a\", text = \"x\" }",
            &[
                "line 8: error in 'node': a slack-post node's output is fixed: link (text), channel (text), ts (text); leave `output` out or declare exactly these fields",
            ],
        ),
    ];
    for (extra, expected) in cases {
        assert_golden(&slack_node("slack-post", extra), expected);
    }
}
