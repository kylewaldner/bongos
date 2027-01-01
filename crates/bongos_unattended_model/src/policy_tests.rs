use std::collections::BTreeSet;

use serde_json::json;
use tempfile::TempDir;

use crate::policy::{
    ASK_TOOL, Action, Builtins, Decision, MAX_COMMAND_BYTES, MAX_COMMAND_NESTING,
    MAX_NESTED_SHELLS, Match, Mode, NESTED_AGENT, NESTED_AGENT_WORD_NOTE, NO_ASK_TOOL, Operands,
    PolicyFolder, PolicySet, Rule, Rules, SECRET_PATTERN, TASK_TOOL, TASK_UNHOOKED, ToolCall,
    decide, effective, loosening, parse_layer, parse_policy_file, simple_commands, summary_line,
    unparseable_command_message, unparseable_message,
};
use crate::secrets::{PROJECT_LIST, PatternList, SecretPatterns};

/// A project's search rules, as project data writes them.
const SEARCH_RULES: &str = r#"
[[rules]]
id = "no-recursive-grep"
match = { command = ["rg"], operands = "not_all_files", skip_operands = 1 }
action = "refuse"
message = "search one named file, or use the project's search tool"

[[rules]]
id = "no-recursive-gnu-grep"
match = { command = ["grep"], flags_any = ["-r", "-R", "--recursive"], operands = "not_all_files", skip_operands = 1 }
action = "refuse"
message = "search one named file"
"#;

/// A working tree with one file, `src/a.rs`.
fn tree() -> TempDir {
    let temp = TempDir::new().unwrap();
    std::fs::create_dir_all(temp.path().join("src")).unwrap();
    std::fs::write(temp.path().join("src/a.rs"), "fn main() {}\n").unwrap();
    temp
}

fn search_rules() -> Vec<Rule> {
    parse_policy_file(SEARCH_RULES).unwrap().rules
}

fn decide_bash(rules: &[Rule], command: &str, tree: &TempDir) -> Decision {
    decide(
        &Rules::plain(rules),
        &ToolCall::bash(command).with_cwd(tree.path()),
    )
}

fn refused_by(decision: &Decision) -> Option<&str> {
    match decision {
        Decision::Refuse { rule, .. } => Some(rule),
        _ => None,
    }
}

#[test]
fn a_tree_search_is_refused_and_one_named_file_is_allowed() {
    let tree = tree();
    let rules = search_rules();
    let refused = decide_bash(&rules, "rg pat", &tree);
    assert_eq!(
        refused,
        Decision::Refuse {
            rule: "no-recursive-grep".to_string(),
            message: "search one named file, or use the project's search tool".to_string(),
        }
    );
    assert_eq!(
        decide_bash(&rules, "rg pat src/a.rs", &tree),
        Decision::Allow
    );
}

#[test]
fn every_simple_command_of_a_pipeline_and_a_chain_is_checked() {
    let tree = tree();
    let rules = search_rules();
    for command in [
        "cat src/a.rs | rg pat",
        "rg pat | head -5",
        "ls && rg pat",
        "rg pat || true",
        "echo start; rg pat",
        "(cd src && rg pat)",
        "echo $(rg pat)",
        "echo `rg pat`",
        "if true; then rg pat; fi",
        "for f in x; do rg pat; done",
    ] {
        assert_eq!(
            refused_by(&decide_bash(&rules, command, &tree)),
            Some("no-recursive-grep"),
            "{command}"
        );
    }
    for command in [
        "cat src/a.rs | rg pat src/a.rs",
        "rg pat src/a.rs | head -5",
        "ls && rg pat src/a.rs",
        "[ -f src/a.rs ] && rg pat src/a.rs",
    ] {
        assert_eq!(
            decide_bash(&rules, command, &tree),
            Decision::Allow,
            "{command}"
        );
    }
}

#[test]
fn quoting_paths_and_prefixes_do_not_hide_the_program_or_its_operands() {
    let tree = tree();
    let rules = search_rules();
    for command in [
        // One quoted pattern holding a space and a path is still one pattern: the tree is searched.
        "rg 'x src/a.rs'",
        "rg \"x src/a.rs\"",
        "rg x\\ src/a.rs",
        "/usr/bin/rg pat",
        "\\rg pat",
        "'rg' pat",
        "r\"g\" pat",
        "FOO=1 rg pat",
        "rg pat src",
        "rg pat .",
        "rg pat src/missing.rs",
        "rg pat src/*.rs",
        "rg pat $DIR",
        "rg pat src/a.rs src",
    ] {
        assert_eq!(
            refused_by(&decide_bash(&rules, command, &tree)),
            Some("no-recursive-grep"),
            "{command}"
        );
    }
    for command in [
        "rg 'a b' src/a.rs",
        "rg -n pat src/a.rs",
        "rg pat -- src/a.rs",
        "rg -- -pat src/a.rs",
        "rg pat src/a.rs > /tmp/out",
    ] {
        assert_eq!(
            decide_bash(&rules, command, &tree),
            Decision::Allow,
            "{command}"
        );
    }
}

#[test]
fn flags_any_matches_clusters_and_long_values() {
    let tree = tree();
    let rules = search_rules();
    for command in [
        "grep -r pat src",
        "grep -rn pat src",
        "grep -nR pat",
        "grep --recursive pat .",
    ] {
        assert_eq!(
            refused_by(&decide_bash(&rules, command, &tree)),
            Some("no-recursive-gnu-grep"),
            "{command}"
        );
    }
    for command in [
        "grep pat src",
        "grep -rn pat src/a.rs",
        "grep -n pat src/a.rs",
    ] {
        assert_eq!(
            decide_bash(&rules, command, &tree),
            Decision::Allow,
            "{command}"
        );
    }
}

#[test]
fn an_unparseable_command_is_refused_under_any_command_rule() {
    let tree = tree();
    let rules = search_rules();
    for command in [
        "rg 'unterminated",
        "echo $(",
        "$PROGRAM pat",
        "r* pat",
        "`which rg` pat",
    ] {
        assert_eq!(
            decide_bash(&rules, command, &tree),
            Decision::Refuse {
                rule: "no-recursive-grep".to_string(),
                message: unparseable_message("no-recursive-grep"),
            },
            "{command}"
        );
    }
    assert_eq!(
        unparseable_message("no-recursive-grep"),
        "could not parse the command for policy `no-recursive-grep`; split it into simple commands (an arithmetic command `(( expr ))` is refused too: use `[ ]` or `test`, or `$(( expr ))` in a word)"
    );
    // A Bash call with no command at all is refused the same way.
    let call = ToolCall {
        tool_name: "Bash".to_string(),
        tool_input: json!({}),
        cwd: None,
    };
    assert_eq!(
        refused_by(&decide(&Rules::plain(&rules), &call)),
        Some("no-recursive-grep")
    );

    // With only tool rules, the shell is not read and nothing is refused for it.
    let tool_only = vec![rule("no-web", Match::tool("WebFetch"), Action::Refuse)];
    assert_eq!(
        decide_bash(&tool_only, "rg 'unterminated", &tree),
        Decision::Allow
    );
}

#[test]
fn simple_commands_keep_words_and_leave_out_assignments_and_redirects() {
    assert_eq!(
        simple_commands("A=1 rg 'a b' src/a.rs > out.txt | sort").unwrap(),
        vec![
            vec!["rg".to_string(), "a b".to_string(), "src/a.rs".to_string()],
            vec!["sort".to_string()],
        ]
    );
    assert_eq!(simple_commands("rg 'open"), None);
}

#[test]
fn nested_subshells_and_arithmetic_commands_are_seen_or_refused() {
    // The parser reads `( ( cmd ) )` as an arithmetic command, so these are refused as
    // unparseable rather than returned with no commands.
    for command in [
        "( ( claude ) )",
        "( (claude) )",
        "(( (claude) ))",
        "( ( rg pat ) )",
        "$( ( claude ) )",
        "(( claude ))",
        "((claude))",
        "(( x = $(claude) ))",
        "ls && (( 1 ))",
    ] {
        assert_eq!(simple_commands(command), None, "{command}");
    }
    let claude = vec![vec!["claude".to_string()]];
    for command in [
        "( claude )",
        "{ ( claude ); }",
        "{ { claude; }; }",
        "( ( claude ); )",
    ] {
        assert_eq!(
            simple_commands(command).as_ref(),
            Some(&claude),
            "{command}"
        );
    }
    // Inside a substitution the word parser keeps the inner parens apart, so it is seen.
    assert_eq!(
        simple_commands("echo $( ( claude ) )").unwrap()[1],
        vec!["claude".to_string()]
    );
    // A command in an arithmetic for header is seen.
    assert_eq!(
        simple_commands("for ((i=$(claude); i<3; i++)); do true; done").unwrap(),
        vec![vec!["claude".to_string()], vec!["true".to_string()]]
    );
    assert_eq!(
        simple_commands("for ((i=0; i<3; i++)); do rg pat src/a.rs; done").unwrap(),
        vec![vec![
            "rg".to_string(),
            "pat".to_string(),
            "src/a.rs".to_string()
        ]]
    );

    // Under the nested-agent rule and a declared command rule, every form is refused.
    let rules = agent_rules();
    for command in [
        "( ( claude ) )",
        "( (claude) )",
        "(( (claude) ))",
        "{ ( claude ); }",
        "$( ( claude ) )",
    ] {
        assert_eq!(
            refused_by(&decide(&rules, &ToolCall::bash(command))),
            Some(NESTED_AGENT),
            "{command}"
        );
    }
    let tree = tree();
    for command in ["( ( rg pat ) )", "( (rg pat) )", "{ ( rg pat ); }"] {
        assert_eq!(
            refused_by(&decide_bash(&search_rules(), command, &tree)),
            Some("no-recursive-grep"),
            "{command}"
        );
    }
    for command in ["( rg pat src/a.rs )", "{ ( git status ); }"] {
        assert_eq!(
            decide_bash(&search_rules(), command, &tree),
            Decision::Allow,
            "{command}"
        );
    }
}

impl Match {
    fn tool(name: &str) -> Self {
        Match {
            tool: Some(name.to_string()),
            ..Match::default()
        }
    }

    fn command(names: &[&str]) -> Self {
        Match {
            command: names.iter().map(|name| name.to_string()).collect(),
            ..Match::default()
        }
    }
}

fn rule(id: &str, matcher: Match, action: Action) -> Rule {
    Rule {
        id: id.to_string(),
        matcher,
        action,
        message: format!("{id} says no"),
        source: String::new(),
    }
}

fn call(tool: &str) -> ToolCall {
    ToolCall {
        tool_name: tool.to_string(),
        tool_input: json!({}),
        cwd: None,
    }
}

#[test]
fn a_tool_rule_matches_a_name_or_a_glob() {
    let rules = vec![
        rule("no-github", Match::tool("mcp__github__*"), Action::Refuse),
        rule("count-reads", Match::tool("Read"), Action::Count),
    ];
    let rules = Rules::plain(&rules);
    assert_eq!(
        refused_by(&decide(&rules, &call("mcp__github__create_issue"))),
        Some("no-github")
    );
    assert_eq!(decide(&rules, &call("mcp__linear__list")), Decision::Allow);
    assert_eq!(
        decide(&rules, &call("Read")),
        Decision::Count {
            rule: "count-reads".to_string()
        }
    );
}

#[test]
fn the_strongest_matching_action_wins() {
    let tree = tree();
    let rules = vec![
        rule("count-git", Match::command(&["git"]), Action::Count),
        rule("no-git", Match::command(&["git"]), Action::Refuse),
        rule("stop-deploy", Match::command(&["deploy"]), Action::Stop),
    ];
    assert_eq!(
        refused_by(&decide_bash(&rules, "git status", &tree)),
        Some("no-git")
    );
    assert_eq!(
        decide_bash(&rules, "git status && deploy prod", &tree),
        Decision::Stop {
            rule: "stop-deploy".to_string(),
            item: "policy `stop-deploy`: stop-deploy says no".to_string(),
        }
    );
}

#[test]
fn args_regex_and_flags_none_narrow_a_command_rule() {
    let tree = tree();
    let mut force = rule("no-force-push", Match::command(&["git"]), Action::Refuse);
    force.matcher.args_regex = Some("^push .*--force".to_string());
    let mut curl = rule("count-curl", Match::command(&["curl"]), Action::Count);
    curl.matcher.flags_none = vec!["--fail".to_string()];
    let rules = vec![force, curl];
    assert_eq!(
        refused_by(&decide_bash(&rules, "git push origin main --force", &tree)),
        Some("no-force-push")
    );
    assert_eq!(
        decide_bash(&rules, "git push origin main", &tree),
        Decision::Allow
    );
    assert_eq!(
        decide_bash(&rules, "curl https://example.com", &tree),
        Decision::Count {
            rule: "count-curl".to_string()
        }
    );
    assert_eq!(
        decide_bash(&rules, "curl --fail https://example.com", &tree),
        Decision::Allow
    );
}

#[test]
fn ask_once_asks_attended_refuses_unattended_and_passes_with_consent() {
    let ask = vec![rule(
        "ask-deploy",
        Match::command(&["deploy"]),
        Action::AskOnce,
    )];
    let deploy = ToolCall::bash("deploy prod");
    let attended = Rules::new(&ask, SecretPatterns::default(), BTreeSet::new(), false);
    assert_eq!(
        decide(&attended, &deploy),
        Decision::AskOnce {
            rule: "ask-deploy".to_string(),
            message:
                "needs consent for this run (`ask-deploy`): end your turn with `bongos_question`"
                    .to_string(),
        }
    );
    let unattended = Rules::new(&ask, SecretPatterns::default(), BTreeSet::new(), true);
    assert_eq!(
        decide(&unattended, &deploy),
        Decision::Refuse {
            rule: "ask-deploy".to_string(),
            message: "ask-deploy says no".to_string(),
        }
    );
    let consented = Rules::new(
        &ask,
        SecretPatterns::default(),
        BTreeSet::from(["ask-deploy".to_string()]),
        false,
    );
    assert_eq!(decide(&consented, &deploy), Decision::Allow);
}

fn ids(rules: &[Rule]) -> Vec<&str> {
    rules.iter().map(|rule| rule.id.as_str()).collect()
}

#[test]
fn with_no_declared_rules_a_node_gets_only_the_built_in_rules() {
    let unattended = Builtins {
        runner_command: Some("/usr/local/bin/claude".to_string()),
        unattended: true,
        ..Builtins::default()
    };
    assert_eq!(
        ids(&effective(&[], &[], &[], &unattended)),
        vec![
            NESTED_AGENT,
            SECRET_PATTERN,
            NO_ASK_TOOL,
            TASK_UNHOOKED,
            TASK_UNHOOKED
        ]
    );
    let attended = Builtins {
        unattended: false,
        ..unattended.clone()
    };
    assert_eq!(
        ids(&effective(&[], &[], &[], &attended)),
        vec![NESTED_AGENT, SECRET_PATTERN, TASK_UNHOOKED, TASK_UNHOOKED]
    );
    let reached = Builtins {
        hooks_reach_task_children: true,
        ..unattended
    };
    assert_eq!(
        ids(&effective(&[], &[], &[], &reached)),
        vec![NESTED_AGENT, SECRET_PATTERN, NO_ASK_TOOL]
    );
}

#[test]
fn an_unparseable_command_is_refused_under_its_own_rule_not_nested_agent() {
    let builtins = Builtins {
        runner_command: Some("claude".to_string()),
        unattended: true,
        ..Builtins::default()
    };
    let rules = Rules::plain(&effective(&[], &[], &[], &builtins));
    let decision = decide(
        &rules,
        &ToolCall::bash("git -C /x for-each-ref --format=%(refname) refs/heads"),
    );
    let Decision::Refuse { rule, message } = decision else {
        panic!("expected a refusal, got {decision:?}");
    };
    assert_eq!(rule, "unparseable-command");
    assert_ne!(rule, NESTED_AGENT);
    assert!(message.contains("parse"), "{message}");
    assert!(message.contains("quote"), "{message}");
}

#[test]
fn the_built_in_rules_refuse_a_nested_cli_the_question_tool_and_the_task_tool() {
    let builtins = Builtins {
        runner_command: Some("claude".to_string()),
        unattended: true,
        ..Builtins::default()
    };
    let rules = Rules::plain(&effective(&[], &[], &[], &builtins));
    assert_eq!(
        decide(&rules, &ToolCall::bash("cd sub && claude -p 'do it'")),
        Decision::Refuse {
            rule: NESTED_AGENT.to_string(),
            message: "use the Task or Agent tool for child agents".to_string(),
        }
    );
    assert_eq!(
        decide(&rules, &call(ASK_TOOL)),
        Decision::Refuse {
            rule: NO_ASK_TOOL.to_string(),
            message: "this run is unattended: take the recommended default and list it in `bongos_decisions`"
                .to_string(),
        }
    );
    assert_eq!(
        decide(&rules, &call(TASK_TOOL)),
        Decision::Refuse {
            rule: TASK_UNHOOKED.to_string(),
            message: "child agents are not covered by this policy on this runner".to_string(),
        }
    );
    assert_eq!(
        decide(&rules, &ToolCall::bash("cargo test")),
        Decision::Allow
    );
}

#[test]
fn the_agent_tool_is_refused_by_task_unhooked_like_the_task_tool() {
    let builtins = Builtins {
        runner_command: Some("claude".to_string()),
        unattended: true,
        ..Builtins::default()
    };
    let rules = Rules::plain(&effective(&[], &[], &[], &builtins));
    for tool in ["Task", "Agent"] {
        assert_eq!(
            decide(&rules, &call(tool)),
            Decision::Refuse {
                rule: TASK_UNHOOKED.to_string(),
                message: "child agents are not covered by this policy on this runner".to_string(),
            }
        );
    }
}

#[test]
fn the_effective_set_is_the_union_and_nothing_below_removes_a_rule_above() {
    let tree = tree();
    let project = vec![rule("no-git", Match::command(&["git"]), Action::Refuse)];
    // The node declares the same id as a count: both stay, and the refusal still wins.
    let node = vec![
        rule("no-git", Match::command(&["git"]), Action::Count),
        rule("count-ls", Match::command(&["ls"]), Action::Count),
    ];
    let workflow = project.clone();
    let rules = effective(&project, &workflow, &node, &Builtins::default());
    assert_eq!(
        ids(&rules),
        vec![
            SECRET_PATTERN,
            "no-git",
            "no-git",
            "count-ls",
            TASK_UNHOOKED,
            TASK_UNHOOKED
        ]
    );
    assert_eq!(rules[1].source, "project");
    assert_eq!(rules[2].source, "node");
    assert_eq!(
        refused_by(&decide_bash(&rules, "git status", &tree)),
        Some("no-git")
    );
    // A node with no rules of its own keeps every rule above it.
    let rules = effective(&project, &[], &[], &Builtins::default());
    assert!(ids(&rules).contains(&"no-git"));
}

#[test]
fn a_workflow_and_a_node_use_files_of_the_policy_folder() {
    let mut folder = PolicyFolder::default();
    folder.files.insert(
        "search".to_string(),
        parse_policy_file(SEARCH_RULES).unwrap(),
    );
    let workflow: toml::Value = toml::from_str(
        r#"
        use = ["search"]
        mode = "audit"
        [[rules]]
        id = "count-ls"
        match = { command = "ls" }
        action = "count"
        "#,
    )
    .unwrap();
    let layer = parse_layer(&workflow, true).unwrap();
    assert_eq!(layer.mode, Some(Mode::Audit));
    assert_eq!(layer.rules[0].matcher.command, vec!["ls".to_string()]);
    let used = folder.used(&layer.uses, "workflow").unwrap();
    assert_eq!(
        ids(&used),
        vec!["no-recursive-grep", "no-recursive-gnu-grep"]
    );
    assert_eq!(used[0].source, "workflow policy/search.toml");
    assert_eq!(
        folder.used(&["missing".to_string()], "node").unwrap_err(),
        "policy `missing` is not a file under `policy/`"
    );

    let node: toml::Value = toml::from_str(r#"mode = "audit""#).unwrap();
    assert_eq!(
        parse_layer(&node, false).unwrap_err(),
        vec!["unknown key `mode` in `policy`".to_string()]
    );
}

#[test]
fn the_mode_of_the_most_specific_layer_wins() {
    assert_eq!(Mode::layered(None, None, None), Mode::Enforce);
    assert_eq!(Mode::layered(Some(Mode::Audit), None, None), Mode::Audit);
    assert_eq!(
        Mode::layered(Some(Mode::Audit), Some(Mode::Enforce), None),
        Mode::Enforce
    );
    assert_eq!(
        Mode::layered(Some(Mode::Enforce), Some(Mode::Enforce), Some(Mode::Audit)),
        Mode::Audit
    );
}

fn problems(text: &str) -> Vec<(usize, String)> {
    parse_policy_file(text)
        .unwrap_err()
        .into_iter()
        .map(|problem| (problem.line, problem.message))
        .collect()
}

#[test]
fn the_validator_names_each_problem_and_its_line() {
    let text = r#"mode = "loose"

[[rules]]
id = "both"
match = { tool = "Grep", command = ["rg"] }
action = "refuse"
message = "m"

[[rules]]
id = "nothing"
match = { flags_any = ["-r"] }
action = "maybe"

[[rules]]
id = "secret-pattern"
match = { command = ["bin/rg"], operands = "some", args_regex = "(" }
action = "refuse"
message = "m"
extra = 1

[[rules]]
id = "tool-flags"
match = { tool = "Grep", flags_any = ["r"], skip_operands = -1 }
action = "count"

[[rules]]
id = "both"
match = { tool = "Read" }
action = "count"
"#;
    assert_eq!(
        problems(text),
        vec![
            (1, "`mode` is \"enforce\" or \"audit\"".to_string()),
            (
                3,
                "rule `both`: `match` names a `tool` or a `command`, not both".to_string()
            ),
            (
                9,
                "rule `nothing`: unknown action `maybe`; use refuse, count, ask_once or stop"
                    .to_string()
            ),
            (
                9,
                "rule `nothing`: `match` names a `tool` or a `command`".to_string()
            ),
            (14, "unknown key `extra` in a rule".to_string()),
            (
                14,
                "rule `secret-pattern`: this id belongs to a built-in rule".to_string()
            ),
            (
                14,
                "rule `secret-pattern`: `command` names program basenames, not paths: `bin/rg`"
                    .to_string()
            ),
            (
                14,
                "rule `secret-pattern`: `operands` is \"any\", \"not_all_files\" or \"none\""
                    .to_string()
            ),
            (
                14,
                "rule `secret-pattern`: `args_regex` is not a valid regular expression".to_string()
            ),
            (
                21,
                "rule `tool-flags`: `flags_any` applies only to a `command` match".to_string()
            ),
            (
                21,
                "rule `tool-flags`: `flags_any` holds flags such as `-r`, not `r`".to_string()
            ),
            (
                21,
                "rule `tool-flags`: `skip_operands` applies only to a `command` match".to_string()
            ),
            (
                21,
                "rule `tool-flags`: `skip_operands` is a number from 0".to_string()
            ),
            (26, "rule `both` is declared twice".to_string()),
        ]
    );
}

#[test]
fn the_validator_refuses_a_refusal_with_no_message_and_unknown_file_keys() {
    assert_eq!(
        problems("[[rules]]\nid = \"quiet\"\nmatch = { tool = \"Grep\" }\naction = \"refuse\"\n"),
        vec![(
            1,
            "rule `quiet`: a rule that refuses, asks or stops needs a `message` naming the route to take instead"
                .to_string()
        )]
    );
    let unknown = problems("rule = 1\n");
    assert_eq!(unknown.len(), 1);
    assert_eq!(unknown[0].0, 1);
    assert!(unknown[0].1.contains("unknown field `rule`"), "{unknown:?}");
    assert_eq!(problems("[[rules]\n")[0].0, 1);
    assert!(parse_policy_file("").unwrap().rules.is_empty());
}

fn set(rules: Vec<Rule>, mode: Option<Mode>) -> PolicySet {
    PolicySet { mode, rules }
}

#[test]
fn loosening_names_what_a_change_lets_through() {
    let grep = search_rules();
    let old = set(grep.clone(), None);

    assert!(loosening(&old, &old).is_empty());

    let mut wider = grep.clone();
    wider[0].matcher.command.push("ag".to_string());
    wider.push(rule("count-ls", Match::command(&["ls"]), Action::Count));
    assert!(loosening(&old, &set(wider, None)).is_empty());

    let mut narrower = grep.clone();
    narrower.remove(1);
    narrower[0].action = Action::Count;
    narrower[0].matcher.operands = Operands::None;
    narrower[0].matcher.skip_operands = 2;
    narrower[0].matcher.flags_none = vec!["-l".to_string()];
    assert_eq!(
        loosening(&old, &set(narrower, Some(Mode::Audit))),
        vec![
            "turns the mode to audit: nothing is refused or stopped".to_string(),
            "rule `no-recursive-grep` weakens its action from refuse to count".to_string(),
            "rule `no-recursive-grep` is skipped with `-l`".to_string(),
            "rule `no-recursive-grep` operands change from not_all_files to none".to_string(),
            "rule `no-recursive-grep` skips 2 operands instead of 1".to_string(),
            "removes rule `no-recursive-gnu-grep`".to_string(),
        ]
    );

    let mut fewer = grep;
    fewer[1].matcher.flags_any = vec!["-r".to_string()];
    fewer[1].matcher.command = vec!["egrep".to_string()];
    assert_eq!(
        loosening(&old, &set(fewer, None)),
        vec![
            "rule `no-recursive-gnu-grep` no longer matches `grep`".to_string(),
            "rule `no-recursive-gnu-grep` matches fewer flags".to_string(),
        ]
    );
}

#[test]
fn a_policy_change_has_one_summary_line() {
    let old = set(search_rules(), None);
    assert_eq!(summary_line("policy/default.toml", &old, &old), None);
    let mut rules = search_rules();
    rules.remove(1);
    rules[0].message = "use the search tool".to_string();
    rules.push(rule("count-ls", Match::command(&["ls"]), Action::Count));
    assert_eq!(
        summary_line("policy/default.toml", &old, &set(rules, None)).unwrap(),
        "policy/default.toml: adds rule `count-ls`; removes rule `no-recursive-gnu-grep`; \
         changes rule `no-recursive-grep`; loosens: removes rule `no-recursive-gnu-grep`"
    );
}

#[test]
fn a_secret_in_a_command_or_a_written_file_stops_with_the_pattern_name() {
    let token = format!("ghp_{}", "a1B2".repeat(9));
    let secrets = SecretPatterns::compile(&[PatternList::new(
        PROJECT_LIST,
        &[
            "AKIA[0-9A-Z]{16}".to_string(),
            "gh[pousr]_[A-Za-z0-9]{36}".to_string(),
        ],
    )]);
    let rules = Rules::new(
        &effective(&[], &[], &[], &Builtins::default()),
        secrets,
        BTreeSet::new(),
        false,
    );
    let stop = Decision::Stop {
        rule: SECRET_PATTERN.to_string(),
        item: "secret pattern 2 (project_repository.secret_patterns)".to_string(),
    };
    let write = ToolCall {
        tool_name: "Write".to_string(),
        tool_input: json!({ "file_path": "src/config.rs", "content": format!("const T: &str = \"{token}\";") }),
        cwd: None,
    };
    assert_eq!(decide(&rules, &write), stop);
    let edit = ToolCall {
        tool_name: "Edit".to_string(),
        tool_input: json!({ "file_path": "a", "old_string": "x", "new_string": token }),
        cwd: None,
    };
    assert_eq!(decide(&rules, &edit), stop);
    let multi = ToolCall {
        tool_name: "MultiEdit".to_string(),
        tool_input: json!({ "file_path": "a", "edits": [
            { "old_string": "x", "new_string": "y" },
            { "old_string": "z", "new_string": token },
        ] }),
        cwd: None,
    };
    assert_eq!(decide(&rules, &multi), stop);
    let notebook = ToolCall {
        tool_name: "NotebookEdit".to_string(),
        tool_input: json!({ "notebook_path": "a.ipynb", "new_source": token }),
        cwd: None,
    };
    assert_eq!(decide(&rules, &notebook), stop);
    assert_eq!(
        decide(&rules, &ToolCall::bash(&format!("export T={token}"))),
        stop
    );
    // Reading a file is not checked: only commands and written text are.
    let read = ToolCall {
        tool_name: "Read".to_string(),
        tool_input: json!({ "file_path": token }),
        cwd: None,
    };
    assert_eq!(decide(&rules, &read), Decision::Allow);
    assert!(!format!("{stop:?}").contains(&token));
}

fn agent_rules() -> Rules {
    let builtins = Builtins {
        runner_command: Some("/usr/local/bin/claude".to_string()),
        unattended: true,
        ..Builtins::default()
    };
    Rules::plain(&effective(&[], &[], &[], &builtins))
}

const AGENT_MESSAGE: &str = "use the Task or Agent tool for child agents";

#[test]
fn nested_agent_sees_the_cli_behind_wrappers_and_inside_c_lines() {
    let rules = agent_rules();
    let behind_a_word = Decision::Refuse {
        rule: NESTED_AGENT.to_string(),
        message: format!("{AGENT_MESSAGE}{NESTED_AGENT_WORD_NOTE}"),
    };
    for command in [
        "bash -c 'claude -p x'",
        "sh -lc \"cd sub && claude -p x\"",
        "bash -c \"bash -c 'claude -p x'\"",
        "env claude -p x",
        "env FOO=1 /usr/bin/claude -p x",
        "command claude -p x",
        "exec claude -p x",
        "nohup claude -p x &",
        "timeout 600 claude -p x",
        "echo task | xargs claude -p",
        "eval 'claude -p x'",
        "ls && sudo -u me claude",
    ] {
        assert_eq!(
            decide(&rules, &ToolCall::bash(command)),
            behind_a_word,
            "{command}"
        );
    }
    assert_eq!(
        decide(&rules, &ToolCall::bash("/opt/bin/claude -p x")),
        Decision::Refuse {
            rule: NESTED_AGENT.to_string(),
            message: AGENT_MESSAGE.to_string(),
        }
    );
}

#[test]
fn nested_agent_refuses_a_plain_argument_naming_the_cli_and_allows_other_mentions() {
    let rules = agent_rules();
    // The safe choice: a word that is the CLI's name is refused even as a plain argument, and
    // the refusal says how to rephrase.
    for command in ["rg claude src/", "echo claude", "grep -n claude notes.txt"] {
        let decision = decide(&rules, &ToolCall::bash(command));
        assert_eq!(refused_by(&decision), Some(NESTED_AGENT), "{command}");
        assert!(format!("{decision:?}").contains("no word is the CLI's name"));
    }
    for command in [
        "git commit -m 'fix the claude hook'",
        "cat .claude/settings.json",
        "rg 'claude -p' src/a.rs",
        "bash -c 'cargo test'",
        "gcc -c main.c",
        "tar -czf out.tgz src",
        "ls claude_notes",
    ] {
        assert_eq!(
            decide(&rules, &ToolCall::bash(command)),
            Decision::Allow,
            "{command}"
        );
    }
}

#[test]
fn nested_agent_refuses_a_c_line_it_cannot_parse_or_that_nests_too_deep() {
    let rules = agent_rules();
    let unparseable = Decision::Refuse {
        rule: NESTED_AGENT.to_string(),
        message: unparseable_message(NESTED_AGENT),
    };
    assert_eq!(
        decide(&rules, &ToolCall::bash("bash -c 'echo ('")),
        unparseable
    );
    let mut line = "true".to_string();
    for _ in 0..=MAX_NESTED_SHELLS {
        line = format!("bash -c {}", shlex::try_quote(&line).unwrap());
    }
    assert_eq!(decide(&rules, &ToolCall::bash(&line)), unparseable);
}

#[test]
fn a_command_too_long_or_nested_too_deep_is_refused_rather_than_parsed() {
    let rules = agent_rules();
    let unparseable = Decision::Refuse {
        rule: "unparseable-command".to_string(),
        message: unparseable_command_message(),
    };
    let subshells = format!("{}true{}", "(".repeat(5000), ")".repeat(5000));
    let substitutions = format!("echo {}x{}", "$(echo ".repeat(5000), ")".repeat(5000));
    let groups = format!("{}true;{}", "{ ".repeat(5000), " }".repeat(5000));
    let long = format!("echo {}", "a".repeat(MAX_COMMAND_BYTES));
    for command in [&subshells, &substitutions, &groups, &long] {
        assert_eq!(decide(&rules, &ToolCall::bash(command)), unparseable);
    }
    assert_eq!(simple_commands(&subshells), None);
    // A declared command rule refuses it the same way.
    let declared = vec![rule("no-git", Match::command(&["git"]), Action::Refuse)];
    assert_eq!(
        refused_by(&decide(
            &Rules::plain(&declared),
            &ToolCall::bash(&subshells)
        )),
        Some("no-git")
    );
    // Nesting up to the cap still parses.
    let deepest = format!(
        "echo {}x{}",
        "$(echo ".repeat(MAX_COMMAND_NESTING),
        ")".repeat(MAX_COMMAND_NESTING)
    );
    assert_eq!(
        simple_commands(&deepest).map(|commands| commands.len()),
        Some(MAX_COMMAND_NESTING + 1)
    );
    assert_eq!(decide(&rules, &ToolCall::bash(&deepest)), Decision::Allow);
}

#[test]
fn nested_agent_reads_the_line_after_the_options_of_a_c_cluster() {
    let rules = agent_rules();
    let behind_a_word = Decision::Refuse {
        rule: NESTED_AGENT.to_string(),
        message: format!("{AGENT_MESSAGE}{NESTED_AGENT_WORD_NOTE}"),
    };
    for command in [
        "bash -c -- 'claude -p x'",
        "bash -c -x 'claude -p x'",
        "bash -lc +e -- 'claude -p x'",
        "bash -c -o pipefail 'claude -p x'",
        "sudo -u me bash -c -- 'claude -p x'",
        "echo task | xargs sh -c 'claude -p \"$0\"'",
        "su -c 'claude -p x' me",
        "script -qc 'claude -p x' /dev/null",
        "flock /tmp/lock -c 'claude -p x'",
        "fish --command='claude -p x'",
    ] {
        assert_eq!(
            decide(&rules, &ToolCall::bash(command)),
            behind_a_word,
            "{command}"
        );
    }
}

#[test]
fn nested_agent_leaves_the_c_flag_of_other_programs_alone() {
    let rules = agent_rules();
    for command in [
        "python3 -c 'print(1'",
        "psql -c 'select (1'",
        "grep -c 'foo(' notes.txt",
        "node -c 'if ('",
        "gcc -c main.c",
    ] {
        assert_eq!(
            decide(&rules, &ToolCall::bash(command)),
            Decision::Allow,
            "{command}"
        );
    }
    // A shell's line that does not parse is still refused.
    assert_eq!(
        refused_by(&decide(&rules, &ToolCall::bash("bash -c -- 'echo ('"))),
        Some(NESTED_AGENT)
    );
}

#[test]
fn deeply_nested_compound_commands_are_refused_rather_than_parsed() {
    let rules = agent_rules();
    let unparseable = Decision::Refuse {
        rule: "unparseable-command".to_string(),
        message: unparseable_command_message(),
    };
    let nested = |open: &str, inner: &str, close: &str, levels: usize| {
        format!("{}{inner}{}", open.repeat(levels), close.repeat(levels))
    };
    let ifs = |levels| nested("if true; then ", "true; ", "fi; ", levels);
    let deep = 5000;
    let commands = [
        ifs(deep),
        nested("while true; do ", "true; ", "done; ", deep),
        nested("until false; do ", "true; ", "done; ", deep),
        nested("for i in 1; do ", "true; ", "done; ", deep),
        nested("case x in x) ", "true", ";; esac", deep),
        nested("[[ ( ", "a", " ) ]]", deep),
        format!("{}true", "! ".repeat(deep)),
        format!(
            "if true; then true; {}fi",
            "elif true; then true; ".repeat(deep)
        ),
        nested("{ ! ", "true; ", "}; ", deep),
        // Closers in quotes, comments or here-document bodies do not lower the count.
        nested("if true; then echo ' fi '; ", "true; ", "fi; ", deep),
        nested("if true; then echo \" fi \"; ", "true; ", "fi; ", deep),
        nested("if true; then # fi\n", "true; ", "fi; ", deep),
        nested("if true; then cat <<E\nfi\nE\n", "true; ", "fi; ", deep),
        // An expanding here-document body is read as text; its substitutions count.
        format!("cat <<E\n$({})\nE", ifs(deep)),
    ];
    for command in &commands {
        assert_eq!(
            decide(&rules, &ToolCall::bash(command)),
            unparseable,
            "{}",
            &command[..60]
        );
        assert_eq!(simple_commands(command), None, "{}", &command[..60]);
    }
    // Up to the cap still parses.
    assert_eq!(
        simple_commands(&ifs(MAX_COMMAND_NESTING)).map(|commands| commands.len()),
        Some(MAX_COMMAND_NESTING + 1)
    );
    assert_eq!(
        decide(&rules, &ToolCall::bash(&ifs(MAX_COMMAND_NESTING))),
        Decision::Allow
    );
}

#[test]
fn long_flat_command_lines_are_not_refused_for_nesting() {
    let rules = agent_rules();
    let file_body =
        "fn a() {\n    if x { y(\"(\") } else { for i in z { w('{') } }\n}\n".repeat(60);
    let commands = [
        // Many keywords one after another, not inside one another.
        "if true; then true; fi; ".repeat(100),
        "for i in 1; do true; done; ".repeat(100),
        // A literal here-document holding code with many brackets and keywords.
        format!("cat <<'EOF' > src/a.rs\n{file_body}EOF\n"),
        format!("cat <<-EOF > src/a.rs\n{file_body}\tEOF\necho done"),
        // `!` that is an argument, and brackets in quotes.
        format!("find . {}-print", "! -name a ".repeat(60)),
        format!("echo '{}' \"{}\"", "(".repeat(100), "{".repeat(100)),
        format!("echo {}", "${x} ".repeat(100)),
    ];
    for command in &commands {
        assert_eq!(
            decide(&rules, &ToolCall::bash(command)),
            Decision::Allow,
            "{}",
            &command[..40]
        );
    }
}
