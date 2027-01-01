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

use crate::core::heal_error::HealError;
use crate::core::heal_store::{HEAL_NAMESPACE, HealOp, HealStore, json_of};
use crate::heal::heal_coordinator::{Coordinator, Outcome};
use crate::heal::heal_coordinator_tests::{Fixture, alert, facts};
use crate::heal::heal_landing::{ChangeNow, HealEnd, HealRunRecord};
use crate::heal::heal_landing_tests::{
    CHANGE, HEAL_RUN, KEY, healing, log_rows, requested, shipping, told,
};
use crate::heal::heal_notes_tests::{Landing, Learning, NOTES_CHANGE};
use crate::heal::heal_recovery::{
    CANCELLED_COPY, CRASHED_COPY, CancelEnd, HealerCopy, LANDED_AFTER_CANCEL, RUN_CANCELLED,
    Recovered, cancelled_key,
};
use crate::heal::heal_rerun_tests::{
    LANDED, LANE, OTHER_KEY, job_commit, landed, landing_with_rerun, lane_record, reruns,
};
use crate::heal::heal_rows::change_key;
use crate::heal::heal_starter::pass_limits;
use crate::test_support::FakeProject;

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
    /// Changes the copies right after a listing was taken: the listing goes stale.
    after_list: Mutex<Option<AfterList>>,
    told: Mutex<Vec<String>>,
}

type AfterList = Box<dyn Fn(&mut BTreeMap<String, Copy>) + Send>;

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

/// The working copies of the project port, answered by the repo.
impl Repo {
    fn create(&self, name: &str, author: &Author) -> Result<PathBuf, HealError> {
        let path = self.root.join(name);
        std::fs::create_dir_all(&path)?;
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

    fn abandon(&self, name: &str) -> Result<(), HealError> {
        if let Some(error) = self.fail_abandon.lock().unwrap().clone() {
            return Err(HealError::Failed(anyhow::anyhow!(error)));
        }
        match self.copies.lock().unwrap().get_mut(name) {
            Some(copy) if copy.open => copy.open = false,
            _ => return Err(HealError::NoWorkingCopy(name.to_string())),
        }
        self.told.lock().unwrap().push(format!("abandon {name}"));
        Ok(())
    }

    /// Answers the working copies of `project` in place of the fixture's recorder.
    fn hook_into(self: &Arc<Self>, project: &FakeProject) {
        let (creates, abandons, opens, healers, changes, abandon_changes) = (
            self.clone(),
            self.clone(),
            self.clone(),
            self.clone(),
            self.clone(),
            self.clone(),
        );
        project.hook(|hooks| {
            hooks.create_copy = Some(Arc::new(move |name, author| creates.create(name, author)));
            hooks.abandon_copy = Some(Arc::new(move |name| abandons.abandon(name)));
            hooks.put_run_file = Some(Arc::new(|_, _, _| Ok(())));
            hooks.open_healer_copies = Some(Arc::new(move || opens.open_healer_copies()));
            hooks.healer_copy = Some(Arc::new(move |change_id| healers.healer_copy(change_id)));
            hooks.change_copy = Some(Arc::new(move |change_id| changes.change_copy(change_id)));
            hooks.abandon_change = Some(Arc::new(move |change_id| {
                abandon_changes.abandon_change(change_id)
            }));
        });
    }
}

impl Repo {
    fn listed(&self) -> Vec<HealerCopy> {
        let requested: Vec<String> = self
            .landing
            .notes_lands
            .lock()
            .unwrap()
            .iter()
            .map(|(change_id, _)| change_id.clone())
            .collect();
        self.copies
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
            .collect()
    }
}

impl Repo {
    fn open_healer_copies(&self) -> Result<Vec<HealerCopy>, HealError> {
        let listed = self.listed();
        if let Some(after) = self.after_list.lock().unwrap().take() {
            after(&mut self.copies.lock().unwrap());
        }
        Ok(listed)
    }

    fn healer_copy(&self, change_id: &str) -> Result<Option<HealerCopy>, HealError> {
        Ok(self
            .listed()
            .into_iter()
            .find(|copy| copy.change_id == change_id))
    }

    fn change_copy(&self, change_id: &str) -> Result<Option<HealerCopy>, HealError> {
        Ok(self
            .copies
            .lock()
            .unwrap()
            .iter()
            .find(|(_, copy)| copy.open && copy.change_id == change_id)
            .map(|(name, copy)| HealerCopy {
                change_id: copy.change_id.clone(),
                name: name.clone(),
                run: copy.run.clone(),
                clean: copy.clean,
                commits_beyond_base: copy.commits,
            }))
    }

    fn abandon_change(&self, change_id: &str) -> Result<(), HealError> {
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
    repo.hook_into(&fixture.project);
    learning.hook_into(&fixture.project);
    landing.hook_into(&fixture.project);
    fixture
        .coordinator_over(fixture.seams())
        .with_learning()
        .with_recovery()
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
        after_list: Mutex::new(None),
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

#[test]
fn heal_startup_never_abandons_a_copy_that_gained_work_after_it_was_listed() {
    let armed = arm(Fixture::new());
    // Both clean with no commits when listed; then one gains an edit and the other's landing
    // is requested (it is no longer open), before either is abandoned.
    armed.repo.add("heal-6", true, 0);
    armed.repo.add("heal-7", true, 0);
    *armed.repo.after_list.lock().unwrap() = Some(Box::new(|copies| {
        let edited = copies.get_mut("heal-7").unwrap();
        edited.clean = false;
        edited.commits = 1;
        copies.get_mut("heal-6").unwrap().open = false;
    }));

    let recovered = armed.fixture.coordinator.started().unwrap();

    assert!(recovered.abandoned.is_empty(), "{recovered:?}");
    assert!(armed.repo.told().is_empty(), "{:?}", armed.repo.told());
    assert!(armed.repo.open("heal-7"));
    let kept: Vec<String> = armed
        .kept()
        .into_iter()
        .map(|kept| kept.working_copy)
        .collect();
    assert_eq!(kept, ["heal-7"]);
    assert_eq!(recovered.kept.len(), 1);
}

impl Repo {
    /// A person types into the working copy `name` (or not): its worktree is `clean` or not.
    fn set_clean(&self, name: &str, clean: bool) {
        self.copies.lock().unwrap().get_mut(name).unwrap().clean = clean;
    }
}

/// A heal ended "run cancelled" while its change waited for approval, with the fix's working
/// copy open: committed (clean, the fix one commit beyond its base).
fn cancelled_while_landing() -> (Armed, String) {
    let (fixture, heal_id) = requested(false);
    let armed = arm(fixture);
    armed.repo.add(&heal_id, true, 1);
    armed
        .repo
        .copies
        .lock()
        .unwrap()
        .get_mut(&heal_id)
        .unwrap()
        .change_id = CHANGE.into();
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
    assert!(armed.has(&cancelled_key(&heal_id)));
    (armed, heal_id)
}

#[test]
fn heal_cancelled_change_whose_landing_stops_without_landing_is_abandoned() {
    let stops = [
        LandingEvent::Refused {
            reasons: vec!["tests failed".into()],
        },
        LandingEvent::Conflict {
            files: vec!["workflows/build/work.md".into()],
        },
        LandingEvent::Ended {
            reason: "the landing failed".into(),
        },
    ];
    for stop in stops {
        let (mut armed, heal_id) = cancelled_while_landing();

        let end = armed
            .fixture
            .coordinator
            .on_landing_event(CHANGE, &stop)
            .unwrap();

        assert_eq!(end, Some(HealEnd::Unchanged), "{stop:?}");
        assert_eq!(
            armed.repo.told(),
            [format!("abandon {heal_id}")],
            "{stop:?}"
        );
        assert!(!armed.repo.open(&heal_id), "{stop:?}");
        assert!(!armed.has(&cancelled_key(&heal_id)), "{stop:?}");
        assert!(!armed.has(&change_key(CHANGE)), "{stop:?}");
        assert_eq!(cancelled_row(&armed, &heal_id).commit, None);

        // No stray working copy: a restart finds nothing to keep or abandon.
        *armed.fixture.landing.now.lock().unwrap() = Some(ChangeNow::Open);
        armed.restart();
        assert_eq!(
            armed.fixture.coordinator.started().unwrap(),
            Recovered::default(),
            "{stop:?}"
        );
        assert!(armed.kept().is_empty(), "{:?}", armed.kept());
    }
}

#[test]
fn heal_cancelled_change_abandoned_by_landing_leaves_no_row() {
    let (armed, heal_id) = cancelled_while_landing();
    armed
        .repo
        .copies
        .lock()
        .unwrap()
        .get_mut(&heal_id)
        .unwrap()
        .open = false;

    let end = armed
        .fixture
        .coordinator
        .on_landing_event(
            CHANGE,
            &LandingEvent::Ended {
                reason: bongos_project_repo::LANDING_ABANDONED.into(),
            },
        )
        .unwrap();

    assert_eq!(end, Some(HealEnd::Unchanged));
    assert!(armed.repo.told().is_empty(), "{:?}", armed.repo.told());
    assert!(!armed.has(&cancelled_key(&heal_id)));
    assert!(!armed.has(&change_key(CHANGE)));
}

#[test]
fn heal_cancelled_change_whose_landing_stops_with_unsaved_edits_is_kept_and_listed() {
    // The landing stopped for the copy's unsaved edits, or was refused after a person typed
    // into it: either way the copy holds work no one landed.
    let stops = [
        LandingEvent::Ended {
            reason: bongos_project_repo::UNSAVED_EDITS.into(),
        },
        LandingEvent::Refused {
            reasons: vec!["tests failed".into()],
        },
        LandingEvent::Conflict {
            files: vec!["workflows/build/work.md".into()],
        },
    ];
    for stop in stops {
        let (mut armed, heal_id) = cancelled_while_landing();
        armed.repo.set_clean(&heal_id, false);

        let end = armed
            .fixture
            .coordinator
            .on_landing_event(CHANGE, &stop)
            .unwrap();

        assert_eq!(end, Some(HealEnd::Unchanged), "{stop:?}");
        assert!(
            armed.repo.told().is_empty(),
            "{stop:?}: {:?}",
            armed.repo.told()
        );
        assert!(armed.repo.open(&heal_id), "{stop:?}");
        assert!(!armed.has(&cancelled_key(&heal_id)), "{stop:?}");
        let kept = armed.kept();
        assert_eq!(kept.len(), 1, "{stop:?}: {kept:?}");
        assert_eq!(kept[0].working_copy, heal_id, "{stop:?}");
        assert_eq!(kept[0].heal_id, heal_id, "{stop:?}");
        assert_eq!(kept[0].workflow, "build", "{stop:?}");
        assert_eq!(kept[0].run, "r1", "{stop:?}");
        assert_eq!(kept[0].why, CANCELLED_COPY, "{stop:?}");

        // A restart neither abandons it nor lists it twice.
        armed.restart();
        assert_eq!(
            armed.fixture.coordinator.started().unwrap(),
            Recovered::default(),
            "{stop:?}"
        );
        assert!(armed.repo.told().is_empty(), "{stop:?}");
        assert_eq!(armed.kept().len(), 1, "{stop:?}");
    }
}

#[test]
fn heal_cancelled_change_stopped_for_unsaved_edits_is_kept_even_if_read_clean() {
    let (armed, heal_id) = cancelled_while_landing();

    armed
        .fixture
        .coordinator
        .on_landing_event(
            CHANGE,
            &LandingEvent::Ended {
                reason: bongos_project_repo::UNSAVED_EDITS.into(),
            },
        )
        .unwrap();

    assert!(armed.repo.told().is_empty(), "{:?}", armed.repo.told());
    assert!(armed.repo.open(&heal_id));
    assert_eq!(armed.kept().len(), 1, "{:?}", armed.kept());
}

#[test]
fn heal_startup_keeps_a_cancelled_change_still_landing_in_this_process() {
    let (mut armed, heal_id) = cancelled_while_landing();
    // Requested, and its landing runs (queued or waiting for approval).
    *armed.fixture.landing.stopped.lock().unwrap() = false;
    armed.restart();

    let recovered = armed.fixture.coordinator.started().unwrap();

    assert_eq!(recovered, Recovered::default());
    assert!(armed.repo.told().is_empty(), "{:?}", armed.repo.told());
    assert!(armed.repo.open(&heal_id));
    assert!(armed.has(&cancelled_key(&heal_id)));
    assert!(armed.has(&change_key(CHANGE)));
    assert!(armed.kept().is_empty(), "{:?}", armed.kept());
}

#[test]
fn heal_startup_keeps_a_cancelled_change_whose_landing_stopped_with_unsaved_edits() {
    let (mut armed, heal_id) = cancelled_while_landing();
    // Its landing stopped while no writer was live, after a person typed into the copy: the
    // change stays `Requested` and nothing lands it now.
    armed.repo.set_clean(&heal_id, false);
    *armed.fixture.landing.stopped.lock().unwrap() = true;
    armed.restart();

    let recovered = armed.fixture.coordinator.started().unwrap();

    assert!(recovered.abandoned.is_empty(), "{recovered:?}");
    assert_eq!(recovered.kept.len(), 1, "{recovered:?}");
    assert_eq!(recovered.kept[0].why, CANCELLED_COPY);
    assert!(armed.repo.told().is_empty(), "{:?}", armed.repo.told());
    assert!(armed.repo.open(&heal_id));
    assert!(!armed.has(&cancelled_key(&heal_id)));
    assert_eq!(armed.kept(), recovered.kept);
}

#[test]
fn heal_startup_abandons_a_cancelled_change_whose_landing_stopped_while_no_writer_was_live() {
    let (mut armed, heal_id) = cancelled_while_landing();
    // Refused while no writer was live: the change stays `Requested`, and no landing of it runs
    // in this process.
    *armed.fixture.landing.stopped.lock().unwrap() = true;
    armed.restart();

    let recovered = armed.fixture.coordinator.started().unwrap();

    assert!(recovered.kept.is_empty(), "{recovered:?}");
    assert_eq!(recovered.abandoned, std::slice::from_ref(&heal_id));
    assert_eq!(armed.repo.told(), [format!("abandon {heal_id}")]);
    assert!(!armed.repo.open(&heal_id));
    assert!(!armed.has(&cancelled_key(&heal_id)));
    assert!(!armed.has(&change_key(CHANGE)));
    assert!(armed.kept().is_empty(), "{:?}", armed.kept());
}

#[test]
fn heal_startup_finishes_an_abandon_whose_copy_is_gone_already() {
    let (fixture, heal_id) = requested(false);
    let mut armed = arm(fixture);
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
    // The abandon went through; the writer died before the rows that follow it.
    *armed.repo.fail_abandon.lock().unwrap() = None;
    armed
        .repo
        .copies
        .lock()
        .unwrap()
        .get_mut(&heal_id)
        .unwrap()
        .open = false;
    armed.restart();

    let recovered = armed.fixture.coordinator.started().unwrap();

    assert_eq!(recovered.abandoned, std::slice::from_ref(&heal_id));
    assert!(armed.repo.told().is_empty(), "{:?}", armed.repo.told());
    assert!(!armed.has(&cancelled_key(&heal_id)));
    assert!(!armed.has(&change_key(CHANGE)));
    assert!(armed.kept().is_empty(), "{:?}", armed.kept());

    // Done for good: a second restart has nothing left.
    assert_eq!(
        armed.fixture.coordinator.started().unwrap(),
        Recovered::default()
    );
}

#[test]
fn heal_startup_ends_the_heal_of_a_run_cancelled_while_no_writer_was_live() {
    let (fixture, heal_id) = requested(false);
    *fixture.bounds.rerun.lock().unwrap() = true;
    *fixture.roll.master.lock().unwrap() = Some("abc".into());
    let mut armed = arm(fixture);
    // The landing was recorded; the rerun that follows it was not taken.
    let mut heal = armed
        .fixture
        .coordinator
        .active_heal("build")
        .unwrap()
        .unwrap();
    heal.landing
        .as_mut()
        .unwrap()
        .decisions
        .push("landed abc".into());
    armed
        .fixture
        .store
        .commit(&[HealOp::put_heal(active_key("build"), heal.to_json())])
        .unwrap();
    // The run was cancelled (a person, say) while no writer was live: its event was missed.
    armed.fixture.engine.set(|answers| {
        answers.facts.get_mut("r1").unwrap().status = Some(RunStatus::Cancelled);
    });
    armed.restart();

    let recovered = armed.fixture.coordinator.started().unwrap();

    assert_eq!(recovered.finished, std::slice::from_ref(&heal_id));
    assert!(recovered.continued.is_empty(), "{recovered:?}");
    // Never rerun, and no job commit, for a run that is not failed.
    assert!(
        reruns(&armed.fixture).is_empty(),
        "{:?}",
        told(&armed.fixture)
    );
    assert!(armed.fixture.roll.asked.lock().unwrap().is_empty());
    let row = cancelled_row(&armed, &heal_id);
    assert_eq!(row.outcome, RUN_CANCELLED);
    assert_eq!(row.commit.as_deref(), Some("abc"));
    assert_eq!(
        armed.fixture.coordinator.active_heal("build").unwrap(),
        None
    );
}
