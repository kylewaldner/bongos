//! Branch-owning task groups: the `[group_branch]` table, the shape and state they derive, and
//! the lookup of the group above a leaf.

use crate::derive::{self, State};
use crate::fixtures::*;
use crate::groups::{branch_group_of, is_branch_group};
use crate::*;

fn declare(mut task: store::Task) -> store::Task {
    file_mut(&mut task).group_branch = Some(Box::new(GroupBranch {
        name: "topic/x".to_string(),
        repository: None,
        landing: None,
        landing_retries: None,
        update_when_behind: None,
        design_workflow: None,
        finish_workflow: None,
        extra: Extra::new(),
    }));
    task
}

fn merged_result(task: &mut store::Task) {
    file_mut(task).result = Some(TaskResult {
        kind: ResultKind::Pr,
        url: None,
        state: Some(ResultState::Merged),
        urls: Vec::new(),
        extra: Extra::new(),
    });
}

fn landed() -> Landed {
    Landed {
        into: "topic/x".to_string(),
        commit: "abc123".to_string(),
        at: at("2026-11-08T10:00:00Z"),
    }
}

fn state_of(tree: &store::WorkTree, slug: &str) -> State {
    derive::state(find(tree, slug), tree)
}

#[test]
fn the_group_branch_table_round_trips_and_an_absent_one_writes_nothing() {
    let mut file = TaskFile::new("g", Kind::Other);
    assert!(!serialize_task(&file).unwrap().contains("group_branch"));
    file.group_branch = Some(Box::new(GroupBranch {
        name: "topic/x".to_string(),
        repository: Some("bongos".to_string()),
        landing: Some(LandingMode::PullRequest),
        landing_retries: Some(2),
        update_when_behind: Some(true),
        design_workflow: Some("design".to_string()),
        finish_workflow: Some("finish".to_string()),
        extra: Extra::new(),
    }));
    let text = serialize_task(&file).unwrap();
    assert!(text.contains("[group_branch]"), "{text}");
    assert!(text.contains("landing = \"pull-request\""), "{text}");
    assert_eq!(parse_task(&text).unwrap(), file);
    let direct = toml::to_string(&LandingMode::Direct);
    assert!(direct.is_err() || direct.unwrap().contains("direct"));
}

#[test]
fn a_childless_declared_task_is_a_group() {
    let t = tree(vec![
        declare(leaf("g", Status::Open)),
        leaf("plain", Status::Open),
    ]);
    assert_eq!(derive::shape(find(&t, "g"), &t), derive::Shape::Group);
    assert_eq!(derive::shape(find(&t, "plain"), &t), derive::Shape::Leaf);
}

#[test]
fn landed_round_trips_through_the_result_extra() {
    let mut task = leaf("a", Status::Open);
    merged_result(&mut task);
    let result = file_mut(&mut task).result.as_mut().unwrap();
    assert_eq!(result.landed(), None);
    result.set_landed(Some(landed()));
    assert_eq!(result.landed(), Some(landed()));
    let text = serialize_task(task.file.as_ref().unwrap()).unwrap();
    let parsed = parse_task(&text).unwrap();
    assert_eq!(parsed.result.unwrap().landed(), Some(landed()), "{text}");
    let result = file_mut(&mut task).result.as_mut().unwrap();
    result.set_landed(None);
    assert_eq!(result.landed(), None);
}

#[test]
fn a_landed_leaf_reaches_merged() {
    let mut a = pr_ship("a");
    file_mut(&mut a).result = Some(TaskResult {
        kind: ResultKind::Pr,
        url: None,
        state: None,
        urls: Vec::new(),
        extra: Extra::new(),
    });
    assert!(!derive::reached(&a, UnblockPoint::Merged));
    file_mut(&mut a)
        .result
        .as_mut()
        .unwrap()
        .set_landed(Some(landed()));
    assert!(derive::reached(&a, UnblockPoint::Merged));
}

#[test]
fn a_branch_group_with_done_children_and_no_merged_result_is_in_progress() {
    let g = declare(group(
        "g",
        vec![leaf("a", Status::Done), leaf("b", Status::Done)],
    ));
    let t = tree(vec![g]);
    assert_eq!(state_of(&t, "g"), State::InProgress);
    assert!(!derive::reached(find(&t, "g"), UnblockPoint::Merged));
}

#[test]
fn a_branch_group_with_a_merged_result_is_done_and_reached() {
    let mut g = declare(group("g", vec![leaf("a", Status::Done)]));
    merged_result(&mut g);
    let t = tree(vec![g]);
    assert_eq!(state_of(&t, "g"), State::Done);
    assert!(derive::reached(find(&t, "g"), UnblockPoint::Merged));
}

#[test]
fn a_childless_branch_group_marked_done_is_done() {
    let t = tree(vec![declare(leaf("g", Status::Done))]);
    assert_eq!(state_of(&t, "g"), State::Done);
    assert!(derive::reached(find(&t, "g"), UnblockPoint::Merged));
}

#[test]
fn cancellation_of_a_branch_group_follows_its_children() {
    let all_cancelled = declare(group("c", vec![leaf("x", Status::Cancelled)]));
    let childless = declare(leaf("e", Status::Open));
    let t = tree(vec![all_cancelled, childless]);
    assert_eq!(state_of(&t, "c"), State::Cancelled);
    assert_ne!(state_of(&t, "e"), State::Cancelled);
}

#[test]
fn an_ordinary_group_with_done_children_is_still_done() {
    let t = tree(vec![group("g", vec![leaf("a", Status::Done)])]);
    assert_eq!(state_of(&t, "g"), State::Done);
}

#[test]
fn a_cancelled_child_is_still_reached() {
    let t = tree(vec![leaf("a", Status::Cancelled)]);
    assert!(derive::reached(find(&t, "a"), UnblockPoint::Merged));
}

#[test]
fn branch_group_of_finds_the_nearest_declaring_ancestor() {
    let inner = declare(group("inner", vec![leaf("deep", Status::Open)]));
    let outer = declare(group("outer", vec![inner, leaf("shallow", Status::Open)]));
    let t = tree(vec![
        outer,
        group("plain", vec![leaf("orphan", Status::Open)]),
    ]);
    let slug = |name: &str| branch_group_of(find(&t, name), &t).map(|g| g.slug.clone());
    assert_eq!(slug("deep").as_deref(), Some("inner"));
    assert_eq!(slug("shallow").as_deref(), Some("outer"));
    assert_eq!(slug("inner").as_deref(), Some("outer"));
    assert_eq!(slug("outer"), None);
    assert_eq!(slug("orphan"), None);
    assert!(is_branch_group(find(&t, "inner")));
    assert!(!is_branch_group(find(&t, "plain")));
}

mod policy_tests {
    use crate::groups::{
        GroupPolicy, ProjectGroupDefaults, UserGroupDefaults, policy, project_defaults,
    };
    use crate::*;

    fn user() -> UserGroupDefaults {
        UserGroupDefaults {
            landing: LandingMode::Direct,
            retries: 3,
            behind: 50,
        }
    }

    fn group() -> GroupBranch {
        GroupBranch {
            name: "topic/x".to_string(),
            repository: None,
            landing: None,
            landing_retries: None,
            update_when_behind: None,
            design_workflow: None,
            finish_workflow: None,
            extra: Extra::new(),
        }
    }

    fn project_with(table: &str) -> ProjectFile {
        let mut project = ProjectFile::new("p");
        project.extra = toml::from_str(table).unwrap();
        project
    }

    #[test]
    fn no_table_gives_empty_defaults() {
        let defaults = project_defaults(&ProjectFile::new("p")).unwrap();
        assert_eq!(defaults, ProjectGroupDefaults::default());
    }

    #[test]
    fn user_values_apply_without_project_or_group_values() {
        let resolved = policy(&group(), &ProjectGroupDefaults::default(), &user());
        assert_eq!(
            resolved,
            GroupPolicy {
                landing: LandingMode::Direct,
                retries: 3,
                behind: 50
            }
        );
    }

    #[test]
    fn project_overrides_user_per_field() {
        let project = project_defaults(&project_with(
            "[task_groups]\nlanding = \"pull-request\"\nlanding_retries = 7",
        ))
        .unwrap();
        let resolved = policy(&group(), &project, &user());
        assert_eq!(resolved.landing, LandingMode::PullRequest);
        assert_eq!(resolved.retries, 7);
        assert_eq!(resolved.behind, 50);
    }

    #[test]
    fn group_overrides_project_and_user() {
        let project = project_defaults(&project_with(
            "[task_groups]\nlanding = \"pull-request\"\nlanding_retries = 7\nupdate_when_behind = 9",
        ))
        .unwrap();
        let mut own = group();
        own.landing = Some(LandingMode::Direct);
        own.landing_retries = Some(1);
        assert_eq!(
            policy(&own, &project, &user()),
            GroupPolicy {
                landing: LandingMode::Direct,
                retries: 1,
                behind: 9
            }
        );
        own.update_when_behind = Some(false);
        assert_eq!(policy(&own, &project, &user()).behind, 0);
    }

    #[test]
    fn invalid_landing_is_an_error() {
        let error =
            project_defaults(&project_with("[task_groups]\nlanding = \"sideways\"")).unwrap_err();
        assert!(error.to_string().contains("task_groups.landing"));
        assert!(project_defaults(&project_with("[task_groups]\nlanding = 3")).is_err());
    }

    #[test]
    fn project_workflow_names_are_parsed() {
        let defaults = project_defaults(&project_with(
            "[task_groups]\ndesign_workflow = \" d \"\nfinish_workflow = \"f\"",
        ))
        .unwrap();
        assert_eq!(defaults.design_workflow.as_deref(), Some("d"));
        assert_eq!(defaults.finish_workflow.as_deref(), Some("f"));
    }

    #[test]
    fn a_wrong_typed_workflow_name_is_an_error() {
        let error =
            project_defaults(&project_with("[task_groups]\ndesign_workflow = 3")).unwrap_err();
        assert!(error.to_string().contains("task_groups.design_workflow"));
        assert!(project_defaults(&project_with("[task_groups]\nfinish_workflow = 3")).is_err());
    }

    #[test]
    fn wrong_typed_counts_are_errors() {
        assert!(
            project_defaults(&project_with("[task_groups]\nlanding_retries = \"many\"")).is_err()
        );
        assert!(project_defaults(&project_with("[task_groups]\nupdate_when_behind = -1")).is_err());
        assert!(project_defaults(&project_with("task_groups = 5")).is_err());
    }
}

mod record {
    use crate::Timestamp;
    use crate::groups::*;

    fn at(offset_minutes: u32) -> Timestamp {
        format!("2026-11-08T10:{offset_minutes:02}:00Z")
            .parse()
            .unwrap()
    }

    fn run(id: &str) -> GroupRunId {
        GroupRunId(id.to_string())
    }

    fn failed(job: GroupJob, fix: Option<&str>) -> GroupRecord {
        let mut record = GroupRecord::default();
        let phase = Phase::Failed {
            reason: "it broke".to_string(),
            fix: fix.map(str::to_string),
        };
        match job {
            GroupJob::Design => record.design = phase,
            GroupJob::Finish => record.finish = phase,
        }
        record
    }

    #[test]
    fn no_record_reads_as_every_phase_not_run() {
        let record = GroupRecord::default();
        assert_eq!(record.design, Phase::NotRun);
        assert_eq!(record.finish, Phase::NotRun);
        assert_eq!(record.update, None);
        assert!(!record.finish_requested);
        assert_eq!(record.last_update_at, None);
        let empty: GroupRecord = toml::from_str("").unwrap();
        assert_eq!(empty, record);
    }

    #[test]
    fn a_record_round_trips_through_toml() {
        let record = GroupRecord {
            finish_requested: true,
            last_update_at: Some(at(1)),
            design: Phase::Done { created: 3 },
            finish: Phase::Failed {
                reason: "conflict".to_string(),
                fix: Some("fix-1".to_string()),
            },
            update: Some(UpdateRequest { at: at(2) }),
        };
        let text = toml::to_string(&record).unwrap();
        assert_eq!(toml::from_str::<GroupRecord>(&text).unwrap(), record);
        let running = GroupRecord {
            design: Phase::Running { run: run("r1") },
            ..GroupRecord::default()
        };
        let text = toml::to_string(&running).unwrap();
        assert_eq!(toml::from_str::<GroupRecord>(&text).unwrap(), running);
    }

    #[test]
    fn design_runs_once() {
        let started = design_started(&GroupRecord::default(), run("r1")).unwrap();
        assert_eq!(started.design, Phase::Running { run: run("r1") });
        assert_eq!(
            design_started(&started, run("r2")),
            Err(GroupRefusal::AlreadyRunning {
                job: GroupJob::Design,
                run: run("r1")
            })
        );
        assert_eq!(
            design_ended(&started, &run("r2"), PhaseEnd::Done { created: 2 }),
            Err(GroupRefusal::OtherRun {
                job: GroupJob::Design,
                running: run("r1"),
                ended: run("r2")
            })
        );
        let done = design_ended(&started, &run("r1"), PhaseEnd::Done { created: 2 }).unwrap();
        assert_eq!(done.design, Phase::Done { created: 2 });
        assert_eq!(
            design_started(&done, run("r3")),
            Err(GroupRefusal::AlreadyDone {
                job: GroupJob::Design
            })
        );
        assert_eq!(
            design_ended(&done, &run("r1"), PhaseEnd::Done { created: 2 }),
            Err(GroupRefusal::NotRunning {
                job: GroupJob::Design
            })
        );
    }

    #[test]
    fn a_failed_design_is_not_started_again() {
        let started = design_started(&GroupRecord::default(), run("r1")).unwrap();
        let failed = design_ended(
            &started,
            &run("r1"),
            PhaseEnd::Failed {
                reason: "no plan".to_string(),
            },
        )
        .unwrap();
        assert_eq!(
            failed.design,
            Phase::Failed {
                reason: "no plan".to_string(),
                fix: None
            }
        );
        assert_eq!(
            design_started(&failed, run("r2")),
            Err(GroupRefusal::StillFailed {
                job: GroupJob::Design
            })
        );
    }

    #[test]
    fn finish_start_clears_the_request_and_done_refuses_another() {
        let requested = GroupRecord {
            finish_requested: true,
            ..GroupRecord::default()
        };
        let started = finish_started(&requested, run("f1")).unwrap();
        assert!(!started.finish_requested);
        assert_eq!(started.finish, Phase::Running { run: run("f1") });
        let done = finish_ended(&started, &run("f1"), PhaseEnd::Done { created: 0 }).unwrap();
        assert_eq!(done.finish, Phase::Done { created: 0 });
        assert_eq!(
            finish_started(&done, run("f2")),
            Err(GroupRefusal::AlreadyDone {
                job: GroupJob::Finish
            })
        );
        let refused = GroupRecord {
            finish_requested: true,
            ..done
        };
        assert!(finish_started(&refused, run("f2")).is_err());
    }

    #[test]
    fn update_request_clears_at_start_and_success_marks_the_time() {
        let requested =
            update_requested(&GroupRecord::default(), UpdateRequest { at: at(1) }).unwrap();
        let again = update_requested(&requested, UpdateRequest { at: at(2) }).unwrap();
        assert_eq!(again.update, Some(UpdateRequest { at: at(1) }));
        let started = update_started(&again).unwrap();
        assert_eq!(started.update, None);
        for outcome in [UpdateOutcome::UpToDate, UpdateOutcome::Merged] {
            let ended = update_ended(&started, &outcome, at(5)).unwrap();
            assert_eq!(ended.last_update_at, Some(at(5)), "{outcome:?}");
        }
        for outcome in [
            UpdateOutcome::Conflicted,
            UpdateOutcome::Failed {
                reason: "offline".to_string(),
            },
        ] {
            let ended = update_ended(&started, &outcome, at(5)).unwrap();
            assert_eq!(ended.last_update_at, None, "{outcome:?}");
        }
    }

    #[test]
    fn failed_held_sets_the_fix_of_that_job_only() {
        let record = failed(GroupJob::Finish, None);
        let held = failed_held(&record, GroupJob::Finish, "fix-1").unwrap();
        assert_eq!(
            held.finish,
            Phase::Failed {
                reason: "it broke".to_string(),
                fix: Some("fix-1".to_string())
            }
        );
        assert_eq!(held.design, Phase::NotRun);
        assert_eq!(
            failed_held(&held, GroupJob::Finish, "fix-1"),
            Ok(held.clone())
        );
        assert_eq!(
            failed_held(&held, GroupJob::Finish, "fix-2"),
            Err(GroupRefusal::HeldByOther {
                job: GroupJob::Finish,
                held: "fix-1".to_string()
            })
        );
        assert_eq!(
            failed_held(&record, GroupJob::Design, "fix-1"),
            Err(GroupRefusal::NotFailed {
                job: GroupJob::Design
            })
        );
    }

    #[test]
    fn failed_released_moves_only_a_failure_held_by_that_item() {
        let held = failed(GroupJob::Design, Some("fix-1"));
        let released = failed_released(&held, GroupJob::Design, "fix-1").unwrap();
        assert_eq!(released.design, Phase::NotRun);
        let not_held_by = |item: &str| GroupRefusal::NotHeldBy {
            job: GroupJob::Design,
            item: item.to_string(),
        };
        assert_eq!(
            failed_released(&held, GroupJob::Design, "fix-2"),
            Err(not_held_by("fix-2"))
        );
        let unheld = failed(GroupJob::Design, None);
        assert_eq!(
            failed_released(&unheld, GroupJob::Design, "fix-1"),
            Err(not_held_by("fix-1"))
        );
        assert_eq!(
            failed_released(&GroupRecord::default(), GroupJob::Design, "fix-1"),
            Err(not_held_by("fix-1"))
        );
        assert!(failed_released(&held, GroupJob::Finish, "fix-1").is_err());
    }

    #[test]
    fn retake_moves_any_failure_back_and_requests_the_finish() {
        for fix in [None, Some("fix-1")] {
            let design = retake(&failed(GroupJob::Design, fix), GroupJob::Design).unwrap();
            assert_eq!(design.design, Phase::NotRun);
            assert!(!design.finish_requested);
            let finish = retake(&failed(GroupJob::Finish, fix), GroupJob::Finish).unwrap();
            assert_eq!(finish.finish, Phase::NotRun);
            assert!(finish.finish_requested);
        }
        let done = GroupRecord {
            finish: Phase::Done { created: 0 },
            ..GroupRecord::default()
        };
        assert_eq!(
            retake(&done, GroupJob::Finish),
            Err(GroupRefusal::NotFailed {
                job: GroupJob::Finish
            })
        );
    }

    #[test]
    fn finish_requested_sets_the_request_unless_the_finish_started() {
        let asked = finish_requested(&GroupRecord::default()).unwrap();
        assert!(asked.finish_requested);
        let done = GroupRecord {
            finish: Phase::Done { created: 0 },
            ..GroupRecord::default()
        };
        assert_eq!(
            finish_requested(&done),
            Err(GroupRefusal::AlreadyDone {
                job: GroupJob::Finish
            })
        );
        assert_eq!(
            finish_requested(&failed(GroupJob::Finish, None)),
            Err(GroupRefusal::StillFailed {
                job: GroupJob::Finish
            })
        );
    }
}

mod ops {
    use crate::groups::{GroupJob, GroupOp, GroupRecord, GroupRefusal, GroupRunId, Phase};

    fn failed_finish() -> GroupRecord {
        GroupRecord {
            finish: Phase::Failed {
                reason: "boom".to_string(),
                fix: None,
            },
            ..GroupRecord::default()
        }
    }

    #[test]
    fn every_op_and_refusal_survives_a_json_round_trip() {
        let ops = [
            GroupOp::update_requested_now(),
            GroupOp::Retake {
                job: GroupJob::Design,
            },
            GroupOp::RetakeOrFinish,
            GroupOp::WithdrawFinish,
        ];
        for op in ops {
            let back: GroupOp = serde_json::from_value(serde_json::to_value(&op).unwrap()).unwrap();
            assert_eq!(back, op);
        }
        let refusals = [
            GroupRefusal::NotFailed {
                job: GroupJob::Finish,
            },
            GroupRefusal::OtherRun {
                job: GroupJob::Design,
                running: GroupRunId("a".to_string()),
                ended: GroupRunId("b".to_string()),
            },
        ];
        for refusal in refusals {
            let back: GroupRefusal =
                serde_json::from_value(serde_json::to_value(&refusal).unwrap()).unwrap();
            assert_eq!(back, refusal);
        }
    }

    #[test]
    fn retake_or_finish_decides_on_the_record_it_is_given() {
        let finish = GroupOp::RetakeOrFinish;
        let retaken = finish.decide(&failed_finish()).unwrap();
        assert_eq!(retaken.finish, Phase::NotRun);
        assert!(retaken.finish_requested);
        let requested = finish.decide(&GroupRecord::default()).unwrap();
        assert!(requested.finish_requested);
    }

    #[test]
    fn withdraw_finish_clears_the_request_and_an_update_op_stamps_its_time() {
        let record = GroupRecord {
            finish_requested: true,
            ..GroupRecord::default()
        };
        assert!(
            !GroupOp::WithdrawFinish
                .decide(&record)
                .unwrap()
                .finish_requested
        );
        let at = "2026-11-08T12:00:00Z".to_string();
        let asked = GroupOp::UpdateRequested { at }
            .decide(&GroupRecord::default())
            .unwrap();
        assert_eq!(asked.update.unwrap().at.to_string(), "2026-11-08T12:00:00Z");
    }

    #[test]
    fn an_update_op_with_an_unparsable_time_is_refused() {
        let at = "not a time".to_string();
        let refused = GroupOp::UpdateRequested { at: at.clone() }
            .decide(&GroupRecord::default())
            .unwrap_err();
        assert_eq!(refused, GroupRefusal::BadTimestamp { at });
    }
}
