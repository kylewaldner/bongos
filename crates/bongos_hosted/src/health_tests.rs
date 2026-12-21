use std::cell::RefCell;
use std::collections::BTreeMap;
use std::sync::Arc;

use bongos_forge::{CallOptions, FakeForge, ForgeError, RepoRef, RunInfo};
use bongos_hosted_model::HostedSettings;
use bongos_hosted_model::dispatch::WorkItem;
use bongos_hosted_model::note::{self, EndClass, HostedNote, RunEnd};
use bongos_project_repo_model::authority::{EngineId, LockRecord, RecordKey};

use crate::dispatch::{
    ClaimSeen, DISPATCHER_ENGINE, PASS_RECORD, PassOptions, PassRecord, PassSeams, PassStore,
    PassWrite, Records, SeamInput, SeamReport, Stored, run_pass,
};
use crate::health::*;

const NOW: u64 = 1_800_000_000;
const ENGINE: &str = "hosted-build-1";
const LANE: &str = "build-1";
const TREE: &str = "tree-a";

fn task(id: &str) -> RecordKey {
    RecordKey::Task(id.to_string())
}

fn lane_of(engine: &str) -> RecordKey {
    RecordKey::Lane {
        engine: EngineId::new(engine).unwrap(),
        lane: LANE.to_string(),
    }
}

fn hosted(name: &str) -> RecordKey {
    RecordKey::Hosted(name.to_string())
}

/// The owned record a lane of `engine` writes when it takes a task in run `run` (attempt 1).
fn claim(engine: &str, run: Option<&str>, prev: Option<&HostedNote>) -> String {
    let mut table = toml::Table::new();
    table.insert("engine".into(), engine.into());
    table.insert("lane".into(), LANE.into());
    table.insert("runs_on".into(), "bongos-smoke".into());
    table.insert("state".into(), "active".into());
    table.insert("finished".into(), toml::Value::Array(vec!["leaf-a".into()]));
    if let Some(run) = run {
        let mut value = toml::Table::new();
        value.insert("run_id".into(), run.into());
        value.insert("attempt".into(), 1.into());
        value.insert(
            "url".into(),
            format!("https://example.invalid/runs/{run}").into(),
        );
        table.insert("run".into(), toml::Value::Table(value));
    }
    if let Some(prev) = prev {
        table.insert("note".into(), toml::Value::try_from(prev).unwrap());
    }
    toml::to_string(&table).unwrap()
}

fn lane_body(task: &str) -> String {
    format!("task = \"{task}\"\nruns_on = \"bongos-smoke\"\n")
}

fn run(id: u64, status: &str, conclusion: Option<&str>) -> RunInfo {
    RunInfo {
        id,
        status: status.into(),
        conclusion: conclusion.map(str::to_string),
        attempt: 1,
        workflow: ".github/workflows/bongos-lane-build.yml".into(),
        url: format!("https://example.invalid/runs/{id}"),
        created_at: "2027-01-15T08:00:00Z".into(),
        name: "bongos build-1".into(),
    }
}

fn prev_note(attempts: u32) -> HostedNote {
    HostedNote {
        attempts,
        class: EndClass::RunnerLost,
        tree: TREE.into(),
        cancels: 0,
        held_by: None,
        ending: None,
    }
}

fn settings(actions: bool) -> HostedSettings {
    let mut settings = HostedSettings::default();
    settings.switches.health_actions = actions;
    settings
}

fn lock(holder: &str) -> LockRecord {
    LockRecord {
        holder: EngineId::new(holder).unwrap(),
        purpose: "a merge".into(),
        taken_at: 1,
        expiry_seconds: 60,
    }
}

/// The shared state in memory: every write checks the versions it names.
#[derive(Default)]
struct Fake {
    records: Records,
    next: u32,
    /// Every call that reads or writes, in order.
    log: Vec<String>,
    cedes: Vec<Vec<CedeWrite>>,
    created: Vec<(RecordKey, String)>,
    locks: Vec<(String, LockRecord)>,
    broken: Vec<(String, LockRecord)>,
    trees: BTreeMap<String, String>,
    cede_error: Option<WriteError>,
    create_error: Option<String>,
    read_error: Option<String>,
}

impl Fake {
    fn new(records: &Records) -> Self {
        Self {
            records: records.clone(),
            trees: BTreeMap::from([("t1".into(), TREE.into()), ("t2".into(), TREE.into())]),
            ..Self::default()
        }
    }

    fn version(&mut self) -> String {
        self.next += 1;
        format!("w{}", self.next)
    }

    fn body(&self, key: &RecordKey) -> Option<toml::Table> {
        self.records
            .get(key)
            .map(|stored| stored.body.parse().unwrap())
    }

    fn note(&self, key: &RecordKey) -> HostedNote {
        self.body(key).unwrap()["note"].clone().try_into().unwrap()
    }

    fn writes(&self) -> Vec<&str> {
        self.log
            .iter()
            .map(String::as_str)
            .filter(|line| !line.starts_with("read"))
            .collect()
    }
}

impl HealthSeams for Fake {
    fn read_fresh(&mut self, keys: &[RecordKey]) -> Result<Records, String> {
        self.log.push(format!("read {}", keys.len()));
        if let Some(error) = &self.read_error {
            return Err(error.clone());
        }
        Ok(keys
            .iter()
            .filter_map(|key| Some((key.clone(), self.records.get(key)?.clone())))
            .collect())
    }

    fn cede(&mut self, writes: Vec<CedeWrite>) -> Result<(), WriteError> {
        self.log.push("cede".into());
        if let Some(error) = &self.cede_error {
            return Err(error.clone());
        }
        // The store's rule: a hosted lane ref deleted with a rewrite of its task, in one change.
        let lanes = writes
            .iter()
            .filter(|write| {
                matches!(&write.key, RecordKey::Lane { engine, .. } if engine.is_hosted())
                    && write.body.is_none()
            })
            .count();
        let tasks = writes
            .iter()
            .filter(|write| matches!(write.key, RecordKey::Task(_)) && write.body.is_some())
            .count();
        assert_eq!((lanes, tasks, writes.len()), (1, 1, 2), "{writes:?}");
        for write in &writes {
            let current = self.records.get(&write.key).map(|stored| &stored.version);
            if current != Some(&write.expected) {
                return Err(WriteError::Lost("contention".into()));
            }
        }
        for write in &writes {
            match &write.body {
                Some(body) => {
                    let version = self.version();
                    self.records.insert(
                        write.key.clone(),
                        Stored {
                            version,
                            body: body.clone(),
                        },
                    );
                }
                None => {
                    self.records.remove(&write.key);
                }
            }
        }
        self.cedes.push(writes);
        Ok(())
    }

    fn delete(&mut self, key: &RecordKey, version: &str) -> Result<(), WriteError> {
        self.log.push(format!("delete {}", key.ref_name()));
        if self.records.get(key).map(|stored| stored.version.as_str()) != Some(version) {
            return Err(WriteError::Lost("contention".into()));
        }
        self.records.remove(key);
        Ok(())
    }

    fn create(&mut self, key: &RecordKey, body: &str) -> Result<bool, String> {
        self.log.push(format!("create {}", key.ref_name()));
        if let Some(error) = &self.create_error {
            return Err(error.clone());
        }
        if self.records.contains_key(key) {
            return Ok(false);
        }
        let version = self.version();
        self.records.insert(
            key.clone(),
            Stored {
                version,
                body: body.to_string(),
            },
        );
        self.created.push((key.clone(), body.to_string()));
        Ok(true)
    }

    fn expired_locks(&mut self) -> Result<Vec<(String, LockRecord)>, String> {
        Ok(self.locks.clone())
    }

    fn break_lock(&mut self, name: &str, seen: &LockRecord) -> Result<(), WriteError> {
        self.log.push(format!("break {name}"));
        self.broken.push((name.to_string(), seen.clone()));
        Ok(())
    }

    fn tree(&mut self, task: &str) -> Option<String> {
        self.trees.get(task).cloned()
    }

    fn project(&self) -> String {
        "project-1".into()
    }
}

/// The records of one read.
#[derive(Default)]
struct Read(Records);

impl Read {
    fn put(mut self, key: RecordKey, body: &str) -> Self {
        let version = format!("v{}", self.0.len() + 1);
        self.0.insert(
            key,
            Stored {
                version,
                body: body.to_string(),
            },
        );
        self
    }

    /// `id` claimed by the lane of [`ENGINE`] in run `run`.
    fn claimed(self, id: &str, run: &str, prev: Option<&HostedNote>) -> Self {
        self.put(task(id), &claim(ENGINE, Some(run), prev))
            .put(lane_of(ENGINE), &lane_body(id))
    }
}

struct Pass {
    forge: Arc<FakeForge>,
    settings: HostedSettings,
    repo: RepoRef,
    call: CallOptions,
    runs: Vec<RunInfo>,
    listed: bool,
    report_only: bool,
}

impl Pass {
    fn new(actions: bool) -> Self {
        Self {
            forge: FakeForge::new(),
            settings: settings(actions),
            repo: RepoRef::parse("owner/project").unwrap(),
            call: CallOptions::default(),
            runs: Vec::new(),
            listed: true,
            report_only: false,
        }
    }

    fn run(&self, fake: &mut Fake, records: &Records) -> SeamReport {
        let input = SeamInput {
            records,
            settings: &self.settings,
            report_only: self.report_only,
            now: NOW,
            engine: DISPATCHER_ENGINE,
            forge: &*self.forge,
            repo: &self.repo,
            call: &self.call,
            runs: self.listed.then_some(self.runs.as_slice()),
        };
        give_back(fake, &input)
    }

    fn views(&self) -> usize {
        self.forge
            .calls()
            .iter()
            .filter(|call| call.method == "run_view")
            .count()
    }
}

fn end(class: EndClass) -> RunEnd {
    RunEnd {
        class,
        usage_limit: false,
        cancel_recorded: class == EndClass::Cancelled,
    }
}

fn has(report: &SeamReport, text: &str) -> bool {
    report.notes.iter().any(|line| line.contains(text))
}

#[test]
fn a_completed_runs_claim_is_ceded_with_the_note_of_note_after() {
    let prev = prev_note(1);
    let read = Read::default().claimed("t1", "6502", Some(&prev)).0;
    let mut fake = Fake::new(&read);
    let pass = Pass::new(true);
    pass.forge
        .push_run_view(Ok(run(6502, "completed", Some("failure"))));

    let report = pass.run(&mut fake, &read);

    assert_eq!(fake.cedes.len(), 1, "one atomic change");
    let writes = &fake.cedes[0];
    assert_eq!(writes[0].key, task("t1"));
    assert_eq!(writes[0].expected, read[&task("t1")].version);
    assert_eq!(writes[1].key, lane_of(ENGINE));
    assert_eq!(writes[1].expected, read[&lane_of(ENGINE)].version);
    assert_eq!(writes[1].body, None, "the lane ref is deleted");
    let released = fake.body(&task("t1")).unwrap();
    for gone in ["engine", "lane", "runs_on", "run", "state"] {
        assert!(!released.contains_key(gone), "{gone} kept: {released:?}");
    }
    assert_eq!(
        released["finished"],
        toml::Value::Array(vec!["leaf-a".into()]),
        "finished leaves are kept"
    );
    let written = fake.note(&task("t1"));
    assert_eq!(
        written,
        note::after(Some(&prev), end(EndClass::RunnerLost), TREE)
    );
    assert_eq!(written.attempts, 2);
    assert!(!fake.records.contains_key(&lane_of(ENGINE)));
    assert_eq!(report.gave_back.len(), 1, "{report:?}");
    assert!(report.gave_back[0].contains("runner-lost, attempt 2 of 3"));
    assert!(fake.created.is_empty(), "no item below max_attempts");
}

#[test]
fn a_changed_tree_restarts_the_attempts() {
    let read = Read::default().claimed("t1", "6502", Some(&prev_note(2))).0;
    let mut fake = Fake::new(&read);
    fake.trees.insert("t1".into(), "tree-b".into());
    let pass = Pass::new(true);
    pass.forge
        .push_run_view(Ok(run(6502, "completed", Some("failure"))));
    pass.run(&mut fake, &read);
    let written = fake.note(&task("t1"));
    assert_eq!((written.attempts, written.tree.as_str()), (1, "tree-b"));
    assert!(fake.body(&task("t1")).unwrap().get("state").is_none());

    // A tree that cannot be read keeps the previous note's, so the count goes on.
    let mut fake = Fake::new(&read);
    fake.trees.clear();
    let pass = Pass::new(true);
    pass.forge
        .push_run_view(Ok(run(6502, "completed", Some("failure"))));
    pass.run(&mut fake, &read);
    assert_eq!(fake.note(&task("t1")).attempts, 3);
}

#[test]
fn a_timed_out_run_gives_job_time_limit() {
    let read = Read::default().claimed("t1", "6502", None).0;
    let mut fake = Fake::new(&read);
    let pass = Pass::new(true);
    pass.forge
        .push_run_view(Ok(run(6502, "completed", Some("timed_out"))));

    pass.run(&mut fake, &read);

    let written = fake.note(&task("t1"));
    assert_eq!(written.class, EndClass::JobTimeLimit);
    assert_eq!(written.attempts, 1);
    assert_eq!(written.tree, TREE);
}

#[test]
fn a_cancel_record_gives_cancelled_and_is_deleted_after_the_cede() {
    let read = Read::default()
        .claimed("t1", "6502", None)
        .put(hosted("cancel-6502"), "at = 1\n")
        .0;
    let mut fake = Fake::new(&read);
    let pass = Pass::new(true);
    pass.forge
        .default_run_view(Ok(run(6502, "completed", Some("cancelled"))));

    pass.run(&mut fake, &read);

    let written = fake.note(&task("t1"));
    assert_eq!(written, note::after(None, end(EndClass::Cancelled), TREE));
    assert_eq!(
        (written.attempts, written.cancels),
        (0, 1),
        "a first cancel does not count"
    );
    assert_eq!(
        fake.writes(),
        vec!["cede", "delete refs/bongos/state/v1/hosted/cancel-6502"]
    );
    assert_eq!(pass.views(), 1, "one view per run");
}

#[test]
fn a_cancel_record_of_a_live_or_held_run_is_kept() {
    let read = Read::default()
        .claimed("t1", "6502", None)
        .put(hosted("cancel-6502"), "at = 1\n")
        .put(hosted("cancel-7000"), "at = 1\n")
        .0;
    let mut fake = Fake::new(&read);
    let pass = Pass::new(true);
    pass.forge.push_run_view(Ok(run(6502, "in_progress", None)));
    pass.forge.push_run_view(Ok(run(7000, "queued", None)));

    pass.run(&mut fake, &read);

    assert!(fake.writes().is_empty(), "{:?}", fake.log);
}

/// The claims every pass leaves alone: a live run, no run, a PC engine, a forge error and a
/// not-found answer.
fn left_alone_read() -> Records {
    Read::default()
        .put(task("live"), &claim("hosted-build-2", Some("100"), None))
        .put(task("no-run"), &claim("hosted-build-3", None, None))
        .put(task("pc"), &claim("kyle-desktop", Some("300"), None))
        .put(task("error"), &claim("hosted-build-4", Some("400"), None))
        .put(task("gone"), &claim("hosted-build-5", Some("500"), None))
        .0
}

/// The provider's answers for [`left_alone_read`], in the order the claims are read (by task).
fn left_alone_forge(pass: &Pass) {
    pass.forge.push_run_view(Err(ForgeError::Offline)); // run 400, "error"
    pass.forge.push_run_view(Err(ForgeError::NotFound)); // run 500, "gone"
    pass.forge.push_run_view(Ok(run(100, "in_progress", None))); // run 100, "live"
}

fn unknown_lines(report: &SeamReport) -> usize {
    report
        .notes
        .iter()
        .filter(|line| line.contains("unknown:"))
        .count()
}

#[test]
fn live_runless_pc_error_and_not_found_claims_are_left_alone_and_unknowns_reported_past_the_grace()
{
    let read = left_alone_read();
    let mut fake = Fake::new(&read);
    let pass = Pass::new(true);
    left_alone_forge(&pass);

    let first = pass.run(&mut fake, &read);

    assert!(fake.writes().is_empty(), "{:?}", fake.log);
    assert!(first.gave_back.is_empty());
    assert_eq!(unknown_lines(&first), 0, "not before the grace: {first:?}");
    assert!(
        has(
            &first,
            "task no-run held by hosted-build-3 names no hosted run"
        ),
        "{first:?}"
    );
    assert!(!has(&first, "task pc "), "{first:?}");
    assert_eq!(
        pass.views(),
        3,
        "the PC's and the runless claims ask nothing"
    );
    let seen = first.claims_seen.unwrap();
    assert_eq!(
        seen.iter()
            .map(|entry| (entry.task.as_str(), entry.at))
            .collect::<Vec<_>>(),
        vec![("error", NOW), ("gone", NOW)]
    );

    // Later passes with those first sightings in the record: one minute before the grace ends,
    // nothing is said; at the grace and long after, both are reported and never given back.
    let grace = u64::from(pass.settings.timing.unknown_run_grace_minutes) * 60;
    for (age, reported) in [(grace - 60, 0), (grace, 2), (100 * grace, 2)] {
        let record = PassRecord {
            claims_seen: seen
                .iter()
                .map(|entry| ClaimSeen {
                    at: NOW - age,
                    ..entry.clone()
                })
                .collect(),
            ..PassRecord::default()
        };
        let read = Read(left_alone_read())
            .put(hosted(PASS_RECORD), &record.to_toml_string())
            .0;
        let mut fake = Fake::new(&read);
        let later = Pass::new(true);
        left_alone_forge(&later);
        let report = later.run(&mut fake, &read);
        assert!(fake.writes().is_empty(), "{:?}", fake.log);
        assert!(report.gave_back.is_empty());
        assert_eq!(unknown_lines(&report), reported, "age {age}: {report:?}");
        assert_eq!(
            report
                .claims_seen
                .unwrap()
                .iter()
                .map(|entry| entry.at)
                .collect::<Vec<_>>(),
            vec![NOW - age, NOW - age],
            "the first sighting is kept"
        );
    }
}

#[test]
fn a_claim_commit_seen_anew_starts_its_grace_again() {
    let record = PassRecord {
        claims_seen: vec![ClaimSeen {
            task: "error".into(),
            version: "an-older-commit".into(),
            at: NOW - 1_000_000,
        }],
        ..PassRecord::default()
    };
    let read = Read(left_alone_read())
        .put(hosted(PASS_RECORD), &record.to_toml_string())
        .0;
    let mut fake = Fake::new(&read);
    let pass = Pass::new(true);
    left_alone_forge(&pass);
    let report = pass.run(&mut fake, &read);
    assert_eq!(unknown_lines(&report), 0, "{report:?}");
    let seen = report.claims_seen.unwrap();
    assert!(seen.iter().all(|entry| entry.at == NOW), "{seen:?}");
}

#[test]
fn a_needs_you_item_with_an_invalid_id_is_skipped_and_the_others_are_still_written() {
    let halted = "state = \"halted\"\n[note]\nattempts = 3\nclass = \"runner-lost\"\ntree = \"x\"\ncancels = 0\n";
    let read = Read::default()
        .put(task("has space"), halted)
        .put(task("good"), halted)
        .0;
    let mut fake = Fake::new(&read);
    let pass = Pass::new(true);
    let report = pass.run(&mut fake, &read);
    assert!(has(&report, "task has space was skipped"), "{report:?}");
    assert!(!has(&report, "could not be read"), "{report:?}");
    assert_eq!(fake.created.len(), 1, "{:?}", fake.created);
    let RecordKey::Inbox(id) = &fake.created[0].0 else {
        panic!("not an inbox key");
    };
    assert!(id.contains("good"), "{id}");
}

#[test]
fn the_last_attempt_halts_and_writes_exactly_one_needs_you_item() {
    let read = Read::default().claimed("t1", "6502", Some(&prev_note(2))).0;
    let mut fake = Fake::new(&read);
    let pass = Pass::new(true);
    pass.forge
        .default_run_view(Ok(run(6502, "completed", Some("failure"))));

    let report = pass.run(&mut fake, &read);

    let released = fake.body(&task("t1")).unwrap();
    assert_eq!(released["state"].as_str(), Some("halted"));
    let written = fake.note(&task("t1"));
    assert_eq!(written.attempts, 3);
    assert!(
        report.gave_back[0].contains("halted for a person"),
        "{report:?}"
    );
    assert_eq!(fake.created.len(), 1);
    let (key, body) = &fake.created[0];
    assert_eq!(*key, RecordKey::Inbox(needs_you_id("t1", &written)));
    let item = bongos_inbox_model::remote::RemoteItem::parse(body).unwrap();
    let parsed = bongos_inbox_model::format::parse(item.item().unwrap().as_bytes()).unwrap();
    assert_eq!(parsed.kind, NEEDS_YOU_KIND);
    assert_eq!(parsed.target.as_deref(), Some("task:t1"));
    assert!(
        parsed
            .extra
            .contains(&("project".to_string(), "project-1".to_string()))
    );
    assert_eq!(fake.writes()[0], "cede", "the item comes after the cede");

    // The next pass finds the kept halted record and its item: nothing more is written.
    let next = fake.records.clone();
    let again = Pass::new(true);
    again.run(&mut fake, &next);
    assert_eq!(fake.created.len(), 1, "exactly one item");
    assert_eq!(
        again.views(),
        0,
        "a released record asks the provider nothing"
    );
}

#[test]
fn an_item_not_written_after_the_cede_is_written_by_the_next_pass() {
    let read = Read::default().claimed("t1", "6502", Some(&prev_note(2))).0;
    let mut fake = Fake::new(&read);
    fake.create_error = Some("the remote cannot be reached".into());
    let pass = Pass::new(true);
    pass.forge
        .default_run_view(Ok(run(6502, "completed", Some("failure"))));
    let report = pass.run(&mut fake, &read);
    assert_eq!(fake.cedes.len(), 1);
    assert!(fake.created.is_empty());
    assert!(has(&report, "the next pass writes it"), "{report:?}");

    fake.create_error = None;
    let next = fake.records.clone();
    Pass::new(true).run(&mut fake, &next);
    assert_eq!(fake.created.len(), 1, "from the kept halted record");
}

#[test]
fn a_new_job_of_the_slot_that_re_took_the_task_is_left_alone() {
    // Run 6502 died; run 6503 of the same slot re-took the task: its claim names a live run.
    let read = Read::default().claimed("t1", "6503", Some(&prev_note(1))).0;
    let mut fake = Fake::new(&read);
    let pass = Pass::new(true);
    pass.forge.push_run_view(Ok(run(6503, "in_progress", None)));
    let report = pass.run(&mut fake, &read);
    assert!(fake.writes().is_empty(), "{:?}", fake.log);
    assert!(report.gave_back.is_empty());
}

#[test]
fn a_claim_that_changed_between_read_and_cede_is_left_for_the_next_pass() {
    let read = Read::default().claimed("t1", "6502", None).0;
    let mut fake = Fake::new(&read);
    // The slot's new job re-took the task after the pass read it.
    fake.records.insert(
        task("t1"),
        Stored {
            version: "retaken".into(),
            body: claim(ENGINE, Some("6503"), None),
        },
    );
    let pass = Pass::new(true);
    pass.forge
        .default_run_view(Ok(run(6502, "completed", Some("failure"))));
    let report = pass.run(&mut fake, &read);
    assert!(fake.cedes.is_empty());
    assert!(report.gave_back.is_empty());
    assert!(has(&report, "left for the next pass"), "{report:?}");
    assert_eq!(fake.records[&task("t1")].version, "retaken");
}

#[test]
fn a_jobs_own_release_and_a_cede_have_one_winner_by_version() {
    let read = Read::default().claimed("t1", "6502", None).0;
    let pass = Pass::new(true);
    pass.forge
        .default_run_view(Ok(run(6502, "completed", Some("failure"))));

    // The job's release came first: the cede at the versions read is lost.
    let mut fake = Fake::new(&read);
    fake.records.remove(&lane_of(ENGINE));
    fake.records.insert(
        task("t1"),
        Stored {
            version: "released".into(),
            body: "[note]\nattempts = 1\nclass = \"runner-lost\"\ntree = \"x\"\ncancels = 0\n"
                .into(),
        },
    );
    pass.run(&mut fake, &read);
    assert!(fake.cedes.is_empty());
    assert_eq!(fake.records[&task("t1")].version, "released");

    // The cede came first: both refs moved, so a release at the versions the job read is lost.
    let mut fake = Fake::new(&read);
    pass.run(&mut fake, &read);
    assert_eq!(fake.cedes.len(), 1);
    assert_ne!(fake.records[&task("t1")].version, read[&task("t1")].version);
    assert!(!fake.records.contains_key(&lane_of(ENGINE)));
}

#[test]
fn two_passes_over_one_read_cede_once() {
    let read = Read::default().claimed("t1", "6502", None).0;
    let mut fake = Fake::new(&read);
    let pass = Pass::new(true);
    pass.forge
        .default_run_view(Ok(run(6502, "completed", Some("failure"))));
    let first = pass.run(&mut fake, &read);
    let second = pass.run(&mut fake, &read);
    assert_eq!(fake.cedes.len(), 1);
    assert_eq!(first.gave_back.len(), 1);
    assert!(second.gave_back.is_empty(), "{second:?}");
}

#[test]
fn with_health_actions_off_or_report_the_same_cases_are_only_reported() {
    for report_only in [false, true] {
        let read = Read(left_alone_read())
            .claimed("t1", "6502", Some(&prev_note(2)))
            .put(
                task("halted"),
                "state = \"halted\"\n[note]\nattempts = 3\nclass = \"runner-lost\"\ntree = \"x\"\ncancels = 0\n",
            )
            .put(hosted("cancel-6700"), "at = 1\n")
            .0;
        let mut fake = Fake::new(&read);
        fake.locks = vec![("release".into(), lock("hosted-build-9"))];
        // health_actions off, then on under --report.
        let mut pass = Pass::new(report_only);
        pass.report_only = report_only;
        left_alone_forge(&pass);
        pass.forge
            .default_run_view(Ok(run(6502, "completed", Some("failure"))));

        let report = pass.run(&mut fake, &read);

        assert!(fake.writes().is_empty(), "{:?}", fake.log);
        assert_eq!(fake.records, read);
        assert!(report.gave_back.is_empty());
        for text in [
            "would give back task t1",
            "halted for a person",
            "would deliver a needs-you item for halted task halted",
            "would deliver a needs-you item for halted task t1",
            "would delete hosted/cancel-6700",
            "would break the expired lock release",
            "names no hosted run",
        ] {
            assert!(has(&report, text), "{text}: {report:?}");
        }
    }
}

#[test]
fn an_empty_state_does_nothing() {
    let read = Read::default()
        .put(task("free"), "")
        .put(hosted(PASS_RECORD), &PassRecord::default().to_toml_string())
        .0;
    let mut fake = Fake::new(&read);
    let pass = Pass::new(true);
    let report = pass.run(&mut fake, &read);
    assert!(fake.log.is_empty(), "{:?}", fake.log);
    assert!(pass.forge.calls().is_empty());
    assert_eq!(
        report,
        SeamReport {
            claims_seen: Some(Vec::new()),
            ..SeamReport::default()
        }
    );
}

#[test]
fn a_remote_error_ends_the_step_and_leaves_every_claim() {
    let read = Read::default()
        .claimed("t1", "6502", Some(&prev_note(2)))
        .put(task("t2"), &claim("hosted-build-2", Some("6600"), None))
        .put(lane_of("hosted-build-2"), &lane_body("t2"))
        .put(hosted("cancel-6600"), "at = 1\n")
        .0;
    let mut fake = Fake::new(&read);
    fake.cede_error = Some(WriteError::Remote("the remote cannot be reached".into()));
    fake.locks = vec![("release".into(), lock("hosted-build-9"))];
    let pass = Pass::new(true);
    pass.forge
        .push_run_view(Ok(run(6502, "completed", Some("failure"))));
    pass.forge
        .push_run_view(Ok(run(6600, "completed", Some("failure"))));
    let report = pass.run(&mut fake, &read);
    assert_eq!(fake.writes(), vec!["cede"], "one try, then nothing");
    assert_eq!(fake.records, read, "every claim stays");
    assert!(report.gave_back.is_empty());

    // A failed read of a lane ref the pass's read lacks ends it before any cede.
    let read = Read::default()
        .put(task("t1"), &claim(ENGINE, Some("6502"), None))
        .0;
    let mut fake = Fake::new(&read);
    fake.read_error = Some("offline".into());
    let pass = Pass::new(true);
    pass.forge
        .default_run_view(Ok(run(6502, "completed", Some("failure"))));
    let report = pass.run(&mut fake, &read);
    assert!(fake.writes().is_empty(), "{:?}", fake.log);
    assert!(has(&report, "every claim stays"), "{report:?}");
}

#[test]
fn a_lane_ref_outside_the_read_is_read_and_a_retained_claim_is_left() {
    // The claim's lane ref is not in the pass's read (a slot past the cap): it is read fresh.
    let read = Read::default()
        .put(task("t1"), &claim(ENGINE, Some("6502"), None))
        .0;
    let lane_at = |fake: &mut Fake, version: &str, body: String| {
        fake.records.insert(
            lane_of(ENGINE),
            Stored {
                version: version.into(),
                body,
            },
        );
    };
    let mut fake = Fake::new(&read);
    lane_at(&mut fake, "lane-1", lane_body("t1"));
    let pass = Pass::new(true);
    pass.forge
        .default_run_view(Ok(run(6502, "completed", Some("failure"))));
    pass.run(&mut fake, &read);
    assert_eq!(fake.cedes.len(), 1);
    assert_eq!(fake.cedes[0][1].expected, "lane-1");

    // A lane ref that is gone, or names another task: a retained claim, left for a person.
    for lane in [None, Some(lane_body("t9"))] {
        let mut fake = Fake::new(&read);
        if let Some(body) = lane {
            lane_at(&mut fake, "lane-2", body);
        }
        let report = pass.run(&mut fake, &read);
        assert!(fake.cedes.is_empty());
        assert!(has(&report, "left for a person"), "{report:?}");
    }
}

#[test]
fn only_expired_locks_of_hosted_engines_with_no_live_run_are_broken_at_the_record_seen() {
    let read = Read::default()
        .put(task("t1"), &claim("hosted-build-3", Some("300"), None))
        .put(lane_of("hosted-build-3"), &lane_body("t1"))
        .0;
    let locks = vec![
        ("dead-slot".to_string(), lock("hosted-build-1")),
        ("live-slot".to_string(), lock("hosted-build-2")),
        ("live-claim".to_string(), lock("hosted-build-3")),
        ("pc".to_string(), lock("kyle-desktop")),
        ("verify".to_string(), lock("hosted-verify")),
        ("earlier-pass".to_string(), lock(DISPATCHER_ENGINE)),
    ];
    let mut fake = Fake::new(&read);
    fake.locks = locks.clone();
    let mut pass = Pass::new(true);
    pass.runs = vec![
        run(1, "completed", Some("failure")),
        RunInfo {
            name: "bongos build-2".into(),
            ..run(2, "in_progress", None)
        },
    ];
    pass.forge.push_run_view(Ok(run(300, "in_progress", None)));
    pass.run(&mut fake, &read);
    assert_eq!(
        fake.broken,
        vec![
            ("dead-slot".to_string(), lock("hosted-build-1")),
            ("earlier-pass".to_string(), lock(DISPATCHER_ENGINE)),
        ]
    );

    // Without a whole runs listing (a rate limit) no lock is broken.
    let mut fake = Fake::new(&read);
    fake.locks = locks;
    let mut pass = Pass::new(true);
    pass.listed = false;
    pass.forge.push_run_view(Ok(run(300, "in_progress", None)));
    pass.run(&mut fake, &read);
    assert!(fake.broken.is_empty());
}

#[test]
fn a_rate_limit_stops_the_run_views_and_cedes_nothing() {
    let read = Read::default()
        .claimed("t1", "6502", None)
        .put(task("t2"), &claim("hosted-build-2", Some("6600"), None))
        .put(lane_of("hosted-build-2"), &lane_body("t2"))
        .0;
    let mut fake = Fake::new(&read);
    let pass = Pass::new(true);
    pass.forge
        .push_run_view(Err(ForgeError::RateLimited { resets_at: None }));
    pass.forge
        .default_run_view(Ok(run(6600, "completed", Some("failure"))));
    pass.run(&mut fake, &read);
    assert_eq!(pass.views(), 1);
    assert!(fake.writes().is_empty(), "{:?}", fake.log);
}

/// The pass's own store, over the records the health step's fake writes too.
struct Store {
    records: RefCell<Records>,
    reads: RefCell<u32>,
}

impl PassStore for Store {
    fn read_fresh(&self, keys: &[RecordKey]) -> Result<Records, String> {
        *self.reads.borrow_mut() += 1;
        let records = self.records.borrow();
        Ok(keys
            .iter()
            .filter_map(|key| Some((key.clone(), records.get(key)?.clone())))
            .collect())
    }

    fn list_hosted(&self) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }

    fn swap(&self, writes: Vec<PassWrite>) -> Result<(), String> {
        let mut records = self.records.borrow_mut();
        for write in writes {
            records.insert(
                write.key,
                Stored {
                    version: "pass".into(),
                    body: write.body,
                },
            );
        }
        Ok(())
    }
}

/// The pass's seams: the health step over a fake that shares the store's records.
struct Seams<'a> {
    store: &'a Store,
}

impl PassSeams for Seams<'_> {
    fn health(&mut self, input: &SeamInput) -> SeamReport {
        let mut fake = Fake::new(&self.store.records.borrow());
        let report = give_back(&mut fake, input);
        *self.store.records.borrow_mut() = fake.records;
        report
    }
}

fn pass_options(actions: bool) -> PassOptions {
    let mut settings = settings(actions);
    settings.caps.kinds.insert("build".into(), 1);
    PassOptions {
        engine: DISPATCHER_ENGINE.into(),
        report_only: false,
        now: NOW,
        settings,
        kinds: vec!["build".into()],
        task_ids: vec!["t1".into(), "lost".into()],
        repo: RepoRef::parse("owner/project").unwrap(),
        git_ref: "main".into(),
        call: CallOptions::default(),
        queues: Vec::new(),
    }
}

#[test]
fn the_pass_record_names_what_health_gave_back_and_keeps_first_sightings() {
    for actions in [true, false] {
        let read = Read::default()
            .claimed("t1", "6502", None)
            .put(task("lost"), &claim("hosted-build-7", Some("700"), None))
            .0;
        let store = Store {
            records: RefCell::new(read),
            reads: RefCell::new(0),
        };
        let forge = FakeForge::new();
        forge.default_runs_list(Ok(Vec::new()));
        forge.push_run_view(Err(ForgeError::NotFound)); // run 700, "lost"
        forge.push_run_view(Ok(run(6502, "completed", Some("failure"))));
        // The plan sees the claim given back once its lane ref is gone.
        let explain = |records: &Records| -> BTreeMap<String, Vec<WorkItem>> {
            if records.contains_key(&lane_of(ENGINE)) {
                BTreeMap::new()
            } else {
                BTreeMap::from([("build".to_string(), vec![WorkItem::default()])])
            }
        };
        let report = run_pass(
            &store,
            &*forge,
            &mut Seams { store: &store },
            &explain,
            &pass_options(actions),
        )
        .unwrap();
        let record = report.record.clone().unwrap();
        assert_eq!(
            record.claims_seen,
            vec![ClaimSeen {
                task: "lost".into(),
                version: store.records.borrow()[&task("lost")].version.clone(),
                at: NOW,
            }]
        );
        if actions {
            assert_eq!(record.gave_back.len(), 1, "{record:?}");
            assert!(record.gave_back[0].starts_with("task t1 of hosted-build-1"));
            assert_eq!(
                *store.reads.borrow(),
                2,
                "the plan reads again after a give-back"
            );
            assert_eq!(report.plan.starts.len(), 0, "dispatch is off");
            assert!(
                report.text().contains("gave back: task t1"),
                "{}",
                report.text()
            );
        } else {
            assert!(record.gave_back.is_empty());
            assert!(
                record
                    .skipped
                    .iter()
                    .any(|line| line.contains("would give back task t1")),
                "{record:?}"
            );
            assert_eq!(*store.reads.borrow(), 1);
        }
        assert!(record.canceled.is_empty());
    }
}

#[test]
fn a_cancel_record_of_a_run_that_is_not_live_and_not_held_is_deleted() {
    // No claim names either run: one completed, one the provider no longer knows.
    let read = Read::default()
        .put(hosted("cancel-6502"), "at = 1\n")
        .put(hosted("cancel-6503"), "at = 1\n")
        .put(hosted("cancel-6504"), "at = 1\n")
        .0;
    let mut fake = Fake::new(&read);
    let pass = Pass::new(true);
    // In the order the records are read (by name).
    pass.forge
        .push_run_view(Ok(run(6502, "completed", Some("cancelled"))));
    pass.forge.push_run_view(Err(ForgeError::NotFound));
    pass.forge.push_run_view(Ok(run(6504, "in_progress", None)));

    let report = pass.run(&mut fake, &read);

    assert_eq!(
        fake.writes(),
        vec![
            "delete refs/bongos/state/v1/hosted/cancel-6502",
            "delete refs/bongos/state/v1/hosted/cancel-6503",
        ],
        "{report:?}"
    );
    assert!(
        fake.records.contains_key(&hosted("cancel-6504")),
        "a live run's record is kept"
    );
    assert!(has(&report, "deleted hosted/cancel-6503"));

    // With the actions off the same records are only reported.
    let mut fake = Fake::new(&read);
    let pass = Pass::new(false);
    pass.forge
        .push_run_view(Ok(run(6502, "completed", Some("cancelled"))));
    pass.forge.push_run_view(Err(ForgeError::NotFound));
    pass.forge.push_run_view(Ok(run(6504, "in_progress", None)));
    let report = pass.run(&mut fake, &read);
    assert!(fake.writes().is_empty(), "{:?}", fake.log);
    assert!(has(&report, "would delete hosted/cancel-6502"));
    assert!(has(&report, "would delete hosted/cancel-6503"));
}
