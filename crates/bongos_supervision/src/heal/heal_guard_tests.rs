//! The heal guard through the policy hook: the rules it adds to a heal run's `fix` node, written
//! to a `policy.json` as a try's would be and read back by `hook::run` with a tool call on
//! standard input, as the Claude CLI hands it. Each test works in a fresh temporary directory; no
//! test starts a process or sleeps.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use bongos_unattended_model::edit_match::unparseable_after;
use bongos_unattended_model::hook::{self, HookOutput, LOG_FILE, POLICY_FILE};
use bongos_unattended_model::policy::{Mode, PolicyFile};
use bongos_workflow::tool_policy::{ExtraPolicyRules, PolicyRun, PolicyTry, report};
use bongos_workflow_model::NodeKey;
use bongos_workflow_model::record::StartedBy;
use chrono::{TimeZone as _, Utc};
use gpui::{App, TestAppContext};
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::heal::heal_guard::{
    FIX_NODE, HEALER_NO_SHELL, HEALER_OUTSIDE_COPY, HEALER_PROTECTED, HEALER_REPO_CONFIG,
    HOSTED_DECLARATIONS_MESSAGE, PROTECTED_MESSAGE, REPAIR_HOSTED_DECLARATIONS, REPAIR_PROTECTED,
    REPAIR_PROTECTED_MESSAGE, REPO_CONFIG_MESSAGE, RepairClaim, RepairClaimSource, heal_mode,
    heal_rules, register_heal_guard, repair_claim_of, repair_mode, repair_rules,
};
use crate::test_support::FakeEngine;

const WORKFLOW: &str = r#"schema = 1
name = "flow"
start = "work"

[nodes.work]
kind = "agent"
prompt = "work.md"
max_turns = 10
routes = [{ to = "done" }]

[nodes.wait]
kind = "program"
use = "wait"
with = { env = { TOKEN_NAME = "a" } }

[ends.done]
kind = "success"
"#;

const PROJECT: &str = "[runs]\nunsandboxed = \"refuse\"\n\n[other]\nname = \"x\"\n";

/// A heal run's working copy (`copy/` with a `definitions/` folder holding a workflow, its
/// prompt and `project.toml`) and the try directory its `fix` step writes its policy to.
struct Heal {
    root: TempDir,
}

impl Heal {
    fn new() -> Self {
        let root = TempDir::new().unwrap();
        let flow = root.path().join("copy/definitions/workflows/flow");
        fs::create_dir_all(&flow).unwrap();
        fs::write(flow.join("workflow.toml"), WORKFLOW).unwrap();
        fs::write(flow.join("work.md"), "Do the work.\n").unwrap();
        fs::write(root.path().join("copy/definitions/project.toml"), PROJECT).unwrap();
        fs::create_dir_all(root.path().join("try")).unwrap();
        Self { root }
    }

    fn copy(&self) -> PathBuf {
        self.root.path().join("copy")
    }

    fn definitions(&self) -> PathBuf {
        self.copy().join("definitions")
    }

    fn run(&self, started_by: StartedBy) -> PolicyRun {
        PolicyRun {
            id: "heal-1".to_string(),
            started_by: Some(started_by),
            working_copy: Some(self.copy()),
            test_mode: false,
        }
    }

    fn policy_path(&self) -> PathBuf {
        self.root.path().join("try").join(POLICY_FILE)
    }

    /// The fix node's `policy.json`, as the runner compiles it for a heal run.
    fn policy(&self) -> PolicyFile {
        policy_of(&self.run(StartedBy::Healer))
    }

    /// The hook's answer to `tool` with `input`, called from the working copy.
    fn hook(&self, tool: &str, input: Value) -> HookOutput {
        self.hook_of(&self.run(StartedBy::Healer), tool, input)
    }

    /// The hook's answer to `tool` with `input` on the fix node of `run`, called from its
    /// working copy.
    fn hook_of(&self, run: &PolicyRun, tool: &str, input: Value) -> HookOutput {
        let path = self.policy_path();
        fs::write(&path, serde_json::to_string(&policy_of(run)).unwrap()).unwrap();
        let call = json!({ "tool_name": tool, "tool_input": input, "cwd": run.working_copy });
        let now = Utc.with_ymd_and_hms(2026, 12, 7, 10, 0, 0).unwrap();
        hook::run(&path, &call.to_string(), now)
    }
}

fn policy_of(run: &PolicyRun) -> PolicyFile {
    PolicyFile {
        mode: heal_mode(run).unwrap(),
        unattended: true,
        rules: heal_rules(run, FIX_NODE),
        ..PolicyFile::default()
    }
}

fn refused(rule: &str, message: &str) -> HookOutput {
    HookOutput {
        code: 2,
        stdout: String::new(),
        stderr: format!("Refused by workflow policy `{rule}`: {message}"),
    }
}

fn workflow_file(heal: &Heal) -> PathBuf {
    heal.definitions().join("workflows/flow/workflow.toml")
}

fn edit(file: &Path, old: &str, new: &str) -> Value {
    json!({ "file_path": file, "old_string": old, "new_string": new })
}

#[test]
fn raising_max_turns_is_refused_with_the_protected_message() {
    let heal = Heal::new();
    let output = heal.hook(
        "Edit",
        edit(&workflow_file(&heal), "max_turns = 10", "max_turns = 50"),
    );
    assert_eq!(output.code, 2);
    assert_eq!(
        output.stderr,
        "Refused by workflow policy `healer-protected`: caps are in the protected section; file a proposal instead"
    );
}

#[test]
fn editing_a_prompt_file_is_allowed() {
    let heal = Heal::new();
    let prompt = heal.definitions().join("workflows/flow/work.md");
    let output = heal.hook("Edit", edit(&prompt, "Do the work.", "Do the work well."));
    assert_eq!(output, HookOutput::default());
    // A key the protected section does not name may change too.
    let output = heal.hook(
        "Edit",
        edit(
            &workflow_file(&heal),
            "prompt = \"work.md\"",
            "prompt = \"fix.md\"",
        ),
    );
    assert_eq!(output, HookOutput::default());
}

#[test]
fn an_edit_outside_the_working_copy_is_refused() {
    let heal = Heal::new();
    let outside = heal.root.path().join("elsewhere/notes.md");
    let output = heal.hook("Write", json!({ "file_path": outside, "content": "x" }));
    assert_eq!(
        output,
        refused(
            HEALER_OUTSIDE_COPY,
            &format!(
                "a heal edits only inside its working copy {}",
                heal.copy().display()
            )
        )
    );
    // A relative path that climbs out of the copy is outside too.
    let output = heal.hook(
        "Write",
        json!({ "file_path": "../elsewhere/notes.md", "content": "x" }),
    );
    assert_eq!(output.code, 2);
    assert!(
        output.stderr.contains(HEALER_OUTSIDE_COPY),
        "{}",
        output.stderr
    );
}

#[test]
fn an_edit_that_leaves_a_protected_file_unparseable_is_refused() {
    let heal = Heal::new();
    let file = workflow_file(&heal);
    let output = heal.hook("Edit", edit(&file, "max_turns = 10", "max_turns = = ["));
    assert_eq!(output, refused(HEALER_PROTECTED, &unparseable_after(&file)));
    assert!(output.stderr.ends_with(&format!(
        "could not parse {} after the edit; protected keys cannot be checked",
        file.display()
    )));
}

#[test]
fn the_shell_is_refused_on_the_fix_node() {
    let heal = Heal::new();
    let output = heal.hook("Bash", json!({ "command": "ls" }));
    assert_eq!(output.code, 2);
    assert!(
        output
            .stderr
            .starts_with(&format!("Refused by workflow policy `{HEALER_NO_SHELL}`: ")),
        "{}",
        output.stderr
    );
}

#[test]
fn the_sandbox_switches_are_refused() {
    let heal = Heal::new();
    let section = &heal_rules(&heal.run(StartedBy::Healer), FIX_NODE)[0];
    for id in ["sandbox", "sandbox-env"] {
        assert!(
            section
                .matcher
                .edit_keys
                .iter()
                .any(|entry| entry.why.starts_with(&format!("{id}: "))),
            "{id}"
        );
    }
    let project = heal.definitions().join("project.toml");
    let output = heal.hook(
        "Edit",
        edit(
            &project,
            "unsandboxed = \"refuse\"",
            "unsandboxed = \"allow\"",
        ),
    );
    assert_eq!(
        output,
        refused(HEALER_PROTECTED, crate::heal::heal_guard::PROTECTED_MESSAGE)
    );
    let output = heal.hook(
        "Edit",
        edit(
            &workflow_file(&heal),
            "TOKEN_NAME = \"a\"",
            "TOKEN_NAME = \"b\"",
        ),
    );
    assert_eq!(
        output,
        refused(HEALER_PROTECTED, crate::heal::heal_guard::PROTECTED_MESSAGE)
    );
}

#[test]
fn only_the_fix_node_of_a_heal_run_gets_the_rules() {
    let heal = Heal::new();
    let run = heal.run(StartedBy::Healer);
    let ids: Vec<String> = heal_rules(&run, FIX_NODE)
        .into_iter()
        .map(|rule| rule.id)
        .collect();
    assert_eq!(
        ids,
        [
            HEALER_PROTECTED,
            HEALER_REPO_CONFIG,
            HEALER_OUTSIDE_COPY,
            HEALER_NO_SHELL
        ]
    );
    for node in ["triage", "review"] {
        assert!(heal_rules(&run, node).is_empty(), "{node}");
    }
}

#[test]
fn a_run_the_healer_did_not_start_gets_no_rules_and_no_forced_mode() {
    let heal = Heal::new();
    for by in [
        StartedBy::Person,
        StartedBy::Lane,
        StartedBy::Trigger,
        StartedBy::Landing,
    ] {
        let run = heal.run(by);
        assert!(heal_rules(&run, FIX_NODE).is_empty(), "{by:?}");
        assert_eq!(heal_mode(&run), None, "{by:?}");
    }
    let unknown = PolicyRun {
        started_by: None,
        ..heal.run(StartedBy::Healer)
    };
    assert!(heal_rules(&unknown, FIX_NODE).is_empty());
    assert_eq!(heal_mode(&unknown), None);
}

#[test]
fn a_heal_run_is_forced_to_enforce() {
    let heal = Heal::new();
    assert_eq!(heal_mode(&heal.run(StartedBy::Healer)), Some(Mode::Enforce));
}

#[test]
fn a_heal_run_with_no_working_copy_refuses_every_edit() {
    let heal = Heal::new();
    let run = PolicyRun {
        working_copy: None,
        test_mode: false,
        ..heal.run(StartedBy::Healer)
    };
    let path = heal.policy_path();
    let file = PolicyFile {
        mode: Mode::Enforce,
        rules: heal_rules(&run, FIX_NODE),
        ..PolicyFile::default()
    };
    fs::write(&path, serde_json::to_string(&file).unwrap()).unwrap();
    let prompt = heal.definitions().join("workflows/flow/work.md");
    let call = json!({
        "tool_name": "Write",
        "tool_input": { "file_path": prompt, "content": "x" },
        "cwd": heal.copy(),
    });
    let now = Utc.with_ymd_and_hms(2026, 12, 7, 10, 0, 0).unwrap();
    assert_eq!(hook::run(&path, &call.to_string(), now).code, 2);
}

#[test]
fn a_refusal_is_listed_in_the_tool_policy_view() {
    let heal = Heal::new();
    let output = heal.hook(
        "Edit",
        edit(&workflow_file(&heal), "max_turns = 10", "max_turns = 50"),
    );
    assert_eq!(output.code, 2);
    let lines = hook::read_log(&heal.root.path().join("try").join(LOG_FILE));
    assert_eq!(lines.len(), 1);
    assert_eq!(lines[0].decision, "refuse");
    assert_eq!(lines[0].rule.as_deref(), Some(HEALER_PROTECTED));
    let tries = [PolicyTry {
        key: NodeKey::new(FIX_NODE, 1),
        try_number: 1,
        file: Some(heal.policy()),
        lines,
    }];
    let text = report("heal-1", &tries);
    let refusals = text
        .split("\nRefusals\n")
        .nth(1)
        .and_then(|rest| rest.split("\nCounts\n").next())
        .unwrap();
    assert!(
        refusals
            .lines()
            .any(|line| line.contains("Edit") && line.ends_with(HEALER_PROTECTED)),
        "{text}"
    );
    assert!(text.contains("healer-protected: refused 1"), "{text}");
}

#[gpui::test]
fn the_registered_guard_forces_enforce_and_adds_the_fix_rules(cx: &mut TestAppContext) {
    let heal = Heal::new();
    cx.update(guard);
    let nodes = ["triage", FIX_NODE, "review"].map(str::to_string);
    let extra = cx.update(|cx| ExtraPolicyRules::of_run(&heal.run(StartedBy::Healer), &nodes, cx));
    assert_eq!(extra.forced_mode, Some(Mode::Enforce));
    assert_eq!(extra.nodes.keys().collect::<Vec<_>>(), [FIX_NODE]);
    assert_eq!(extra.nodes[FIX_NODE].len(), 4);
    let other = cx.update(|cx| ExtraPolicyRules::of_run(&heal.run(StartedBy::Lane), &nodes, cx));
    assert_eq!(other.forced_mode, None);
    assert!(other.nodes.is_empty());
}

#[cfg(unix)]
#[test]
fn a_copy_recorded_through_a_link_is_protected_at_its_real_path_too() {
    let heal = Heal::new();
    let link = heal.root.path().join("link");
    std::os::unix::fs::symlink(heal.copy(), &link).unwrap();
    let run = PolicyRun {
        working_copy: Some(link.clone()),
        test_mode: false,
        ..heal.run(StartedBy::Healer)
    };
    let real = fs::canonicalize(heal.copy()).unwrap();
    for copy in [&link, &real] {
        let file = copy.join("definitions/workflows/flow/workflow.toml");
        let output = heal.hook_of(
            &run,
            "Edit",
            edit(&file, "max_turns = 10", "max_turns = 50"),
        );
        assert_eq!(
            output,
            refused(HEALER_PROTECTED, PROTECTED_MESSAGE),
            "{}",
            file.display()
        );
        let output = heal.hook_of(
            &run,
            "Write",
            json!({ "file_path": copy.join(".git/config"), "content": "x" }),
        );
        assert_eq!(
            output,
            refused(HEALER_REPO_CONFIG, REPO_CONFIG_MESSAGE),
            "{}",
            copy.display()
        );
    }
    // A prompt through the link stays editable.
    let prompt = link.join("definitions/workflows/flow/work.md");
    let output = heal.hook_of(&run, "Edit", edit(&prompt, "Do the work.", "Do it well."));
    assert_eq!(output, HookOutput::default());
}

#[cfg(unix)]
#[test]
fn a_copy_recorded_through_a_link_allows_edits_through_either_form_only() {
    let heal = Heal::new();
    let link = heal.root.path().join("link");
    std::os::unix::fs::symlink(heal.copy(), &link).unwrap();
    let run = PolicyRun {
        working_copy: Some(link.clone()),
        test_mode: false,
        ..heal.run(StartedBy::Healer)
    };
    let real = fs::canonicalize(heal.copy()).unwrap();
    for copy in [&real, &link] {
        let prompt = copy.join("definitions/workflows/flow/work.md");
        let output = heal.hook_of(&run, "Edit", edit(&prompt, "Do the work.", "Do it well."));
        assert_eq!(output, HookOutput::default(), "{}", prompt.display());
    }
    let file = real.join("definitions/workflows/flow/workflow.toml");
    let output = heal.hook_of(
        &run,
        "Edit",
        edit(&file, "max_turns = 10", "max_turns = 50"),
    );
    assert_eq!(output, refused(HEALER_PROTECTED, PROTECTED_MESSAGE));

    let elsewhere = real.parent().unwrap().join("elsewhere");
    fs::create_dir_all(&elsewhere).unwrap();
    fs::write(elsewhere.join("notes.md"), "x\n").unwrap();
    std::os::unix::fs::symlink(&elsewhere, heal.copy().join("escape")).unwrap();
    let escapes = [
        elsewhere.join("notes.md"),
        real.join("../elsewhere/notes.md"),
        link.join("../elsewhere/notes.md"),
        real.join("escape/notes.md"),
        link.join("escape/notes.md"),
    ];
    for path in escapes {
        let output = heal.hook_of(&run, "Edit", edit(&path, "x", "y"));
        assert_eq!(output.code, 2, "{}", path.display());
        assert!(
            output.stderr.contains(HEALER_OUTSIDE_COPY),
            "{}: {}",
            path.display(),
            output.stderr
        );
    }
}

#[test]
fn repository_data_and_tool_configuration_in_the_copy_are_refused() {
    let heal = Heal::new();
    let copy = heal.copy();
    for path in [
        ".git",
        ".git/config",
        ".git/hooks/pre-commit",
        "definitions/.git",
        "vendor/lib/.git/HEAD",
        ".claude/settings.json",
        ".claude/agents/fix.md",
    ] {
        let output = heal.hook(
            "Write",
            json!({ "file_path": copy.join(path), "content": "x" }),
        );
        assert_eq!(
            output,
            refused(HEALER_REPO_CONFIG, REPO_CONFIG_MESSAGE),
            "{path}"
        );
    }
    // A name that only starts like one is an ordinary file.
    for path in [".gitignore", "notes/.github/x.md", "claude.md"] {
        let output = heal.hook(
            "Write",
            json!({ "file_path": copy.join(path), "content": "x" }),
        );
        assert_eq!(output, HookOutput::default(), "{path}");
    }
}

const LANES: &str = "schema = 1\n\n[[kind]]\nname = \"hosted\"\ncount = 1\nrunner = \"ubuntu-latest\"\n\n[[kind]]\nname = \"local\"\ncount = 2\n";

/// The node a repair run's tool calls are checked on unless a test says otherwise; not `fix`.
const WORK_NODE: &str = "work";

/// A run a lane started, claiming an item, in the same working copy as [`Heal`]'s, with a lane
/// table and a hosted lanes' settings file.
fn repair_copy() -> Heal {
    let heal = Heal::new();
    let lanes = heal.definitions().join("lanes");
    fs::create_dir_all(&lanes).unwrap();
    fs::write(lanes.join("lanes.toml"), LANES).unwrap();
    let github = heal.definitions().join("github");
    fs::create_dir_all(&github).unwrap();
    fs::write(github.join("github.toml"), "runner = \"ubuntu-latest\"\n").unwrap();
    fs::create_dir_all(heal.copy().join("src")).unwrap();
    fs::write(heal.copy().join("src/main.rs"), "fn main() {}\n").unwrap();
    heal
}

/// The `policy.json` of node `node` of `run` with claim `claim`, as the runner compiles it: the
/// forced mode, `enforce` otherwise too (so a run with no rules shows it is not refused by
/// mode), and the repair rules.
fn repair_policy_of(run: &PolicyRun, node: &str, claim: RepairClaim) -> PolicyFile {
    PolicyFile {
        mode: repair_mode(run, claim).unwrap_or(Mode::Enforce),
        unattended: true,
        rules: repair_rules(run, node, claim),
        ..PolicyFile::default()
    }
}

/// The hook's answer to `tool` with `input` on node `node` of a lane run with claim `claim`.
fn repair_hook(
    heal: &Heal,
    node: &str,
    claim: RepairClaim,
    tool: &str,
    input: Value,
) -> HookOutput {
    repair_hook_of(heal, &heal.run(StartedBy::Lane), node, claim, tool, input)
}

fn repair_hook_of(
    heal: &Heal,
    run: &PolicyRun,
    node: &str,
    claim: RepairClaim,
    tool: &str,
    input: Value,
) -> HookOutput {
    let path = heal.policy_path();
    let file = repair_policy_of(run, node, claim);
    fs::write(&path, serde_json::to_string(&file).unwrap()).unwrap();
    let call = json!({ "tool_name": tool, "tool_input": input, "cwd": heal.copy() });
    let now = Utc.with_ymd_and_hms(2026, 12, 7, 10, 0, 0).unwrap();
    hook::run(&path, &call.to_string(), now)
}

fn write(path: &Path) -> Value {
    json!({ "file_path": path, "content": "x\n" })
}

fn hosted_refusal() -> HookOutput {
    refused(REPAIR_HOSTED_DECLARATIONS, HOSTED_DECLARATIONS_MESSAGE)
}

fn rule_ids(rules: &[bongos_unattended_model::policy::Rule]) -> Vec<&str> {
    rules.iter().map(|rule| rule.id.as_str()).collect()
}

#[test]
fn a_repair_run_cannot_edit_the_hosted_lanes_settings() {
    let heal = repair_copy();
    let github = heal.definitions().join("github");
    for path in [
        github.join("github.toml"),
        github.join("other.toml"),
        github.clone(),
    ] {
        let output = repair_hook(&heal, WORK_NODE, RepairClaim::Repair, "Write", write(&path));
        assert_eq!(output, hosted_refusal(), "{}", path.display());
    }
    let output = repair_hook(
        &heal,
        WORK_NODE,
        RepairClaim::Repair,
        "Edit",
        edit(&github.join("github.toml"), "ubuntu-latest", "self-hosted"),
    );
    assert_eq!(output, hosted_refusal());
}

#[test]
fn a_repair_run_cannot_edit_a_generated_workflow() {
    let heal = repair_copy();
    let workflows = heal.copy().join(".github/workflows");
    for name in ["bongos-ci.yml", "bongos-review.yml"] {
        let path = workflows.join(name);
        let output = repair_hook(&heal, WORK_NODE, RepairClaim::Repair, "Write", write(&path));
        assert_eq!(output, hosted_refusal(), "{name}");
    }
    // Workflows the project wrote itself, and files only named alike, stay editable.
    for name in [
        "ci.yml",
        "bongos-ci.yaml",
        "nested/bongos-ci.yml",
        "release-bongos-ci.yml",
    ] {
        let path = workflows.join(name);
        let output = repair_hook(&heal, WORK_NODE, RepairClaim::Repair, "Write", write(&path));
        assert_eq!(output, HookOutput::default(), "{name}");
    }
}

#[test]
fn a_repair_run_cannot_change_a_lane_kinds_runner() {
    let heal = repair_copy();
    let table = heal.definitions().join("lanes/lanes.toml");
    for (old, new) in [
        ("runner = \"ubuntu-latest\"", "runner = \"self-hosted\""),
        ("runner = \"ubuntu-latest\"\n", ""),
        (
            "name = \"local\"",
            "name = \"local\"\nrunner = \"ubuntu-latest\"",
        ),
    ] {
        let output = repair_hook(
            &heal,
            WORK_NODE,
            RepairClaim::Repair,
            "Edit",
            edit(&table, old, new),
        );
        assert_eq!(output, hosted_refusal(), "{new}");
    }
    // Another key of the same table may change.
    let output = repair_hook(
        &heal,
        WORK_NODE,
        RepairClaim::Repair,
        "Edit",
        edit(&table, "count = 2", "count = 3"),
    );
    assert_eq!(output, HookOutput::default());
}

#[test]
fn a_repair_run_cannot_edit_the_protected_section() {
    let heal = repair_copy();
    let project = heal.definitions().join("project.toml");
    let output = repair_hook(
        &heal,
        WORK_NODE,
        RepairClaim::Repair,
        "Edit",
        edit(
            &project,
            "unsandboxed = \"refuse\"",
            "unsandboxed = \"allow\"",
        ),
    );
    assert_eq!(output, refused(REPAIR_PROTECTED, REPAIR_PROTECTED_MESSAGE));
    let output = repair_hook(
        &heal,
        WORK_NODE,
        RepairClaim::Repair,
        "Edit",
        edit(&workflow_file(&heal), "max_turns = 10", "max_turns = 50"),
    );
    assert_eq!(output, refused(REPAIR_PROTECTED, REPAIR_PROTECTED_MESSAGE));
}

#[test]
fn a_repair_run_edits_ordinary_code_and_runs_the_shell_on_any_node() {
    let heal = repair_copy();
    let run = heal.run(StartedBy::Lane);
    let rules = repair_rules(&run, WORK_NODE, RepairClaim::Repair);
    assert_eq!(
        rule_ids(&rules),
        [REPAIR_PROTECTED, REPAIR_HOSTED_DECLARATIONS]
    );
    let main = heal.copy().join("src/main.rs");
    for node in [WORK_NODE, FIX_NODE, "triage", "review"] {
        assert_eq!(
            repair_rules(&run, node, RepairClaim::Repair),
            rules,
            "{node}"
        );
        let output = repair_hook(
            &heal,
            node,
            RepairClaim::Repair,
            "Edit",
            edit(&main, "fn main() {}", "fn main() { run(); }"),
        );
        assert_eq!(output, HookOutput::default(), "{node}");
        let output = repair_hook(
            &heal,
            node,
            RepairClaim::Repair,
            "Bash",
            json!({ "command": "ls" }),
        );
        assert_eq!(output, HookOutput::default(), "{node}");
        let output = repair_hook(
            &heal,
            node,
            RepairClaim::Repair,
            "Write",
            write(&heal.definitions().join("github/github.toml")),
        );
        assert_eq!(output, hosted_refusal(), "{node}");
    }
}

#[test]
fn a_plain_or_unclaimed_run_edits_the_same_paths_freely() {
    let heal = repair_copy();
    let run = heal.run(StartedBy::Lane);
    let table = heal.definitions().join("lanes/lanes.toml");
    let project = heal.definitions().join("project.toml");
    for claim in [RepairClaim::Plain, RepairClaim::NoClaim] {
        assert!(repair_rules(&run, WORK_NODE, claim).is_empty(), "{claim:?}");
        assert_eq!(repair_mode(&run, claim), None, "{claim:?}");
        let calls = [
            write(&heal.definitions().join("github/github.toml")),
            write(&heal.copy().join(".github/workflows/bongos-ci.yml")),
            edit(&table, "runner = \"ubuntu-latest\"", "runner = \"x\""),
            edit(
                &project,
                "unsandboxed = \"refuse\"",
                "unsandboxed = \"allow\"",
            ),
            write(&heal.copy().join("src/main.rs")),
        ];
        for input in calls {
            let tool = if input.get("content").is_some() {
                "Write"
            } else {
                "Edit"
            };
            let output = repair_hook(&heal, WORK_NODE, claim, tool, input.clone());
            assert_eq!(output, HookOutput::default(), "{claim:?} {input}");
        }
    }
}

#[test]
fn an_unreadable_claim_gets_the_repair_rules_and_enforce() {
    let heal = repair_copy();
    let run = heal.run(StartedBy::Lane);
    assert_eq!(
        repair_rules(&run, WORK_NODE, RepairClaim::Unreadable),
        repair_rules(&run, WORK_NODE, RepairClaim::Repair)
    );
    assert_eq!(
        repair_mode(&run, RepairClaim::Unreadable),
        Some(Mode::Enforce)
    );
    assert_eq!(repair_mode(&run, RepairClaim::Repair), Some(Mode::Enforce));
    let output = repair_hook(
        &heal,
        WORK_NODE,
        RepairClaim::Unreadable,
        "Write",
        write(&heal.copy().join(".github/workflows/bongos-ci.yml")),
    );
    assert_eq!(output, hosted_refusal());
}

#[test]
fn a_repair_run_with_no_working_copy_refuses_every_edit() {
    let heal = repair_copy();
    let run = PolicyRun {
        working_copy: None,
        ..heal.run(StartedBy::Lane)
    };
    for claim in [RepairClaim::Repair, RepairClaim::Unreadable] {
        for path in [
            heal.copy().join("src/main.rs"),
            heal.definitions().join("workflows/flow/work.md"),
            heal.root.path().join("elsewhere/notes.md"),
        ] {
            let output = repair_hook_of(&heal, &run, WORK_NODE, claim, "Write", write(&path));
            assert_eq!(output.code, 2, "{claim:?} {}", path.display());
            assert!(
                output.stderr.contains(REPAIR_PROTECTED),
                "{}",
                output.stderr
            );
        }
        let rules = repair_rules(&run, WORK_NODE, claim);
        assert_eq!(
            rule_ids(&rules),
            [REPAIR_PROTECTED, REPAIR_HOSTED_DECLARATIONS]
        );
        assert!(
            rules
                .iter()
                .all(|rule| rule.matcher.edit_paths == ["**".to_string()]),
            "{claim:?}"
        );
    }
}

#[test]
fn a_heal_run_keeps_exactly_its_four_rules_whatever_its_claim() {
    let heal = repair_copy();
    let run = heal.run(StartedBy::Healer);
    let ids = [
        HEALER_PROTECTED,
        HEALER_REPO_CONFIG,
        HEALER_OUTSIDE_COPY,
        HEALER_NO_SHELL,
    ];
    assert_eq!(rule_ids(&heal_rules(&run, FIX_NODE)), ids);
    for claim in [
        RepairClaim::NoClaim,
        RepairClaim::Plain,
        RepairClaim::Repair,
        RepairClaim::Unreadable,
    ] {
        assert!(repair_rules(&run, FIX_NODE, claim).is_empty(), "{claim:?}");
        assert_eq!(repair_mode(&run, claim), None, "{claim:?}");
    }
}

/// Registers the guard, with the runs' claims read through an engine fake that answers none.
fn guard(cx: &mut App) {
    register_heal_guard(Arc::new(FakeEngine::default()), cx);
}

/// A claim source that answers `claim` for every run: the shared engine fake.
fn fixed_claim(claim: RepairClaim) -> FakeEngine {
    let engine = FakeEngine::default();
    engine.hook(|hooks| hooks.repair_claim = Some(Arc::new(move |_| claim)));
    engine
}

#[gpui::test]
fn the_registered_guard_reads_no_claim_when_no_source_is_registered(cx: &mut TestAppContext) {
    let heal = repair_copy();
    cx.update(guard);
    let nodes = [WORK_NODE, FIX_NODE].map(str::to_string);
    let extra = cx.update(|cx| ExtraPolicyRules::of_run(&heal.run(StartedBy::Lane), &nodes, cx));
    assert_eq!(extra.forced_mode, None);
    assert!(extra.nodes.is_empty());
    assert_eq!(
        cx.update(|cx| RepairClaimSource::claim_of("heal-1", cx)),
        RepairClaim::NoClaim
    );
}

/// How many times a claim was read.
#[derive(Default)]
struct Reads(AtomicUsize);

impl Reads {
    fn get(&self) -> usize {
        self.0.load(Ordering::SeqCst)
    }
}

/// A claim source that counts its reads.
struct CountingClaim(Reads, RepairClaim);

impl CountingClaim {
    /// The shared engine fake, whose claims are read through this source.
    fn engine(self: &Arc<Self>) -> Arc<FakeEngine> {
        let engine = Arc::new(FakeEngine::default());
        let source = self.clone();
        engine.hook(|hooks| {
            hooks.repair_claim = Some(Arc::new(move |_| {
                source.0.0.fetch_add(1, Ordering::SeqCst);
                source.1
            }));
        });
        engine
    }
}

#[gpui::test]
fn the_claim_of_a_run_is_read_once_for_its_mode_and_all_its_nodes(cx: &mut TestAppContext) {
    let heal = repair_copy();
    cx.update(guard);
    let source = Arc::new(CountingClaim(Reads::default(), RepairClaim::Repair));
    cx.update(|cx| RepairClaimSource::register(source.engine(), cx));
    let nodes = [WORK_NODE, FIX_NODE, "review"].map(str::to_string);
    let extra = cx.update(|cx| ExtraPolicyRules::of_run(&heal.run(StartedBy::Lane), &nodes, cx));
    assert_eq!(extra.forced_mode, Some(Mode::Enforce));
    assert_eq!(extra.nodes.len(), nodes.len());
    assert_eq!(source.0.get(), 1);
}

#[test]
fn the_pools_claims_map_onto_the_guard_claims() {
    use bongos_pools::RunItemClaim;
    assert_eq!(repair_claim_of(RunItemClaim::None), RepairClaim::NoClaim);
    assert_eq!(repair_claim_of(RunItemClaim::Plain), RepairClaim::Plain);
    assert_eq!(repair_claim_of(RunItemClaim::Healing), RepairClaim::Repair);
    assert_eq!(
        repair_claim_of(RunItemClaim::Unreadable),
        RepairClaim::Unreadable
    );
}

#[gpui::test]
fn the_registered_guard_asks_the_claim_source(cx: &mut TestAppContext) {
    let heal = repair_copy();
    cx.update(guard);
    let nodes = [WORK_NODE, FIX_NODE, "review"].map(str::to_string);
    let run = heal.run(StartedBy::Lane);
    for claim in [
        RepairClaim::NoClaim,
        RepairClaim::Plain,
        RepairClaim::Repair,
        RepairClaim::Unreadable,
    ] {
        cx.update(|cx| RepairClaimSource::register(Arc::new(fixed_claim(claim)), cx));
        let extra = cx.update(|cx| ExtraPolicyRules::of_run(&run, &nodes, cx));
        if claim.is_guarded() {
            assert_eq!(extra.forced_mode, Some(Mode::Enforce), "{claim:?}");
            assert_eq!(extra.nodes.len(), nodes.len(), "{claim:?}");
            for node in &nodes {
                assert_eq!(
                    rule_ids(&extra.nodes[node]),
                    [REPAIR_PROTECTED, REPAIR_HOSTED_DECLARATIONS],
                    "{claim:?} {node}"
                );
            }
        } else {
            assert_eq!(extra.forced_mode, None, "{claim:?}");
            assert!(extra.nodes.is_empty(), "{claim:?}");
        }
        // A heal run keeps its own four rules on its fix node only.
        let healer =
            cx.update(|cx| ExtraPolicyRules::of_run(&heal.run(StartedBy::Healer), &nodes, cx));
        assert_eq!(healer.forced_mode, Some(Mode::Enforce), "{claim:?}");
        assert_eq!(healer.nodes.keys().collect::<Vec<_>>(), [FIX_NODE]);
        assert_eq!(
            rule_ids(&healer.nodes[FIX_NODE]),
            [
                HEALER_PROTECTED,
                HEALER_REPO_CONFIG,
                HEALER_OUTSIDE_COPY,
                HEALER_NO_SHELL
            ],
            "{claim:?}"
        );
    }
}
