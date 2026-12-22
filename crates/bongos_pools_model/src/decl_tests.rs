use std::time::Duration;

use crate::decl::{
    Action, AllDone, ExhaustedAction, FieldType, GuardCheck, On, PoolKind, PoolScope, RunResult,
    lane_fields, parse_pools, parse_queues, parse_triggers, parse_triggers_for_tests,
};
use crate::schedule::{Schedule, TimeOfDay};

const POOLS: &str = r#"schema = 1
[[pool]]
name = "jobs"
kind = "rw"
scope = "project"
hold_while_waiting = false
max_hold = "4h"
releasable = false

[[pool]]
name = "compile"
kind = "slots"
size = 1
guard = { free_memory_gb = 4 }
settle_seconds = 5

[[pool]]
name = "disk"
kind = "slots"
size = 2
guard = { free_disk_gb = 20, path = "{project_folder}" }

[[pool]]
name = "swap"
kind = "slots"
size = 1
guard = { script = "pools/scripts/enough-swap" }

[[pool]]
name = "free-memory"
kind = "guard"
guard = { free_memory_gb = 8 }
"#;

#[test]
fn pool_examples_parse() {
    let parsed = parse_pools(POOLS).unwrap();
    assert_eq!(parsed.diagnostics, vec![]);
    let names: Vec<_> = parsed.decls.iter().map(|pool| pool.name.as_str()).collect();
    assert_eq!(names, ["jobs", "compile", "disk", "swap", "free-memory"]);
    let jobs = &parsed.decls[0];
    assert_eq!(jobs.kind, PoolKind::Rw);
    assert_eq!(jobs.scope, PoolScope::Project);
    assert_eq!(jobs.max_hold.as_deref(), Some("4h"));
    assert_eq!(jobs.line, 2);
    assert_eq!(jobs.key_line("max_hold"), 7);
    let compile = &parsed.decls[1];
    assert_eq!(compile.size, Some(1));
    assert_eq!(compile.settle_seconds, Some(5));
    assert_eq!(
        compile.guard.as_ref().map(|guard| &guard.check),
        Some(&GuardCheck::FreeMemoryGb(4.0))
    );
    assert_eq!(
        parsed.decls[2].guard.as_ref().map(|guard| &guard.check),
        Some(&GuardCheck::FreeDiskGb {
            gb: 20.0,
            path: Some("{project_folder}".to_string())
        })
    );
    assert_eq!(
        parsed.decls[3].guard.as_ref().map(|guard| &guard.check),
        Some(&GuardCheck::Script("pools/scripts/enough-swap".to_string()))
    );
    assert_eq!(parsed.decls[4].kind, PoolKind::Guard);
}

#[test]
fn blank_text_declares_nothing() {
    for text in ["", "  \n\n"] {
        assert!(parse_pools(text).unwrap().decls.is_empty());
        assert!(parse_queues(text).unwrap().decls.is_empty());
        assert!(parse_triggers(text).unwrap().decls.is_empty());
    }
}

#[test]
fn unknown_keys_are_errors_with_lines() {
    let parsed =
        parse_pools("schema = 1\nextra = 1\n[[pool]]\nname = \"a\"\nkind = \"rw\"\nsise = 2\n")
            .unwrap();
    let lines: Vec<_> = parsed.diagnostics.iter().map(|d| d.line).collect();
    assert_eq!(lines, vec![2, 6]);
    assert!(parsed.diagnostics[1].message.contains("sise"));
    let parsed =
        parse_pools("schema = 1\n[[pool]]\nname = \"a\"\nkind = \"guard\"\nguard = { free_memory_gb = 1, bogus = 2 }\n")
            .unwrap();
    assert_eq!(parsed.diagnostics[0].line, 5);
}

#[test]
fn syntax_and_schema_errors_name_a_line() {
    let error = parse_pools("schema = 1\n[[pool]\n").unwrap_err();
    assert_eq!(error.line, 2);
    let error = parse_queues("schema = 2\n").unwrap_err();
    assert_eq!(error.line, 1);
    assert!(error.message.contains("unsupported schema"));
}

#[test]
fn queue_example_parses() {
    let text = r#"schema = 1
[[queue]]
name = "fixes"
item = { test = { type = "text" }, task = { type = "task", optional = true }, note = { type = "text", optional = true } }
task_field = "task"
max_attempts = 3
on_exhausted = "notify"
unattended = true
"#;
    let parsed = parse_queues(text).unwrap();
    assert_eq!(parsed.diagnostics, vec![]);
    let queue = &parsed.decls[0];
    assert_eq!(queue.name, "fixes");
    assert_eq!(queue.item.len(), 3);
    let task = queue
        .item
        .iter()
        .find(|field| field.name == "task")
        .unwrap();
    assert_eq!(task.ty, FieldType::Task);
    assert!(task.optional);
    assert_eq!(queue.task_field.as_deref(), Some("task"));
    assert_eq!(queue.max_attempts, Some(3));
    assert_eq!(queue.on_exhausted, ExhaustedAction::Notify);
    assert_eq!(queue.unattended, Some(true));
    assert_eq!(queue.key_line("task_field"), 5);
}

/// The `on_exhausted` of a queue with `on_exhausted = <value>` (or none when `None`), and the
/// diagnostics of the file.
fn on_exhausted_of(value: Option<&str>) -> (ExhaustedAction, Vec<(usize, String)>) {
    let line = value.map_or(String::new(), |value| {
        format!("on_exhausted = \"{value}\"\n")
    });
    let text = format!("schema = 1\n[[queue]]\nname = \"fixes\"\n{line}");
    let parsed = parse_queues(&text).unwrap();
    let diagnostics = parsed
        .diagnostics
        .iter()
        .map(|diagnostic| (diagnostic.line, diagnostic.message.clone()))
        .collect();
    (parsed.decls[0].on_exhausted, diagnostics)
}

#[test]
fn on_exhausted_parses_repair_beside_notify_and_stop() {
    assert_eq!(on_exhausted_of(None), (ExhaustedAction::Notify, vec![]));
    assert_eq!(
        on_exhausted_of(Some("notify")),
        (ExhaustedAction::Notify, vec![])
    );
    assert_eq!(
        on_exhausted_of(Some("stop")),
        (ExhaustedAction::Stop, vec![])
    );
    assert_eq!(
        on_exhausted_of(Some("repair")),
        (ExhaustedAction::Repair, vec![])
    );
}

#[test]
fn an_unknown_on_exhausted_is_refused_on_its_line_and_reads_as_notify() {
    assert_eq!(
        on_exhausted_of(Some("mend")),
        (
            ExhaustedAction::Notify,
            vec![(
                4,
                "queue `fixes`: on_exhausted must be notify, stop or repair, not \"mend\""
                    .to_string()
            )]
        )
    );
}

const TRIGGERS: &str = r#"schema = 1
[[trigger]]
name = "nightly-check"
title = "nightly check"
on = { timer = { at = ["03:00"] } }
catch_up = false
action = { workflow = "release check", task = "0193abc", inputs = { mode = "literal:full" } }
unattended = true

[[trigger]]
name = "release-build"
on = { all_done = { work_kind = "feature" } }
action = { workflow = "build release", repo = "app", base = "main", merge_into = "release" }

[[trigger]]
name = "triage"
on = { queue = "reports", consume = true }
action = { workflow = "triage report", inputs = { report = "item.text" } }

[[trigger]]
name = "requeue-to-fixes"
on = { run_ended = { workflow = "release check", result = "failed" } }
action = { push = { queue = "fixes", fields = { test = "literal:see the release check run" } } }

[[trigger]]
name = "start-lanes"
on = { task_done = "0193def" }
action = { dispatcher = {} }

[[trigger]]
name = "weekly"
on = { timer = { every = "1d" } }
action = { dispatcher = {} }

[[trigger]]
name = "under"
on = { all_done = { under = "0193abc" } }
action = { dispatcher = {} }
"#;

#[test]
fn trigger_examples_parse() {
    let parsed = parse_triggers(TRIGGERS).unwrap();
    assert_eq!(parsed.diagnostics, vec![]);
    let decls = &parsed.decls;
    assert_eq!(decls.len(), 7);
    assert_eq!(decls[0].title.as_deref(), Some("nightly check"));
    assert_eq!(
        decls[0].on,
        On::Timer(Schedule::At {
            times: vec![TimeOfDay { hour: 3, minute: 0 }],
            days: None
        })
    );
    assert_eq!(decls[0].unattended, Some(true));
    match &decls[0].action {
        Action::Workflow {
            workflow,
            task,
            inputs,
            ..
        } => {
            assert_eq!(workflow, "release check");
            assert_eq!(task.as_deref(), Some("0193abc"));
            assert_eq!(inputs["mode"], "literal:full");
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(
        decls[1].on,
        On::AllDone(AllDone::WorkKind("feature".to_string()))
    );
    assert!(matches!(
        &decls[1].action,
        Action::Workflow { repo: Some(repo), base: Some(base), merge_into: Some(into), .. }
            if repo == "app" && base == "main" && into == "release"
    ));
    assert_eq!(
        decls[2].on,
        On::Queue {
            queue: "reports".to_string(),
            consume: true
        }
    );
    assert_eq!(
        decls[3].on,
        On::RunEnded {
            workflow: Some("release check".to_string()),
            result: RunResult::Failed
        }
    );
    assert!(
        matches!(&decls[3].action, Action::Push { queue, fields, before, after }
        if queue == "fixes" && fields["test"] == "literal:see the release check run"
            && before.is_empty() && after.is_empty())
    );
    assert_eq!(decls[4].on, On::TaskDone("0193def".to_string()));
    assert_eq!(decls[4].action, Action::Dispatcher);
    assert_eq!(
        decls[5].on,
        On::Timer(Schedule::Every(Duration::from_secs(86_400)))
    );
    assert_eq!(
        decls[6].on,
        On::AllDone(AllDone::Under("0193abc".to_string()))
    );
}

#[test]
fn on_and_action_must_be_exactly_one_variant() {
    let text = "schema = 1\n[[trigger]]\nname = \"a\"\non = { task_done = \"x\", timer = { every = \"5m\" } }\naction = { dispatcher = {} }\n";
    let parsed = parse_triggers(text).unwrap();
    assert!(parsed.decls.is_empty());
    assert_eq!(parsed.diagnostics[0].line, 4);
    let text = "schema = 1\n[[trigger]]\nname = \"a\"\non = { task_done = \"x\" }\naction = { dispatcher = {}, push = { queue = \"q\" } }\n";
    let parsed = parse_triggers(text).unwrap();
    assert_eq!(parsed.diagnostics[0].line, 5);
}

const LANES: &str = r#"schema = 1
[[kind]]
name = "build"
pulls = [{ queue = "fixes", priority = "before_picker", workflow = "fix release", inputs = { failing = "item.test" }, unattended = true, repo = "app", base = "main", merge_into = "queue/fixes" }]
[kind.binding]
pools = ["jobs", { pool = "compile", count = 2 }]
[kind.binding.hooks]
before_job   = { run = "lanes/hooks/preflight", needs = ["disk-io"], timeout = "10m" }
during_job   = { run = "lanes/hooks/janitor", every = "15m" }

[[kind]]
name = "docs"
[[kind.pulls]]
queue = "reports"
workflow = "triage report"
[[kind.pulls]]
queue = "fixes"
"#;

#[test]
fn lane_fields_are_raw_located_values() {
    let kinds = lane_fields(LANES).unwrap();
    assert_eq!(kinds.len(), 2);
    let build = &kinds["build"];
    assert_eq!(build.pulls.len(), 1);
    assert_eq!(build.pulls[0].line, 4);
    assert_eq!(
        build.pulls[0].value["queue"],
        toml::Value::String("fixes".to_string())
    );
    assert_eq!(build.pools.len(), 2);
    assert_eq!(build.pools[0].line, 6);
    assert_eq!(
        build.pools[0].value,
        toml::Value::String("jobs".to_string())
    );
    let hooks: Vec<_> = build
        .hooks
        .iter()
        .map(|(name, hook)| (name.as_str(), hook.line))
        .collect();
    assert_eq!(hooks, [("before_job", 8), ("during_job", 9)]);
    let docs = &kinds["docs"];
    assert_eq!(docs.pulls.len(), 2);
    assert_eq!(docs.pulls[1].value["queue"].as_str(), Some("fixes"));
    assert!(docs.hooks.is_empty());
}

fn push_trigger(on: &str) -> String {
    format!(
        "schema = 1\n[[trigger]]\nname = \"deploy\"\non = {on}\naction = {{ dispatcher = {{}} }}\n"
    )
}

#[test]
fn a_push_trigger_names_a_repository_and_a_branch() {
    let parsed = parse_triggers(&push_trigger(
        "{ push = { repository = \"app\", branch = \"release/1\" } }",
    ))
    .unwrap();
    assert_eq!(parsed.diagnostics, vec![]);
    assert_eq!(
        parsed.decls[0].on,
        On::Push {
            repository: "app".to_string(),
            branch: "release/1".to_string()
        }
    );
}

#[test]
fn a_push_trigger_with_no_repository_or_an_empty_branch_is_refused() {
    for (on, message) in [
        (
            "{ push = { branch = \"main\" } }",
            "trigger `deploy`: push needs a repository",
        ),
        (
            "{ push = { repository = \"\", branch = \"main\" } }",
            "trigger `deploy`: push needs a repository",
        ),
        (
            "{ push = { repository = \"app\" } }",
            "trigger `deploy`: push needs a branch",
        ),
        (
            "{ push = { repository = \"app\", branch = \"\" } }",
            "trigger `deploy`: push needs a branch",
        ),
        (
            "{ push = { repository = \"app\", branch = \"--upload-pack=x\" } }",
            "trigger `deploy`: push branch \"--upload-pack=x\" must not start with a dash",
        ),
        (
            "{ push = { repository = \"app\", branch = \"a b\" } }",
            "trigger `deploy`: push branch \"a b\" must not hold a space or a control character",
        ),
        (
            "{ push = { repository = \"app\", branch = \"main\", paths = [\"x\"] } }",
            "trigger `deploy`: unknown key \"paths\" in push",
        ),
        (
            "{ push = \"app\" }",
            "trigger `deploy`: push must be a table",
        ),
    ] {
        let parsed = parse_triggers(&push_trigger(on)).unwrap();
        assert!(parsed.decls.is_empty(), "{on}");
        assert_eq!(
            parsed.diagnostics.len(),
            1,
            "{on}: {:?}",
            parsed.diagnostics
        );
        assert_eq!(parsed.diagnostics[0].message, message, "{on}");
        assert_eq!(parsed.diagnostics[0].line, 4, "{on}");
    }
}

#[test]
fn the_landing_check_refuses_a_push_trigger_with_an_empty_branch() {
    let problems = crate::validate_triggers(
        "triggers/triggers.toml",
        &push_trigger("{ push = { repository = \"app\", branch = \"\" } }"),
    );
    assert_eq!(problems.len(), 1);
    assert_eq!(
        problems[0].to_string(),
        "triggers/triggers.toml line 4: trigger `deploy`: push needs a branch"
    );
}

const DEDUPE_QUEUE: &str = r#"schema = 1
[[queue]]
name = "fixes"
item = { signature = { type = "text" } }
dedupe = "signature"
"#;

#[test]
fn dedupe_names_a_declared_field() {
    let parsed = parse_queues(DEDUPE_QUEUE).unwrap();
    assert_eq!(parsed.diagnostics, vec![]);
    assert_eq!(parsed.decls[0].dedupe.as_deref(), Some("signature"));
}

#[test]
fn dedupe_of_an_undeclared_field_is_refused_with_its_line() {
    let text = DEDUPE_QUEUE.replace("dedupe = \"signature\"", "dedupe = \"other\"");
    let parsed = parse_queues(&text).unwrap();
    assert_eq!(parsed.diagnostics.len(), 1);
    assert_eq!(parsed.diagnostics[0].line, 5);
    assert!(parsed.diagnostics[0].message.contains("`other`"));
    assert_eq!(parsed.decls[0].dedupe, None);
}

#[test]
fn dedupe_is_accepted_by_the_project_parse() {
    let problems = crate::validate_queues("queues/queues.toml", DEDUPE_QUEUE);
    assert!(problems.is_empty(), "{problems:?}");
    let parsed = parse_queues(DEDUPE_QUEUE).unwrap();
    assert_eq!(parsed.diagnostics, vec![]);
    assert_eq!(parsed.decls[0].dedupe.as_deref(), Some("signature"));
}

const STOP_PUSH: &str = r#"schema = 1
[[trigger]]
name = "on-stop"
on = "halt"
action = { push = { queue = "fixes", fields = { run = "run.id", why = "run.failure" }, before = ["run.task"], after = ["run.evidence"] } }
"#;

#[test]
fn halt_and_alert_parse_with_the_test_allowance() {
    let parsed = parse_triggers_for_tests(STOP_PUSH).unwrap();
    assert_eq!(parsed.diagnostics, vec![]);
    assert_eq!(parsed.decls[0].on, On::Halt);
    let Action::Push { before, after, .. } = &parsed.decls[0].action else {
        panic!("not a push");
    };
    assert_eq!(before, &vec!["run.task".to_string()]);
    assert_eq!(after, &vec!["run.evidence".to_string()]);
    for on in ["\"alert\"", "{ alert = {} }"] {
        let text = STOP_PUSH.replace("\"halt\"", on);
        let parsed = parse_triggers_for_tests(&text).unwrap();
        assert_eq!(parsed.diagnostics, vec![]);
        assert_eq!(parsed.decls[0].on, On::Alert { watcher: None });
    }
}

#[test]
fn an_alert_names_its_watcher() {
    let text = STOP_PUSH.replace("\"halt\"", "{ alert = { watcher = \"stuck\" } }");
    let parsed = parse_triggers_for_tests(&text).unwrap();
    assert_eq!(parsed.diagnostics, vec![]);
    assert_eq!(
        parsed.decls[0].on,
        On::Alert {
            watcher: Some("stuck".to_string())
        }
    );
    let text = STOP_PUSH.replace("\"halt\"", "{ alert = { watcher = \"a\", other = 1 } }");
    let parsed = parse_triggers_for_tests(&text).unwrap();
    assert_eq!(parsed.diagnostics.len(), 1);
    assert!(parsed.decls.is_empty());
}

#[test]
fn halt_and_alert_are_not_yet_available_without_the_allowance() {
    for on in ["\"halt\"", "\"alert\""] {
        let text = STOP_PUSH.replace("\"halt\"", on);
        let parsed = parse_triggers(&text).unwrap();
        assert_eq!(parsed.diagnostics.len(), 1);
        assert_eq!(parsed.diagnostics[0].line, 4);
        assert!(parsed.diagnostics[0].message.contains("not yet available"));
        assert!(parsed.decls.is_empty());
    }
}

#[test]
fn a_stop_trigger_refuses_a_workflow_or_dispatcher_action() {
    for on in ["\"halt\"", "\"alert\""] {
        for action in ["{ workflow = \"fix\" }", "{ dispatcher = {} }"] {
            let text =
                format!("schema = 1\n[[trigger]]\nname = \"s\"\non = {on}\naction = {action}\n");
            let parsed = parse_triggers_for_tests(&text).unwrap();
            assert_eq!(parsed.diagnostics.len(), 1, "{parsed:?}");
            assert_eq!(parsed.diagnostics[0].line, 5);
            assert!(parsed.decls.is_empty());
        }
    }
}

#[test]
fn a_run_source_is_refused_outside_a_stop_trigger() {
    let text = "schema = 1\n[[trigger]]\nname = \"t\"\non = { timer = { every = \"1d\" } }\naction = { push = { queue = \"q\", fields = { a = \"run.task\" } } }\n";
    let parsed = parse_triggers_for_tests(text).unwrap();
    assert_eq!(parsed.diagnostics.len(), 1, "{parsed:?}");
    assert_eq!(parsed.diagnostics[0].line, 5);
    assert!(parsed.diagnostics[0].message.contains("run.task"));
}

#[test]
fn a_push_with_before_and_after_parses_and_old_pushes_are_unchanged() {
    let text = "schema = 1\n[[trigger]]\nname = \"t\"\non = { timer = { every = \"1d\" } }\naction = { push = { queue = \"q\", before = [\"item.a\"], after = [\"item.b\", \"item.c\"] } }\n";
    let parsed = parse_triggers(text).unwrap();
    assert_eq!(parsed.diagnostics, vec![]);
    assert!(
        matches!(&parsed.decls[0].action, Action::Push { before, after, .. }
        if before == &["item.a"] && after == &["item.b", "item.c"])
    );
    let old = text.replace(
        ", before = [\"item.a\"], after = [\"item.b\", \"item.c\"]",
        "",
    );
    let parsed = parse_triggers(&old).unwrap();
    assert_eq!(parsed.diagnostics, vec![]);
    assert!(
        matches!(&parsed.decls[0].action, Action::Push { before, after, .. }
        if before.is_empty() && after.is_empty())
    );
    let bad = text.replace("[\"item.a\"]", "\"item.a\"");
    assert_eq!(parse_triggers(&bad).unwrap().diagnostics.len(), 1);
}
