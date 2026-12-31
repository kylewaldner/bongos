//! A heal past triage: the shipped `heal` workflow driven by the scripted runner, its end read
//! by the coordinator, the review row, landing as a healer change and the landing events.

use std::sync::{Arc, Mutex};

use bongos_project_repo::LandingEvent;
use bongos_project_repo_model::ChangeMeta;
use bongos_supervision_model::FileSet;
use bongos_supervision_model::heal::{ActiveHeal, active_key};
use bongos_supervision_model::heal::{HealLogRow, LOG_PREFIX};
use bongos_supervision_model::heal_run::{
    CheckOutput, FIX_ROUNDS_USED_UP, PERMISSION_DENIED, REVIEW_ROUNDS_USED_UP, TestsReport,
};
use bongos_supervision_model::protected::ProtectedSection;
use bongos_supervision_model::watchers::To;
use bongos_work_model::AuthorKind;
use bongos_workflow_model::definition::Target;
use bongos_workflow_model::fake::{FakeRunner, Scripted};
use bongos_workflow_model::record::EndState;
use bongos_workflow_model::scheduler::Limits;
use bongos_workflow_model::{
    Definition, Failure, FailureClass, FailureReason, NodeKey, PassLimit, RunState,
};
use serde_json::json;

use crate::core::heal_error::HealError;
use crate::core::heal_store::{HEAL_NAMESPACE, HealOp, HealStore, json_of};
use crate::heal::heal_check::{CheckContext, CheckTrees, run_check};
use crate::heal::heal_coordinator_tests::{FakeStore, Fixture, alert, facts};
use crate::heal::heal_landing::{ChangeNow, HealChange, HealEnd, HealRunRecord};
use crate::heal::heal_rows::{
    HealChangeKind, HealChangeRow, HealReviewRow, change_key, review_key,
};
use crate::heal::heal_seams::RunFacts;
use crate::heal::heal_starter::pass_limits;
use crate::heal::heal_triage::TriageOutcome;
use crate::test_support::{FakeEngine, FakeProject};

pub(crate) const KEY: &str = "definition:node output invalid:work";
pub(crate) const CAUSE: &str = "the prompt never names the output field";
pub(crate) const HEAL_RUN: &str = "heal-run-1";
pub(crate) const CHANGE: &str = "change-7";
const DIGEST: &str = "digest-now";

/// The landing seam: the run state a test drove, the change, and what landing was asked.
#[derive(Default)]
pub(crate) struct FakeLanding {
    pub(crate) record: Mutex<Option<HealRunRecord>>,
    pub(crate) files: Mutex<Vec<String>>,
    pub(crate) lands: Mutex<Vec<(String, ChangeMeta)>>,
    /// Whether the review row of the change was in the store at each landing request.
    pub(crate) review_row_at_land: Mutex<Vec<bool>>,
    pub(crate) now: Mutex<Option<ChangeNow>>,
    /// A `Requested` change's landing has stopped: none of it runs in this process.
    pub(crate) stopped: Mutex<bool>,
    pub(crate) reviews: Mutex<Vec<String>>,
    /// A heal run is going: a review started and has not ended.
    pub(crate) alive: Mutex<bool>,
    pub(crate) store: Mutex<Option<Arc<FakeStore>>>,
    /// The heal run that is going, for a wall-time end.
    pub(crate) going: Mutex<Option<String>>,
}

impl FakeLanding {
    fn run(&self, _: &str, _: &str) -> Result<HealRunRecord, HealError> {
        self.record
            .lock()
            .unwrap()
            .clone()
            .ok_or_else(|| HealError::Failed(anyhow::anyhow!("no run")))
    }

    pub(crate) fn change(&self, _: &str, _: &str) -> Result<HealChange, HealError> {
        Ok(HealChange {
            change_id: CHANGE.into(),
            files: self.files.lock().unwrap().clone(),
            digest: DIGEST.into(),
        })
    }

    pub(crate) fn land(&self, _: &str, change_id: &str, meta: ChangeMeta) -> Result<(), HealError> {
        let row = self
            .store
            .lock()
            .unwrap()
            .as_ref()
            .and_then(|store| store.get(HEAL_NAMESPACE, &review_key(change_id)))
            .is_some();
        self.review_row_at_land.lock().unwrap().push(row);
        self.lands
            .lock()
            .unwrap()
            .push((change_id.to_string(), meta));
        Ok(())
    }

    fn change_now(&self, _: &str, _: &str) -> Option<ChangeNow> {
        self.now.lock().unwrap().clone()
    }

    fn landing_stopped(&self, _: &str, _: &str) -> bool {
        *self.stopped.lock().unwrap()
    }

    fn review_again(&self, _: &str, heal: &ActiveHeal, change_id: &str) -> Result<(), HealError> {
        self.reviews
            .lock()
            .unwrap()
            .push(format!("{} {change_id}", heal.heal_id));
        *self.alive.lock().unwrap() = true;
        Ok(())
    }

    fn heal_run_alive(&self, _: &str, _: &str) -> bool {
        *self.alive.lock().unwrap()
    }

    fn heal_run_of(&self, _: &str, _: &str) -> Option<String> {
        self.going.lock().unwrap().clone()
    }

    /// Answers `project`'s heal runs, changes and landing through this landing.
    pub(crate) fn hook_into(self: &Arc<Self>, project: &FakeProject) {
        let (run, change, land, now, stopped, review, alive, going) = (
            self.clone(),
            self.clone(),
            self.clone(),
            self.clone(),
            self.clone(),
            self.clone(),
            self.clone(),
            self.clone(),
        );
        project.hook(|hooks| {
            hooks.heal_run = Some(Arc::new(move |heal_run| run.run("", heal_run)));
            hooks.heal_change = Some(Arc::new(move |heal_id| change.change("", heal_id)));
            hooks.land = Some(Arc::new(move |change_id, meta| {
                land.land("", change_id, meta)
            }));
            hooks.change_now = Some(Arc::new(move |change_id| now.change_now("", change_id)));
            hooks.landing_stopped = Some(Arc::new(move |change_id| {
                stopped.landing_stopped("", change_id)
            }));
            hooks.review_again = Some(Arc::new(move |heal, change_id| {
                review.review_again("", heal, change_id)
            }));
            hooks.heal_run_alive = Some(Arc::new(move |heal_id| alive.heal_run_alive("", heal_id)));
            hooks.heal_run_of = Some(Arc::new(move |heal_id| going.heal_run_of("", heal_id)));
        });
    }
}

fn heal_definition() -> Definition {
    let file = bongos_workflow::shipped::FILES
        .iter()
        .find(|file| file.path == "heal/workflow.toml")
        .unwrap();
    bongos_workflow_model::parse(file.contents).unwrap()
}

/// The shipped definition with `limits` applied as a start applies them: a limit only lowers.
fn limited(limits: &[PassLimit]) -> Definition {
    let mut definition = heal_definition();
    for limit in limits {
        let node = definition
            .nodes
            .iter_mut()
            .find(|node| node.name == limit.from)
            .unwrap();
        for route in &mut node.routes {
            if matches!(&route.to, Some(Target::One(to)) if *to == limit.to) {
                route.max_passes = Some(route.max_passes.unwrap_or(limit.max).min(limit.max));
            }
        }
    }
    definition
}

pub(crate) fn triage() -> Scripted {
    Scripted::ok(json!({
        "cause": CAUSE, "evidence": ["workflows/build/work.md"], "layer": "prompt",
        "action": "edit", "suspicions": []
    }))
}

pub(crate) fn fix(safe: bool, proposal: bool) -> Scripted {
    Scripted::ok(json!({
        "summary": "the prompt names `summary`", "files": ["workflows/build/work.md"],
        "compatibility_safe": if safe { "yes" } else { "no" },
        "compatibility_reason": "a prompt edit", "proposal": if proposal { "yes" } else { "no" },
        "notes_so_far": "", "suspicions": []
    }))
}

pub(crate) fn review(verdict: &str) -> Scripted {
    Scripted::ok(json!({ "verdict": verdict, "findings": [] }))
}

/// Drives a heal run to its end; every try gets a session id of its own.
pub(crate) fn drive(
    limits: &[PassLimit],
    scripts: Vec<(&str, Vec<Scripted>)>,
) -> (RunState, Vec<NodeKey>) {
    let mut runner = FakeRunner::new(limited(limits), Limits::default());
    for (node, script) in scripts {
        runner.script(node, script);
    }
    let mut state = runner.run();
    for finished in &mut state.finished {
        finished.session_id = Some(format!(
            "session-{}-{}",
            finished.key.node, finished.key.pass
        ));
    }
    (state, runner.started.clone())
}

const WORKFLOW: &str = "workflows/build/workflow.toml";
const DEFINITION: &str =
    "schema = 1\nname = \"build\"\n[nodes.work]\nkind = \"agent\"\nmax_turns = 10\n";

/// The check's project: master and the working copy's commit, and the tests' report.
struct Work {
    change: FileSet,
    tests: TestsReport,
}

impl Work {
    fn commit(&self) -> Result<CheckTrees, HealError> {
        Ok(CheckTrees {
            commit: "c1".into(),
            master: FileSet::new([
                (WORKFLOW, DEFINITION),
                ("workflows/build/work.md", "Write it."),
            ]),
            change: self.change.clone(),
        })
    }

    /// The shared engine fake, whose check methods answer through this work.
    fn engine(self: Arc<Self>) -> FakeEngine {
        let engine = FakeEngine::default();
        engine.hook(|hooks| {
            hooks.check_context = Some(Arc::new(|_, _| {
                Ok(CheckContext {
                    section: ProtectedSection::new(None).unwrap(),
                    healed: Some("build".into()),
                    routing_table: None,
                    shared: Vec::new(),
                })
            }));
            let commits = self.clone();
            hooks.commit_check = Some(Arc::new(move |_, _| commits.commit()));
            hooks.validate_copy = Some(Arc::new(|_, _| Vec::new()));
            hooks.check_tests = Some(Arc::new(move |_, _, _, _| self.tests.clone()));
        });
        engine
    }
}

/// What `heal-check` says of a prompt fix (or, with `protected`, of a fix that raises a cap).
pub(crate) fn check(protected: bool, tests: TestsReport) -> Scripted {
    let workflow = if protected {
        DEFINITION.replace("max_turns = 10", "max_turns = 50")
    } else {
        DEFINITION.to_string()
    };
    let work = Arc::new(Work {
        change: FileSet::new([
            (WORKFLOW, workflow.as_str()),
            ("workflows/build/work.md", "Write it as `summary`."),
        ]),
        tests,
    });
    let output = run_check(&work.engine(), HEAL_RUN, std::path::Path::new("/copy")).unwrap();
    Scripted::ok(output.to_result())
}

pub(crate) fn passing_tests() -> TestsReport {
    TestsReport::Cases(vec![bongos_supervision_model::heal_run::CaseReport {
        name: "greets".into(),
        verdict: bongos_supervision_model::heal_run::CaseVerdict::Passed,
        why: String::new(),
        refusals: vec!["merge".into()],
    }])
}

/// A started heal of a definition failure of run `r1`, past triage.
pub(crate) fn healing() -> (Fixture, String) {
    let fixture = Fixture::new();
    // These tests are of the landing: with `rerun` off a landed fix ends the heal. The rerun
    // that follows a landing is tested with it on.
    *fixture.bounds.rerun.lock().unwrap() = false;
    *fixture.landing.store.lock().unwrap() = Some(fixture.store.clone());
    *fixture.landing.files.lock().unwrap() = vec!["workflows/build/work.md".into()];
    fixture.run(
        "r1",
        RunFacts {
            failure_key: Some(KEY.into()),
            failure_class: Some(FailureClass::Definition),
            ..facts("build", "job1")
        },
    );
    let heal_id = fixture.started(fixture.offer(&alert(1, "halt", KEY, "r1", To::Healer)));
    let text = format!(
        "```json\n{{\"cause\": \"{CAUSE}\", \"evidence\": [], \"layer\": \"prompt\", \"action\": \"edit\", \"suspicions\": []}}\n```"
    );
    assert_eq!(
        fixture.coordinator.triage_done(&heal_id, HEAL_RUN, &text),
        Ok(Some(TriageOutcome::Fixing))
    );
    (fixture, heal_id)
}

pub(crate) fn ended(
    fixture: &Fixture,
    heal_id: &str,
    state: RunState,
    limits: Vec<PassLimit>,
) -> HealEnd {
    *fixture.landing.record.lock().unwrap() = Some(HealRunRecord {
        state,
        pass_limits: limits,
    });
    fixture
        .coordinator
        .heal_run_ended(heal_id, HEAL_RUN)
        .unwrap()
        .unwrap()
}

pub(crate) fn shipping(safe: bool) -> (RunState, Vec<NodeKey>) {
    drive(
        &pass_limits(2, 2, None),
        vec![
            ("triage", vec![triage()]),
            ("fix", vec![fix(safe, false)]),
            ("check", vec![check(false, passing_tests())]),
            ("review", vec![review("ship")]),
        ],
    )
}

/// A heal whose landing was requested.
pub(crate) fn requested(safe: bool) -> (Fixture, String) {
    let (fixture, heal_id) = healing();
    let (state, _) = shipping(safe);
    assert_eq!(
        ended(&fixture, &heal_id, state, pass_limits(2, 2, None)),
        HealEnd::Requested {
            change_id: CHANGE.into()
        }
    );
    (fixture, heal_id)
}

fn change_row(fixture: &Fixture) -> Option<HealChangeRow> {
    fixture
        .store
        .get(HEAL_NAMESPACE, &change_key(CHANGE))?
        .try_into()
        .ok()
}

fn review_row(fixture: &Fixture) -> Option<HealReviewRow> {
    fixture
        .store
        .get(HEAL_NAMESPACE, &review_key(CHANGE))?
        .try_into()
        .ok()
}

pub(crate) fn log_rows(fixture: &Fixture) -> Vec<HealLogRow> {
    fixture
        .store
        .scan(HEAL_NAMESPACE, LOG_PREFIX)
        .unwrap()
        .into_iter()
        .map(|(_, value)| HealLogRow::from_json(json_of(&value).unwrap()).unwrap())
        .collect()
}

pub(crate) fn told(fixture: &Fixture) -> Vec<String> {
    fixture.recorder.told.lock().unwrap().clone()
}

pub(crate) fn event(fixture: &Fixture, event: LandingEvent) -> HealEnd {
    fixture
        .coordinator
        .on_landing_event(CHANGE, &event)
        .unwrap()
        .unwrap()
}

#[test]
fn heal_fixes_a_broken_prompt_and_lands_it_as_the_healer_naming_key_and_run() {
    let (fixture, heal_id) = requested(false);

    let review = review_row(&fixture).expect("the review row");
    assert_eq!(review.heal_id, heal_id);
    assert_eq!(review.verdict, "ship");
    assert_eq!(review.round, 1);
    assert_eq!(review.reviewed_digest, DIGEST);
    assert_eq!(review.reviewer_session, "session-review-1");
    assert_eq!(review.fix_sessions, vec!["session-fix-1".to_string()]);
    assert!(!review.fix_sessions.contains(&review.reviewer_session));
    assert_eq!(change_row(&fixture).unwrap().kind, HealChangeKind::Fix);

    let lands = fixture.landing.lands.lock().unwrap().clone();
    assert_eq!(lands.len(), 1);
    let meta = &lands[0].1;
    assert_eq!(meta.author.kind(), AuthorKind::Healer);
    assert_eq!(meta.author.run.as_deref(), Some("r1"));
    assert_eq!(meta.subject, format!("Heal build: {CAUSE}"));
    assert!(meta.body.contains(KEY) && meta.body.contains("Failed run: r1"));
    assert_eq!(meta.compatibility, None, "the fix said not safe");
    assert_eq!(
        *fixture.landing.review_row_at_land.lock().unwrap(),
        vec![true]
    );

    assert_eq!(
        event(
            &fixture,
            LandingEvent::Landed {
                commit: "abc".into()
            }
        ),
        HealEnd::Landed {
            commit: "abc".into()
        }
    );
    assert_eq!(fixture.coordinator.active_heal("build").unwrap(), None);
    let rows = log_rows(&fixture);
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].outcome, "landed");
    assert_eq!(rows[0].commit.as_deref(), Some("abc"));
    assert_eq!(rows[0].cause, CAUSE);
    assert!(!told(&fixture).iter().any(|line| line.contains("r1")));
}

#[test]
fn heal_with_no_person_lands_and_a_protected_fix_stays_a_proposal() {
    // Unattended: the bounds are capped and the whole path runs with nobody there.
    let limits = pass_limits(2, 2, Some(2));
    let (fixture, heal_id) = healing();
    let (state, _) = drive(
        &limits,
        vec![
            ("triage", vec![triage()]),
            ("fix", vec![fix(false, false)]),
            ("check", vec![check(false, passing_tests())]),
            ("review", vec![review("ship")]),
        ],
    );
    ended(&fixture, &heal_id, state, limits.clone());
    assert_eq!(
        event(
            &fixture,
            LandingEvent::Landed {
                commit: "c2".into()
            }
        ),
        HealEnd::Landed {
            commit: "c2".into()
        }
    );

    let (fixture, heal_id) = healing();
    let (state, started) = drive(
        &limits,
        vec![
            ("triage", vec![triage()]),
            ("fix", vec![fix(false, false)]),
            ("check", vec![check(true, passing_tests())]),
        ],
    );
    assert!(
        !started.iter().any(|key| key.node.starts_with("review")),
        "a protected change is never reviewed"
    );
    let end = ended(&fixture, &heal_id, state, limits);
    let HealEnd::Proposal { why, change_id } = end else {
        panic!("{end:?}");
    };
    assert!(why.contains("max_turns"), "{why}");
    assert_eq!(change_id.as_deref(), Some(CHANGE));
    assert_eq!(change_row(&fixture).unwrap().kind, HealChangeKind::Proposal);
    assert_eq!(review_row(&fixture), None);
    assert_eq!(
        fixture.landing.lands.lock().unwrap().len(),
        1,
        "waits for a person"
    );
    // The failed run is left failed: nothing retried, revised or cancelled on it.
    assert!(!told(&fixture).iter().any(|line| line.contains("r1")));
    assert_eq!(fixture.coordinator.active_heal("build").unwrap(), None);
}

#[test]
fn heal_review_rounds_used_up_escalate_and_nothing_lands() {
    let (fixture, heal_id) = healing();
    let limits = pass_limits(3, 2, None);
    let (state, _) = drive(
        &limits,
        vec![
            ("triage", vec![triage()]),
            ("fix", vec![fix(false, false)]),
            ("check", vec![check(false, passing_tests())]),
            ("review", vec![review("fix_first")]),
        ],
    );
    let end = ended(&fixture, &heal_id, state, limits);
    assert_eq!(
        end,
        HealEnd::Escalated {
            why: REVIEW_ROUNDS_USED_UP.into(),
            change_id: Some(CHANGE.into())
        }
    );
    assert_eq!(review_row(&fixture), None);
    assert_eq!(change_row(&fixture).unwrap().kind, HealChangeKind::Proposal);
    assert_eq!(log_rows(&fixture)[0].outcome, REVIEW_ROUNDS_USED_UP);

    // The fix loop reads the same way.
    let (fixture, heal_id) = healing();
    let limits = pass_limits(2, 2, None);
    let failing = Scripted::ok(
        CheckOutput {
            verdict: bongos_supervision_model::heal_run::CheckVerdict::Fail,
            untested: false,
            raise_review: false,
            problems: vec!["test greets failed".into()],
            refusals: Vec::new(),
        }
        .to_result(),
    );
    let (state, _) = drive(
        &limits,
        vec![
            ("triage", vec![triage()]),
            ("fix", vec![fix(false, false)]),
            ("check", vec![failing]),
        ],
    );
    let HealEnd::Escalated { why, .. } = ended(&fixture, &heal_id, state, limits) else {
        panic!()
    };
    assert_eq!(why, FIX_ROUNDS_USED_UP);
    assert!(
        fixture
            .landing
            .review_row_at_land
            .lock()
            .unwrap()
            .iter()
            .all(|row| !row)
    );
}

#[test]
fn heal_unattended_with_three_review_rounds_escalates_before_the_stop_list_blocks_it() {
    let rules = bongos_workflow::reports::UnattendedRules {
        max_fix_rounds: 2,
        ..Default::default()
    };
    let scripts = || {
        vec![
            ("triage", vec![triage()]),
            ("fix", vec![fix(false, false)]),
            ("check", vec![check(false, passing_tests())]),
            ("review", vec![review("fix_first")]),
        ]
    };
    // Unattended, `review.rounds = 3` is lowered to `unattended.max_fix_rounds`.
    let limits = pass_limits(3, 3, Some(rules.max_fix_rounds));
    let (state, started) = drive(&limits, scripts());
    let definition = limited(&limits);
    for key in &started {
        assert_eq!(
            bongos_workflow::reports::fix_round_stop(&definition, &state, key, &rules),
            None,
            "{key:?} would be stopped"
        );
    }
    let (fixture, heal_id) = healing();
    let HealEnd::Escalated { why, .. } = ended(&fixture, &heal_id, state, limits) else {
        panic!()
    };
    assert_eq!(why, REVIEW_ROUNDS_USED_UP);

    // Without the cap the third fix round starts, and the stop list would block it there.
    let uncapped = pass_limits(3, 3, None);
    let (state, started) = drive(&uncapped, scripts());
    let definition = limited(&uncapped);
    assert!(started.iter().any(|key| {
        bongos_workflow::reports::fix_round_stop(&definition, &state, key, &rules).is_some()
    }));
}

#[test]
fn heal_untested_change_is_reviewed_one_tier_higher() {
    let limits = pass_limits(2, 2, None);
    let (state, started) = drive(
        &limits,
        vec![
            ("triage", vec![triage()]),
            ("fix", vec![fix(false, false)]),
            ("check", vec![check(false, TestsReport::Untested)]),
            ("review_raised", vec![review("ship")]),
        ],
    );
    assert!(started.iter().any(|key| key.node == "review_raised"));
    assert!(!started.iter().any(|key| key.node == "review"));
    let (fixture, heal_id) = healing();
    assert_eq!(
        ended(&fixture, &heal_id, state, limits),
        HealEnd::Requested {
            change_id: CHANGE.into()
        }
    );
    assert_eq!(
        review_row(&fixture).unwrap().reviewer_session,
        "session-review_raised-1"
    );
    event(&fixture, LandingEvent::Landed { commit: "c".into() });
    assert!(log_rows(&fixture)[0].untested);
}

#[test]
fn heal_permission_denial_is_quoted_unchanged_and_nothing_is_loosened() {
    const DENIAL: &str = "Refused by workflow policy `healer-protected`: caps are in the protected section; file a proposal instead";
    let (fixture, heal_id) = healing();
    fixture.landing.files.lock().unwrap().clear();
    let limits = pass_limits(2, 2, None);
    let (mut state, _) = drive(
        &limits,
        vec![
            ("triage", vec![triage()]),
            ("fix", vec![Scripted::Fail(FailureReason::PermissionDenied)]),
        ],
    );
    // The replayed failure carries the denial as the runner recorded it.
    state.ended = Some((
        EndState::Failed,
        Some(Failure::new(
            FailureReason::PermissionDenied,
            Some(NodeKey::new("fix", 1)),
            DENIAL,
        )),
    ));
    let end = ended(&fixture, &heal_id, state, limits);
    let expected = format!("{PERMISSION_DENIED}: {DENIAL}");
    assert_eq!(
        end,
        HealEnd::Escalated {
            why: expected.clone(),
            change_id: None
        }
    );
    assert_eq!(log_rows(&fixture)[0].outcome, expected);
    assert!(fixture.landing.lands.lock().unwrap().is_empty());
    assert_eq!(change_row(&fixture), None);
    assert!(!told(&fixture).iter().any(|line| line.starts_with("retry")));
}

#[test]
fn heal_never_safe_change_marked_safe_is_landed_again_without_the_mark() {
    let (fixture, _) = requested(true);
    let mark = fixture.landing.lands.lock().unwrap()[0]
        .1
        .compatibility
        .clone();
    assert_eq!(mark.map(|mark| mark.safe), Some(true));

    let refused = LandingEvent::Refused {
        reasons: vec![
            "compatibility-mark: this change touches state/queue.toml (shared by every lane)"
                .into(),
        ],
    };
    assert_eq!(
        event(&fixture, refused),
        HealEnd::RequestedWithoutMark {
            change_id: CHANGE.into()
        }
    );
    let lands = fixture.landing.lands.lock().unwrap().clone();
    assert_eq!(lands.len(), 2);
    assert_eq!(lands[1].1.compatibility, None);
    let active = fixture.coordinator.active_heal("build").unwrap().unwrap();
    let landing = active.landing.unwrap();
    assert!(landing.mark_dropped);
    assert!(
        landing
            .decisions
            .iter()
            .any(|d| d.contains("without the mark"))
    );

    assert_eq!(
        event(&fixture, LandingEvent::Landed { commit: "d".into() }),
        HealEnd::Landed { commit: "d".into() }
    );
}

#[test]
fn heal_refusal_of_another_check_naming_the_mark_keeps_the_mark() {
    let (fixture, _) = requested(true);
    let end = event(
        &fixture,
        LandingEvent::Refused {
            reasons: vec![
                "checks: the compatibility-mark check passed but the build failed".into(),
            ],
        },
    );
    assert!(matches!(&end, HealEnd::Escalated { .. }), "{end:?}");
    let landing = fixture
        .coordinator
        .active_heal("build")
        .unwrap()
        .and_then(|active| active.landing);
    assert!(!landing.is_some_and(|landing| landing.mark_dropped));
}

#[test]
fn heal_other_refusal_escalates_and_leaves_a_proposal() {
    let (fixture, _) = requested(false);
    let end = event(
        &fixture,
        LandingEvent::Refused {
            reasons: vec!["checks: the build failed".into()],
        },
    );
    assert!(
        matches!(&end, HealEnd::Escalated { why, change_id: Some(_) } if why.contains("the build failed")),
        "{end:?}"
    );
    assert_eq!(change_row(&fixture).unwrap().kind, HealChangeKind::Proposal);
    assert_eq!(
        fixture.landing.lands.lock().unwrap().len(),
        2,
        "the proposal's landing is requested and waits for a person"
    );
    assert!(
        inbox_bodies(&fixture)
            .last()
            .unwrap()
            .contains("waits for your approval")
    );
}

#[test]
fn heal_landing_ended_marks_a_proposal_abandons_the_copy_and_tells_the_person() {
    let (fixture, heal_id) = requested(false);
    let end = event(
        &fixture,
        LandingEvent::Ended {
            reason: "abandoned by a person".into(),
        },
    );
    assert_eq!(
        end,
        HealEnd::Escalated {
            why: "escalated: landing ended: abandoned by a person".into(),
            change_id: Some(CHANGE.into())
        }
    );
    assert_eq!(change_row(&fixture).unwrap().kind, HealChangeKind::Proposal);
    assert!(told(&fixture).contains(&format!("abandon {heal_id}")));
    assert!(
        inbox_bodies(&fixture)
            .last()
            .unwrap()
            .contains("working copy was abandoned")
    );
    assert_eq!(fixture.coordinator.active_heal("build").unwrap(), None);
}

#[test]
fn heal_conflict_keeps_the_working_copy_as_a_proposal() {
    let (fixture, heal_id) = requested(false);
    let end = event(
        &fixture,
        LandingEvent::Conflict {
            files: vec!["workflows/build/work.md".into()],
        },
    );
    assert_eq!(
        end,
        HealEnd::Escalated {
            why: "escalated: the change conflicts in workflows/build/work.md".into(),
            change_id: Some(CHANGE.into())
        }
    );
    assert_eq!(change_row(&fixture).unwrap().kind, HealChangeKind::Proposal);
    assert!(!told(&fixture).contains(&format!("abandon {heal_id}")));
    assert_eq!(fixture.landing.lands.lock().unwrap().len(), 2);
}

#[test]
fn heal_waiting_gets_a_new_review_only_while_review_rounds_remain() {
    let (fixture, heal_id) = requested(false);
    let waiting = LandingEvent::Waiting {
        reason: bongos_project_repo::LandingWait::relayed("the digest no longer matches".into()),
        approvals: 0,
    };
    assert_eq!(
        event(&fixture, waiting.clone()),
        HealEnd::Reviewing {
            change_id: CHANGE.into()
        }
    );
    // The same event again is not decided twice.
    assert_eq!(event(&fixture, waiting.clone()), HealEnd::Unchanged);
    assert_eq!(
        *fixture.landing.reviews.lock().unwrap(),
        vec![format!("{heal_id} {CHANGE}")]
    );

    // The review of the rebased change said ship in a session of its own.
    let (mut state, _) = shipping(false);
    for finished in &mut state.finished {
        if finished.key.node == "review" {
            finished.session_id = Some("session-rereview".into());
        }
    }
    assert_eq!(
        ended(&fixture, &heal_id, state, pass_limits(2, 2, None)),
        HealEnd::Requested {
            change_id: CHANGE.into()
        }
    );
    let review = review_row(&fixture).unwrap();
    assert_eq!(
        (review.round, review.reviewer_session.as_str()),
        (2, "session-rereview")
    );

    // Both review rounds are used: the change stays a proposal for a person.
    let end = event(&fixture, waiting);
    assert!(
        matches!(
            &end,
            HealEnd::Proposal {
                change_id: Some(_),
                ..
            }
        ),
        "{end:?}"
    );
    assert_eq!(change_row(&fixture).unwrap().kind, HealChangeKind::Proposal);
    assert_eq!(fixture.landing.reviews.lock().unwrap().len(), 1);
    // The first request, the request after the second review, and the proposal's.
    assert_eq!(fixture.landing.lands.lock().unwrap().len(), 3);
}

#[test]
fn heal_restart_resumes_from_the_row_and_the_change_state() {
    let (fixture, _) = requested(false);
    assert!(fixture.coordinator.resume_landings().unwrap().is_empty());
    *fixture.landing.now.lock().unwrap() = Some(ChangeNow::Landed { commit: "e".into() });
    let ends = fixture.coordinator.resume_landings().unwrap();
    assert_eq!(ends.len(), 1);
    assert_eq!(ends[0].1, HealEnd::Landed { commit: "e".into() });
    assert_eq!(fixture.coordinator.active_heal("build").unwrap(), None);
}

fn inbox_bodies(fixture: &Fixture) -> Vec<String> {
    fixture
        .recorder
        .inbox
        .lock()
        .unwrap()
        .iter()
        .map(|item| item.body.clone())
        .collect()
}

/// Puts the heal's row back as it was after its last write but one: the crash came before the
/// step that the last write recorded. The steps landing saw are forgotten with it.
fn crash_before_landing_accepted(fixture: &Fixture) {
    let mut active = fixture.coordinator.active_heal("build").unwrap().unwrap();
    let mut landing = active.landing.clone().unwrap();
    assert!(landing.land_requested);
    landing.land_requested = false;
    active.landing = Some(landing);
    fixture
        .store
        .commit(&[HealOp::put_heal(active_key("build"), active.to_json())])
        .unwrap();
    fixture.landing.lands.lock().unwrap().pop();
}

fn resumed(fixture: &Fixture) -> Vec<HealEnd> {
    fixture
        .coordinator
        .resume_landings()
        .unwrap()
        .into_iter()
        .map(|(_, end)| end)
        .collect()
}

#[test]
fn heal_restart_between_the_rows_and_the_landing_request_requests_it_once() {
    let (fixture, _) = requested(true);
    crash_before_landing_accepted(&fixture);
    assert!(fixture.landing.lands.lock().unwrap().is_empty());
    *fixture.landing.now.lock().unwrap() = Some(ChangeNow::Open);

    assert_eq!(
        resumed(&fixture),
        vec![HealEnd::Requested {
            change_id: CHANGE.into()
        }]
    );
    let lands = fixture.landing.lands.lock().unwrap().clone();
    assert_eq!(lands.len(), 1);
    assert_eq!(
        lands[0].1.compatibility.as_ref().map(|mark| mark.safe),
        Some(true),
        "the mark the fix gave"
    );
    assert_eq!(lands[0].1.subject, format!("Heal build: {CAUSE}"));
    let landing = fixture
        .coordinator
        .active_heal("build")
        .unwrap()
        .unwrap()
        .landing
        .unwrap();
    assert!(landing.land_requested);
    assert!(
        landing
            .decisions
            .iter()
            .any(|d| d == "restart: landing requested")
    );

    // Decided once: another restart asks nothing.
    assert!(resumed(&fixture).is_empty());
    assert_eq!(fixture.landing.lands.lock().unwrap().len(), 1);
}

#[test]
fn heal_restart_after_the_mark_was_dropped_requests_landing_without_it() {
    let (fixture, _) = requested(true);
    let refused = LandingEvent::Refused {
        reasons: vec!["compatibility-mark: this change touches state/queue.toml".into()],
    };
    assert_eq!(
        event(&fixture, refused),
        HealEnd::RequestedWithoutMark {
            change_id: CHANGE.into()
        }
    );
    crash_before_landing_accepted(&fixture);
    assert_eq!(fixture.landing.lands.lock().unwrap().len(), 1);
    *fixture.landing.now.lock().unwrap() = Some(ChangeNow::Requested);

    assert_eq!(
        resumed(&fixture),
        vec![HealEnd::RequestedWithoutMark {
            change_id: CHANGE.into()
        }]
    );
    let lands = fixture.landing.lands.lock().unwrap().clone();
    assert_eq!(lands.len(), 2);
    assert_eq!(lands[1].1.compatibility, None);
    assert!(resumed(&fixture).is_empty());
    assert_eq!(fixture.landing.lands.lock().unwrap().len(), 2);
}

#[test]
fn heal_restart_while_reviewing_with_no_run_going_reviews_again_once() {
    let (fixture, heal_id) = requested(false);
    let waiting = LandingEvent::Waiting {
        reason: bongos_project_repo::LandingWait::relayed("the digest no longer matches".into()),
        approvals: 0,
    };
    assert_eq!(
        event(&fixture, waiting),
        HealEnd::Reviewing {
            change_id: CHANGE.into()
        }
    );
    // The crash came after `reviewing` was recorded and before the review run started.
    fixture.landing.reviews.lock().unwrap().clear();
    *fixture.landing.alive.lock().unwrap() = false;
    *fixture.landing.now.lock().unwrap() = Some(ChangeNow::Requested);

    assert_eq!(
        resumed(&fixture),
        vec![HealEnd::Reviewing {
            change_id: CHANGE.into()
        }]
    );
    assert_eq!(
        *fixture.landing.reviews.lock().unwrap(),
        vec![format!("{heal_id} {CHANGE}")]
    );
    let landing = fixture
        .coordinator
        .active_heal("build")
        .unwrap()
        .unwrap()
        .landing
        .unwrap();
    assert_eq!(landing.review_rounds, 2, "the round is not counted twice");
    // The review run is going: another restart starts none.
    assert!(resumed(&fixture).is_empty());
    assert_eq!(fixture.landing.reviews.lock().unwrap().len(), 1);
    assert_eq!(fixture.landing.lands.lock().unwrap().len(), 1);
}

#[test]
fn heal_review_in_a_fix_session_never_lands() {
    let (fixture, heal_id) = healing();
    let (mut state, _) = shipping(false);
    for finished in &mut state.finished {
        if finished.key.node == "review" {
            finished.session_id = Some("session-fix-1".into());
        }
    }
    let end = ended(&fixture, &heal_id, state, pass_limits(2, 2, None));
    assert!(matches!(&end, HealEnd::Escalated { .. }), "{end:?}");
    assert_eq!(review_row(&fixture), None);
    assert_eq!(change_row(&fixture).unwrap().kind, HealChangeKind::Proposal);
}

#[test]
fn unwired_landing_errors_keep_their_text() {
    use crate::core::ports::ProjectPort as _;

    let project = FakeProject::default();
    let text = |error: HealError| error.to_string();
    assert_eq!(
        text(project.heal_run("p", "r1").unwrap_err()),
        "the state of heal run r1 cannot be read"
    );
    assert_eq!(
        text(project.heal_change("p", "h1").unwrap_err()),
        "the change of h1 cannot be read"
    );
    project.refuse("land", || HealError::LandingUnavailable {
        change: "c1".into(),
    });
    assert_eq!(
        text(
            project
                .land(
                    "p",
                    "c1",
                    ChangeMeta::new("s".to_string(), bongos_work_model::Author::healer("healer"))
                )
                .unwrap_err()
        ),
        "landing c1 is not available"
    );
}
