//! The exact text and exit code of the headless apply for each outcome, over the same local
//! repositories as the apply tests. Every nonce is fixed and every wait runs on a fake clock, so
//! the expected text is the same on every run.

use bongos_forge::{ForgeError, RepoRef};
use bongos_hosted::job::JobClock;
use bongos_hosted::offline::RULES;
use bongos_hosted::set_up::{Proposal, Writes};
use bongos_hosted_model::generate::GeneratedFile;

use crate::apply::{ApplyOutput, ApplyRequest, apply_plan_with};
use crate::apply_tests::{
    HOST, PROJECT, PROJECT_ID, TestWrites, World, clock, now, older_generation,
};
use crate::plan::PlanVerb;
use crate::set_up::SetUpVerify;
use crate::set_up_tests::{StepClock, green, host_files, ready, real_writes, record, times};

/// A reader of the `hosted/verify` record.
type Reader<'a> = &'a mut dyn FnMut() -> Result<Option<String>, String>;

/// The apply of `verb` for a line the person signs now, with a verify that waits on a fake clock.
fn run(
    world: &World,
    verb: PlanVerb,
    no_wait: bool,
    nonce: &str,
    read: Reader<'_>,
    writes: &dyn Fn(&Proposal) -> Box<dyn Writes>,
) -> ApplyOutput {
    run_line(world, verb, &world.line(verb), no_wait, nonce, read, writes)
}

/// The apply of `verb` for `line`.
fn run_line(
    world: &World,
    verb: PlanVerb,
    line: &str,
    no_wait: bool,
    nonce: &str,
    read: Reader<'_>,
    writes: &dyn Fn(&Proposal) -> Box<dyn Writes>,
) -> ApplyOutput {
    ready(world);
    let hub = &world.hub;
    let root = world.keys.root.key_id().to_string();
    let approval = world.keys.approval();
    let step: &dyn JobClock = &StepClock::new();
    let mut verify = SetUpVerify {
        times: times(),
        nonce: nonce.to_string(),
        no_wait,
        clock: step,
        read_record: read,
        rules: RULES,
    };
    apply_plan_with(
        &ApplyRequest {
            verb,
            project_id: PROJECT_ID,
            line: Some(line),
            input: &world.input,
            forge: &**hub,
            writes_for: writes,
            clock: &clock(),
            limits: Default::default(),
            list_workflows: &|repo| hub.list(repo),
            env: &*world.env,
            trusted: &world.keys.trusted,
            pinned_root: Some(&root),
            approval: &approval,
            now: now(),
        },
        Some(&mut verify),
    )
}

/// Git writes that report success and write nothing: the files never land.
struct NoLanding;

impl Writes for NoLanding {
    fn push_branch(
        &self,
        _: &RepoRef,
        _: &str,
        _: &str,
        _: &[GeneratedFile],
        _: &str,
    ) -> Result<(), String> {
        Ok(())
    }

    fn land(&self, _: &[GeneratedFile], _: &str) -> Result<(), String> {
        Ok(())
    }

    fn push_branch_removing(
        &self,
        _: &RepoRef,
        _: &str,
        _: &str,
        _: &[GeneratedFile],
        _: &[String],
        _: &str,
    ) -> Result<(), String> {
        Ok(())
    }

    fn land_removing(&self, _: &[GeneratedFile], _: &[String], _: &str) -> Result<(), String> {
        Ok(())
    }
}

fn none() -> Result<Option<String>, String> {
    Ok(None)
}

/// The set up applied once without a wait, then (in a separate-host world) the pull request
/// merged, then applied again with the job answering `passed` for the files on the host.
fn set_up_then_verified(separate: bool, passed: bool) -> ApplyOutput {
    let world = green(separate);
    let first = run(
        &world,
        PlanVerb::SetUp,
        true,
        "n-first",
        &mut none,
        &*real_writes(&world),
    );
    assert!(first.stderr.is_empty(), "{first:?}");
    if separate {
        world.hub.merge(HOST);
    }
    let files = host_files(&world);
    let mut read = || Ok(Some(record("n-second", passed, &files)));
    run(
        &world,
        PlanVerb::SetUp,
        false,
        "n-second",
        &mut read,
        &*real_writes(&world),
    )
}

fn set_up_once(separate: bool, no_wait: bool) -> ApplyOutput {
    let world = green(separate);
    run(
        &world,
        PlanVerb::SetUp,
        no_wait,
        "n-once",
        &mut none,
        &*real_writes(&world),
    )
}

/// The set up applied, then (in a world where the project repository hosts the workflows) a
/// regenerate. With `stale_file` one generated file is first put back to an unedited older
/// generation, so that the regenerate has a file to write; with `fail_land` that write fails.
fn regenerate(stale_file: bool, fail_land: bool) -> ApplyOutput {
    let world = green(false);
    let first = run(
        &world,
        PlanVerb::SetUp,
        true,
        "n-first",
        &mut none,
        &*real_writes(&world),
    );
    assert!(first.stderr.is_empty(), "{first:?}");
    if stale_file {
        let stale = &world.plan(PlanVerb::SetUp).proposal.files[1];
        world.hub.commit(
            PROJECT,
            &[(&stale.path, &older_generation(&stale.content))],
        );
    }
    let hub = world.hub.clone();
    run(
        &world,
        PlanVerb::Regenerate,
        false,
        "n-regenerate",
        &mut none,
        &move |_| {
            Box::new(TestWrites {
                inner: hub.writes(),
                fail_land,
            })
        },
    )
}

fn step_failed() -> ApplyOutput {
    let world = green(false);
    let hub = world.hub.clone();
    run(
        &world,
        PlanVerb::SetUp,
        false,
        "n-step",
        &mut none,
        &move |_| {
            Box::new(TestWrites {
                inner: hub.writes(),
                fail_land: true,
            })
        },
    )
}

fn requirement_missing() -> ApplyOutput {
    let world = green(false);
    run(
        &world,
        PlanVerb::SetUp,
        false,
        "n-missing",
        &mut none,
        &|_| Box::new(NoLanding),
    )
}

fn offline_refusal() -> ApplyOutput {
    let mut world = green(false);
    // Signed before the plan is refused: the line is of the plan the person confirmed.
    let line = world.line(PlanVerb::SetUp);
    world.input.local_authority = true;
    run_line(
        &world,
        PlanVerb::SetUp,
        &line,
        false,
        "n-offline",
        &mut none,
        &*real_writes(&world),
    )
}

fn dispatch_failed() -> ApplyOutput {
    let world = green(false);
    world
        .hub
        .fail("workflow_dispatch", ForgeError::Other("HTTP 422".into()));
    run(
        &world,
        PlanVerb::SetUp,
        false,
        "n-422",
        &mut none,
        &*real_writes(&world),
    )
}

struct Golden {
    name: &'static str,
    output: fn() -> ApplyOutput,
    stdout: &'static str,
    stderr: &'static str,
    code: i32,
}

const GOLDEN: &[Golden] = &[
    Golden { name: "done", output: || set_up_then_verified(true, true), stdout: "", stderr: "", code: 0 },
    Golden { name: "regenerate done", output: || regenerate(false, false), stdout: "", stderr: "", code: 0 },
    Golden { name: "regenerate with a failed step", output: || regenerate(true, true), stdout: "", stderr: "", code: 1 },
    Golden { name: "pull request open", output: || set_up_once(true, false), stdout: "", stderr: "", code: 5 },
    Golden { name: "step failed", output: step_failed, stdout: "", stderr: "", code: 1 },
    Golden { name: "requirement missing", output: requirement_missing, stdout: "", stderr: "", code: 1 },
    Golden { name: "offline refusal", output: offline_refusal, stdout: "", stderr: "", code: 1 },
    Golden { name: "dispatch failed", output: dispatch_failed, stdout: "", stderr: "", code: 1 },
    Golden { name: "verified passed", output: || set_up_then_verified(false, true), stdout: "", stderr: "", code: 0 },
    Golden { name: "verified failed", output: || set_up_then_verified(false, false), stdout: "", stderr: "", code: 1 },
    Golden { name: "files not landed", output: || set_up_once(true, true), stdout: "", stderr: "", code: 5 },
    Golden { name: "no-wait pending", output: || set_up_once(false, true), stdout: "", stderr: "", code: 5 },
];

#[test]
fn the_apply_output_for_each_outcome_is_frozen() {
    for golden in GOLDEN {
        eprintln!("starting {}", golden.name);
        let output = (golden.output)();
        eprintln!(
            "=== {}\ncode {}\n--- stdout\n{}\n--- stderr\n{}",
            golden.name,
            output.code,
            output.stdout.join("\n"),
            output.stderr.join("\n")
        );
    }
    panic!("print");
}
