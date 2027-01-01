//! The check pass over in-memory definitions: every kind of problem in one run, each in its group,
//! and nothing executed.

use std::collections::{BTreeMap, BTreeSet};

use bongos_definitions_check_model::{
    DEFAULT_MACHINE_NOT_RUN, DEFAULT_NOT_CHECKED, DefinitionFiles, Group, Report, shown_file,
    shown_line,
};
use bongos_project_repo::CheckSettings;
use bongos_workflow_model::definition::AgentKind;

use crate::{MachineFacts, check};

const PROJECT: &str = "schema = 1\nid = \"project-1\"\ntitle = \"Invoicing\"\n";

fn task(id: &str, extra: &str) -> String {
    format!(
        "schema = 1\nid = \"{id}\"\ngoal = \"{id}\"\nkind = \"other\"\n\
         created = 2026-01-01T10:00:00Z\n{extra}"
    )
}

const LANE_TABLE: &str = "schema = 1\n\n[[kind]]\nname = \"build\"\ncount = 2\n\
                          rules = [\"implement\"]\n\n[rules.implement]\nworkflow = \"implement\"\n";

const IMPLEMENT: &str = "schema = 1\nname = \"implement\"\nstart = \"work\"\n\n[nodes.work]\n\
                         kind = \"agent\"\nprompt = \"work.md\"\nroutes = [{ to = \"done\" }]\n\n\
                         [ends.done]\nkind = \"success\"\n";

/// A project with a lane table and one workflow, which every rule accepts.
fn clean() -> Vec<(String, String)> {
    [
        ("project.toml", PROJECT.to_string()),
        ("task.toml", task("g1", "")),
        ("tasks/build/task.toml", task("l1", "")),
        ("lanes/lanes.toml", LANE_TABLE.to_string()),
        ("workflows/implement/workflow.toml", IMPLEMENT.to_string()),
        (
            "workflows/implement/work.md",
            "Read the plan.\n".to_string(),
        ),
    ]
    .into_iter()
    .map(|(path, text)| (path.to_string(), text))
    .collect()
}

/// `base` with `changes` laid over it (a path given twice takes the later text).
fn with(base: Vec<(String, String)>, changes: &[(&str, &str)]) -> Vec<(String, String)> {
    let mut files: BTreeMap<String, String> = base.into_iter().collect();
    for (path, text) in changes {
        files.insert(path.to_string(), text.to_string());
    }
    files.into_iter().collect()
}

fn files(texts: &[(String, String)]) -> DefinitionFiles {
    let mut files = DefinitionFiles::new();
    for (path, text) in texts {
        files.insert(format!("definitions/{path}"), text.as_bytes());
    }
    files
}

fn run(texts: &[(String, String)], facts: &MachineFacts) -> Report {
    check(&files(texts), facts, &CheckSettings::shipped())
}

fn shown(report: &Report) -> String {
    report
        .problems
        .iter()
        .map(|problem| format!("{problem:?}\n"))
        .collect()
}

/// One problem of a report as it is printed.
#[derive(Clone, Debug, PartialEq)]
struct Printed {
    file: String,
    line: Option<u32>,
    rule: String,
    message: String,
    group: Group,
}

/// The problems of `report` as they are printed, in report order.
fn printed(report: &Report) -> Vec<Printed> {
    report
        .problems
        .iter()
        .map(|(group, problem)| Printed {
            file: shown_file(problem),
            line: shown_line(problem),
            rule: problem.rule.clone(),
            message: problem.message.clone(),
            group: *group,
        })
        .collect()
}

fn find(report: &Report, rule: &str, text: &str) -> Vec<Printed> {
    printed(report)
        .into_iter()
        .filter(|problem| problem.rule == rule && problem.message.contains(text))
        .collect()
}

/// The one problem of `rule` whose message holds `text`.
fn one(report: &Report, rule: &str, text: &str) -> Printed {
    let found = find(report, rule, text);
    assert_eq!(found.len(), 1, "{rule} {text:?} in:\n{}", shown(report));
    found[0].clone()
}

const MCP_WORKFLOW: &str = "schema = 1\nname = \"tools\"\nstart = \"work\"\n\n[nodes.work]\n\
                            kind = \"agent\"\nagent = \"claude\"\nprompt = \"work.md\"\n\
                            allowed_tools = [\"Read\", \"mcp__github__get_issue\"]\n\
                            routes = [{ to = \"done\" }]\n\n[ends.done]\nkind = \"success\"\n";

#[test]
fn one_problem_of_each_kind_is_reported_in_one_run() {
    let texts = with(
        clean(),
        &[
            ("notes.txt", "stray\n"),
            (
                "tasks/build/task.toml",
                &task(
                    "l1",
                    "after = [{ task = \"ghost\", unblock = \"merged\" }]\n",
                ),
            ),
            (
                "workflows/implement/work.md",
                "Read the plan.\nAsk build-2 for help.\n",
            ),
            (
                "workflows/loose/workflow.toml",
                "schema = 1\nname = \"loose\"\nstart = \"work\"\n\n[nodes.work]\nkind = \"agent\"\n\
                 prompt = \"work.md\"\nroutes = [{ to = \"nowhere\" }]\n",
            ),
            ("workflows/loose/work.md", "Do it.\n"),
            (
                "lanes/lanes.toml",
                &format!("{LANE_TABLE}\n[[pin]]\nkind = \"ghost\"\n"),
            ),
            ("pools/pools.toml", "schema = 1\nbogus = true\n"),
        ],
    );
    let report = run(&texts, &MachineFacts::none());
    let unknown = one(&report, "schema", "not a known file or folder");
    assert_eq!(unknown.file, "definitions/notes.txt");
    one(&report, "references", "ghost");
    // The lane hook reads the lane table beside the workflows: a task's workflow naming a lane
    // instance where it must name the kind.
    let lane = one(&report, "workflow", "names lane build-2");
    assert_eq!(lane.file, "definitions/workflows/implement/workflow.toml");
    assert_eq!(lane.line, Some(7));
    let route = one(&report, "workflow", "nowhere");
    assert_eq!(route.file, "definitions/workflows/loose/workflow.toml");
    let lanes = find(&report, "lanes", "");
    assert!(!lanes.is_empty(), "{}", shown(&report));
    assert!(
        lanes
            .iter()
            .all(|problem| problem.file == "definitions/lanes/lanes.toml")
    );
    assert!(lanes.iter().all(|problem| problem.line.is_some()));
    let pools = find(&report, "pools", "");
    assert!(!pools.is_empty(), "{}", shown(&report));
    assert_eq!(report.count(Group::Machine), 0, "{}", shown(&report));
    assert_eq!(report.count(Group::HostedOffline), 0, "{}", shown(&report));
}

/// Every kind of definition holds one problem, and each is reported in the same run, under its
/// own rule. The task reference problem stands for a task naming something no definition has.
#[test]
fn every_kind_of_definition_reports_its_problem_in_one_run() {
    let texts = with(
        clean(),
        &[
            ("notes.txt", "stray\n"),
            (
                "tasks/build/task.toml",
                &task(
                    "l1",
                    "after = [{ task = \"ghost\", unblock = \"merged\" }]\n",
                ),
            ),
            (
                "lanes/lanes.toml",
                &format!("{HOSTED_LANES}\n[[pin]]\nkind = \"ghost\"\n"),
            ),
            ("pools/pools.toml", "schema = 1\nbogus = true\n"),
            ("project.toml", HOSTED_PROJECT),
            ("github/github.toml", HOSTED_SETTINGS),
            ("profiles/Bad_Name/notes.txt", "x\n"),
            (
                "routing/routing.toml",
                "mystery = 1\n[tiers.a]\nrunner = \"r\"\n",
            ),
            (
                "queues/queues.toml",
                "schema = 1\n[[queue]]\nname = \"fixes\"\nitem = { test = { type = \"text\" } }\n\
                 task_field = \"task\"\n",
            ),
            (
                "triggers/triggers.toml",
                "schema = 1\n[[trigger]]\nname = \"t\"\non = { timer = { every = \"1d\" } }\n\
                 action = { push = { queue = \"fixes\", fields = { a = \"run.task\" } } }\n",
            ),
            (
                "checks/sets/neither.toml",
                "[[check]]\nname = \"neither\"\n",
            ),
            (
                "checks/flaky.toml",
                "version = 2\n[registry]\nqueue = \"fixes\"\n",
            ),
        ],
    );
    let report = run(&texts, &MachineFacts::none());
    one(&report, "schema", "not a known file or folder");
    one(&report, "references", "ghost");
    assert!(!find(&report, "lanes", "").is_empty(), "{}", shown(&report));
    assert!(!find(&report, "pools", "").is_empty(), "{}", shown(&report));
    one(
        &report,
        "hosted-release-source",
        "release_source is not set",
    );
    one(&report, "profiles", "is not a profile name");
    one(&report, "routing", "unknown key 'mystery'");
    one(&report, "queues", "task_field `task` is not an item field");
    one(&report, "pool-references", "field `a` reads \"run.task\"");
    one(&report, "checks", "neither run nor command");
    one(&report, "checks", "version must be 1");
    assert_eq!(report.count(Group::Machine), 0, "{}", shown(&report));
}

const BESIDE_PROFILE: &str = "schema = 1\nname = \"ci\"\n[runner]\nlabels = [\"ubuntu-24.04\"]\n\
    [[cache]]\nname = \"cargo\"\npaths = [\"{home}/.cargo/registry\"]\nkey_files_in = [\"crates\"]\n\
    writer = \"warm\"\nmax_bytes = 1000000000\nkey_toolchain = [\"rustc --version\"]\n\
    [warm]\nrun = \"cargo build\"\nrepository = \"app\"\nevery_hours = 6\n";

const BESIDE_NODE: &str = "\n[nodes.perf]\nkind = \"agent\"\nprompt = \"review.md\"\n\
    output = { summary = { type = \"text\" } }\nroutes = [{ to = \"test\" }]\n";

/// A definition that uses the fields of the 112 features (`fan_out.beside`, a cache's
/// `write_roots`, `max_bytes` and `key_toolchain`) checks clean with the shipped settings on.
#[test]
fn a_definition_using_fan_beside_and_cache_limits_checks_clean() {
    let workflow = include_str!("../../bongos_workflow_model/test-fixtures/valid.toml").replacen(
        "width = 8",
        "width = 8, spread = true, beside = [\"perf\"]",
        1,
    );
    let workflow = format!("{workflow}{BESIDE_NODE}");
    let project = HOSTED_PROJECT.replace("https://example.com/", "https://github.com/");
    let mut changes = vec![
        ("workflows/implement-pr/workflow.toml", workflow.as_str()),
        ("profiles/ci/profile.toml", BESIDE_PROFILE),
        ("project.toml", project.as_str()),
        (
            "github/github.toml",
            "schema = 1\ntrigger_kind = \"implement\"\nrelease_source = \"https://example.com/owner/app/releases\"\n\
             [cache]\nkeyed = true\nwrite_roots = [\"/opt/app\"]\n[caps]\nkind = { implement = 4 }\n\
             [tokens]\nproject = \"PROJECT_TOKEN\"\nproject_repository = \"PROJECT_REPOSITORY\"\n\
             actions = \"job\"\nagent = \"AGENT_TOKEN\"\n",
        ),
        ("lanes/lanes.toml", HOSTED_LANES),
    ];
    for file in [
        "triage.md",
        "plan.md",
        "implement_item.md",
        "run_tests.py",
        "fix.md",
        "review.md",
    ] {
        changes.push((
            Box::leak(format!("workflows/implement-pr/{file}").into_boxed_str()),
            "Do it.\n",
        ));
    }
    let report = run(&with(clean(), &changes), &MachineFacts::none());
    assert!(report.is_clean(), "{}", shown(&report));
}

#[test]
fn an_unknown_file_under_definitions_is_a_schema_problem() {
    let report = run(
        &with(clean(), &[("stray/file.md", "x\n")]),
        &MachineFacts::none(),
    );
    let problem = one(&report, "schema", "");
    assert_eq!(problem.file, "definitions/stray/file.md");
    assert_eq!(problem.group, Group::Definitions);
    assert_eq!(
        problem.message,
        "not a known file or folder of definitions/"
    );
    assert_eq!(report.problems.len(), 1, "{}", shown(&report));
}

#[test]
fn an_mcp_problem_is_only_a_machine_problem() {
    let texts = with(
        clean(),
        &[
            ("workflows/tools/workflow.toml", MCP_WORKFLOW),
            ("workflows/tools/work.md", "Look it up.\n"),
        ],
    );
    let without = run(&texts, &MachineFacts::none());
    assert!(without.is_clean(), "{}", shown(&without));
    assert!(without.machine_checks_ran.is_empty());
    assert!(
        without
            .machine_checks_not_run
            .contains(&"mcp-servers".to_string())
    );

    let facts = MachineFacts {
        mcp_servers: Some(BTreeMap::from([(
            AgentKind::Claude,
            BTreeSet::from(["linear".to_string()]),
        )])),
        ..MachineFacts::none()
    };
    let with_facts = run(&texts, &facts);
    let problem = one(&with_facts, "mcp-servers", "MCP server 'github'");
    assert_eq!(problem.group, Group::Machine);
    assert_eq!(problem.file, "definitions/workflows/tools/workflow.toml");
    assert_eq!(with_facts.problems.len(), 1, "{}", shown(&with_facts));
    assert_eq!(with_facts.machine_checks_ran, ["mcp-servers"]);
    assert!(
        !with_facts
            .machine_checks_not_run
            .contains(&"mcp-servers".to_string())
    );
    assert!(
        with_facts
            .machine_checks_not_run
            .contains(&"repositories-valid".to_string())
    );

    let installed = MachineFacts {
        mcp_servers: Some(BTreeMap::from([(
            AgentKind::Claude,
            BTreeSet::from(["github".to_string()]),
        )])),
        ..MachineFacts::none()
    };
    assert!(run(&texts, &installed).is_clean());
}

const HOSTED_PROJECT: &str = "schema = 1\nid = \"project-1\"\ntitle = \"Solo\"\n\
                              repositories = [\"app\"]\n[release]\nversion = \"0.4.7\"\n\
                              [code_repository.app]\nurl = \"https://example.com/owner/app.git\"\n\
                              token = \"APP_TOKEN\"\n";

const HOSTED_SETTINGS: &str = "schema = 1\ntrigger_kind = \"implement\"\n[caps]\n\
                               kind = { implement = 4 }\n[tokens]\nproject = \"PROJECT_TOKEN\"\n\
                               project_repository = \"PROJECT_REPOSITORY\"\nactions = \"job\"\n\
                               agent = \"AGENT_TOKEN\"\n";

const HOSTED_LANES: &str =
    "schema = 1\n[[kind]]\nname = \"implement\"\nrunner = \"ubuntu-24.04\"\n";

#[test]
fn hosted_problems_are_hosted_offline_problems() {
    let texts = with(
        clean(),
        &[
            ("project.toml", HOSTED_PROJECT),
            ("github/github.toml", HOSTED_SETTINGS),
            ("lanes/lanes.toml", HOSTED_LANES),
        ],
    );
    let report = run(&texts, &MachineFacts::none());
    let problem = one(
        &report,
        "hosted-release-source",
        "release_source is not set",
    );
    assert_eq!(problem.group, Group::HostedOffline);
    assert_eq!(problem.file, "definitions/github/github.toml");
    assert!(
        printed(&report)
            .iter()
            .filter(|problem| problem.rule.starts_with("hosted-"))
            .all(|problem| problem.group == Group::HostedOffline),
        "{}",
        shown(&report)
    );
    // With the release source set the hosted rules have nothing to say.
    let fixed =
        format!("release_source = \"https://example.com/owner/repo/releases\"\n{HOSTED_SETTINGS}");
    let texts = with(texts, &[("github/github.toml", &fixed)]);
    let report = run(&texts, &MachineFacts::none());
    assert_eq!(report.count(Group::HostedOffline), 0, "{}", shown(&report));
}

#[test]
fn release_address_a_pin_that_the_release_source_cannot_address_is_a_hosted_offline_problem() {
    let settings =
        format!("release_source = \"https://example.com/files/bongos\"\n{HOSTED_SETTINGS}");
    let texts = with(
        clean(),
        &[
            ("project.toml", HOSTED_PROJECT),
            ("github/github.toml", &settings),
            ("lanes/lanes.toml", HOSTED_LANES),
        ],
    );
    let report = run(&texts, &MachineFacts::none());
    let problem = one(
        &report,
        "hosted-release-source",
        "release pin 0.4.7 cannot be downloaded from release_source",
    );
    assert_eq!(problem.group, Group::HostedOffline);
    assert_eq!(problem.file, "definitions/github/github.toml");
}

#[test]
fn a_parse_error_in_one_file_leaves_the_others_checked() {
    let texts = with(
        clean(),
        &[
            ("tasks/build/task.toml", "schema = 1\nid = \n"),
            ("notes.txt", "stray\n"),
            (
                "workflows/implement/work.md",
                "Read the plan.\nAsk build-2 for help.\n",
            ),
            ("pools/pools.toml", "schema = 1\nbogus = true\n"),
        ],
    );
    let report = run(&texts, &MachineFacts::none());
    let parse = find(&report, "schema", "");
    assert!(
        parse
            .iter()
            .any(|problem| problem.file == "definitions/tasks/build/task.toml"),
        "{}",
        shown(&report)
    );
    one(&report, "schema", "not a known file or folder");
    one(&report, "workflow", "names lane build-2");
    assert!(!find(&report, "pools", "").is_empty(), "{}", shown(&report));
}

#[test]
fn a_program_node_that_would_write_a_marker_leaves_none() {
    let scratch = tempfile::tempdir().unwrap();
    let marker = scratch.path().join("marker");
    let marker = marker.to_string_lossy();
    let script = format!("open({marker:?}, \"w\").write(\"ran\")\n");
    let shell = format!("#!/bin/sh\ntouch '{marker}'\n");
    let workflow = "schema = 1\nname = \"mark\"\nstart = \"mark\"\n\n[nodes.mark]\n\
                    kind = \"program\"\nscript = \"mark.py\"\nroutes = [{ to = \"done\" }]\n\n\
                    [ends.done]\nkind = \"success\"\n";
    let project = format!(
        "{PROJECT}\n[[landing.checks]]\nname = \"mark\"\nrun = {{ script = \"checks/mark.sh\" }}\n"
    );
    let texts = with(
        clean(),
        &[
            ("project.toml", &project),
            ("checks/mark.sh", &shell),
            ("workflows/mark/workflow.toml", workflow),
            ("workflows/mark/mark.py", &script),
        ],
    );
    let report = run(&texts, &MachineFacts::none());
    assert!(
        find(&report, "workflow", "").is_empty(),
        "the program node is valid: {}",
        shown(&report)
    );
    assert!(!scratch.path().join("marker").exists());
    assert_eq!(std::fs::read_dir(scratch.path()).unwrap().count(), 0);
}

#[test]
fn a_clean_fixture_is_clean() {
    let report = run(&clean(), &MachineFacts::none());
    assert!(report.is_clean(), "{}", shown(&report));
    assert!(report.machine_checks_ran.is_empty());
    assert_eq!(report.machine_checks_not_run, DEFAULT_MACHINE_NOT_RUN);
    assert_eq!(report.not_checked, DEFAULT_NOT_CHECKED);
    assert!(
        report
            .not_checked
            .contains(&"usage-dependent start rules".to_string())
    );
}

#[test]
fn two_runs_give_equal_reports() {
    let texts = with(
        clean(),
        &[
            ("notes.txt", "stray\n"),
            (
                "workflows/implement/work.md",
                "Read the plan.\nAsk build-2 for help.\n",
            ),
            ("workflows/tools/workflow.toml", MCP_WORKFLOW),
            ("workflows/tools/work.md", "Look it up.\n"),
            ("github/github.toml", HOSTED_SETTINGS),
        ],
    );
    let facts = MachineFacts {
        mcp_servers: Some(BTreeMap::new()),
        workflow_layers: Some(BTreeSet::new()),
        ..MachineFacts::none()
    };
    let first = run(&texts, &facts);
    let second = run(&texts, &facts);
    assert!(!first.is_clean());
    assert_eq!(first, second);
    let one_file_set = files(&texts);
    let settings = CheckSettings::shipped();
    assert_eq!(
        check(&one_file_set, &facts, &settings),
        check(&one_file_set, &facts, &settings)
    );
}

const TASKED_QUEUE: &str = "schema = 1\n[[queue]]\nname = \"tasked\"\n\
                            item = { test = { type = \"text\" }, task = { type = \"task\" } }\n\
                            task_field = \"task\"\n";

/// The clean project with a lane rule that pulls from a queue into `workflow`, which no shipped
/// or project workflow holds.
fn pulling(workflow: &str) -> Vec<(String, String)> {
    let lanes = format!(
        "schema = 1\n\n[[kind]]\nname = \"build\"\ncount = 2\nrules = [\"implement\"]\n\
         pulls = [{{ queue = \"tasked\", workflow = \"{workflow}\" }}]\n\n\
         [rules.implement]\nworkflow = \"implement\"\n"
    );
    with(
        clean(),
        &[
            ("lanes/lanes.toml", &lanes),
            ("queues/queues.toml", TASKED_QUEUE),
        ],
    )
}

#[test]
fn a_profile_workflow_named_by_a_lane_rule_is_only_a_machine_problem() {
    let texts = pulling("my-flow");
    let report = run(&texts, &MachineFacts::none());
    let named: Vec<Printed> = printed(&report)
        .into_iter()
        .filter(|problem| problem.message.contains("my-flow"))
        .collect();
    assert_eq!(named.len(), 1, "{}", shown(&report));
    let problem = &named[0];
    assert_eq!(problem.group, Group::Machine);
    assert_eq!(problem.rule, "pool-references");
    assert_eq!(problem.file, "definitions/lanes/lanes.toml");
    assert_eq!(problem.line, Some(7));
    assert!(
        problem
            .message
            .contains("the profile and user workflow layers were not read"),
        "{}",
        problem.message
    );
    assert_eq!(report.count(Group::Machine), 1, "{}", shown(&report));
    // The lane table accepts `pulls` while pools are on: the definitions have no problem.
    let definitions: Vec<Printed> = printed(&report)
        .into_iter()
        .filter(|problem| problem.group == Group::Definitions)
        .collect();
    assert!(definitions.is_empty(), "{}", shown(&report));

    let layers = MachineFacts {
        workflow_layers: Some(BTreeSet::from(["my-flow".to_string()])),
        ..MachineFacts::none()
    };
    let cleared = run(&texts, &layers);
    assert_eq!(printed(&cleared), definitions, "{}", shown(&cleared));
    assert_eq!(cleared.machine_checks_ran, ["profile-layer"]);

    let other = MachineFacts {
        workflow_layers: Some(BTreeSet::from(["other".to_string()])),
        ..MachineFacts::none()
    };
    let missing = run(&texts, &other);
    let problem = one(&missing, "pool-references", "my-flow");
    assert_eq!(problem.group, Group::Machine);
    assert_eq!(missing.count(Group::Machine), 1, "{}", shown(&missing));
}

#[test]
fn a_lane_table_that_pulls_is_refused_only_while_pools_are_off() {
    let texts = pulling("implement");
    let on = run(&texts, &MachineFacts::none());
    assert!(on.problems.is_empty(), "{}", shown(&on));

    let settings = CheckSettings::shipped().with("pools.enabled", false.into());
    let off = check(&files(&texts), &MachineFacts::none(), &settings);
    let problem = one(&off, "lanes", "pulls are not available yet");
    assert_eq!(problem.group, Group::Definitions);
    assert_eq!(problem.file, "definitions/lanes/lanes.toml");
}

const POOL_M: &str = "schema = 1\n[[pool]]\nname = \"m\"\nkind = \"slots\"\nsize = 2\n";

/// The clean project whose workflow's one node has `needs`, with the pool `m` declared.
fn needing(needs: &str) -> Vec<(String, String)> {
    let workflow = IMPLEMENT.replace(
        "prompt = \"work.md\"\n",
        &format!("prompt = \"work.md\"\nneeds = {needs}\n"),
    );
    with(
        clean(),
        &[
            ("workflows/implement/workflow.toml", &workflow),
            ("pools/pools.toml", POOL_M),
        ],
    )
}

#[test]
fn a_workflow_node_that_needs_a_pool_is_refused_only_while_pools_are_off() {
    let texts = needing("[\"m\"]");
    let on = run(&texts, &MachineFacts::none());
    assert!(on.problems.is_empty(), "{}", shown(&on));

    let settings = CheckSettings::shipped().with("pools.enabled", false.into());
    let off = check(&files(&texts), &MachineFacts::none(), &settings);
    let problem = one(&off, "workflow", bongos_workflow::NEEDS_NOT_AVAILABLE);
    assert_eq!(problem.group, Group::Definitions);
    assert_eq!(
        problem.file,
        "definitions/workflows/implement/workflow.toml"
    );
}

#[test]
fn a_malformed_needs_entry_is_a_workflow_problem_with_pools_on() {
    let texts = needing("[{ pool = \"m\", size = 2 }]");
    let report = run(&texts, &MachineFacts::none());
    // The needs validator's own problem, beside the pools reference hook's.
    let problem = one(
        &report,
        "workflow",
        "node work: unknown key \"size\" in a needs entry",
    );
    assert_eq!(problem.group, Group::Definitions);
    assert!(
        find(&report, "workflow", bongos_workflow::NEEDS_NOT_AVAILABLE).is_empty(),
        "{}",
        shown(&report)
    );
}

#[test]
fn open_projects_is_listed_as_run_only_when_it_ran() {
    let facts = MachineFacts {
        open_projects: Some(vec![("project-1".to_string(), "Invoicing".to_string())]),
        ..MachineFacts::none()
    };
    let with_settings = |enabled: bool| {
        let settings = CheckSettings::shipped().with("graph_edits.enabled", enabled.into());
        check(&files(&clean()), &facts, &settings)
    };
    let off = with_settings(false);
    assert!(
        off.machine_checks_ran.is_empty(),
        "{:?}",
        off.machine_checks_ran
    );
    assert!(
        off.machine_checks_not_run
            .contains(&"open-projects".to_string())
    );
    let on = with_settings(true);
    assert_eq!(on.machine_checks_ran, ["open-projects"]);
    assert!(
        !on.machine_checks_not_run
            .contains(&"open-projects".to_string())
    );
    // The exclusions are judged only with the installed servers.
    let exclude_only = MachineFacts {
        mcp_exclude: Some(vec!["github".to_string()]),
        ..MachineFacts::none()
    };
    assert!(run(&clean(), &exclude_only).machine_checks_ran.is_empty());
}

#[test]
fn the_engines_workflow_folders_do_not_change_the_pass() {
    let texts = with(
        pulling("my-flow"),
        &[
            ("workflows/tools/workflow.toml", MCP_WORKFLOW),
            ("workflows/tools/work.md", "Look it up.\n"),
        ],
    );
    let before = run(&texts, &MachineFacts::none());
    let scratch = tempfile::tempdir().unwrap();
    let profile = scratch.path().join("profile");
    std::fs::create_dir_all(profile.join("my-flow")).unwrap();
    std::fs::write(
        profile.join("my-flow/workflow.toml"),
        IMPLEMENT.replace("\"implement\"", "\"my-flow\""),
    )
    .unwrap();
    // The engine sets the folders on its wiring and on the app's installed rules when it starts,
    // so the app's `workflow` rules resolve through them.
    let layers = bongos_workflow_model::LayerDirs {
        shipped: None,
        profile: Some(profile),
        project: None,
    };
    let wiring = std::sync::Arc::new(bongos_workflow::EngineWiring::new());
    wiring.set_resolver_dirs(Some(layers.clone()));
    let mut app =
        bongos_project_repo::InstalledRules::new(bongos_project_repo::CheckSettings::shipped());
    for contributor in crate::rules::CONTRIBUTORS {
        app.install(*contributor);
    }
    app.set_workflow_kind(Some(bongos_workflow::landing::workflow_parser(&wiring)));
    app.set_workflow_layers(layers);
    assert!(app.set().has_workflow_resolver());
    assert!(app.set().workflow_resolves("my-flow"));
    assert!(!app.set().workflow_resolves("ghost"));
    // The pass gives its rule context no workflow layers, so none of that is read: the pass
    // reads nothing of this machine's disk.
    let during = run(&texts, &MachineFacts::none());
    assert_eq!(before, during);
    one(&during, "pool-references", "my-flow");
}

const LANE_KEYS: &str = "schema = 1\n\n[[kind]]\nname = \"build\"\ncount = 2\nrules = [\"implement\"]\n\
                         pulls = [{ queue = \"tasked\", workflow = \"implement\" }]\n\
                         [kind.binding]\npools = [\"jobs\"]\nhooks = { before_job = { run = \"lanes/hooks/setup.sh\" } }\n\n\
                         [rules.implement]\nworkflow = \"implement\"\n";

const NEEDY: &str = "schema = 1\nname = \"implement\"\nstart = \"work\"\n\n[nodes.work]\n\
                     kind = \"agent\"\nprompt = \"work.md\"\nneeds = [\"jobs\"]\n\
                     routes = [{ to = \"done\" }]\n\n[ends.done]\nkind = \"success\"\n";

#[test]
fn lane_keys_of_pools_are_clean_with_pools_on_and_refused_with_pools_off() {
    use bongos_definitions_check_model::{render_json, render_text};

    let texts = with(
        clean(),
        &[
            ("lanes/lanes.toml", LANE_KEYS),
            ("queues/queues.toml", TASKED_QUEUE),
            ("lanes/hooks/setup.sh", "#!/bin/sh\n"),
            (
                "pools/pools.toml",
                "schema = 1\n\n[[pool]]\nname = \"jobs\"\nkind = \"rw\"\n",
            ),
            ("workflows/implement/workflow.toml", NEEDY),
        ],
    );
    let facts = MachineFacts::none();
    let on = check(
        &files(&texts),
        &facts,
        &CheckSettings::shipped().with("pools.enabled", true.into()),
    );
    let definitions: Vec<_> = on.in_group(Group::Definitions).collect();
    assert!(definitions.is_empty(), "{}", shown(&on));
    assert!(!render_text(&on).contains("lanes/lanes.toml"));
    assert!(!render_json(&on).contains("lanes/lanes.toml"));

    let off = check(
        &files(&texts),
        &facts,
        &CheckSettings::shipped().with("pools.enabled", false.into()),
    );
    let refused: Vec<&str> = off
        .problems
        .iter()
        .filter(|(_, problem)| problem.rule == "lanes")
        .map(|(_, problem)| problem.message.as_str())
        .collect();
    assert_eq!(
        refused,
        [
            "pulls are not available yet",
            "unknown key \"pools\" in [kind.binding]",
            "unknown key \"hooks\" in [kind.binding]",
        ],
        "{}",
        shown(&off)
    );
    assert!(render_text(&off).contains("pulls are not available yet"));
    assert!(render_json(&off).contains("unknown key \\\"pools\\\" in [kind.binding]"));
}

#[test]
fn runs_of_other_trees_between_two_runs_do_not_change_the_report() {
    let texts = with(
        clean(),
        &[
            ("notes.txt", "stray\n"),
            ("workflows/tools/workflow.toml", MCP_WORKFLOW),
            ("workflows/tools/work.md", "Look it up.\n"),
        ],
    );
    let facts = MachineFacts {
        mcp_servers: Some(BTreeMap::new()),
        ..MachineFacts::none()
    };
    let first = run(&texts, &facts);
    let between = run(&pulling("my-flow"), &MachineFacts::none());
    assert_ne!(first, between);
    let clean_between = run(&clean(), &facts);
    assert!(clean_between.is_clean(), "{}", shown(&clean_between));
    assert_eq!(run(&texts, &facts), first);
}

#[test]
fn a_workflow_that_does_not_parse_is_a_problem_on_the_line_the_parse_names() {
    let texts = with(
        clean(),
        &[(
            "workflows/broken/workflow.toml",
            "schema = 1\nname = \"broken\"\nstart = \n",
        )],
    );
    let report = run(&texts, &MachineFacts::none());
    let problems = find(&report, "workflow", "");
    let broken: Vec<&Printed> = problems
        .iter()
        .filter(|problem| problem.file == "definitions/workflows/broken/workflow.toml")
        .collect();
    assert_eq!(broken.len(), 1, "{}", shown(&report));
    assert_eq!(broken[0].line, Some(3));
    assert!(
        !broken[0].message.starts_with("line "),
        "{}",
        broken[0].message
    );
    assert!(
        bongos_definitions_check_model::render_text(&report).contains(&format!(
            "definitions/workflows/broken/workflow.toml:3: workflow: {}\n",
            broken[0].message
        ))
    );
}
