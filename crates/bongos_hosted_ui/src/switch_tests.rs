use std::cell::RefCell;

use bongos_forge::{CallOptions, FakeForge, RepoRef};
use bongos_hosted::dispatch::{PassOptions, Records, Stored, VERIFY_RECORD, VerifyRecord};
use bongos_hosted::set_up::Writes;
use bongos_hosted_model::generate::{FileTarget, GeneratedFile};
use bongos_hosted_model::{HostedSettings, Switches};
use bongos_project_repo_model::AuthorKind;
use bongos_project_repo_model::authority::RecordKey;

use crate::switch::{
    SETTINGS_PATH, SwitchInput, WorkflowSteps, change_switch, with_switch, workflow_steps,
};

#[derive(Default)]
struct FakeWrites {
    landed: RefCell<Vec<(Vec<GeneratedFile>, String)>>,
}

impl Writes for FakeWrites {
    fn push_branch(
        &self,
        _: &RepoRef,
        _: &str,
        _: &str,
        _: &[GeneratedFile],
        _: &str,
    ) -> Result<(), String> {
        Err("not used".into())
    }

    fn land(&self, files: &[GeneratedFile], message: &str) -> Result<(), String> {
        self.landed
            .borrow_mut()
            .push((files.to_vec(), message.to_string()));
        Ok(())
    }
}

fn options(forge_ref: &str) -> PassOptions {
    PassOptions {
        engine: String::new(),
        report_only: false,
        now: 0,
        settings: HostedSettings::parse("schema = 1\n").unwrap(),
        kinds: Vec::new(),
        task_ids: Vec::new(),
        repo: RepoRef::parse("owner/host").unwrap(),
        git_ref: forge_ref.to_string(),
        call: CallOptions::default(),
        queues: Vec::new(),
    }
}

fn settings_text(dispatch: bool, health: bool) -> String {
    format!("schema = 1\n\n[switches]\ndispatch = {dispatch}\nhealth_actions = {health}\n")
}

fn no_records() -> Records {
    Records::new()
}

fn count(forge: &FakeForge, method: &str) -> usize {
    forge
        .calls()
        .iter()
        .filter(|call| call.method == method)
        .count()
}

fn forge() -> std::sync::Arc<FakeForge> {
    let forge = FakeForge::new();
    forge.default_workflow_enable(Ok(()));
    forge.default_workflow_disable(Ok(()));
    forge.default_workflow_dispatch(Ok(()));
    forge
}

fn run(
    text: &str,
    author: AuthorKind,
    key: &str,
    on: bool,
    records: &Records,
    forge: &FakeForge,
    writes: &FakeWrites,
) -> Vec<String> {
    let options = options("main");
    let input = SwitchInput {
        text,
        author,
        records,
        options: &options,
    };
    change_switch(&input, key, on, forge, writes)
}

#[test]
fn the_text_changes_one_key_and_nothing_else() {
    let text = "schema = 1\n# keep\n\n[switches]\ndispatch = false\nhealth_actions = true\n\n[timing]\nprogress_seconds = 300\n";
    let changed = with_switch(text, "dispatch", true).unwrap();
    assert_eq!(
        changed,
        "schema = 1\n# keep\n\n[switches]\ndispatch = true\nhealth_actions = true\n\n[timing]\nprogress_seconds = 300\n"
    );
    // A key the table lacks is added to the table; a missing table is added.
    let added = with_switch("schema = 1\n[switches]\n\n[timing]\n", "cancel", true).unwrap();
    assert_eq!(added, "schema = 1\n[switches]\ncancel = true\n\n[timing]\n");
    let table = with_switch("schema = 1\n", "stacking", true).unwrap();
    assert_eq!(table, "schema = 1\n\n[switches]\nstacking = true\n");
    assert!(with_switch("schema = 1\n", "nonsense", true).is_err());
}

#[test]
fn each_switch_lands_as_a_persons_change() {
    for key in [
        "dispatch",
        "health_actions",
        "two_lanes",
        "stacking",
        "cancel",
    ] {
        let forge = forge();
        let writes = FakeWrites::default();
        let text = settings_text(false, false);
        let lines = run(
            &text,
            AuthorKind::Person,
            key,
            true,
            &no_records(),
            &forge,
            &writes,
        );
        if key == "dispatch" {
            assert!(
                lines[0].starts_with("refused: dispatch stays off"),
                "{lines:?}"
            );
            assert!(writes.landed.borrow().is_empty());
            continue;
        }
        let landed = writes.landed.borrow();
        assert_eq!(landed.len(), 1, "{key}: {lines:?}");
        let (files, _) = &landed[0];
        assert_eq!(files.len(), 1);
        assert_eq!(files[0].path, SETTINGS_PATH);
        assert_eq!(files[0].target, FileTarget::ProjectRepository);
        let now = HostedSettings::parse(&files[0].content).unwrap().switches;
        assert_eq!(crate::switch::switch_value(&now, key), Some(true), "{key}");
    }
}

#[test]
fn a_jobs_same_change_is_refused_and_writes_nothing() {
    for author in [
        AuthorKind::Agent,
        AuthorKind::Workflow,
        AuthorKind::Healer,
        AuthorKind::Unattributed,
    ] {
        let forge = forge();
        let writes = FakeWrites::default();
        let lines = run(
            &settings_text(false, false),
            author,
            "cancel",
            true,
            &no_records(),
            &forge,
            &writes,
        );
        assert!(lines[0].starts_with("refused:"), "{author:?}: {lines:?}");
        assert!(
            lines[0].contains("only a person can change it"),
            "{lines:?}"
        );
        assert!(writes.landed.borrow().is_empty());
        assert!(forge.calls().is_empty());
    }
}

#[test]
fn dispatch_on_is_refused_before_verify_with_the_reason() {
    let forge = forge();
    let writes = FakeWrites::default();
    let lines = run(
        &settings_text(false, false),
        AuthorKind::Person,
        "dispatch",
        true,
        &no_records(),
        &forge,
        &writes,
    );
    assert_eq!(lines, vec!["refused: dispatch stays off: no verify record"]);
    assert!(writes.landed.borrow().is_empty());
    assert_eq!(count(&forge, "workflow_enable"), 0);
    assert_eq!(count(&forge, "workflow_dispatch"), 0);
}

#[test]
fn a_failed_verify_gives_its_reason() {
    let record = VerifyRecord {
        passed: false,
        ..Default::default()
    };
    let mut records = Records::new();
    records.insert(
        RecordKey::Hosted(VERIFY_RECORD.to_string()),
        Stored {
            version: "1".into(),
            body: toml::to_string(&record).unwrap(),
        },
    );
    let forge = forge();
    let writes = FakeWrites::default();
    let lines = run(
        &settings_text(false, false),
        AuthorKind::Person,
        "dispatch",
        true,
        &records,
        &forge,
        &writes,
    );
    assert_eq!(
        lines,
        vec!["refused: dispatch stays off: the last verify failed"]
    );
}

#[test]
fn the_workflows_follow_the_two_switches() {
    let off = Switches::default();
    let dispatch = Switches {
        dispatch: true,
        ..off
    };
    let health = Switches {
        health_actions: true,
        ..off
    };
    let both = Switches {
        dispatch: true,
        health_actions: true,
        ..off
    };
    let on = WorkflowSteps {
        enable: true,
        disable: false,
        dispatch: true,
    };
    let down = WorkflowSteps {
        enable: false,
        disable: true,
        dispatch: false,
    };
    assert_eq!(workflow_steps("dispatch", &off, &dispatch), on);
    assert_eq!(workflow_steps("health_actions", &off, &health), on);
    assert_eq!(workflow_steps("health_actions", &dispatch, &both), on);
    // One switch off while the other is on: still enabled.
    assert_eq!(workflow_steps("dispatch", &both, &health), on);
    assert_eq!(workflow_steps("dispatch", &dispatch, &off), down);
    assert_eq!(workflow_steps("health_actions", &health, &off), down);
    // Another switch moves no workflow.
    let cancel = Switches {
        cancel: true,
        ..dispatch
    };
    assert_eq!(
        workflow_steps("cancel", &dispatch, &cancel),
        WorkflowSteps::default()
    );
}

#[test]
fn health_actions_on_enables_and_dispatches_once() {
    let forge = forge();
    let writes = FakeWrites::default();
    let lines = run(
        &settings_text(false, false),
        AuthorKind::Person,
        "health_actions",
        true,
        &no_records(),
        &forge,
        &writes,
    );
    assert_eq!(writes.landed.borrow().len(), 1, "{lines:?}");
    assert_eq!(count(&forge, "workflow_enable"), 2);
    assert_eq!(count(&forge, "workflow_dispatch"), 1);
    assert_eq!(count(&forge, "workflow_disable"), 0);
}

#[test]
fn both_off_disables_the_workflows_and_dispatches_nothing() {
    let forge = forge();
    let writes = FakeWrites::default();
    let lines = run(
        &settings_text(false, true),
        AuthorKind::Person,
        "health_actions",
        false,
        &no_records(),
        &forge,
        &writes,
    );
    assert_eq!(writes.landed.borrow().len(), 1, "{lines:?}");
    assert_eq!(count(&forge, "workflow_disable"), 2);
    assert_eq!(count(&forge, "workflow_enable"), 0);
    assert_eq!(count(&forge, "workflow_dispatch"), 0);
}

#[test]
fn an_unchanged_switch_writes_nothing() {
    let forge = forge();
    let writes = FakeWrites::default();
    let lines = run(
        &settings_text(false, true),
        AuthorKind::Person,
        "health_actions",
        true,
        &no_records(),
        &forge,
        &writes,
    );
    assert!(lines[0].contains("already on"), "{lines:?}");
    assert!(writes.landed.borrow().is_empty());
    assert!(forge.calls().is_empty());
}
