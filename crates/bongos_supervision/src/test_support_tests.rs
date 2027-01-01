use std::path::PathBuf;

use bongos_work_model::Author;

use crate::core::heal_error::HealError;
use crate::core::ports::{ChangeNow, EnginePort, HealerCopy, Landing, LandingDetails, ProjectPort};
use crate::core::rerun::{RerunCommit, RetryRefusal};
use crate::core::roll_error::RollError;
use crate::core::run_facts::RunFacts;
use crate::test_support::{FakeEngine, FakeProject, active};

fn landing(seq: u64) -> Landing {
    Landing {
        seq,
        commit: format!("c{seq}"),
        change_id: format!("change-{seq}"),
        subject: format!("landing {seq}"),
    }
}

#[test]
fn the_fake_project_records_calls_in_order_and_answers_its_tables() {
    let project = FakeProject::default();
    let details = LandingDetails {
        message: "fix the prompt".into(),
        files: vec!["workflows/build/workflow.toml".into()],
        landed_at: 7,
        ..LandingDetails::default()
    };
    let copy = HealerCopy {
        change_id: "change-9".into(),
        name: "heal-build".into(),
        run: Some("run-1".into()),
        clean: true,
        commits_beyond_base: 0,
    };
    project.set(|answers| {
        answers.master.insert("alpha".into(), "c2".into());
        answers.landings.push((landing(1), details.clone()));
        answers
            .copies
            .insert("heal-build".into(), PathBuf::from("copies/heal-build"));
        answers.healer_copies.push(copy.clone());
        answers.change_now.insert(
            "change-9".into(),
            ChangeNow::Landed {
                commit: "c3".into(),
            },
        );
        answers.heal_enabled.insert("build".into(), true);
        answers
            .notes
            .insert("healing/build.md".into(), "notes".into());
        answers.fix_queue = Some("fixes".into());
    });
    project.refuse("abandon_change", || {
        HealError::NoWorkingCopy("change-9".into())
    });
    project.refuse_roll("landings", || RollError::SupervisionOff);
    let heal = active("build");

    assert_eq!(project.master("alpha"), Some("c2".into()));
    assert_eq!(project.master("beta"), None);
    assert!(matches!(
        project.landings("alpha"),
        Err(RollError::SupervisionOff)
    ));
    assert_eq!(project.details("alpha", &landing(1)).unwrap(), details);
    assert!(matches!(
        project.details("alpha", &landing(2)),
        Err(RollError::NotClassified { seq: 2 })
    ));
    assert_eq!(
        project
            .create_copy("alpha", "heal-build", &Author::healer("heal h1"))
            .unwrap(),
        PathBuf::from("copies/heal-build")
    );
    assert_eq!(
        project.healer_copy("alpha", "change-9").unwrap(),
        Some(copy)
    );
    assert!(matches!(
        project.abandon_change("alpha", "change-9"),
        Err(HealError::NoWorkingCopy(_))
    ));
    assert_eq!(
        project.change_now("alpha", "change-9"),
        Some(ChangeNow::Landed {
            commit: "c3".into()
        })
    );
    assert!(matches!(
        project.heal_run("alpha", "run-7"),
        Err(HealError::RunStateUnreadable { .. })
    ));
    assert!(!project.toggle_heal("alpha", "build").unwrap());
    assert!(matches!(
        project.toggle_heal("alpha", "deploy"),
        Err(HealError::DefinitionEditUnavailable)
    ));
    assert_eq!(
        project.master_notes("alpha", "healing/build.md").unwrap(),
        Some("notes".into())
    );
    assert!(!project.unattended("alpha").value);
    assert_eq!(project.fix_queue("alpha"), Some("fixes".into()));
    assert_eq!(project.flaky_queue("alpha"), None);
    assert_eq!(project.failure("alpha", &heal).text, "");

    assert_eq!(
        project.calls(),
        [
            "master(alpha)",
            "master(beta)",
            "landings(alpha)",
            "details(alpha, 1)",
            "details(alpha, 2)",
            "create_copy(alpha, heal-build, heal h1)",
            "healer_copy(alpha, change-9)",
            "abandon_change(alpha, change-9)",
            "change_now(alpha, change-9)",
            "heal_run(alpha, run-7)",
            "toggle_heal(alpha, build)",
            "toggle_heal(alpha, deploy)",
            "master_notes(alpha, healing/build.md)",
            "unattended(alpha)",
            "fix_queue(alpha)",
            "flaky_queue(alpha)",
            "failure(alpha, heal-build)",
        ]
    );
}

#[test]
fn the_fake_engine_records_calls_in_order_and_answers_its_tables() {
    let engine = FakeEngine::default();
    let facts = RunFacts {
        workflow: "build".into(),
        job: "job-1".into(),
        lane: Some("build-1".into()),
        ..RunFacts::default()
    };
    engine.set(|answers| {
        answers.facts.insert("run-9".into(), facts.clone());
        answers.costs.insert("run-9".into(), 1.5);
        answers.retry_refusals.insert(
            "run-8".into(),
            RetryRefusal {
                reason: "not failed".into(),
                restart: false,
            },
        );
        answers
            .rerun_commits
            .insert(Some("build-1".into()), RerunCommit::Use("c4".into()));
        answers
            .hand_started
            .insert("alpha".into(), vec!["run-3".into()]);
        answers.verified.insert("run-9".into());
        answers.lane_count = 3;
        answers.busy_lanes.insert("build-1".into());
    });
    engine.refuse("cancel", || HealError::NoEngine);
    engine.refuse_roll("dispatcher", || RollError::SupervisionOff);

    assert!(matches!(
        engine.cancel("alpha", "run-9", "done"),
        Err(HealError::NoEngine)
    ));
    assert_eq!(engine.run_facts("alpha", "run-9"), Some(facts));
    assert_eq!(engine.run_facts("alpha", "run-1"), None);
    assert_eq!(engine.cost_usd("alpha", "run-9"), 1.5);
    assert!(matches!(
        engine.stop_overrun("alpha", "run-9", "work#1", Default::default()),
        Err(HealError::NoTryStops)
    ));
    assert_eq!(
        engine.retry_fresh_at("alpha", "run-8", "boom", "c4"),
        Err(RetryRefusal {
            reason: "not failed".into(),
            restart: false,
        })
    );
    assert_eq!(
        engine.retry_fresh_at("alpha", "run-9", "boom", "c4"),
        Ok(())
    );
    assert_eq!(
        engine.commit_for_rerun("alpha", Some("build-1")),
        RerunCommit::Use("c4".into())
    );
    assert!(matches!(
        engine.commit_for_rerun("alpha", None),
        RerunCommit::Wait(_)
    ));
    assert_eq!(engine.live_hand_started("alpha"), ["run-3"]);
    assert!(engine.live_hand_started("beta").is_empty());
    assert!(engine.verification_ran("alpha", "run-9"));
    assert_eq!(engine.lane_count("alpha").unwrap(), 3);
    assert!(engine.has_job("alpha", "build-1"));
    assert!(!engine.has_job("alpha", "build-2"));
    assert!(matches!(
        engine.dispatcher("alpha"),
        Err(RollError::SupervisionOff)
    ));
    assert!(engine.lanes_at_rest("alpha").unwrap());

    assert_eq!(
        engine.calls(),
        [
            "cancel(alpha, run-9, done)",
            "run_facts(alpha, run-9)",
            "run_facts(alpha, run-1)",
            "cost_usd(alpha, run-9)",
            "stop_overrun(alpha, run-9, work#1)",
            "retry_fresh_at(alpha, run-8, boom, c4)",
            "retry_fresh_at(alpha, run-9, boom, c4)",
            "commit_for_rerun(alpha, build-1)",
            "commit_for_rerun(alpha, )",
            "live_hand_started(alpha)",
            "live_hand_started(beta)",
            "verification_ran(alpha, run-9)",
            "lane_count(alpha)",
            "has_job(alpha, build-1)",
            "has_job(alpha, build-2)",
            "dispatcher(alpha)",
            "lanes_at_rest(alpha)",
        ]
    );
}
