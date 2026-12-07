//! The heal guard through the policy hook: the rules it adds to a heal run's `fix` node, written
//! to a `policy.json` as a try's would be and read back by `hook::run` with a tool call on
//! standard input, as the Claude CLI hands it. Each test works in a fresh temporary directory; no
//! test starts a process or sleeps.

use std::fs;
use std::path::{Path, PathBuf};

use bongos_unattended_model::edit_match::unparseable_after;
use bongos_unattended_model::hook::{self, HookOutput, LOG_FILE, POLICY_FILE};
use bongos_unattended_model::policy::{Mode, PolicyFile};
use bongos_workflow::tool_policy::{ExtraPolicyRules, PolicyRun, PolicyTry, report};
use bongos_workflow_model::NodeKey;
use bongos_workflow_model::record::StartedBy;
use chrono::{TimeZone as _, Utc};
use gpui::TestAppContext;
use serde_json::{Value, json};
use tempfile::TempDir;

use crate::heal_guard::{
    FIX_NODE, HEALER_NO_SHELL, HEALER_OUTSIDE_COPY, HEALER_PROTECTED, HEALER_REPO_CONFIG,
    PROTECTED_MESSAGE, REPO_CONFIG_MESSAGE, heal_mode, heal_rules, register_heal_guard,
};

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
        refused(HEALER_PROTECTED, crate::heal_guard::PROTECTED_MESSAGE)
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
        refused(HEALER_PROTECTED, crate::heal_guard::PROTECTED_MESSAGE)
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
    cx.update(register_heal_guard);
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
