//! What a heal learns: its notes filed at every end, the fresh healer generation, the hand-off
//! past the context limit, the recurrence of a key. Fakes of the working copies, landing and the
//! notes on master; an injected clock; no process.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use bongos_project_repo::LandingEvent;
use bongos_project_repo_model::ChangeMeta;
use bongos_supervision_model::bounds::DEFAULT_RECURRENCE_DAYS;
use bongos_supervision_model::brief::RECURRING_ASK;
use bongos_supervision_model::heal::{
    ActiveHeal, HealLine, HealLogRow, KeptCopy, kept_key, line_key, log_key,
};
use bongos_supervision_model::notes::{NotesEntry, append, parse, render};
use bongos_supervision_model::watchers::To;
use bongos_work_model::{Author, AuthorKind};
use bongos_workflow_model::FailureClass;
use bongos_workflow_model::Tokens;
use bongos_workflow_model::fake::Scripted;
use serde_json::json;
use tempfile::TempDir;

use crate::core::heal_error::HealError;
use crate::core::heal_store::{HEAL_NAMESPACE, HealOp, HealStore};
use crate::heal::heal_coordinator::CoordinatorSeams;
use crate::heal::heal_coordinator_tests::{Fixture, NOW, PROJECT, alert, facts};
use crate::heal::heal_handoff::{HANDOFF_FILE, TryEnd};
use crate::heal::heal_landing::{ChangeNow, HealChange, HealEnd, HealLandingSeam, HealRunRecord};
use crate::heal::heal_landing_tests::{
    CAUSE, CHANGE, HEAL_RUN, KEY, check, drive, ended, event, fix, healing, log_rows,
    passing_tests, review, triage,
};
use crate::heal::heal_rows::{HealChangeKind, HealChangeRow, change_key};
use crate::heal::heal_seams::RunFacts;
use crate::heal::heal_starter::pass_limits;
use crate::heal::heal_starter_tests::{Fakes, TABLE, heal};
use crate::test_support::FakeProject;

pub(crate) const NOTES_PATH: &str = "healing/build.md";
const DAY: i64 = 86_400_000;

/// Master's copy of the notes, and what was attached to failed runs.
#[derive(Default)]
pub(crate) struct Learning {
    pub(crate) master: Mutex<Option<String>>,
    pub(crate) attached: Mutex<Vec<(String, String)>>,
}

impl Learning {
    fn master_notes(&self, path: &str) -> Result<Option<String>, HealError> {
        assert_eq!(path, NOTES_PATH);
        Ok(self.master.lock().unwrap().clone())
    }

    fn attach_to_failure(&self, run: &str, text: &str) -> Result<(), HealError> {
        self.attached
            .lock()
            .unwrap()
            .push((run.to_string(), text.to_string()));
        Ok(())
    }

    /// Answers the notes on master and the attached notes of `project`.
    pub(crate) fn hook_into(self: &Arc<Self>, project: &FakeProject) {
        let (notes, attaches) = (self.clone(), self.clone());
        project.hook(|hooks| {
            hooks.master_notes = Some(Arc::new(move |path| notes.master_notes(path)));
            hooks.attach_to_failure = Some(Arc::new(move |run, text| {
                attaches.attach_to_failure(run, text)
            }));
        });
    }
}

/// Working copies under a unique temp dir; the files put into a heal run's files.
struct Copies {
    root: PathBuf,
    files: Mutex<Vec<(String, String, String)>>,
}

impl Copies {
    fn create(&self, name: &str) -> Result<PathBuf, HealError> {
        let path = self.root.join(name);
        std::fs::create_dir_all(&path)?;
        Ok(path)
    }

    fn put_run_file(&self, name: &str, file: &str, text: &str) -> Result<(), HealError> {
        self.files
            .lock()
            .unwrap()
            .push((name.into(), file.into(), text.into()));
        Ok(())
    }

    /// Answers the working copies of `project` in place of the fixture's recorder.
    fn hook_into(self: &Arc<Self>, project: &FakeProject) {
        let (creates, puts) = (self.clone(), self.clone());
        project.hook(|hooks| {
            hooks.create_copy = Some(Arc::new(move |name, _: &Author| creates.create(name)));
            hooks.abandon_copy = Some(Arc::new(|_| Ok(())));
            hooks.put_run_file = Some(Arc::new(move |name, file, text| {
                puts.put_run_file(name, file, text)
            }));
        });
    }
}

/// The landing seam of the fix tests, plus a notes change per notes working copy: landing it
/// puts the file on master (what the landed change does), unless a test makes it fail.
pub(crate) struct Landing {
    pub(crate) inner: Arc<crate::heal::heal_landing_tests::FakeLanding>,
    pub(crate) root: PathBuf,
    pub(crate) learning: Arc<Learning>,
    pub(crate) notes_lands: Mutex<Vec<(String, ChangeMeta)>>,
    pub(crate) fail: Mutex<Option<String>>,
}

pub(crate) const NOTES_CHANGE: &str = "notes-";

impl HealLandingSeam for Landing {
    fn run(&self, project: &str, heal_run: &str) -> Result<HealRunRecord, HealError> {
        self.inner.run(project, heal_run)
    }

    fn change(&self, project: &str, heal_id: &str) -> Result<HealChange, HealError> {
        if heal_id.contains("-notes") {
            return Ok(HealChange {
                change_id: format!("{NOTES_CHANGE}{heal_id}"),
                files: vec![NOTES_PATH.into()],
                digest: String::new(),
            });
        }
        self.inner.change(project, heal_id)
    }

    fn land(&self, project: &str, change_id: &str, meta: ChangeMeta) -> Result<(), HealError> {
        let Some(name) = change_id.strip_prefix(NOTES_CHANGE) else {
            return self.inner.land(project, change_id, meta);
        };
        if let Some(error) = self.fail.lock().unwrap().clone() {
            return Err(HealError::Failed(anyhow::anyhow!(error)));
        }
        let file = self.root.join(name).join("definitions").join(NOTES_PATH);
        *self.learning.master.lock().unwrap() = Some(std::fs::read_to_string(file).unwrap());
        self.notes_lands
            .lock()
            .unwrap()
            .push((change_id.to_string(), meta));
        Ok(())
    }

    fn change_now(&self, project: &str, change_id: &str) -> Option<ChangeNow> {
        self.inner.change_now(project, change_id)
    }

    fn landing_stopped(&self, project: &str, change_id: &str) -> bool {
        self.inner.landing_stopped(project, change_id)
    }

    fn review_again(
        &self,
        project: &str,
        heal: &ActiveHeal,
        change_id: &str,
    ) -> Result<(), HealError> {
        self.inner.review_again(project, heal, change_id)
    }

    fn heal_run_alive(&self, project: &str, heal_id: &str) -> bool {
        self.inner.heal_run_alive(project, heal_id)
    }

    fn heal_run_of(&self, project: &str, heal_id: &str) -> Option<String> {
        self.inner.heal_run_of(project, heal_id)
    }
}

/// A fixture whose coordinator files learnings.
struct Armed {
    fixture: Fixture,
    landing: Arc<Landing>,
    learning: Arc<Learning>,
    copies: Arc<Copies>,
    _root: TempDir,
}

fn arm(mut fixture: Fixture) -> Armed {
    let root = TempDir::new().unwrap();
    let learning = Arc::new(Learning::default());
    let copies = Arc::new(Copies {
        root: root.path().to_path_buf(),
        files: Mutex::new(Vec::new()),
    });
    let landing = Arc::new(Landing {
        inner: fixture.landing.clone(),
        root: root.path().to_path_buf(),
        learning: learning.clone(),
        notes_lands: Mutex::new(Vec::new()),
        fail: Mutex::new(None),
    });
    copies.hook_into(&fixture.project);
    learning.hook_into(&fixture.project);
    fixture.coordinator = fixture
        .coordinator_over(CoordinatorSeams {
            landing: landing.clone(),
            ..fixture.seams()
        })
        .with_learning();
    Armed {
        fixture,
        landing,
        learning,
        copies,
        _root: root,
    }
}

impl Armed {
    fn line(&self) -> HealLine {
        let json = self
            .fixture
            .store
            .json(HEAL_NAMESPACE, &line_key("build"))
            .expect("the healer line");
        HealLine::from_json(&json).unwrap()
    }

    fn master(&self) -> String {
        self.learning
            .master
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_default()
    }

    fn advance(&self, millis: i64) {
        *self.fixture.now.lock().unwrap() += millis;
    }
}

fn summary(text: &str) -> Scripted {
    Scripted::ok(json!({
        "summary": text, "files": ["workflows/build/work.md"], "compatibility_safe": "no",
        "compatibility_reason": "a prompt edit", "proposal": "no", "notes_so_far": "",
        "suspicions": []
    }))
}

/// The broken-prompt heal of the landing tests, with a failed first round: the review sent the
/// first fix back, the second one shipped. Landing it ends the heal.
fn landed_heal() -> Armed {
    let (fixture, heal_id) = healing();
    let armed = arm(fixture);
    let limits = pass_limits(2, 2, None);
    let sent_back =
        Scripted::ok(json!({ "verdict": "fix_first", "findings": ["`title` is missing"] }));
    let (state, _) = drive(
        &limits,
        vec![
            ("triage", vec![triage()]),
            (
                "fix",
                vec![
                    fix(false, false),
                    summary("the prompt names `summary` and `title`"),
                ],
            ),
            (
                "check",
                vec![check(false, passing_tests()), check(false, passing_tests())],
            ),
            ("review", vec![sent_back, review("ship")]),
        ],
    );
    assert_eq!(
        ended(&armed.fixture, &heal_id, state, limits),
        HealEnd::Requested {
            change_id: CHANGE.into()
        }
    );
    armed
}

fn landed(armed: &Armed) -> HealEnd {
    event(
        &armed.fixture,
        LandingEvent::Landed {
            commit: "abc".into(),
        },
    )
}

fn usage(prompt: u64) -> String {
    format!(
        r#"{{"type":"assistant","message":{{"usage":{{"input_tokens":{prompt},"cache_read_input_tokens":0,"cache_creation_input_tokens":0}}}}}}"#
    )
}

fn old_entry(n: u32) -> NotesEntry {
    NotesEntry {
        date: format!("2026-01-0{n}"),
        heal_id: format!("old-{n}"),
        key: format!("old:key-{n}"),
        outcome: "healed".into(),
        seen: format!("old cause {n}"),
        ..NotesEntry::default()
    }
}

#[test]
fn heal_of_a_broken_prompt_files_notes_and_the_healer_starts_a_fresh_generation() {
    let armed = landed_heal();
    let before = armed.line();
    let count = armed.fixture.store.count("job1");
    armed.advance(5_000);

    assert_eq!(
        landed(&armed),
        HealEnd::Landed {
            commit: "abc".into()
        }
    );

    let notes = armed.master();
    assert!(notes.contains("# Healing notes: build"), "{notes}");
    assert!(notes.contains(&format!("key `{KEY}`, landed")), "{notes}");
    assert!(notes.contains(&format!("- Seen: {CAUSE}")), "{notes}");
    assert!(
        notes.contains(
            "- Tried: round 1 the prompt names `summary` (review: `title` is missing); round 2 the prompt names `summary` and `title`"
        ),
        "{notes}"
    );
    assert!(
        notes.contains("- Worked: the prompt names `summary` and `title`"),
        "{notes}"
    );
    assert!(
        notes.contains(&format!("- `{KEY}`: 1 time, runs r1")),
        "{notes}"
    );

    // The notes were landed as a `Notes` change of the healer in a copy of their own.
    let lands = armed.landing.notes_lands.lock().unwrap().clone();
    assert_eq!(lands.len(), 1);
    assert_eq!(lands[0].1.author.kind(), AuthorKind::Healer);
    let row: HealChangeRow = armed
        .fixture
        .store
        .get(HEAL_NAMESPACE, &change_key(&lands[0].0))
        .unwrap()
        .try_into()
        .unwrap();
    assert_eq!(row.kind, HealChangeKind::Notes);
    assert_eq!(row.notes_path, NOTES_PATH);
    assert_eq!(row.heal_id, "heal-1");

    // The healer line: one generation up, assigned now, no context; key and count rows unchanged.
    let after = armed.line();
    assert_eq!(after.generation, before.generation + 1);
    assert_eq!(after.assigned_at, NOW + 5_000);
    assert_eq!(after.context_peak, 0);
    assert_eq!(after.notes_lines as usize, notes.lines().count());
    assert_eq!(armed.fixture.store.count("job1"), count);
}

#[test]
fn heal_hands_off_past_the_context_limit_and_counts_once() {
    let (fixture, heal_id) = healing();
    let armed = arm(fixture);
    let start = armed.line();
    let count = armed.fixture.store.count("job1");
    let try_end = |prompt: u64, context: Option<u64>, continues: bool| TryEnd {
        node: "fix".into(),
        stream: vec!["not json".into(), usage(prompt)],
        context_tokens: context,
        notes_so_far: Some("tried the `summary` field; `title` still missing".into()),
        summary: "a summary".into(),
        continues,
        ..TryEnd::default()
    };
    let coordinator = &armed.fixture.coordinator;

    // Under the limit: nothing is handed off, the line records the peak.
    assert_eq!(
        coordinator
            .agent_try_ended(&heal_id, &try_end(100_000, Some(200_000), true))
            .unwrap(),
        None
    );
    assert_eq!(armed.line().context_peak, 100_000);
    // Past the limit with no other agent step, or with no `context_tokens`: no hand-off.
    assert_eq!(
        coordinator
            .agent_try_ended(&heal_id, &try_end(150_000, Some(200_000), false))
            .unwrap(),
        None
    );
    assert_eq!(
        coordinator
            .agent_try_ended(&heal_id, &try_end(190_000, None, true))
            .unwrap(),
        None
    );
    assert_eq!(armed.line().context_peak, 190_000);
    assert_eq!(armed.line().generation, start.generation);
    assert!(armed.learning.master.lock().unwrap().is_none());

    armed.advance(1_000);
    let handoff = coordinator
        .agent_try_ended(&heal_id, &try_end(150_000, Some(200_000), true))
        .unwrap()
        .expect("a hand-off");
    assert_eq!(handoff.percent, 75);
    assert_eq!(handoff.generation, start.generation + 1);
    assert!(handoff.entry.contains("tried the `summary` field"));
    let line = armed.line();
    assert_eq!(
        (line.generation, line.context_peak),
        (start.generation + 1, 0)
    );
    assert_eq!(line.assigned_at, NOW + 1_000);
    // The interim entry is filed, and passed on to the next step.
    assert!(armed.master().contains("tried the `summary` field"));
    assert!(armed.master().contains("handed off"));
    let files = armed.copies.files.lock().unwrap().clone();
    assert_eq!(files.len(), 1);
    assert_eq!(
        (files[0].0.as_str(), files[0].1.as_str()),
        (heal_id.as_str(), HANDOFF_FILE)
    );
    assert!(files[0].2.contains("tried the `summary` field"));
    // The same heal goes on: its id, its count and its key rows are unchanged.
    let active = coordinator.active_heal("build").unwrap().unwrap();
    assert_eq!(active.heal_id, heal_id);
    assert_eq!(armed.fixture.store.count("job1"), count);

    // It ends once: one more generation, the same count.
    let limits = pass_limits(2, 2, None);
    let (state, _) = drive(
        &limits,
        vec![
            ("triage", vec![triage()]),
            ("fix", vec![fix(false, false)]),
            ("check", vec![check(false, passing_tests())]),
            ("review", vec![review("ship")]),
        ],
    );
    ended(&armed.fixture, &heal_id, state, limits);
    landed(&armed);
    assert_eq!(armed.line().generation, start.generation + 2);
    assert_eq!(armed.fixture.store.count("job1"), count);
}

#[test]
fn heal_hands_off_on_the_token_totals_when_the_stream_shows_no_turns() {
    let (fixture, heal_id) = healing();
    let armed = arm(fixture);
    let end = TryEnd {
        stream: vec!["{}".into()],
        tokens: Some(Tokens {
            input: 100_000,
            output: 50,
            cache_read: 40_000,
            cache_write: 0,
        }),
        context_tokens: Some(200_000),
        summary: "what the try did".into(),
        continues: true,
        ..TryEnd::default()
    };
    let handoff = armed
        .fixture
        .coordinator
        .agent_try_ended(&heal_id, &end)
        .unwrap()
        .expect("70 percent is past 60");
    assert_eq!(handoff.percent, 70);
    assert!(handoff.entry.contains("what the try did"));
}

#[test]
fn a_persons_landed_edit_is_in_the_next_brief_and_the_oldest_entries_are_compacted() {
    let (fixture, heal_id) = healing();
    let armed = arm(fixture);
    let mut notes = parse("", "build");
    for n in 1..=3 {
        notes = append(&notes, old_entry(n), &format!("r-old-{n}"), None);
    }
    let prefilled = render(&notes);
    // Room for the new entry only when the first old one moves to Lessons.
    *armed.fixture.bounds.notes_max_lines.lock().unwrap() =
        Some(prefilled.lines().count() as u32 + 3);
    *armed.learning.master.lock().unwrap() = Some(prefilled);
    let limits = pass_limits(2, 2, None);
    let (state, _) = drive(
        &limits,
        vec![
            ("triage", vec![triage()]),
            ("fix", vec![fix(false, false)]),
            ("check", vec![check(false, passing_tests())]),
            ("review", vec![review("ship")]),
        ],
    );
    ended(&armed.fixture, &heal_id, state, limits);
    landed(&armed);

    let text = armed.master();
    let filed = parse(&text, "build");
    assert!(
        filed.lessons.iter().any(|line| line.contains("old:key-1")),
        "{text}"
    );
    assert!(
        !text.contains("heal old-1,"),
        "the oldest entry moved: {text}"
    );
    assert!(
        text.contains("heal old-3,") && text.contains("heal heal-1,"),
        "{text}"
    );

    // A person edits the file and lands it; the next brief holds what is on master.
    let edited = format!("{text}- a person: never rename the summary field\n");
    *armed.learning.master.lock().unwrap() = Some(edited);
    let fakes = Fakes::new(Some(TABLE));
    fakes.brief(|input| input.notes = "a stale copy".into());
    armed.learning.hook_into(&fakes.project);
    let starter = fakes.starter().with_learning();
    let brief = starter.brief(PROJECT, &heal());
    assert!(
        brief.contains("a person: never rename the summary field"),
        "{brief}"
    );
    assert!(brief.contains("heal heal-1,"), "{brief}");
    assert!(!brief.contains("a stale copy"), "{brief}");
}

fn seeded_rows(fixture: &Fixture, rows: &[(&str, i64)]) {
    let ops: Vec<HealOp> = rows
        .iter()
        .enumerate()
        .map(|(n, (run, at))| {
            let row = HealLogRow {
                at: *at,
                run: (*run).into(),
                workflow: "build".into(),
                key: KEY.into(),
                action: "edit".into(),
                outcome: "healed".into(),
                ..HealLogRow::default()
            };
            HealOp::put_heal(log_key(n as u64 + 1), row.to_json())
        })
        .collect();
    fixture.store.commit(&ops).unwrap();
}

fn start_heal_of_r1(fixture: &Fixture) -> String {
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
    fixture.started(fixture.offer(&alert(1, "halt", KEY, "r1", To::Healer)))
}

fn triage_text() -> String {
    format!(
        "```json\n{{\"cause\": \"{CAUSE}\", \"evidence\": [], \"layer\": \"prompt\", \"action\": \"edit\", \"suspicions\": []}}\n```"
    )
}

#[test]
fn a_key_healed_in_three_runs_in_seven_days_is_recurring_and_yields_a_proposal() {
    let fixture = Fixture::new();
    seeded_rows(&fixture, &[("r-a", NOW - 2 * DAY), ("r-b", NOW - DAY)]);
    let heal_id = start_heal_of_r1(&fixture);
    let armed = arm(fixture);
    let active = armed
        .fixture
        .coordinator
        .active_heal("build")
        .unwrap()
        .unwrap();
    assert!(active.recurring);
    armed
        .fixture
        .coordinator
        .triage_done(&heal_id, HEAL_RUN, &triage_text())
        .unwrap();

    // Its brief says so and asks for a test case or a validation rule, not an edit.
    let fakes = Fakes::new(Some(TABLE));
    let brief = fakes.starter().brief(PROJECT, &active);
    assert!(brief.contains(RECURRING_ASK), "{brief}");

    let limits = pass_limits(2, 2, None);
    let (state, _) = drive(
        &limits,
        vec![
            ("triage", vec![triage()]),
            ("fix", vec![fix(false, false)]),
            ("check", vec![check(false, passing_tests())]),
            ("review", vec![review("ship")]),
        ],
    );
    let end = ended(&armed.fixture, &heal_id, state, limits);
    let HealEnd::Proposal { why, change_id } = end else {
        panic!("a recurring heal proposes: {end:?}");
    };
    assert!(why.contains("recurred"), "{why}");
    assert_eq!(change_id.as_deref(), Some(CHANGE));
    let row: HealChangeRow = armed
        .fixture
        .store
        .get(HEAL_NAMESPACE, &change_key(CHANGE))
        .unwrap()
        .try_into()
        .unwrap();
    assert_eq!(row.kind, HealChangeKind::Proposal);
    let logged = log_rows(&armed.fixture)
        .into_iter()
        .find(|row| row.run == "r1")
        .unwrap();
    assert!(logged.recurring);
    assert!(logged.text().contains("recurring"), "{}", logged.text());
    assert!(
        armed.master().contains("recurring proposal"),
        "{}",
        armed.master()
    );
}

#[test]
fn a_key_healed_in_two_runs_or_long_ago_is_not_recurring() {
    let fixture = Fixture::new();
    let old = NOW - (i64::from(DEFAULT_RECURRENCE_DAYS) + 1) * DAY;
    seeded_rows(
        &fixture,
        &[("r-a", old), ("r-b", NOW - DAY), ("r-b", NOW - 2 * DAY)],
    );
    start_heal_of_r1(&fixture);
    let active = fixture.coordinator.active_heal("build").unwrap().unwrap();
    assert!(!active.recurring, "two runs in the window, one long ago");
}

#[test]
fn a_proposals_notes_are_attached_to_the_failed_runs_detail() {
    let (fixture, heal_id) = healing();
    let armed = arm(fixture);
    let limits = pass_limits(2, 2, None);
    let (state, _) = drive(
        &limits,
        vec![
            ("triage", vec![triage()]),
            ("fix", vec![fix(false, false)]),
            ("check", vec![check(true, passing_tests())]),
        ],
    );
    let end = ended(&armed.fixture, &heal_id, state, limits);
    assert!(matches!(end, HealEnd::Proposal { .. }), "{end:?}");

    let attached = armed.learning.attached.lock().unwrap().clone();
    assert_eq!(attached.len(), 1);
    assert_eq!(attached[0].0, "r1");
    assert!(
        attached[0].1.contains(&format!("- Seen: {CAUSE}")),
        "{}",
        attached[0].1
    );
    assert!(
        attached[0].1.contains("- Did not work: proposal"),
        "{}",
        attached[0].1
    );
    assert!(armed.master().contains("heal heal-1, key"), "also filed");

    // A landed heal attaches nothing.
    let armed = landed_heal();
    landed(&armed);
    assert!(armed.learning.attached.lock().unwrap().is_empty());
}

#[test]
fn notes_that_cannot_be_landed_do_not_fail_the_heal_and_the_copy_is_listed() {
    let armed = landed_heal();
    let before = armed.line();
    *armed.landing.fail.lock().unwrap() = Some("landing is down".into());

    assert_eq!(
        landed(&armed),
        HealEnd::Landed {
            commit: "abc".into()
        }
    );
    assert_eq!(
        armed.fixture.coordinator.active_heal("build").unwrap(),
        None
    );
    assert_eq!(log_rows(&armed.fixture)[0].outcome, "landed");
    assert_eq!(armed.line().generation, before.generation + 1);
    assert!(armed.learning.master.lock().unwrap().is_none());
    let kept = KeptCopy::from_json(
        &armed
            .fixture
            .store
            .json(HEAL_NAMESPACE, &kept_key("heal-1-notes"))
            .expect("the working copy is listed"),
    )
    .unwrap();
    assert_eq!(kept.working_copy, "heal-1-notes");
    assert!(kept.why.contains("landing is down"), "{}", kept.why);
}

#[test]
fn a_refused_heal_files_its_notes_and_starts_a_fresh_generation_too() {
    let fixture = Fixture::new();
    let heal_id = start_heal_of_r1(&fixture);
    let armed = arm(fixture);
    let before = armed.line();
    let outcome = armed
        .fixture
        .coordinator
        .triage_done(&heal_id, HEAL_RUN, "no block at all")
        .unwrap();
    assert!(outcome.is_some());

    let notes = armed.master();
    assert!(notes.contains(&format!("key `{KEY}`, refused")), "{notes}");
    assert_eq!(armed.line().generation, before.generation + 1);
    assert_eq!(log_rows(&armed.fixture).len(), 1);
}
