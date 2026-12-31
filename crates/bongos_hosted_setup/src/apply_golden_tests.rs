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
            forge: hub.forge(),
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
        world
            .hub
            .commit(PROJECT, &[(&stale.path, &older_generation(&stale.content))]);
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
    stdout: &'static [&'static str],
    stderr: &'static [&'static str],
    code: i32,
}

// The regenerate cases end pending (5), never done: its list always holds "last verify", which
// only a set up's own verify answers.
const GOLDEN: &[Golden] = &[
    Golden {
        name: "done",
        output: || set_up_then_verified(true, true),
        stdout: &[
            "proof: weaker (paired from another machine)",
            "host files: unchanged, the files are as generated; no branch, no pull request",
            "land wake workflow: unchanged, the files are as generated",
            "timer environment: bongos-timer exists with a wait timer of 5 minutes; left as is",
            "disable bongos-dispatch.yml: disabled",
            "disable bongos-timer.yml: disabled",
            "last verify of these files: passed (nonce n-second)",
            "bongos-verify.yml dispatched on owner/actions-host (trunk) with nonce n-second",
            "verify: passed; dispatch may be turned on",
            "files verified: 0",
        ],
        stderr: &[],
        code: 0,
    },
    Golden {
        name: "regenerate done",
        output: || regenerate(false, false),
        stdout: &[
            "proof: weaker (paired from another machine)",
            "regenerate: unchanged, nothing to write; no branch, no pull request, no landing",
            "requirement not known: last verify (bongos): no verify result is recorded",
        ],
        stderr: &[],
        code: 5,
    },
    Golden {
        name: "regenerate with a failed step",
        output: || regenerate(true, true),
        stdout: &[
            "proof: weaker (paired from another machine)",
            "land workflow files: FAILED, git push: the connection was reset",
            "requirement not known: last verify (bongos): no verify result is recorded",
        ],
        stderr: &[],
        code: 1,
    },
    Golden {
        name: "pull request open",
        output: || set_up_once(true, false),
        stdout: &[
            "proof: weaker (paired from another machine)",
            "push bongos/workflows: .github/workflows/bongos-dispatch.yml, .github/workflows/bongos-timer.yml, .github/workflows/bongos-verify.yml, .github/workflows/bongos-lane-implement.yml, .github/workflows/bongos-lane-finish.yml, .github/workflows/bongos-fan.yml",
            "pull request: opened https://example.com/owner/actions-host/pull/1",
            "land wake workflow: .github/workflows/bongos-wake.yml",
            "timer environment: bongos-timer exists with a wait timer of 5 minutes; left as is",
            "disable bongos-dispatch.yml: PENDING, bongos-dispatch.yml is not on the default branch of owner/actions-host yet; run set up again after the pull request merges, which disables it",
            "disable bongos-timer.yml: PENDING, bongos-timer.yml is not on the default branch of owner/actions-host yet; run set up again after the pull request merges, which disables it",
            "pull request #1: https://example.com/owner/actions-host/pull/1",
            "verify: NOT STARTED, the workflow files are not on the default branch of owner/actions-host yet; run github: set up again once the pull request is merged (or the landing is done)",
            "requirement missing: .github/workflows/bongos-dispatch.yml (actions-host)",
            "requirement missing: .github/workflows/bongos-timer.yml (actions-host)",
            "requirement missing: .github/workflows/bongos-verify.yml (actions-host)",
            "requirement missing: .github/workflows/bongos-lane-implement.yml (actions-host)",
            "requirement missing: .github/workflows/bongos-lane-finish.yml (actions-host)",
            "requirement missing: .github/workflows/bongos-fan.yml (actions-host)",
            "requirement not known: last verify (bongos): no verify result is recorded",
        ],
        stderr: &[],
        code: 5,
    },
    Golden {
        name: "step failed",
        output: step_failed,
        stdout: &[
            "proof: weaker (paired from another machine)",
            "land workflow files: FAILED, git push: the connection was reset",
            "timer environment: bongos-timer exists with a wait timer of 5 minutes; left as is",
            "disable bongos-dispatch.yml: FAILED, not found",
            "disable bongos-timer.yml: FAILED, not found",
            "verify: NOT STARTED, a step failed or a requirement is missing; fix it and run set up again",
            "requirement missing: .github/workflows/bongos-dispatch.yml (the project repository)",
            "requirement missing: .github/workflows/bongos-timer.yml (the project repository)",
            "requirement missing: .github/workflows/bongos-verify.yml (the project repository)",
            "requirement missing: .github/workflows/bongos-lane-implement.yml (the project repository)",
            "requirement missing: .github/workflows/bongos-fan.yml (the project repository)",
            "requirement not known: last verify (bongos): no verify result is recorded",
        ],
        stderr: &[],
        code: 1,
    },
    Golden {
        name: "requirement missing",
        output: requirement_missing,
        stdout: &[
            "proof: weaker (paired from another machine)",
            "land workflow files: .github/workflows/bongos-dispatch.yml, .github/workflows/bongos-timer.yml, .github/workflows/bongos-verify.yml, .github/workflows/bongos-lane-implement.yml, .github/workflows/bongos-fan.yml",
            "timer environment: bongos-timer exists with a wait timer of 5 minutes; left as is",
            "disable bongos-dispatch.yml: FAILED, not found",
            "disable bongos-timer.yml: FAILED, not found",
            "verify: NOT STARTED, a step failed or a requirement is missing; fix it and run set up again",
            "requirement missing: .github/workflows/bongos-dispatch.yml (the project repository)",
            "requirement missing: .github/workflows/bongos-timer.yml (the project repository)",
            "requirement missing: .github/workflows/bongos-verify.yml (the project repository)",
            "requirement missing: .github/workflows/bongos-lane-implement.yml (the project repository)",
            "requirement missing: .github/workflows/bongos-fan.yml (the project repository)",
            "requirement not known: last verify (bongos): no verify result is recorded",
        ],
        stderr: &[],
        code: 1,
    },
    Golden {
        name: "offline refusal",
        output: offline_refusal,
        stdout: &[],
        stderr: &["hosted lanes need GitHub authority; run project: hand over authority first"],
        code: 1,
    },
    Golden {
        name: "dispatch failed",
        output: dispatch_failed,
        stdout: &[
            "proof: weaker (paired from another machine)",
            "land workflow files: .github/workflows/bongos-dispatch.yml, .github/workflows/bongos-timer.yml, .github/workflows/bongos-verify.yml, .github/workflows/bongos-lane-implement.yml, .github/workflows/bongos-fan.yml",
            "timer environment: bongos-timer exists with a wait timer of 5 minutes; left as is",
            "disable bongos-dispatch.yml: disabled",
            "disable bongos-timer.yml: disabled",
            "verify: FAILED, bongos-verify.yml could not be dispatched on owner/project: HTTP 422",
            "requirement not known: last verify (bongos): no verify result is recorded",
        ],
        stderr: &[],
        code: 1,
    },
    Golden {
        name: "verified passed",
        output: || set_up_then_verified(false, true),
        stdout: &[
            "proof: weaker (paired from another machine)",
            "land workflow files: unchanged, the files are as generated",
            "timer environment: bongos-timer exists with a wait timer of 5 minutes; left as is",
            "disable bongos-dispatch.yml: disabled",
            "disable bongos-timer.yml: disabled",
            "last verify of these files: passed (nonce n-second)",
            "bongos-verify.yml dispatched on owner/project (main) with nonce n-second",
            "verify: passed; dispatch may be turned on",
            "files verified: 0",
        ],
        stderr: &[],
        code: 0,
    },
    Golden {
        name: "verified failed",
        output: || set_up_then_verified(false, false),
        stdout: &[
            "proof: weaker (paired from another machine)",
            "land workflow files: unchanged, the files are as generated",
            "timer environment: bongos-timer exists with a wait timer of 5 minutes; left as is",
            "disable bongos-dispatch.yml: disabled",
            "disable bongos-timer.yml: disabled",
            "last verify of these files: FAILED (nonce n-second)",
            "bongos-verify.yml dispatched on owner/project (main) with nonce n-second",
            "verify: FAILED; dispatch cannot be turned on",
            "files verified: 0",
        ],
        stderr: &[],
        code: 1,
    },
    Golden {
        name: "files not landed",
        output: || set_up_once(true, true),
        stdout: &[
            "proof: weaker (paired from another machine)",
            "push bongos/workflows: .github/workflows/bongos-dispatch.yml, .github/workflows/bongos-timer.yml, .github/workflows/bongos-verify.yml, .github/workflows/bongos-lane-implement.yml, .github/workflows/bongos-lane-finish.yml, .github/workflows/bongos-fan.yml",
            "pull request: opened https://example.com/owner/actions-host/pull/1",
            "land wake workflow: .github/workflows/bongos-wake.yml",
            "timer environment: bongos-timer exists with a wait timer of 5 minutes; left as is",
            "disable bongos-dispatch.yml: PENDING, bongos-dispatch.yml is not on the default branch of owner/actions-host yet; run set up again after the pull request merges, which disables it",
            "disable bongos-timer.yml: PENDING, bongos-timer.yml is not on the default branch of owner/actions-host yet; run set up again after the pull request merges, which disables it",
            "pull request #1: https://example.com/owner/actions-host/pull/1",
            "verify: NOT STARTED, the workflow files are not on the default branch of owner/actions-host yet; run github: set up again once the pull request is merged (or the landing is done)",
            "requirement missing: .github/workflows/bongos-dispatch.yml (actions-host)",
            "requirement missing: .github/workflows/bongos-timer.yml (actions-host)",
            "requirement missing: .github/workflows/bongos-verify.yml (actions-host)",
            "requirement missing: .github/workflows/bongos-lane-implement.yml (actions-host)",
            "requirement missing: .github/workflows/bongos-lane-finish.yml (actions-host)",
            "requirement missing: .github/workflows/bongos-fan.yml (actions-host)",
            "requirement not known: last verify (bongos): no verify result is recorded",
        ],
        stderr: &[],
        code: 5,
    },
    Golden {
        name: "no-wait pending",
        output: || set_up_once(false, true),
        stdout: &[
            "proof: weaker (paired from another machine)",
            "land workflow files: .github/workflows/bongos-dispatch.yml, .github/workflows/bongos-timer.yml, .github/workflows/bongos-verify.yml, .github/workflows/bongos-lane-implement.yml, .github/workflows/bongos-fan.yml",
            "timer environment: bongos-timer exists with a wait timer of 5 minutes; left as is",
            "disable bongos-dispatch.yml: disabled",
            "disable bongos-timer.yml: disabled",
            "bongos-verify.yml dispatched on owner/project (main) with nonce n-once",
            "verify: PENDING, dispatched with nonce n-once; the verify job is still running; github: status and github: switch accept the record when it lands",
            "requirement not known: last verify (bongos): no verify result is recorded",
        ],
        stderr: &[],
        code: 5,
    },
];

#[test]
fn the_apply_output_for_each_outcome_is_frozen() {
    for golden in GOLDEN {
        let output = (golden.output)();
        assert_eq!(output.stdout, golden.stdout, "stdout of {}", golden.name);
        assert_eq!(output.stderr, golden.stderr, "stderr of {}", golden.name);
        assert_eq!(output.code, golden.code, "exit code of {}", golden.name);
    }
}

#[test]
fn a_default_branch_that_requires_no_check_does_not_stop_the_verify() {
    let world = green(false);
    world.hub.fake.set_branch_required_checks(Vec::new());
    let output = run(
        &world,
        PlanVerb::SetUp,
        true,
        "n-nocheck",
        &mut none,
        &*real_writes(&world),
    );
    assert!(
        !output.stdout.iter().any(|l| l.contains("NOT STARTED")),
        "{output:?}"
    );
    assert!(
        output
            .stdout
            .iter()
            .any(|l| l == "verify: PENDING, dispatched with nonce n-nocheck; the verify job is still running; github: status and github: switch accept the record when it lands"),
        "{output:?}"
    );
}

/// A set up while dispatch is off, with the dispatcher and the timer already disabled and every
/// other workflow enabled; `forbid_disable` makes every disable call answer forbidden.
fn set_up_with_switched_workflows_disabled(forbid_disable: bool) -> ApplyOutput {
    let mut world = green(false);
    world.input.plan.as_mut().unwrap().switches.dispatch = false;
    for repo in [PROJECT, HOST] {
        let repo = RepoRef::parse(repo).unwrap();
        for workflow in ["bongos-dispatch.yml", "bongos-timer.yml"] {
            world.hub.fake.set_git_workflow_state(
                &repo,
                workflow,
                bongos_forge::WorkflowState::Disabled,
            );
        }
    }
    if forbid_disable {
        world.hub.fail("workflow_disable", ForgeError::Forbidden);
    }
    run(
        &world,
        PlanVerb::SetUp,
        true,
        "n-disabled",
        &mut none,
        &*real_writes(&world),
    )
}

fn assert_verify_started(output: &ApplyOutput) {
    assert!(
        !output.stdout.iter().any(|l| l.contains("NOT STARTED")
            || l.contains("FAILED")
            || l.starts_with("requirement missing")),
        "{output:?}"
    );
    assert!(
        output
            .stdout
            .iter()
            .any(|l| l.starts_with("verify: PENDING, dispatched with nonce n-disabled")),
        "{output:?}"
    );
}

#[test]
fn workflows_the_set_up_disables_and_finds_disabled_do_not_stop_the_verify() {
    let output = set_up_with_switched_workflows_disabled(false);
    assert_verify_started(&output);
    for name in ["bongos-dispatch.yml", "bongos-timer.yml"] {
        let line = format!("disable {name}: disabled");
        assert!(output.stdout.contains(&line), "{output:?}");
    }
}

#[test]
fn a_forbidden_disable_of_a_disabled_workflow_does_not_stop_the_verify() {
    let output = set_up_with_switched_workflows_disabled(true);
    assert_verify_started(&output);
    for name in ["bongos-dispatch.yml", "bongos-timer.yml"] {
        let line = format!("disable {name}: already disabled");
        assert!(output.stdout.contains(&line), "{output:?}");
    }
}
