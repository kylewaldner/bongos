//! Cancelled runs and crash recovery: a healed run adopted by a lane (or cancelled by a person)
//! ends its heal by where the heal was, and a restart takes up every heal in progress and the
//! healer's working copies. Fakes of the engine, landing, the notes on master and the project's
//! working copies; a fake state store; an injected clock; no process.

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use bongos_project_repo::LandingEvent;
use bongos_supervision_model::heal::{HealLogRow, KEPT_PREFIX, KeptCopy, active_key, log_key};
use bongos_supervision_model::notes::{Stored, parse};
use bongos_supervision_model::router::AlertState;
use bongos_supervision_model::watchers::To;
use bongos_work_model::Author;
use bongos_workflow::{RunStatus, WorkflowEvent};
use tempfile::TempDir;

use crate::heal_coordinator::{Coordinator, CoordinatorSeams, Outcome};
use crate::heal_coordinator_tests::{Fixture, PROJECT, alert, facts};
use crate::heal_landing::{ChangeNow, HealEnd, HealRunRecord};
use crate::heal_landing_tests::{
    CHANGE, HEAL_RUN, KEY, healing, log_rows, requested, shipping, told,
};
use crate::heal_notes_tests::{Landing, Learning, NOTES_CHANGE};
use crate::heal_recovery::{
    CRASHED_COPY, CancelEnd, HealRecovery, HealerCopy, LANDED_AFTER_CANCEL, RUN_CANCELLED,
    Recovered, cancelled_key,
};
use crate::heal_rerun_tests::{
    LANDED, LANE, OTHER_KEY, job_commit, landed, landing_with_rerun, lane_record, reruns,
};
use crate::heal_rows::change_key;
use crate::heal_seams::NoDefinitionEdit;
use crate::heal_starter::{HealWorkingCopies, pass_limits};
use crate::heal_store::{HEAL_NAMESPACE, HealOp, HealStore, json_of};

/// One working copy of the fake project.
#[derive(Debug, Clone)]
struct Copy {
    change_id: String,
    run: Option<String>,
    open: bool,
    clean: bool,
    commits: u32,
}

/// The project's working copies: made, abandoned and listed. A notes copy whose landing was
/// requested is no longer open, as the project's changes say.
struct Repo {
    root: PathBuf,
    landing: Arc<Landing>,
    copies: Mutex<BTreeMap<String, Copy>>,
    /// An abandon fails with this (the writer died before it finished).
    fail_abandon: Mutex<Option<String>>,
    told: Mutex<Vec<String>>,
}

impl Repo {
    /// A healer working copy `name` with its worktree `clean` or not and `commits` beyond its
    /// base, as a heal left it.
    fn add(&self, name: &str, clean: bool, commits: u32) {
        self.copies.lock().unwrap().insert(
            name.to_string(),
            Copy {
                change_id: format!("change-of-{name}"),
                run: Some("r1".into()),
                open: true,
                clean,
                commits,
            },
        );
    }

    fn open(&self, name: &str) -> bool {
        self.copies
            .lock()
            .unwrap()
            .get(name)
            .is_some_and(|copy| copy.open)
    }

    fn told(&self) -> Vec<String> {
        self.told.lock().unwrap().clone()
    }
}

impl HealWorkingCopies for Repo {
    fn create(&self, _: &str, name: &str, author: &Author) -> Result<PathBuf, String> {
        let path = self.root.join(name);
        std::fs::create_dir_all(&path).map_err(|error| error.to_string())?;
        let change_id = if name.contains("-notes") {
            format!("{NOTES_CHANGE}{name}")
        } else {
            format!("change-of-{name}")
        };
        self.copies.lock().unwrap().insert(
            name.to_string(),
            Copy {
                change_id,
                run: author.run.clone(),
                open: true,
                clean: true,
                commits: 0,
            },
        );
        Ok(path)
    }

    fn abandon(&self, _: &str, name: &str) -> Result<(), String> {
        if let Some(error) = self.fail_abandon.lock().unwrap().clone() {
            return Err(error);
        }
        self.told.lock().unwrap().push(format!("abandon {name}"));
        if let Some(copy) = self.copies.lock().unwrap().get_mut(name) {
            copy.open = false;
        }
        Ok(())
    }

    fn put_run_file(&self, _: &str, _: &str, _: &str, _: &str) -> Result<(), String> {
        Ok(())
    }
}

impl HealRecovery for Repo {
    fn open_healer_copies(&self, _: &str) -> Result<Vec<HealerCopy>, String> {
        let requested: Vec<String> = self
            .landing
            .notes_lands
            .lock()
            .unwrap()
            .iter()
            .map(|(change_id, _)| change_id.clone())
            .collect();
        Ok(self
            .copies
            .lock()
            .unwrap()
            .iter()
            .filter(|(_, copy)| copy.open && !requested.contains(&copy.change_id))
            .map(|(name, copy)| HealerCopy {
                change_id: copy.change_id.clone(),
                name: name.clone(),
                run: copy.run.clone(),
                clean: copy.clean,
                commits_beyond_base: copy.commits,
            })
            .collect())
    }

    fn abandon_change(&self, _: &str, change_id: &str) -> Result<(), String> {
        self.told
            .lock()
            .unwrap()
            .push(format!("abandon_change {change_id}"));
        for copy in self.copies.lock().unwrap().values_mut() {
            if copy.change_id == change_id {
                copy.open = false;
            }
        }
        Ok(())
    }
}

/// A fixture whose coordinator files notes and recovers working copies.
struct Armed {
    fixture: Fixture,
    landing: Arc<Landing>,
    learning: Arc<Learning>,
    repo: Arc<Repo>,
    _root: TempDir,
}

fn coordinator(
    fixture: &Fixture,
    landing: &Arc<Landing>,
    learning: &Arc<Learning>,
    repo: &Arc<Repo>,
) -> Coordinator {
    let now = fixture.now.clone();
    Coordinator::new(
        PROJECT,
        fixture.store.clone(),
        CoordinatorSeams {
            runs: fixture.runs.clone(),
            bounds: fixture.bounds.clone(),
            environment: fixture.recorder.clone(),
            inbox: fixture.recorder.clone(),
            start: fixture.would_heal.clone(),
            stalls: fixture.recorder.clone(),
            jobs: fixture.recorder.clone(),
            definitions: Arc::new(NoDefinitionEdit),
            engine: fixture.recorder.clone(),
            copies: repo.clone(),
            landing: landing.clone(),
            roll: fixture.roll.clone(),
            rerun: fixture.recorder.clone(),
            enabled: Arc::new(|| true),
        },
        Arc::new(move || *now.lock().unwrap()),
    )
    .with_learning(learning.clone())
    .with_recovery(repo.clone())
}

fn arm(mut fixture: Fixture) -> Armed {
    let root = TempDir::new().unwrap();
    let learning = Arc::new(Learning::default());
    let landing = Arc::new(Landing {
        inner: fixture.landing.clone(),
        root: root.path().to_path_buf(),
        learning: learning.clone(),
        notes_lands: Mutex::new(Vec::new()),
        fail: Mutex::new(None),
    });
    let repo = Arc::new(Repo {
        root: root.path().to_path_buf(),
        landing: landing.clone(),
        copies: Mutex::new(BTreeMap::new()),
        fail_abandon: Mutex::new(None),
        told: Mutex::new(Vec::new()),
    });
    fixture.coordinator = coordinator(&fixture, &landing, &learning, &repo);
    Armed {
        fixture,
        landing,
        learning,
        repo,
        _root: root,
    }
}

impl Armed {
    /// The application restarts: a new coordinator over the same project.
    fn restart(&mut self) {
        self.fixture.coordinator =
            coordinator(&self.fixture, &self.landing, &self.learning, &self.repo);
    }

    fn master(&self) -> String {
        self.learning
            .master
            .lock()
            .unwrap()
            .clone()
            .unwrap_or_default()
    }

    fn kept(&self) -> Vec<KeptCopy> {
        self.fixture
            .store
            .scan(HEAL_NAMESPACE, KEPT_PREFIX)
            .unwrap()
            .iter()
            .map(|(_, value)| KeptCopy::from_json(json_of(value).unwrap()).unwrap())
            .collect()
    }

    fn has(&self, key: &str) -> bool {
        self.fixture.store.get(HEAL_NAMESPACE, key).is_some()
    }

    /// The healed run's task is adopted by another lane: its run is cancelled.
    fn adopt(&self) -> Option<(String, CancelEnd)> {
        self.fixture
            .coordinator
            .on_workflow_event(&WorkflowEvent::Changed {
                run: "r1".into(),
                task_id: "leaf".into(),
                state: RunStatus::Cancelled,
            })
            .unwrap()
    }
}

fn cancelled_row(armed: &Armed, heal_id: &str) -> HealLogRow {
    log_rows(&armed.fixture)
        .into_iter()
        .find(|row| {
            row.heal_id.as_deref() == Some(heal_id) && row.outcome.starts_with(RUN_CANCELLED)
        })
        .expect("the heal's row says run cancelled")
}

#[test]
fn heal_adopt_of_the_healed_runs_task_ends_the_heal_and_a_landed_fix_stays_landed() {
    let armed = arm(landing_with_rerun(Some(LANE)).0);
    let fixture = &armed.fixture;
    let heal_id = fixture
        .coordinator
        .active_heal("build")
        .unwrap()
        .unwrap()
        .heal_id;
    assert_eq!(
        landed(fixture),
        HealEnd::Rerunning {
            commit: LANDED.into()
        }
    );
    // An alert of the run's rerun (not its failure) is muted by the heal that verifies it.
    assert_eq!(
        fixture.offer(&alert(2, "loop", KEY, "r1", To::Healer)),
        Outcome::Muted {
            heal_id: heal_id.clone()
        }
    );
    fixture.run("r2", facts("build", "job2"));
    assert_eq!(
        fixture.offer(&alert(3, "halt", OTHER_KEY, "r2", To::Healer)),
        Outcome::Queued
    );
    // The adopting lane runs a fresh job of the task; the cancelled run is no lane's job now.
    fixture.store.put_lane(&lane_record("r-fresh", "c0"));

    assert_eq!(
        armed.adopt(),
        Some((
            heal_id.clone(),
            CancelEnd::Landed {
                commit: Some(LANDED.into())
            }
        ))
    );

    let row = cancelled_row(&armed, &heal_id);
    assert_eq!(row.outcome, RUN_CANCELLED);
    assert_eq!(row.commit.as_deref(), Some(LANDED));
    // No rerun and no job commit for a run that is not failed.
    assert_eq!(reruns(fixture).len(), 1, "only the rerun before the adopt");
    assert_eq!(job_commit(fixture).as_deref(), Some("c0"));
    // The landed fix stays landed: nothing is abandoned.
    assert!(
        !told(fixture).iter().any(|line| line.starts_with("abandon")),
        "{:?}",
        told(fixture)
    );
    assert!(armed.repo.told().is_empty(), "{:?}", armed.repo.told());
    assert!(!armed.has(&cancelled_key(&heal_id)));
    // Its alerts are shown again, its notes filed, and the queue moved on.
    assert_eq!(fixture.store.alert(2).state, AlertState::Shown);
    let notes = armed.master();
    assert!(notes.contains(&format!("heal {heal_id}")), "{notes}");
    assert!(notes.contains("run cancelled"), "{notes}");
    let next = fixture.coordinator.active_heal("build").unwrap().unwrap();
    assert_eq!(next.run, "r2");
    // Nothing verifies the cancelled run, and its heal has no timer left.
    assert_eq!(fixture.coordinator.run_succeeded("r1").unwrap(), None);
    assert_eq!(
        fixture.coordinator.next_deadline().unwrap(),
        Some(next.started_at + 60 * 60_000)
    );
}

#[test]
fn heal_adopt_during_the_fix_step_abandons_its_change_and_the_restart_lists_no_crashed_copy() {
    let (fixture, heal_id) = healing();
    let mut armed = arm(fixture);
    armed.repo.add(&heal_id, false, 1);
    *armed.fixture.landing.going.lock().unwrap() = Some(HEAL_RUN.into());

    assert_eq!(
        armed.adopt(),
        Some((heal_id.clone(), CancelEnd::Abandoned { change_id: None }))
    );

    assert!(
        told(&armed.fixture)
            .iter()
            .any(|line| line.starts_with(&format!("cancel {HEAL_RUN}"))),
        "{:?}",
        told(&armed.fixture)
    );
    assert_eq!(armed.repo.told(), [format!("abandon {heal_id}")]);
    assert!(!armed.repo.open(&heal_id));
    assert_eq!(cancelled_row(&armed, &heal_id).change_id, None);
    assert_eq!(
        armed.fixture.coordinator.active_heal("build").unwrap(),
        None
    );
    assert!(!armed.has(&cancelled_key(&heal_id)));

    *armed.fixture.landing.going.lock().unwrap() = None;
    armed.restart();
    let recovered = armed.fixture.coordinator.started().unwrap();

    assert_eq!(recovered, Recovered::default());
    assert!(armed.kept().is_empty(), "{:?}", armed.kept());
}

#[test]
fn heal_adopt_while_the_change_waits_for_approval_lets_it_land_and_records_the_commit() {
    let (fixture, heal_id) = requested(false);
    *fixture.bounds.rerun.lock().unwrap() = true;
    *fixture.roll.master.lock().unwrap() = Some(LANDED.into());
    let armed = arm(fixture);
    *armed.fixture.landing.now.lock().unwrap() = Some(ChangeNow::Requested);

    assert_eq!(
        armed.adopt(),
        Some((
            heal_id.clone(),
            CancelEnd::StillLanding {
                change_id: CHANGE.into()
            }
        ))
    );
    assert!(armed.repo.told().is_empty(), "{:?}", armed.repo.told());
    assert!(armed.has(&change_key(CHANGE)), "the change keeps its row");
    assert!(armed.has(&cancelled_key(&heal_id)));
    assert_eq!(cancelled_row(&armed, &heal_id).commit, None);

    let end = armed
        .fixture
        .coordinator
        .on_landing_event(
            CHANGE,
            &LandingEvent::Landed {
                commit: "abc".into(),
            },
        )
        .unwrap();

    assert_eq!(
        end,
        Some(HealEnd::Landed {
            commit: "abc".into()
        })
    );
    let row = cancelled_row(&armed, &heal_id);
    assert_eq!(row.commit.as_deref(), Some("abc"));
    assert!(
        row.outcome.contains(&format!("{LANDED_AFTER_CANCEL}: abc")),
        "{}",
        row.outcome
    );
    let rows: Vec<HealLogRow> = log_rows(&armed.fixture)
        .into_iter()
        .filter(|row| row.heal_id.as_deref() == Some(heal_id.as_str()))
        .collect();
    assert_eq!(rows.len(), 1, "{rows:?}");
    let notes = parse(&armed.master(), "build");
    let entry = notes
        .entries
        .iter()
        .find_map(|stored| match stored {
            Stored::Entry(entry) if entry.heal_id == heal_id => Some(entry),
            _ => None,
        })
        .expect("the heal's entry");
    assert!(
        entry
            .extra
            .contains(&format!("- {LANDED_AFTER_CANCEL}: abc")),
        "{entry:?}"
    );
    // The fix landed for later jobs; the cancelled run is never rerun.
    assert!(reruns(&armed.fixture).is_empty());
    assert!(armed.fixture.roll.asked.lock().unwrap().is_empty());
    assert!(!armed.has(&cancelled_key(&heal_id)));
    assert_eq!(
        armed
            .fixture
            .coordinator
            .on_landing_event(
                CHANGE,
                &LandingEvent::Landed {
                    commit: "abc".into()
                }
            )
            .unwrap(),
        None
    );
}

#[test]
fn heal_startup_removes_a_clean_crashed_working_copy_and_keeps_one_with_unsaved_work() {
    let (fixture, heal_id) = healing();
    let armed = arm(fixture);
    // The heal in progress: its copy has edits and is its own.
    armed.repo.add(&heal_id, false, 1);
    // Copies of heals that crashed: clean, with unsaved edits, with unlanded commits.
    armed.repo.add("heal-7", true, 0);
    armed.repo.add("heal-8", false, 0);
    armed.repo.add("heal-9", true, 2);

    let recovered = armed.fixture.coordinator.started().unwrap();

    assert_eq!(recovered.abandoned, ["heal-7"]);
    assert_eq!(recovered.continued, std::slice::from_ref(&heal_id));
    assert_eq!(armed.repo.told(), ["abandon_change change-of-heal-7"]);
    assert!(!armed.repo.open("heal-7"));
    for name in ["heal-8", "heal-9", heal_id.as_str()] {
        assert!(armed.repo.open(name), "{name} is kept");
    }
    let kept: Vec<(String, String, String)> = armed
        .kept()
        .into_iter()
        .map(|kept| (kept.working_copy, kept.why, kept.run))
        .collect();
    let listed = |name: &str| (name.to_string(), CRASHED_COPY.to_string(), "r1".to_string());
    assert_eq!(kept, [listed("heal-8"), listed("heal-9")]);
    assert_eq!(recovered.kept.len(), 2);
    assert!(armed.has(&active_key("build")));

    // A second restart lists them once and removes nothing.
    let again = armed.fixture.coordinator.started().unwrap();
    assert!(
        again.abandoned.is_empty() && again.kept.is_empty(),
        "{again:?}"
    );
    assert_eq!(armed.kept().len(), 2);
}

#[test]
fn heal_startup_with_no_heal_and_no_healer_copy_recovers_nothing() {
    let armed = arm(Fixture::new());

    assert_eq!(
        armed.fixture.coordinator.started().unwrap(),
        Recovered::default()
    );
    assert!(
        armed
            .fixture
            .store
            .scan(HEAL_NAMESPACE, "")
            .unwrap()
            .is_empty()
    );
    assert!(armed.repo.told().is_empty());
    assert!(told(&armed.fixture).is_empty());
}

#[test]
fn heal_startup_finishes_the_abandon_a_writer_died_before() {
    let (fixture, heal_id) = requested(false);
    let mut armed = arm(fixture);
    // Landing was decided but never asked (a crash before `land`): the change is open.
    *armed.fixture.landing.now.lock().unwrap() = Some(ChangeNow::Open);
    armed.repo.add(&heal_id, false, 1);
    *armed.repo.fail_abandon.lock().unwrap() = Some("the writer died".into());

    assert_eq!(
        armed.adopt(),
        Some((
            heal_id.clone(),
            CancelEnd::AbandonPending {
                change_id: Some(CHANGE.into())
            }
        ))
    );
    assert!(armed.has(&cancelled_key(&heal_id)));
    assert!(armed.has(&change_key(CHANGE)));
    assert_eq!(
        armed.fixture.coordinator.active_heal("build").unwrap(),
        None
    );

    *armed.repo.fail_abandon.lock().unwrap() = None;
    armed.restart();
    let recovered = armed.fixture.coordinator.started().unwrap();

    assert_eq!(recovered.abandoned, std::slice::from_ref(&heal_id));
    assert!(recovered.kept.is_empty(), "{recovered:?}");
    assert_eq!(armed.repo.told(), [format!("abandon {heal_id}")]);
    assert!(!armed.repo.open(&heal_id));
    assert!(!armed.has(&cancelled_key(&heal_id)));
    assert!(!armed.has(&change_key(CHANGE)));
    assert!(armed.kept().is_empty(), "{:?}", armed.kept());
}

#[test]
fn heal_startup_finishes_a_heal_whose_end_was_logged_but_not_taken() {
    let (fixture, heal_id) = healing();
    let armed = arm(fixture);
    let fixture = &armed.fixture;
    assert_eq!(
        fixture.offer(&alert(2, "halt", KEY, "r1", To::Healer)),
        Outcome::Muted {
            heal_id: heal_id.clone()
        }
    );
    fixture.run("r2", facts("build", "job2"));
    assert_eq!(
        fixture.offer(&alert(3, "halt", OTHER_KEY, "r2", To::Healer)),
        Outcome::Queued
    );
    // The heal's end row was written; the writer died before the transaction that ends it.
    let row = HealLogRow {
        run: "r1".into(),
        workflow: "build".into(),
        key: KEY.into(),
        action: "edit".into(),
        outcome: "escalated: the heal run failed".into(),
        heal_id: Some(heal_id.clone()),
        ..HealLogRow::default()
    };
    fixture
        .store
        .commit(&[HealOp::put_heal(log_key(1), row.to_json())])
        .unwrap();

    let recovered = fixture.coordinator.started().unwrap();

    assert_eq!(recovered.finished, std::slice::from_ref(&heal_id));
    assert_eq!(fixture.store.alert(2).state, AlertState::Shown);
    let next = fixture.coordinator.active_heal("build").unwrap().unwrap();
    assert_eq!(next.run, "r2");
    assert_eq!(recovered.continued, Vec::<String>::new());
}

#[test]
fn heal_startup_takes_up_a_heal_run_that_ended_while_no_writer_was_live() {
    let (fixture, heal_id) = healing();
    let armed = arm(fixture);
    let (state, _) = shipping(false);
    *armed.fixture.landing.record.lock().unwrap() = Some(HealRunRecord {
        state,
        pass_limits: pass_limits(2, 2, None),
    });
    *armed.fixture.landing.going.lock().unwrap() = Some(HEAL_RUN.into());

    let recovered = armed.fixture.coordinator.started().unwrap();

    // The heal run shipped: its landing is requested now, and the heal waits for it.
    assert_eq!(recovered.continued, std::slice::from_ref(&heal_id));
    assert_eq!(armed.fixture.landing.lands.lock().unwrap().len(), 1);
    let active = armed
        .fixture
        .coordinator
        .active_heal("build")
        .unwrap()
        .unwrap();
    assert_eq!(active.landing.unwrap().change_id, CHANGE);
}
