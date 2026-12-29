use crate::work_ahead::{DEFAULT_REMOTE_POLL_SECONDS, DEFAULT_SAFE_POINT_WAIT_SECONDS};
use crate::{
    Counters, LaneId, ParentChange, PendingMerge, TaskId, ValidationContext, WaitReason,
    WorkAheadLine, WorkAheadReason, WorkAheadRecord, WorkAheadState, lane_table_warnings_in, parse,
    validate_lane_table,
};

const ALL_REASONS: [WorkAheadReason; 9] = [
    WorkAheadReason::SwitchOff,
    WorkAheadReason::OptedOut,
    WorkAheadReason::EdgeOnGroup,
    WorkAheadReason::TwoParents,
    WorkAheadReason::ParentNotInReview,
    WorkAheadReason::GrandparentNotComplete,
    WorkAheadReason::WorkAheadUsed,
    WorkAheadReason::NoFreeLane,
    WorkAheadReason::Area,
];

fn diagnostics(text: &str) -> Vec<(usize, String)> {
    let table = parse(text).expect("parses");
    validate_lane_table(&table, &ValidationContext::default())
        .into_iter()
        .map(|diagnostic| (diagnostic.line, diagnostic.message))
        .collect()
}

#[test]
fn pipeline_table_parses_with_all_keys() {
    let table = parse(
        "schema = 1\n\n[pipeline]\nenabled = true\nsafe_point_wait_seconds = 30\nremote_poll_seconds = 15\n",
    )
    .unwrap();
    assert_eq!(table.pipeline.line, Some(3));
    assert!(table.pipeline.enabled);
    assert_eq!(table.pipeline.safe_point_wait_seconds, 30);
    assert_eq!(table.pipeline.remote_poll_seconds, 15);
    assert!(table.diagnostics.is_empty());
}

#[test]
fn absent_pipeline_table_is_off_with_defaults() {
    let table = parse("schema = 1\n").unwrap();
    assert!(!table.pipeline.enabled);
    assert!(!table.pipeline.is_present());
    assert_eq!(
        table.pipeline.safe_point_wait_seconds,
        DEFAULT_SAFE_POINT_WAIT_SECONDS
    );
    assert_eq!(
        table.pipeline.remote_poll_seconds,
        DEFAULT_REMOTE_POLL_SECONDS
    );
}

#[test]
fn empty_pipeline_table_is_off() {
    let table = parse("schema = 1\n[pipeline]\n").unwrap();
    assert!(table.pipeline.is_present());
    assert!(!table.pipeline.enabled);
}

#[test]
fn unknown_pipeline_key_names_its_line() {
    let found = diagnostics("schema = 1\n[pipeline]\nenabled = true\nspeed = 3\n");
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!(found[0].0, 4);
    assert!(found[0].1.contains("speed"), "{found:?}");
}

#[test]
fn wrongly_typed_pipeline_keys_name_their_line() {
    let found = diagnostics(
        "schema = 1\n[pipeline]\nenabled = \"yes\"\nsafe_point_wait_seconds = \"soon\"\nremote_poll_seconds = 0\n",
    );
    let lines: Vec<usize> = found.iter().map(|(line, _)| *line).collect();
    assert_eq!(lines, vec![3, 4, 5], "{found:?}");
    assert!(found[0].1.contains("pipeline.enabled"));
    assert!(found[1].1.contains("safe_point_wait_seconds"));
    assert!(found[2].1.contains("remote_poll_seconds"));
}

#[test]
fn ignored_note_appears_only_with_the_table_and_the_setting_off() {
    let with = parse("schema = 1\n\n[pipeline]\nenabled = true\n").unwrap();
    let without = parse("schema = 1\n").unwrap();
    let off = ValidationContext::default();
    let on = ValidationContext {
        pipelining: true,
        ..ValidationContext::default()
    };
    assert!(!off.pipelining);
    let notes = lane_table_warnings_in(&with, &off);
    assert_eq!(notes.len(), 1, "{notes:?}");
    assert_eq!(notes[0].line, 3);
    assert!(notes[0].message.contains("lanes.pipelining"));
    assert!(lane_table_warnings_in(&with, &on).is_empty());
    assert!(lane_table_warnings_in(&without, &off).is_empty());
    assert!(validate_lane_table(&with, &off).is_empty());
}

#[test]
fn work_ahead_record_round_trips() {
    let record = WorkAheadRecord {
        child: TaskId::new("0194"),
        parent: TaskId::new("0193"),
        edge: "dependency".to_string(),
        state: WorkAheadState::ParentChanged {
            why: ParentChange::Split,
            since: "2026-01-01T00:00:00Z".to_string(),
        },
        lane: Some(LaneId::new("build", 2)),
        run_id: Some("run-1".to_string()),
        pending_merge: Some(PendingMerge {
            parent_sha: "abc123".to_string(),
            started_at: "stamp-1".to_string(),
            conflicts: vec!["src/a.rs".to_string()],
            in_tree: true,
            try_dir: Some("/runs/r/attempts/1/nodes/build/1-1".into()),
        }),
        merged_tip: Some("abc000".to_string()),
        changed: Vec::new(),
        engine: Some("hosted-2".to_string()),
        accepted: Some(ParentChange::Halted),
    };
    let json = serde_json::to_string(&record).unwrap();
    assert_eq!(
        serde_json::from_str::<WorkAheadRecord>(&json).unwrap(),
        record
    );

    let bare = WorkAheadRecord {
        lane: None,
        run_id: None,
        pending_merge: None,
        merged_tip: None,
        changed: Vec::new(),
        engine: None,
        accepted: None,
        state: WorkAheadState::Active,
        ..record
    };
    let json = serde_json::to_string(&bare).unwrap();
    assert!(!json.contains("pending_merge"));
    assert!(!json.contains("merged_tip"));
    assert!(!json.contains("engine"));
    assert!(!json.contains("accepted"));
    assert!(json.contains(r#""state":"active""#), "{json}");
    assert_eq!(
        serde_json::from_str::<WorkAheadRecord>(&json).unwrap(),
        bare
    );
}

#[test]
fn work_ahead_states_round_trip_through_toml() {
    // The store keeps records as TOML: `active` stays a string, the others are tables.
    let states = [
        WorkAheadState::Active,
        WorkAheadState::ParentChanged {
            why: ParentChange::Rewritten,
            since: "2026-01-01T00:00:00Z".to_string(),
        },
        WorkAheadState::Parked {
            by: "Ada".to_string(),
            since: "2026-01-02T00:00:00Z".to_string(),
        },
    ];
    for state in states {
        let record = WorkAheadRecord {
            child: TaskId::new("0194"),
            parent: TaskId::new("0193"),
            edge: "after".to_string(),
            state: state.clone(),
            lane: None,
            run_id: None,
            pending_merge: None,
            merged_tip: None,
            changed: Vec::new(),
            engine: None,
            accepted: None,
        };
        let value = toml::Value::try_from(&record).unwrap();
        let back: WorkAheadRecord = value.try_into().unwrap();
        assert_eq!(back.state, state);
    }
    // A record written before the states carried fields reads.
    let old: WorkAheadRecord =
        toml::from_str("child = \"c\"\nparent = \"p\"\nedge = \"after\"\nstate = \"active\"\n")
            .unwrap();
    assert!(old.state.is_active());
}

#[test]
fn a_changed_or_parked_state_is_a_wait_with_its_text() {
    let parent = TaskId::new("0193");
    let changed = WorkAheadState::ParentChanged {
        why: ParentChange::Split,
        since: String::new(),
    };
    let reason = changed.wait_reason(&parent).unwrap();
    assert_eq!(reason.to_string(), "parent changed: 0193 was split");
    for (why, text) in [
        (ParentChange::Halted, "parent changed: 0193 halted"),
        (
            ParentChange::Cancelled,
            "parent changed: 0193 was cancelled",
        ),
        (
            ParentChange::Rewritten,
            "parent changed: 0193 was rewritten",
        ),
    ] {
        let reason = WaitReason::ParentChanged {
            parent: parent.clone(),
            why: Some(why),
        };
        assert_eq!(reason.to_string(), text);
    }
    let parked = WorkAheadState::Parked {
        by: "Ada".to_string(),
        since: String::new(),
    };
    assert_eq!(
        parked.wait_reason(&parent).unwrap().to_string(),
        "parked by Ada after 0193 changed"
    );
    assert_eq!(WorkAheadState::Active.wait_reason(&parent), None);
}

#[test]
fn line_and_counters_round_trip() {
    let lines = [
        WorkAheadLine::taken(TaskId::new("a")),
        WorkAheadLine::refused(TaskId::new("b"), WorkAheadReason::Area),
    ];
    for line in lines {
        let json = serde_json::to_string(&line).unwrap();
        assert_eq!(serde_json::from_str::<WorkAheadLine>(&json).unwrap(), line);
    }
    let counters = Counters {
        taken: 2,
        ..Counters::default()
    };
    let json = serde_json::to_string(&counters).unwrap();
    assert_eq!(serde_json::from_str::<Counters>(&json).unwrap(), counters);
}

#[test]
fn every_work_ahead_reason_has_wait_text() {
    for reason in ALL_REASONS {
        assert!(!reason.to_string().is_empty(), "{reason:?}");
        let wait = WaitReason::WorkAhead(reason);
        assert!(wait.to_string().contains(&reason.to_string()));
        let json = serde_json::to_string(&wait).unwrap();
        assert_eq!(serde_json::from_str::<WaitReason>(&json).unwrap(), wait);
    }
}

#[test]
fn new_wait_reasons_have_wait_text() {
    let reasons = [
        WaitReason::WorkedAheadBy {
            child: TaskId::new("0194"),
        },
        WaitReason::WaitsForParent {
            parent: TaskId::new("0193"),
        },
        WaitReason::ParentChanged {
            parent: TaskId::new("0193"),
            why: None,
        },
        WaitReason::ParentChanged {
            parent: TaskId::new("0193"),
            why: Some(ParentChange::Halted),
        },
        WaitReason::Parked {
            parent: TaskId::new("0193"),
            by: "Ada".to_string(),
        },
    ];
    for reason in reasons {
        let text = reason.to_string();
        assert!(text.contains("019"), "{text}");
        let json = serde_json::to_string(&reason).unwrap();
        assert_eq!(serde_json::from_str::<WaitReason>(&json).unwrap(), reason);
    }
}

// ---------------------------------------------------------------------------------------------
// Eligibility: which leaf a lane works ahead of its parent
// ---------------------------------------------------------------------------------------------

mod eligibility {
    use crate::graph::{EdgeKind, OpenTodo, PickEdge, PickGraph, PickTask, Shape, TaskState};
    use crate::picker::{AssignedWork, PickOptions, PickOutcome, explain, pick};
    use crate::state::{Author, LaneId, LanesState, OwnerRecord, OwnerState, TaskId, WaitReason};
    use crate::table::{LaneTable, parse};
    use crate::work_ahead::{
        WorkAheadLine, WorkAheadReason, WorkAheadRecord, WorkAheadState, WorkAheadVerdict, judge,
    };

    fn id(text: &str) -> TaskId {
        TaskId::new(text)
    }

    fn lane(index: u32) -> LaneId {
        LaneId::new("build", index)
    }

    /// A ready leaf whose open todo runs `w`.
    fn ready(name: &str) -> PickTask {
        let mut task = PickTask::leaf(name);
        task.open_todo = Some(OpenTodo {
            index: 0,
            name: "implement".to_string(),
            workflow: Some("w".to_string()),
        });
        task
    }

    /// A leaf in review with a branch and no open todo: nothing for a lane to do on it.
    fn in_review(name: &str) -> PickTask {
        let mut task = PickTask::leaf(name);
        task.state = TaskState::Review;
        task.branch = true;
        task
    }

    fn done(name: &str) -> PickTask {
        let mut task = PickTask::leaf(name);
        task.state = TaskState::Done;
        task
    }

    fn edge(
        mut task: PickTask,
        kind: EdgeKind,
        target: &str,
        unblock: &str,
        reached: bool,
    ) -> PickTask {
        task.edges.push(PickEdge {
            kind,
            target: id(target),
            unblock: unblock.to_string(),
            reached,
            progress: String::new(),
        });
        task
    }

    fn after(task: PickTask, target: &str, reached: bool) -> PickTask {
        edge(task, EdgeKind::After, target, "merged", reached)
    }

    fn graph(top: &[&str], tasks: Vec<PickTask>) -> PickGraph {
        PickGraph::new(top.iter().map(|t| id(t)).collect(), tasks)
    }

    /// `T` holding `children`, in order, with the other tasks given.
    fn under_t(children: &[&str], tasks: Vec<PickTask>) -> PickGraph {
        let mut all = vec![PickTask::group("T", children)];
        all.extend(tasks);
        graph(&["T"], all)
    }

    fn table(count: u32, enabled: bool) -> LaneTable {
        parse(&format!(
            "schema = 1\n[[kind]]\nname = \"build\"\ncount = {count}\n\n[pipeline]\nenabled = {enabled}\n"
        ))
        .unwrap()
    }

    fn on() -> PickOptions {
        PickOptions {
            pipelining: true,
            ..PickOptions::default()
        }
    }

    fn record(child: &str, parent: &str, on: Option<LaneId>) -> WorkAheadRecord {
        WorkAheadRecord {
            child: id(child),
            parent: id(parent),
            edge: "after".to_string(),
            state: WorkAheadState::Active,
            lane: on,
            run_id: None,
            pending_merge: None,
            merged_tip: None,
            changed: Vec::new(),
            engine: None,
            accepted: None,
        }
    }

    fn owned(task: &str, on: LaneId) -> LanesState {
        let mut state = LanesState::default();
        state.owners.insert(
            id(task),
            OwnerRecord {
                lane: Some(on),
                state: OwnerState::Active,
                since: "t0".to_string(),
                by: Author::System,
                reason: None,
                prepared_commit: None,
                refreshed: false,
            },
        );
        state
    }

    /// The leaf picked and what it is worked ahead of.
    #[track_caller]
    fn picked(outcome: &PickOutcome) -> (String, Option<(TaskId, String)>) {
        match outcome {
            PickOutcome::Assign(assignment) => match &assignment.work {
                AssignedWork::Leaf { task, .. } => (task.0.clone(), assignment.work_ahead.clone()),
                other => panic!("expected a leaf, got {other:?}"),
            },
            other => panic!("expected an assignment, got {other:?}"),
        }
    }

    #[track_caller]
    fn reason_of(outcome: &PickOutcome, task: &str) -> WaitReason {
        match outcome {
            PickOutcome::Nothing { reasons, .. } => reasons
                .iter()
                .find(|waiting| waiting.task.0 == task)
                .map(|waiting| waiting.reason.clone())
                .unwrap_or_else(|| panic!("{task} is not waiting: {reasons:?}")),
            other => panic!("expected nothing, got {other:?}"),
        }
    }

    /// What `judge` says of `leaf` for build-1: taken, a work-ahead reason, or a picker reason.
    #[track_caller]
    fn verdict(
        graph: &PickGraph,
        state: &LanesState,
        table: &LaneTable,
        opts: &PickOptions,
        leaf: &str,
    ) -> Result<WorkAheadVerdict, WaitReason> {
        let judgement = judge(graph, state, table, &lane(1), opts);
        if let Some(line) = judgement.lines.iter().find(|line| line.leaf.0 == leaf) {
            return Ok(line.verdict);
        }
        match judgement
            .waiting
            .iter()
            .find(|waiting| waiting.task.0 == leaf)
        {
            Some(waiting) => Err(waiting.reason.clone()),
            None => panic!("{leaf} was not judged: {judgement:?}"),
        }
    }

    fn refused(reason: WorkAheadReason) -> Result<WorkAheadVerdict, WaitReason> {
        Ok(WorkAheadVerdict::Refused(reason))
    }

    fn worked_ahead(parent: &str, edge: &str) -> Option<(TaskId, String)> {
        Some((id(parent), edge.to_string()))
    }

    // a -> b -> c: b while a is in review, c only once a is done and b is in review.
    #[test]
    fn a_chain_works_one_step_ahead() {
        let table = table(1, true);
        let state = LanesState::default();

        let a_in_review = under_t(
            &["a", "b", "c"],
            vec![
                in_review("a"),
                after(ready("b"), "a", false),
                after(ready("c"), "b", false),
            ],
        );
        let outcome = pick(&a_in_review, &state, &table, &lane(1), &on());
        assert_eq!(
            picked(&outcome),
            ("b".to_string(), worked_ahead("a", "after"))
        );
        let PickOutcome::Assign(assignment) = &outcome else {
            unreachable!()
        };
        assert!(assignment.owner_change.is_empty());
        assert_eq!(
            verdict(&a_in_review, &state, &table, &on(), "c"),
            refused(WorkAheadReason::ParentNotInReview)
        );

        let a_done = under_t(
            &["a", "b", "c"],
            vec![
                done("a"),
                after(in_review("b"), "a", true),
                after(ready("c"), "b", false),
            ],
        );
        assert_eq!(
            picked(&pick(&a_done, &state, &table, &lane(1), &on())),
            ("c".to_string(), worked_ahead("b", "after"))
        );
    }

    // A leaf that waits on its parent is Blocked; a rule that names ready or in-progress still
    // gives it its workflow when a lane works it ahead.
    #[test]
    fn a_blocked_leaf_matches_a_rule_that_names_ready() {
        let table = parse(
            "schema = 1\n[[kind]]\nname = \"build\"\ncount = 1\nrules = [\"build\"]\n\n\
             [rules.build]\nstate = [\"ready\", \"in-progress\"]\nworkflow = \"w\"\n\n\
             [pipeline]\nenabled = true\n",
        )
        .unwrap();
        let state = LanesState::default();
        let mut b = after(ready("b"), "a", false);
        b.state = TaskState::Blocked;
        let graph = under_t(&["a", "b"], vec![in_review("a"), b]);
        assert_eq!(
            picked(&pick(&graph, &state, &table, &lane(1), &on())),
            ("b".to_string(), worked_ahead("a", "after"))
        );
    }

    // b is in review ahead of a with no record of it: c still waits for a to be done.
    #[test]
    fn a_missing_record_on_the_parent_still_refuses() {
        let table = table(1, true);
        let state = LanesState::default();
        let graph = under_t(
            &["a", "b", "c"],
            vec![
                in_review("a"),
                after(in_review("b"), "a", false),
                after(ready("c"), "b", false),
            ],
        );
        assert_eq!(
            verdict(&graph, &state, &table, &on(), "c"),
            refused(WorkAheadReason::GrandparentNotComplete)
        );
        assert!(matches!(
            pick(&graph, &state, &table, &lane(1), &on()),
            PickOutcome::Nothing { .. }
        ));

        // With b's record, the parent being worked ahead refuses it too.
        let mut opts = on();
        opts.work_ahead_held
            .insert(id("b"), record("b", "a", Some(lane(2))));
        assert_eq!(
            verdict(&graph, &state, &table, &opts, "c"),
            refused(WorkAheadReason::WorkAheadUsed)
        );
    }

    // Each reason, in the order the rules are checked.
    #[test]
    fn each_reason_in_rule_order() {
        let state = LanesState::default();
        let base = || vec![in_review("a"), after(ready("b"), "a", false)];
        let ab = under_t(&["a", "b"], base());

        // Rule 1: either switch off.
        assert_eq!(
            verdict(&ab, &state, &table(1, false), &on(), "b"),
            refused(WorkAheadReason::SwitchOff)
        );
        assert_eq!(
            verdict(&ab, &state, &table(1, true), &PickOptions::default(), "b"),
            refused(WorkAheadReason::SwitchOff)
        );
        let table = table(1, true);
        assert_eq!(
            verdict(&ab, &state, &table, &on(), "b"),
            Ok(WorkAheadVerdict::Taken)
        );
        for opted in ["T", "b"] {
            let mut tasks = base();
            let mut group = PickTask::group("T", &["a", "b"]);
            if opted == "T" {
                group.opted_out = true;
            } else {
                tasks[1].opted_out = true;
            }
            tasks.push(group);
            let graph = graph(&["T"], tasks);
            assert_eq!(
                verdict(&graph, &state, &table, &on(), "b"),
                refused(WorkAheadReason::OptedOut),
                "{opted}"
            );
        }

        // Rule 2: the picker's own reasons.
        let mut held = base();
        held[1].held = Some("moving".to_string());
        assert_eq!(
            verdict(&under_t(&["a", "b"], held), &state, &table, &on(), "b"),
            Err(WaitReason::Held {
                reason: "moving".to_string()
            })
        );
        let mut no_todo = base();
        no_todo[1].open_todo = None;
        assert_eq!(
            verdict(&under_t(&["a", "b"], no_todo), &state, &table, &on(), "b"),
            Err(WaitReason::NoWorkflow)
        );

        // Rule 3: an edge on a group, or two parents.
        let on_group = graph(
            &["T"],
            vec![
                PickTask::group("T", &["a", "G"]),
                in_review("a"),
                after(PickTask::group("G", &["x"]), "a", false),
                ready("x"),
            ],
        );
        assert_eq!(
            verdict(&on_group, &state, &table, &on(), "x"),
            refused(WorkAheadReason::EdgeOnGroup)
        );
        let two = under_t(
            &["a", "b", "c"],
            vec![
                in_review("a"),
                in_review("b"),
                after(after(ready("c"), "a", false), "b", false),
            ],
        );
        assert_eq!(
            verdict(&two, &state, &table, &on(), "c"),
            refused(WorkAheadReason::TwoParents)
        );

        // Rule 4: the parent in review with a branch.
        let mut no_branch = base();
        no_branch[0].branch = false;
        assert_eq!(
            verdict(&under_t(&["a", "b"], no_branch), &state, &table, &on(), "b"),
            refused(WorkAheadReason::ParentNotInReview)
        );

        // Rule 5: covered with the chain above; rule 6: another lane holds the leaf's record.
        let mut opts = on();
        opts.work_ahead_held
            .insert(id("b"), record("b", "a", Some(lane(2))));
        assert_eq!(
            verdict(&ab, &state, &table, &opts, "b"),
            refused(WorkAheadReason::WorkAheadUsed)
        );
        // Another engine's record refuses every lane here.
        let mut elsewhere = record("b", "a", None);
        elsewhere.engine = Some("hosted-2".to_string());
        opts.work_ahead_held.insert(id("b"), elsewhere);
        assert_eq!(
            verdict(&ab, &state, &table, &opts, "b"),
            refused(WorkAheadReason::WorkAheadUsed)
        );
        // A free record (its job ended) refuses no lane.
        opts.work_ahead_held.insert(id("b"), record("b", "a", None));
        assert_eq!(
            verdict(&ab, &state, &table, &opts, "b"),
            Ok(WorkAheadVerdict::Taken)
        );
        // Its own record does not refuse the holding lane.
        opts.work_ahead_held
            .insert(id("b"), record("b", "a", Some(lane(1))));
        assert_eq!(
            verdict(&ab, &state, &table, &opts, "b"),
            Ok(WorkAheadVerdict::Taken)
        );

        // Rule 7: an earlier unit in flight on another lane shares an area.
        let mut tagged = base();
        tagged[1].areas = vec!["ui".to_string()];
        let mut u = ready("U");
        u.areas = vec!["ui".to_string()];
        tagged.push(u);
        tagged.push(PickTask::group("T", &["a", "b"]));
        let area = graph(&["U", "T"], tagged);
        assert_eq!(
            verdict(&area, &owned("U", lane(2)), &table, &on(), "b"),
            refused(WorkAheadReason::Area)
        );
    }

    // A ready leaf elsewhere wins over working ahead.
    #[test]
    fn normal_work_wins_over_work_ahead() {
        let graph = graph(
            &["T", "n"],
            vec![
                PickTask::group("T", &["a", "b"]),
                in_review("a"),
                after(ready("b"), "a", false),
                ready("n"),
            ],
        );
        let outcome = pick(
            &graph,
            &LanesState::default(),
            &table(1, true),
            &lane(1),
            &on(),
        );
        assert_eq!(picked(&outcome), ("n".to_string(), None));
    }

    // Three children of one parent go to three lanes; a fourth child finds no free lane.
    #[test]
    fn three_children_go_to_three_lanes() {
        let graph = under_t(
            &["a", "b1", "b2", "b3", "b4"],
            vec![
                in_review("a"),
                after(ready("b1"), "a", false),
                after(ready("b2"), "a", false),
                after(ready("b3"), "a", false),
                after(ready("b4"), "a", false),
            ],
        );
        let dry = explain(&graph, &LanesState::default(), &table(3, true), &on());
        let taken: Vec<(String, Option<(TaskId, String)>)> = dry
            .per_lane
            .iter()
            .map(|(_, outcome)| picked(outcome))
            .collect();
        assert_eq!(
            taken,
            vec![
                ("b1".to_string(), worked_ahead("a", "after")),
                ("b2".to_string(), worked_ahead("a", "after")),
                ("b3".to_string(), worked_ahead("a", "after")),
            ]
        );
        assert_eq!(
            dry.work_ahead,
            vec![
                WorkAheadLine::taken(id("b1")),
                WorkAheadLine::taken(id("b2")),
                WorkAheadLine::taken(id("b3")),
                WorkAheadLine::refused(id("b4"), WorkAheadReason::NoFreeLane),
            ]
        );
    }

    /// g in review, p in review ahead of it, c stacked on p (reached at review).
    fn stacked(g: PickTask, c: PickTask) -> PickGraph {
        under_t(
            &["g", "p", "c"],
            vec![
                g,
                after(in_review("p"), "g", false),
                edge(c, EdgeKind::StackedOn, "p", "review", true),
            ],
        )
    }

    #[test]
    fn a_reached_stacked_on_child_is_worked_ahead() {
        let table = table(1, true);
        let state = LanesState::default();
        let graph = stacked(in_review("g"), ready("c"));
        assert_eq!(
            reason_of(&pick(&graph, &state, &table, &lane(1), &on()), "c"),
            WaitReason::WorkAhead(WorkAheadReason::GrandparentNotComplete)
        );

        let mut p = in_review("p");
        p = after(p, "g", true);
        let finished = under_t(
            &["g", "p", "c"],
            vec![
                done("g"),
                p,
                edge(ready("c"), EdgeKind::StackedOn, "p", "review", true),
            ],
        );
        assert_eq!(
            picked(&pick(&finished, &state, &table, &lane(1), &on())),
            ("c".to_string(), worked_ahead("p", "stacked_on"))
        );
    }

    // The ships todo of a worked-ahead child waits while its parent is not Done.
    #[test]
    fn the_ships_todo_of_a_worked_ahead_child_waits_for_a_parent_not_done() {
        let table = table(1, true);
        let state = LanesState::default();
        let mut opts = on();
        opts.work_ahead_held.insert(id("c"), record("c", "p", None));
        let shipping = || {
            let mut c = ready("c");
            c.branch = true;
            c.ships_next = true;
            edge(c, EdgeKind::StackedOn, "p", "review", true)
        };
        let waiting = under_t(
            &["g", "p", "c"],
            vec![done("g"), after(in_review("p"), "g", true), shipping()],
        );
        assert_eq!(
            reason_of(&pick(&waiting, &state, &table, &lane(1), &opts), "c"),
            WaitReason::WaitsForParent { parent: id("p") }
        );

        let landed = under_t(
            &["g", "p", "c"],
            vec![done("g"), after(done("p"), "g", true), shipping()],
        );
        assert_eq!(
            picked(&pick(&landed, &state, &table, &lane(1), &opts)).0,
            "c"
        );
    }

    // A child whose parent changed, or that a person parked, starts no new job: it waits with
    // the reason, whatever its next todo, and starts again once the record is active.
    #[test]
    fn a_child_whose_parent_changed_or_parked_starts_no_job() {
        let table = table(1, true);
        let state = LanesState::default();
        let graph = || {
            let mut c = ready("c");
            c.branch = true;
            under_t(
                &["g", "p", "c"],
                vec![
                    done("g"),
                    after(in_review("p"), "g", true),
                    edge(c, EdgeKind::StackedOn, "p", "review", true),
                ],
            )
        };
        let mut changed = record("c", "p", None);
        changed.state = WorkAheadState::ParentChanged {
            why: crate::ParentChange::Halted,
            since: "2026-01-01T00:00:00Z".to_string(),
        };
        let mut opts = on();
        opts.work_ahead_held.insert(id("c"), changed);
        assert_eq!(
            reason_of(&pick(&graph(), &state, &table, &lane(1), &opts), "c"),
            WaitReason::ParentChanged {
                parent: id("p"),
                why: Some(crate::ParentChange::Halted),
            }
        );

        let mut parked = record("c", "p", None);
        parked.state = WorkAheadState::Parked {
            by: "Ada".to_string(),
            since: "2026-01-01T00:00:00Z".to_string(),
        };
        opts.work_ahead_held.insert(id("c"), parked);
        assert_eq!(
            reason_of(&pick(&graph(), &state, &table, &lane(1), &opts), "c"),
            WaitReason::Parked {
                parent: id("p"),
                by: "Ada".to_string(),
            }
        );

        opts.work_ahead_held.insert(id("c"), record("c", "p", None));
        assert_eq!(
            picked(&pick(&graph(), &state, &table, &lane(1), &opts)).0,
            "c"
        );
    }

    // A review run of a worked-ahead child gets the files merged since its review last ran.
    #[test]
    fn a_review_run_gets_the_files_forward_merges_changed() {
        let table = table(1, true);
        let state = LanesState::default();
        let mut opts = on();
        let mut held = record("c", "p", None);
        held.changed = vec!["a.rs".to_string(), "b.rs".to_string()];
        opts.work_ahead_held.insert(id("c"), held);
        let tree = |todo: &str| {
            let mut c = ready("c");
            c.open_todo.as_mut().unwrap().name = todo.to_string();
            under_t(
                &["g", "p", "c"],
                vec![
                    done("g"),
                    after(in_review("p"), "g", true),
                    edge(c, EdgeKind::StackedOn, "p", "review", true),
                ],
            )
        };
        let inputs = |graph: &PickGraph| match pick(graph, &state, &table, &lane(1), &opts) {
            PickOutcome::Assign(assignment) => assignment.inputs,
            other => panic!("expected an assignment, got {other:?}"),
        };
        assert_eq!(
            inputs(&tree("review")),
            vec![("work_ahead.changed".to_string(), "a.rs\nb.rs".to_string())]
        );
        assert!(inputs(&tree("implement")).is_empty());
    }

    // An opted-out or hand-started stacked child is picked as without pipelining.
    #[test]
    fn opted_out_and_hand_started_stacked_children_are_picked_as_today() {
        let state = LanesState::default();
        let mut opted = ready("c");
        opted.opted_out = true;
        let mut by_hand = ready("c");
        by_hand.branch = true;
        for c in [opted, by_hand] {
            let graph = stacked(in_review("g"), c);
            let with = pick(&graph, &state, &table(1, true), &lane(1), &on());
            let without = pick(
                &graph,
                &state,
                &table(1, false),
                &lane(1),
                &PickOptions::default(),
            );
            assert_eq!(with, without);
            assert_eq!(picked(&with), ("c".to_string(), None));
        }
    }

    // The owner lane of the top-level task waits on a child another lane works ahead; the
    // holding lane does not.
    #[test]
    fn the_owner_lane_waits_on_a_child_worked_ahead_by_another_lane() {
        let table = table(3, true);
        let graph = under_t(&["a", "c"], vec![done("a"), after(ready("c"), "a", true)]);
        let mut opts = on();
        opts.work_ahead_held
            .insert(id("c"), record("c", "a", Some(lane(2))));
        let held = WaitReason::WorkedAheadBy { child: id("c") };

        let state = owned("T", lane(1));
        assert_eq!(
            reason_of(&pick(&graph, &state, &table, &lane(1), &opts), "c"),
            held
        );
        let holder = pick(&graph, &state, &table, &lane(2), &opts);
        assert_ne!(reason_of(&holder, "c"), held);

        // Unowned, the holding lane takes it and any other lane waits.
        let free = LanesState::default();
        assert_eq!(picked(&pick(&graph, &free, &table, &lane(2), &opts)).0, "c");
        assert_eq!(
            reason_of(&pick(&graph, &free, &table, &lane(3), &opts), "c"),
            held
        );
        // With pipelining off the record is not read.
        let off = pick(
            &graph,
            &state,
            &table,
            &lane(1),
            &PickOptions {
                pipelining: false,
                ..opts.clone()
            },
        );
        assert_eq!(picked(&off).0, "c");
    }

    // A leaf another engine works ahead is started by no lane here, with this machine's
    // pipelining off or the table's off: the switch only restricts what lanes here work ahead.
    #[test]
    fn a_leaf_another_engine_works_ahead_is_refused_with_pipelining_off() {
        let graph = under_t(&["a", "c"], vec![done("a"), after(ready("c"), "a", true)]);
        let mut elsewhere = record("c", "a", None);
        elsewhere.engine = Some("engine-b".to_string());
        let mut opts = PickOptions {
            pipelining: false,
            ..PickOptions::default()
        };
        opts.work_ahead_held.insert(id("c"), elsewhere);
        let held = WaitReason::WorkedAheadBy { child: id("c") };

        let free = LanesState::default();
        let owner = owned("T", lane(1));
        for (table, options) in [(table(2, true), &opts), (table(2, false), &on())] {
            let mut options = options.clone();
            options.work_ahead_held = opts.work_ahead_held.clone();
            // Unowned, no lane starts it; owned, not even the owner lane.
            for (state, lanes) in [(&free, vec![lane(1), lane(2)]), (&owner, vec![lane(1)])] {
                for lane in lanes {
                    assert_eq!(
                        reason_of(&pick(&graph, state, &table, &lane, &options), "c"),
                        held
                    );
                }
            }
        }
        // With no record the leaf is picked as before.
        let none = PickOptions {
            pipelining: false,
            ..PickOptions::default()
        };
        assert_eq!(
            picked(&pick(&graph, &free, &table(2, true), &lane(1), &none)).0,
            "c"
        );
    }

    // A group target is a dependency on a group.
    #[test]
    fn a_group_parent_is_an_edge_on_a_group() {
        let graph = graph(
            &["T"],
            vec![
                PickTask {
                    state: TaskState::Review,
                    branch: true,
                    ..PickTask::group("P", &["p1"])
                },
                in_review("p1"),
                PickTask::group("T", &["P", "c"]),
                after(ready("c"), "P", false),
            ],
        );
        assert_eq!(
            graph.task(&id("P")).map(|task| task.shape),
            Some(Shape::Group)
        );
        assert_eq!(
            verdict(&graph, &LanesState::default(), &table(1, true), &on(), "c"),
            refused(WorkAheadReason::EdgeOnGroup)
        );
    }
}
