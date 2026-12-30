//! The headless switch, over a local bare project repository: the forge reads the switch file
//! from it, the real git writes land on it, and the workflow calls are counted in memory.

use bongos_approvals_model::{ProofMethod, ProtectedChangeStatement};
use bongos_forge::ForgeError;
use bongos_hosted::dispatch::Records;
use bongos_hosted::set_up::{Proposal, Writes};
use bongos_hosted_model::HostedSettings;
use bongos_project_repo::ApprovalPolicy;
use bongos_work_model::Author;

use crate::apply::{ApplyOutput, NO_LINE, STALE};
use crate::apply_tests::{PROJECT, PROJECT_ID, TestWrites, World, now, sign};
use crate::switch::{SETTINGS_PATH, switch_value};
use crate::switch_mode::{
    SwitchApplyRequest, SwitchPlan, SwitchPlanRequest, apply_switch, land_switch,
    parse_switch_args, plan_switch,
};

fn settings_text(dispatch: bool, health: bool) -> String {
    format!("schema = 1\n\n[switches]\ndispatch = {dispatch}\nhealth_actions = {health}\n")
}

/// A project whose repository holds `text` as the switch file.
fn world_with(text: &str) -> World {
    let world = World::in_project();
    world.hub.fake.default_workflow_dispatch(Ok(()));
    world.hub.commit(PROJECT, &[(SETTINGS_PATH, text)]);
    world
}

fn file(world: &World) -> Option<String> {
    world.hub.show(PROJECT, "main", SETTINGS_PATH)
}

fn plan(world: &World, key: &str, on: bool, nonce: &str) -> SwitchPlan {
    plan_switch(&SwitchPlanRequest {
        project_id: PROJECT_ID,
        key,
        on,
        nonce,
        method: ProofMethod::Paired,
        input: &world.input,
        forge: world.hub.forge(),
        env: &*world.env,
    })
    .expect("a plan")
}

fn statement(world: &World, key: &str, on: bool) -> ProtectedChangeStatement {
    plan(world, key, on, "nonce-1").statement
}

/// A line the person signs for turning `key` to `on`, against the file as it is now.
fn line(world: &World, key: &str, on: bool) -> String {
    sign(&world.keys.person, &statement(world, key, on))
}

fn apply_full(
    world: &World,
    key: &str,
    on: bool,
    line: Option<&str>,
    records: &Records,
    fail_land: bool,
) -> ApplyOutput {
    let hub = world.hub.clone();
    let writes = move |_: &Proposal| -> Box<dyn Writes> {
        Box::new(TestWrites {
            inner: hub.writes(),
            fail_land,
        })
    };
    let root = world.keys.root.key_id().to_string();
    let approval: ApprovalPolicy = world.keys.approval();
    apply_switch(&SwitchApplyRequest {
        project_id: PROJECT_ID,
        key,
        on,
        line,
        input: &world.input,
        forge: world.hub.forge(),
        writes_for: &writes,
        records,
        env: &*world.env,
        trusted: &world.keys.trusted,
        pinned_root: Some(&root),
        approval: &approval,
        now: now(),
    })
}

fn apply(world: &World, key: &str, on: bool, line: Option<&str>) -> ApplyOutput {
    apply_full(world, key, on, line, &Records::new(), false)
}

fn switch_in_file(world: &World, key: &str) -> Option<bool> {
    let text = file(world).expect("the switch file");
    switch_value(&HostedSettings::parse(&text).unwrap().switches, key)
}

#[test]
fn switch_a_verified_line_turns_a_switch_on_and_the_workflows_follow() {
    let world = world_with(&settings_text(false, false));
    let shown = plan(&world, "health_actions", true, "nonce-1");
    assert_eq!(shown.document["key"], "health_actions");
    assert_eq!(shown.document["value"], "on");
    assert_eq!(shown.document["current"], "off");
    assert_eq!(shown.document["would_change"], true);
    assert_eq!(shown.document["statement"]["verb"], "switch");
    // The plan wrote nothing.
    assert_eq!(world.hub.count("workflow_enable"), 0);
    assert_eq!(file(&world), Some(settings_text(false, false)));

    let line = line(&world, "health_actions", true);
    let output = apply(&world, "health_actions", true, Some(&line));
    assert_eq!(output.code, 0, "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    assert!(
        output
            .stdout
            .iter()
            .any(|l| l == &format!("health_actions is now on in {SETTINGS_PATH}")),
        "{output:?}"
    );
    assert_eq!(file(&world), Some(settings_text(false, true)));
    assert_eq!(world.hub.count("workflow_enable"), 2);
    assert_eq!(world.hub.count("workflow_dispatch"), 1);
    assert_eq!(world.hub.count("workflow_disable"), 0);
}

#[test]
fn switch_without_a_line_refuses_and_the_file_is_unchanged() {
    let text = settings_text(false, false);
    let world = world_with(&text);
    let before = world.hub.snapshot();
    for line in [None, Some(""), Some("  \n")] {
        let output = apply(&world, "health_actions", true, line);
        assert_eq!(output.stderr, [NO_LINE]);
        assert!(output.stdout.is_empty());
        assert_eq!(output.code, 1);
    }
    assert_eq!(world.hub.snapshot(), before);
    assert_eq!(file(&world), Some(text));
    assert_eq!(world.hub.count("workflow_enable"), 0);
}

#[test]
fn switch_a_jobs_author_through_the_same_path_refuses() {
    let text = settings_text(false, false);
    let world = world_with(&text);
    let before = world.hub.snapshot();
    // A key a job minted into the chain, not listed as paired: refused before any author exists.
    let minted = sign(&world.keys.minted, &statement(&world, "cancel", true));
    let output = apply(&world, "cancel", true, Some(&minted));
    assert!(
        output.stderr[0].contains("is not in this project's paired keys"),
        "{output:?}"
    );
    assert_eq!(output.code, 1);

    // A job's author handed straight to the step after the verify: the hosted-protected rule
    // refuses it, the value already set included.
    let shown = plan(&world, "cancel", true, "nonce-1");
    let already = plan(&world, "health_actions", false, "nonce-1");
    let hub = &*world.hub;
    let writes = hub.writes();
    let options = bongos_hosted::dispatch::PassOptions {
        engine: String::new(),
        report_only: false,
        now: 0,
        settings: shown.settings.clone(),
        kinds: Vec::new(),
        task_ids: Vec::new(),
        repo: shown.proposal.host.clone(),
        git_ref: "main".into(),
        call: world.input.call.clone(),
        queues: Vec::new(),
        budget: false,
    };
    for author in [
        Author::agent("a"),
        Author::workflow("w"),
        Author::healer("h"),
        Author::unattributed("u"),
    ] {
        for plan in [&shown, &already] {
            let lines = land_switch(
                plan,
                author.clone(),
                &options,
                &Records::new(),
                hub.forge(),
                &writes,
            );
            assert_eq!(lines.len(), 1, "{author:?}: {lines:?}");
            assert!(
                lines[0].starts_with("refused:")
                    && lines[0].contains("only a person can change it"),
                "{author:?}: {lines:?}"
            );
        }
    }
    assert_eq!(world.hub.snapshot(), before);
    assert_eq!(file(&world), Some(text));
    assert_eq!(world.hub.count("workflow_enable"), 0);
    assert_eq!(world.hub.count("workflow_disable"), 0);
}

#[test]
fn switch_the_value_already_set_changes_nothing() {
    let text = settings_text(false, false);
    let world = world_with(&text);
    let shown = plan(&world, "cancel", false, "nonce-1");
    assert_eq!(shown.document["would_change"], false);
    assert_eq!(shown.document["current"], "off");
    let before = world.hub.snapshot();
    let line = line(&world, "cancel", false);
    let output = apply(&world, "cancel", false, Some(&line));
    assert_eq!(output.code, 0, "{output:?}");
    assert!(
        output
            .stdout
            .iter()
            .any(|l| l == "cancel is already off; nothing changed"),
        "{output:?}"
    );
    assert_eq!(world.hub.snapshot(), before);
    assert_eq!(file(&world), Some(text));
    // `cancel` moves no workflow.
    assert_eq!(world.hub.count("workflow_enable"), 0);
    assert_eq!(world.hub.count("workflow_disable"), 0);
}

#[test]
fn switch_dispatch_on_before_the_verify_refuses() {
    let text = settings_text(false, false);
    let world = world_with(&text);
    let before = world.hub.snapshot();
    let line = line(&world, "dispatch", true);
    // The line verifies; no verify record is there.
    let output = apply(&world, "dispatch", true, Some(&line));
    assert_eq!(
        output.stderr,
        ["refused: dispatch stays off: no verify record"]
    );
    assert_eq!(output.code, 1);
    assert_eq!(world.hub.snapshot(), before);
    assert_eq!(file(&world), Some(text));
    assert_eq!(world.hub.count("workflow_enable"), 0);
    assert_eq!(world.hub.count("workflow_dispatch"), 0);
}

#[test]
fn switch_a_line_for_on_cannot_turn_it_off() {
    let text = settings_text(false, true);
    let world = world_with(&text);
    let before = world.hub.snapshot();
    // Signed for `health_actions on` (already on), used for `off`, and for another key.
    let line = line(&world, "health_actions", true);
    for (key, on) in [("health_actions", false), ("cancel", true)] {
        let output = apply(&world, key, on, Some(&line));
        assert_eq!(output.stderr, [STALE], "{key} {on}");
        assert_eq!(output.code, 1);
    }
    assert_eq!(world.hub.snapshot(), before);
    assert_eq!(file(&world), Some(text));
    assert_eq!(world.hub.count("workflow_disable"), 0);
}

#[test]
fn switch_a_file_with_no_switches_table_gets_the_table_with_the_one_key() {
    let world = world_with("schema = 1\n");
    let line = line(&world, "stacking", true);
    let output = apply(&world, "stacking", true, Some(&line));
    assert_eq!(output.code, 0, "{output:?}");
    assert_eq!(
        file(&world),
        Some("schema = 1\n\n[switches]\nstacking = true\n".to_string())
    );
}

#[test]
fn switch_a_failed_write_is_reported_and_the_file_is_unchanged() {
    let text = settings_text(false, false);
    let world = world_with(&text);
    let before = world.hub.snapshot();
    let line = line(&world, "health_actions", true);
    let output = apply_full(
        &world,
        "health_actions",
        true,
        Some(&line),
        &Records::new(),
        true,
    );
    assert_eq!(output.code, 1, "{output:?}");
    assert!(
        output
            .stdout
            .iter()
            .any(|l| l.starts_with(&format!("FAILED, writing {SETTINGS_PATH}"))),
        "{output:?}"
    );
    assert_eq!(world.hub.snapshot(), before);
    assert_eq!(file(&world), Some(text));
    // The workflows are enabled before the write; with the setting still off they run nothing.
    assert_eq!(world.hub.count("workflow_enable"), 2);
}

#[test]
fn switch_a_failed_workflow_enable_is_reported_and_the_setting_stays_off() {
    let world = world_with(&settings_text(false, false));
    world
        .hub
        .fail("workflow_enable", ForgeError::Other("HTTP 502".into()));
    let line = line(&world, "health_actions", true);
    let output = apply(&world, "health_actions", true, Some(&line));
    assert_eq!(output.code, 1, "{output:?}");
    assert!(output.stderr.is_empty(), "{output:?}");
    assert!(
        output
            .stdout
            .iter()
            .any(|l| l.starts_with("FAILED, enabling")),
        "the enable failure is reported: {output:?}"
    );
    assert!(
        !output.stdout.iter().any(|l| l.contains("is now on")),
        "{output:?}"
    );
    assert_eq!(switch_in_file(&world, "health_actions"), Some(false));
}

#[test]
fn switch_of_two_switches_of_one_file_the_second_is_stale() {
    let world = world_with(&settings_text(false, false));
    // Both are signed against the same text.
    let first = line(&world, "health_actions", true);
    let second = line(&world, "cancel", true);
    assert_eq!(apply(&world, "health_actions", true, Some(&first)).code, 0);
    let after_first = world.hub.snapshot();
    let output = apply(&world, "cancel", true, Some(&second));
    assert_eq!(output.stderr, [STALE]);
    assert_eq!(output.code, 1);
    assert_eq!(world.hub.snapshot(), after_first);
    assert_eq!(switch_in_file(&world, "cancel"), Some(false));
}

#[test]
fn switch_a_rerun_after_the_write_says_already_on_and_moves_the_workflows() {
    // The file was written, then the process stopped before the workflow calls.
    let text = settings_text(false, true);
    let world = world_with(&text);
    let shown = plan(&world, "health_actions", true, "nonce-1");
    assert_eq!(shown.document["would_change"], false);
    assert_eq!(
        shown.document["pending_steps"],
        serde_json::json!([
            "enable bongos-timer.yml",
            "enable bongos-dispatch.yml",
            "dispatch bongos-dispatch.yml once"
        ])
    );
    let before = world.hub.snapshot();
    let line = line(&world, "health_actions", true);
    let output = apply(&world, "health_actions", true, Some(&line));
    assert_eq!(output.code, 0, "{output:?}");
    assert!(
        output
            .stdout
            .iter()
            .any(|l| l == "health_actions is already on; nothing changed"),
        "{output:?}"
    );
    assert_eq!(world.hub.snapshot(), before);
    assert_eq!(file(&world), Some(text));
    assert_eq!(world.hub.count("workflow_enable"), 2);
    assert_eq!(world.hub.count("workflow_dispatch"), 1);
}

#[test]
fn switch_plan_refuses_under_local_authority_and_the_args_parse() {
    let mut world = world_with(&settings_text(false, false));
    world.input.local_authority = true;
    let refusal = plan_switch(&SwitchPlanRequest {
        project_id: PROJECT_ID,
        key: "cancel",
        on: true,
        nonce: "nonce-1",
        method: ProofMethod::Keyring,
        input: &world.input,
        forge: world.hub.forge(),
        env: &*world.env,
    })
    .unwrap_err();
    assert!(refusal.is_local_authority(), "{refusal}");

    let args = |words: &[&str]| words.iter().map(|w| w.to_string()).collect::<Vec<_>>();
    let parsed = parse_switch_args(&args(&["apply", "dispatch", "on"])).unwrap();
    assert!(parsed.apply && parsed.on && parsed.key == "dispatch");
    for wrong in [
        &["apply"][..],
        &["plan", "nonsense", "on"],
        &["plan", "cancel", "yes"],
        &["apply", "cancel", "on", "line"],
    ] {
        assert_eq!(parse_switch_args(&args(wrong)).unwrap_err().code, 2);
    }
}
