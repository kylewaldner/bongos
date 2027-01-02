use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use bongos_forge::{CallOptions, FakeForge, ForgeError, RepoRef, RunInfo};
use bongos_hosted_model::dispatch::WorkItem;
use bongos_hosted_model::healing::{Ending, Filed, HealthStop, StopFacts, StopFired, StopSource};
use bongos_hosted_model::note::{self, EndClass, HostedNote, RunEnd, UsageReset};
use bongos_hosted_model::{HostedSettings, SelfHealing};
use bongos_project_repo_model::authority::{EngineId, LockRecord, RecordKey};

use crate::dispatch::{
    ClaimSeen, DISPATCHER_ENGINE, LockSeen, PASS_RECORD, PassOptions, PassRecord, PassSeams,
    PassStore, PassWrite, Records, SeamInput, SeamReport, Stored, run_pass,
};
use crate::finish::class_word;
use crate::health::*;
use crate::triggers::{FiringClaim, FiringRecord, finished_firings};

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

fn work_ahead(child: &str) -> RecordKey {
    RecordKey::WorkAhead(child.to_string())
}

/// The work-ahead record of `child` (ahead of `t1`) held by the lane of `engine` in run `run`.
fn ahead_claim(engine: &str, run: &str) -> String {
    let mut table = toml::Table::new();
    table.insert("parent".into(), "t1".into());
    table.insert("edge".into(), "after".into());
    table.insert("engine".into(), engine.into());
    table.insert("lane".into(), LANE.into());
    table.insert("runs_on".into(), "bongos-smoke".into());
    let mut value = toml::Table::new();
    value.insert("run_id".into(), run.into());
    value.insert("attempt".into(), 1.into());
    value.insert(
        "url".into(),
        format!("https://example.invalid/runs/{run}").into(),
    );
    table.insert("run".into(), toml::Value::Table(value));
    toml::to_string(&table).unwrap()
}

/// The lane ref of a lane working `child` ahead of its parent.
fn ahead_lane_body(child: &str) -> String {
    format!("task = \"{child}\"\nwork_ahead = true\nruns_on = \"bongos-smoke\"\n")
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
        limit_ends: 0,
        usage_ends: 0,
        give_backs: 0,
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
    /// Every lock the store lists, expired or not ([`HealthSeams::listed_locks`]).
    listed_locks: Vec<(String, LockRecord)>,
    broken: Vec<(String, LockRecord)>,
    trees: BTreeMap<String, String>,
    cede_error: Option<WriteError>,
    create_error: Option<String>,
    read_error: Option<String>,
    rewrite_error: Option<WriteError>,
    delete_error: Option<WriteError>,
    /// Why the fix queue's record cannot be read, or a release cannot be made.
    queue_read_error: Option<String>,
    release_error: Option<String>,
    /// The fix queue, while self-healing has a sink to file through.
    queue: Option<FakeQueue>,
    /// Every filing that answered, with its facts, in order.
    filed: Vec<(StopFacts, Filed)>,
    /// Every stop the project's triggers were fired for, in order, and why a firing fails.
    fired: Vec<StopFacts>,
    fire_error: Option<String>,
    /// Whether a run at the job time limit is one stop (`github_lanes.run_reporting`).
    reports_limits: bool,
    /// Every fix-queue item given back: queue, seq, holder, run id and why, in order.
    items_given_back: Vec<(String, u64, String, String, String)>,
    /// The `now` of every retry sweep, in order.
    sweeps: Vec<u64>,
}

/// A fix queue that de-duplicates its stops on their signature, as the real sink's queue does.
#[derive(Default)]
struct FakeQueue {
    /// The signature of each item's stops, by item sequence (from 1).
    items: Vec<String>,
    stops: Vec<u32>,
    fails: bool,
    /// Answers every stop as one only a person can act on.
    person: bool,
}

impl FakeQueue {
    fn file(&mut self, facts: &StopFacts) -> Result<Filed, String> {
        if self.fails {
            return Err("the fix queue cannot be reached".to_string());
        }
        let signature = facts.signature();
        let (seq, new) = match self.items.iter().position(|item| *item == signature) {
            Some(at) => {
                self.stops[at] += 1;
                (at + 1, false)
            }
            None => {
                self.items.push(signature);
                self.stops.push(1);
                (self.items.len(), true)
            }
        };
        Ok(Filed {
            id: format!("fixes#{seq}.{}", self.stops[seq - 1]),
            item: format!("fixes#{seq}"),
            new,
            person: self.person || facts.person_must_act(false).is_some(),
            stops: self.stops[seq - 1],
        })
    }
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
        for write in &writes {
            let current = self.records.get(&write.key).map(|stored| &stored.version);
            if current != Some(&write.expected) {
                return Err(WriteError::Lost("contention".into()));
            }
        }
        // The store's rule: a hosted lane ref deleted with a rewrite of the record it holds (its
        // task's, or for a lane working a leaf ahead, the leaf's work-ahead record), in one
        // change.
        let ceded: Vec<&CedeWrite> = writes
            .iter()
            .filter(|write| {
                matches!(&write.key, RecordKey::Lane { engine, .. } if engine.is_hosted())
                    && write.body.is_none()
            })
            .collect();
        assert_eq!((ceded.len(), writes.len()), (1, 2), "{writes:?}");
        let lane = self.body(&ceded[0].key);
        let named = lane
            .as_ref()
            .and_then(|lane| lane.get("task")?.as_str().map(str::to_string))
            .unwrap_or_default();
        let ahead = lane
            .as_ref()
            .and_then(|lane| lane.get("work_ahead")?.as_bool())
            .unwrap_or(false);
        let held = if ahead {
            RecordKey::WorkAhead(named)
        } else {
            task(&named)
        };
        let rewritten = writes
            .iter()
            .filter(|write| write.key == held && write.body.is_some())
            .count();
        if rewritten != 1 {
            return Err(WriteError::Remote(format!("denied: {writes:?}")));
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
        if let Some(error) = &self.delete_error {
            return Err(error.clone());
        }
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

    fn listed_locks(&mut self) -> Result<Vec<(String, LockRecord)>, WriteError> {
        Ok(self.listed_locks.clone())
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

    fn rewrite(&mut self, key: &RecordKey, version: &str, body: &str) -> Result<(), WriteError> {
        self.log.push(format!("rewrite {}", key.ref_name()));
        if let Some(error) = &self.rewrite_error {
            return Err(error.clone());
        }
        if self.records.get(key).map(|stored| stored.version.as_str()) != Some(version) {
            return Err(WriteError::Lost("contention".into()));
        }
        let version = self.version();
        self.records.insert(
            key.clone(),
            Stored {
                version,
                body: body.to_string(),
            },
        );
        Ok(())
    }

    fn files_stops(&self) -> bool {
        self.queue.is_some()
    }

    fn reports_time_limits(&self) -> bool {
        self.reports_limits
    }

    fn file_stop(&mut self, facts: &StopFacts) -> Result<Filed, String> {
        self.log.push(format!(
            "file {}",
            facts.task.as_deref().unwrap_or_default()
        ));
        let queue = self.queue.as_mut().expect("filed only with a queue");
        let filed = queue.file(facts)?;
        self.filed.push((facts.clone(), filed.clone()));
        Ok(filed)
    }

    fn person_must_act(&self, facts: &StopFacts) -> bool {
        self.queue.as_ref().is_some_and(|queue| queue.person)
            || facts.person_must_act(false).is_some()
    }

    fn fire_stop_triggers(&mut self, facts: &StopFacts) -> Result<Vec<StopFired>, String> {
        if let Some(error) = &self.fire_error {
            return Err(error.clone());
        }
        self.fired.push(facts.clone());
        Ok(vec![StopFired {
            trigger: "page".into(),
            item: "alerts#1".into(),
            folded: false,
        }])
    }

    /// The fake queue record is one line per item: `<name> <state> [<evidence path>...]`.
    fn ended_items(&mut self, queue: &str, body: &str) -> Result<Vec<EndedItem>, String> {
        self.log.push(format!("read queue {queue}"));
        if let Some(error) = &self.queue_read_error {
            return Err(error.clone());
        }
        Ok(body
            .lines()
            .filter_map(|line| {
                let mut words = line.split_whitespace();
                let name = words.next()?.to_string();
                let state = words.next()?;
                ["done", "closed"].contains(&state).then(|| EndedItem {
                    name,
                    evidence: words.map(str::to_string).collect(),
                })
            })
            .collect())
    }

    fn live_evidence(&mut self, _queue: &str, body: &str) -> Option<BTreeSet<String>> {
        Some(
            body.lines()
                .filter_map(|line| {
                    let mut words = line.split_whitespace();
                    let _name = words.next()?;
                    let state = words.next()?;
                    (!["done", "closed"].contains(&state)).then_some(words)
                })
                .flatten()
                .map(str::to_string)
                .collect(),
        )
    }

    fn give_back_item(
        &mut self,
        queue: &str,
        seq: u64,
        holder: &str,
        run_id: &str,
        why: &str,
    ) -> Result<bool, WriteError> {
        self.log.push(format!("give back {queue}#{seq}"));
        self.items_given_back.push((
            queue.to_string(),
            seq,
            holder.to_string(),
            run_id.to_string(),
            why.to_string(),
        ));
        Ok(true)
    }

    fn retry_sweep(&mut self, now: u64) -> Result<Vec<String>, WriteError> {
        self.sweeps.push(now);
        Ok(Vec::new())
    }

    /// As the store's release: one swap of a record kept halted and held by `item`.
    fn release_held(&mut self, task_id: &str, item: &str) -> Result<bool, String> {
        self.log.push(format!("release {task_id} {item}"));
        if let Some(error) = &self.release_error {
            return Err(error.clone());
        }
        let key = task(task_id);
        let Some(mut table) = self.body(&key) else {
            return Ok(false);
        };
        let held = !table.contains_key("lane")
            && table.get("state").and_then(|state| state.as_str()) == Some("halted");
        let Some(mut note) = table
            .get("note")
            .cloned()
            .and_then(|note| note.try_into::<HostedNote>().ok())
        else {
            return Ok(false);
        };
        if !held || note.held_by.as_deref() != Some(item) {
            return Ok(false);
        }
        note.attempts = 0;
        note.held_by = None;
        table.remove("state");
        table.insert("note".into(), toml::Value::try_from(&note).unwrap());
        let version = self.version();
        self.records.insert(
            key,
            Stored {
                version,
                body: toml::to_string(&table).unwrap(),
            },
        );
        Ok(true)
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
            kinds: &[],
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
        reset: UsageReset::Named,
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

/// The record of the fix queue `fixes` with one claimed item per `(seq, holder, run)`.
fn queue_body(items: &[(u64, &str, Option<&str>)]) -> String {
    let mut body = format!("sequence = {}\n", items.len());
    for (seq, holder, run) in items {
        body.push_str(&format!("\n[[items]]\nholder = \"{holder}\"\n"));
        if let Some(run) = run {
            body.push_str(&format!(
                "[items.run]\nrun_id = \"{run}\"\nattempt = 1\nurl = \"https://example.invalid/runs/{run}\"\n"
            ));
        }
        body.push_str(&format!(
            "[items.item]\nid = \"id-{seq}\"\nqueue = \"fixes\"\nseq = {seq}\nstate = \"claimed\"\n\
             attempts = 0\n[items.item.pushed]\nby = \"kim\"\nat = \"2027-01-15T07:00:00Z\"\n\
             [items.item.claim]\nrun = \"{}\"\nsince = \"2027-01-15T08:00:00Z\"\n\
             [items.item.claim.by]\nlane = \"build-1\"\n",
            run.unwrap_or("none")
        ));
    }
    body
}

#[test]
fn a_completed_runs_fix_item_is_given_back_and_live_or_desktop_items_are_left() {
    let read = Read::default().put(
        RecordKey::Queue("fixes".to_string()),
        &queue_body(&[
            (1, "hosted-build-1", Some("6502")),
            (2, "hosted-build-2", Some("100")),
            (3, "kyle-desktop", Some("7000")),
        ]),
    );
    let read = read.0;
    let mut fake = Fake::new(&read);
    let pass = Pass::new(true);
    pass.forge
        .push_run_view(Ok(run(6502, "completed", Some("failure"))));
    pass.forge.push_run_view(Ok(run(100, "in_progress", None)));

    pass.run(&mut fake, &read);

    assert_eq!(
        fake.items_given_back.len(),
        1,
        "{:?}",
        fake.items_given_back
    );
    let (queue, seq, holder, run_id, why) = &fake.items_given_back[0];
    assert_eq!(
        (queue.as_str(), *seq, holder.as_str(), run_id.as_str()),
        ("fixes", 1, "hosted-build-1", "6502")
    );
    assert!(why.contains("runner-lost"), "{why}");
    assert_eq!(pass.views(), 2, "the desktop holder's run is never viewed");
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

/// A full listing of [`crate::dispatch::RUNS_LIMIT`] completed `build` runs of slot 1, the
/// oldest created `oldest_age` seconds before `NOW`.
fn full_build_listing(oldest_age: u64) -> Vec<RunInfo> {
    (0..u64::from(crate::dispatch::RUNS_LIMIT))
        .map(|i| {
            let created = if i == 0 { NOW - oldest_age } else { NOW - 60 };
            RunInfo {
                created_at: chrono::DateTime::from_timestamp(created as i64, 0)
                    .unwrap()
                    .to_rfc3339(),
                ..run(1000 + i, "completed", Some("success"))
            }
        })
        .collect()
}

#[test]
fn an_expired_slot_lock_whose_run_may_be_older_than_a_full_listing_is_not_broken() {
    let read = Read::default().0;
    let mut fake = Fake::new(&read);
    fake.locks = vec![("old-slot".to_string(), lock("hosted-build-5"))];
    let mut pass = Pass::new(true);
    // The newest runs of the workflow, all of slot 1, reach back one hour: a live run of slot 5
    // started two hours ago is not among them.
    pass.runs = full_build_listing(3600);
    pass.run(&mut fake, &read);
    assert!(fake.broken.is_empty(), "{:?}", fake.broken);
}

#[test]
fn an_expired_slot_lock_absent_from_a_full_listing_that_covers_the_job_limit_is_broken() {
    let read = Read::default().0;
    let mut fake = Fake::new(&read);
    fake.locks = vec![("old-slot".to_string(), lock("hosted-build-5"))];
    let mut pass = Pass::new(true);
    let timing = &pass.settings.timing;
    let window = u64::from(timing.provider_job_limit_minutes + timing.queued_grace_minutes) * 60;
    pass.runs = full_build_listing(window);
    pass.run(&mut fake, &read);
    assert_eq!(
        fake.broken,
        vec![("old-slot".to_string(), lock("hosted-build-5"))]
    );
}

/// The pass record of an earlier pass that saw `dead-slot` (held by slot 1 at `taken_at`) `age`
/// seconds before `NOW`, as a one-record read.
fn lock_seen_read(taken_at: u64, age: u64) -> Records {
    let record = PassRecord {
        locks_seen: vec![LockSeen {
            name: "dead-slot".into(),
            holder: "hosted-build-1".into(),
            taken_at,
            at: NOW - age,
        }],
        ..PassRecord::default()
    };
    Read::default()
        .put(hosted(PASS_RECORD), &record.to_toml_string())
        .0
}

/// A pass whose newest slot 1 run failed (`live` false) or is still going (`live` true).
fn slot_one_pass(live: bool) -> Pass {
    let mut pass = Pass::new(true);
    pass.runs = vec![if live {
        run(1, "in_progress", None)
    } else {
        run(1, "completed", Some("failure"))
    }];
    pass
}

#[test]
fn a_lock_first_seen_this_pass_is_not_broken_and_its_sighting_is_kept() {
    let read = Read::default().0;
    let mut fake = Fake::new(&read);
    fake.listed_locks = vec![("dead-slot".to_string(), lock("hosted-build-1"))];
    let report = slot_one_pass(false).run(&mut fake, &read);
    assert!(fake.broken.is_empty(), "{:?}", fake.broken);
    let seen = report
        .locks_seen
        .clone()
        .unwrap_or_else(|| panic!("the report keeps the lock sightings: {report:?}"));
    assert_eq!(
        seen,
        vec![LockSeen {
            name: "dead-slot".into(),
            holder: "hosted-build-1".into(),
            taken_at: 1,
            at: NOW,
        }]
    );
}

#[test]
fn a_lock_seen_past_its_expiry_with_no_live_run_is_broken_and_keeps_its_sighting() {
    let read = lock_seen_read(1, 61);
    let mut fake = Fake::new(&read);
    fake.listed_locks = vec![("dead-slot".to_string(), lock("hosted-build-1"))];
    let report = slot_one_pass(false).run(&mut fake, &read);
    assert_eq!(
        fake.broken,
        vec![("dead-slot".to_string(), lock("hosted-build-1"))]
    );
    let seen = report
        .locks_seen
        .clone()
        .unwrap_or_else(|| panic!("the report keeps the lock sightings: {report:?}"));
    assert_eq!(
        seen.iter().map(|entry| entry.at).collect::<Vec<_>>(),
        vec![NOW - 61]
    );
}

#[test]
fn a_lock_taken_anew_since_its_sighting_is_not_broken() {
    // The sighting was of the lock taken at 7; the lock now is the one taken at 1.
    let read = lock_seen_read(7, 61);
    let mut fake = Fake::new(&read);
    fake.listed_locks = vec![("dead-slot".to_string(), lock("hosted-build-1"))];
    slot_one_pass(false).run(&mut fake, &read);
    assert!(fake.broken.is_empty(), "{:?}", fake.broken);
}

#[test]
fn an_old_sighted_lock_whose_holder_has_a_live_run_is_not_broken() {
    let read = lock_seen_read(1, 61);
    let mut fake = Fake::new(&read);
    fake.listed_locks = vec![("dead-slot".to_string(), lock("hosted-build-1"))];
    slot_one_pass(true).run(&mut fake, &read);
    assert!(fake.broken.is_empty(), "{:?}", fake.broken);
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
        budget: false,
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

/// A health step that releases one hold and keeps the kinds it was shown.
struct Releasing {
    kinds: Vec<String>,
}

impl PassSeams for Releasing {
    fn health(&mut self, input: &SeamInput) -> SeamReport {
        self.kinds = input.kinds.to_vec();
        SeamReport {
            holds_released: vec!["pool gpu: ticket 1 of hosted-build-1 (no live run)".into()],
            ..SeamReport::default()
        }
    }
}

#[test]
fn the_pass_report_names_the_released_holds_and_the_seams_see_the_kinds() {
    let store = Store {
        records: RefCell::new(Records::new()),
        reads: RefCell::new(0),
    };
    let forge = FakeForge::new();
    forge.default_runs_list(Ok(Vec::new()));
    let mut seams = Releasing { kinds: Vec::new() };
    let explain = |_: &Records| BTreeMap::new();

    let report = run_pass(&store, &*forge, &mut seams, &explain, &pass_options(true)).unwrap();

    assert_eq!(seams.kinds, ["build"]);
    assert!(
        report
            .text()
            .contains("released hold: pool gpu: ticket 1 of hosted-build-1 (no live run)"),
        "{}",
        report.text()
    );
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

const HALTED: &str = "state = \"halted\"\n[note]\nattempts = 3\nclass = \"runner-lost\"\ntree = \"x\"\ncancels = 0\n";

/// A pass that acts, with self-healing on.
fn healing_pass() -> Pass {
    let mut pass = Pass::new(true);
    pass.settings.self_healing = SelfHealing::on_for_tests("fixes");
    pass
}

/// The shared state of `read`, with a fix queue to file in.
fn healing_fake(read: &Records) -> Fake {
    Fake {
        queue: Some(FakeQueue::default()),
        ..Fake::new(read)
    }
}

fn queue_items(fake: &Fake) -> usize {
    fake.queue.as_ref().unwrap().items.len()
}

fn count(report: &SeamReport, text: &str) -> usize {
    report
        .notes
        .iter()
        .filter(|line| line.contains(text))
        .count()
}

/// One claim of each case left for a person, the unknown run's first seen `age` seconds ago: no
/// run, an unknown run, a lane ref gone and a lane ref naming another task.
fn left_for_a_person_read(age: u64) -> Records {
    let read = Read::default()
        .put(task("no-run"), &claim("hosted-build-3", None, None))
        .put(task("error"), &claim("hosted-build-4", Some("400"), None))
        .put(task("t-gone"), &claim("hosted-build-6", Some("600"), None))
        .put(task("t-other"), &claim("hosted-build-7", Some("700"), None))
        .put(lane_of("hosted-build-7"), &lane_body("t9"));
    let record = PassRecord {
        claims_seen: vec![ClaimSeen {
            task: "error".into(),
            version: read.0[&task("error")].version.clone(),
            at: NOW - age,
        }],
        ..PassRecord::default()
    };
    read.put(hosted(PASS_RECORD), &record.to_toml_string()).0
}

/// The provider's answers for [`left_for_a_person_read`], in the order the claims are read.
fn left_for_a_person_forge(pass: &Pass) {
    pass.forge.push_run_view(Err(ForgeError::Offline)); // run 400, "error"
    pass.forge
        .push_run_view(Ok(run(600, "completed", Some("failure"))));
    pass.forge
        .push_run_view(Ok(run(700, "completed", Some("failure"))));
}

fn grace(pass: &Pass) -> u64 {
    u64::from(pass.settings.timing.unknown_run_grace_minutes) * 60
}

#[test]
fn healing_files_each_case_left_for_a_person_once_per_pass_and_folds_on_the_next() {
    let pass = healing_pass();
    let read = left_for_a_person_read(grace(&pass));
    let mut fake = healing_fake(&read);
    left_for_a_person_forge(&pass);

    let first = pass.run(&mut fake, &read);

    assert_eq!(fake.records, read, "every claim stays: {:?}", fake.log);
    assert!(fake.cedes.is_empty() && fake.created.is_empty());
    let health = |stop| StopSource::Health(stop);
    assert_eq!(
        fake.filed
            .iter()
            .map(|(facts, _)| (facts.task.clone().unwrap(), facts.source.clone()))
            .collect::<Vec<_>>(),
        vec![
            ("error".to_string(), health(HealthStop::UnknownRun)),
            ("no-run".to_string(), health(HealthStop::NoRun)),
            ("t-gone".to_string(), health(HealthStop::LaneRefGone)),
            ("t-other".to_string(), health(HealthStop::LaneRefOther)),
        ]
    );
    assert!(fake.filed.iter().all(|(_, filed)| filed.new));
    assert_eq!(queue_items(&fake), 4);
    assert_eq!(
        count(&first, "filed in the fix queue as fixes#"),
        4,
        "{first:?}"
    );
    assert_eq!(count(&first, "left for a person"), 0, "{first:?}");
    assert_eq!(unknown_lines(&first), 0, "{first:?}");

    // The next pass files each again: folded into the same items, none new.
    let again = healing_pass();
    left_for_a_person_forge(&again);
    let second = again.run(&mut fake, &read);
    assert_eq!(fake.filed.len(), 8);
    let (one, two) = fake.filed.split_at(4);
    for ((_, before), (_, after)) in one.iter().zip(two) {
        assert_eq!(before.item, after.item);
        assert!(!after.new);
    }
    assert_eq!(queue_items(&fake), 4, "no duplicate item");
    assert_eq!(
        count(&second, "already in the fix queue as fixes#"),
        4,
        "{second:?}"
    );
    assert_eq!(fake.records, read);
}

#[test]
fn healing_the_last_attempt_files_attempts_reached_and_the_halted_record_names_the_item() {
    let read = Read::default().claimed("t1", "6502", Some(&prev_note(2))).0;
    let mut fake = healing_fake(&read);
    let pass = healing_pass();
    pass.forge
        .default_run_view(Ok(run(6502, "completed", Some("failure"))));

    let report = pass.run(&mut fake, &read);

    assert_eq!(fake.filed.len(), 1);
    let (facts, filed) = &fake.filed[0];
    assert_eq!(
        facts.source,
        StopSource::Health(HealthStop::AttemptsReached)
    );
    assert_eq!(facts.task.as_deref(), Some("t1"));
    assert_eq!(facts.run.as_deref(), Some("6502"));
    assert!(filed.new);
    assert_eq!(
        fake.writes(),
        vec!["file t1", "cede"],
        "filed before the one cede, and no inbox item"
    );
    assert_eq!(
        fake.body(&task("t1")).unwrap()["state"].as_str(),
        Some("halted")
    );
    let written = fake.note(&task("t1"));
    assert_eq!(written.attempts, 3);
    assert_eq!(written.held_by.as_deref(), Some("fixes#1"));
    assert_eq!(
        written.ending,
        Some(Ending::FixQueued {
            item: "fixes#1".into()
        })
    );
    assert!(fake.created.is_empty(), "{:?}", fake.created);
    assert!(
        report.gave_back[0].contains("fix queued: fixes#1"),
        "{report:?}"
    );

    // The next pass finds the record held: nothing is filed or written.
    let next = fake.records.clone();
    healing_pass().run(&mut fake, &next);
    assert_eq!(fake.filed.len(), 1, "a held record is not filed again");
    assert!(fake.created.is_empty());
    assert_eq!(fake.records, next);
}

#[test]
fn healing_a_crash_between_the_filing_and_the_cede_folds_and_marks_on_the_next_pass() {
    let read = Read::default().claimed("t1", "6502", Some(&prev_note(2))).0;
    let mut fake = healing_fake(&read);
    fake.cede_error = Some(WriteError::Remote("the runner died".into()));
    let pass = healing_pass();
    pass.forge
        .default_run_view(Ok(run(6502, "completed", Some("failure"))));

    pass.run(&mut fake, &read);
    assert_eq!(fake.filed.len(), 1);
    assert_eq!(fake.records, read, "the claim is left as it was");
    assert!(fake.created.is_empty());

    fake.cede_error = None;
    pass.run(&mut fake, &read);
    assert_eq!(fake.filed.len(), 2);
    assert_eq!(fake.filed[0].1.item, fake.filed[1].1.item);
    assert!(!fake.filed[1].1.new, "the second filing folds");
    assert_eq!(queue_items(&fake), 1);
    assert_eq!(fake.cedes.len(), 1);
    assert_eq!(fake.note(&task("t1")).held_by.as_deref(), Some("fixes#1"));
    assert!(fake.created.is_empty());
}

#[test]
fn healing_a_failed_filing_is_a_note_and_the_next_pass_files() {
    // A claim left for a person stays held, with today's note.
    let read = Read::default()
        .put(task("no-run"), &claim("hosted-build-3", None, None))
        .0;
    let mut fake = healing_fake(&read);
    fake.queue.as_mut().unwrap().fails = true;
    let report = healing_pass().run(&mut fake, &read);
    assert!(has(&report, "was not filed in the fix queue"), "{report:?}");
    assert!(has(&report, "names no hosted run: left for a person"));
    assert!(fake.filed.is_empty());
    assert_eq!(fake.records, read);
    fake.queue.as_mut().unwrap().fails = false;
    healing_pass().run(&mut fake, &read);
    assert_eq!(fake.filed.len(), 1);
    assert!(fake.filed[0].1.new);

    // The last attempt is ceded as today, with its inbox item; the next pass files and marks.
    let read = Read::default().claimed("t1", "6502", Some(&prev_note(2))).0;
    let mut fake = healing_fake(&read);
    fake.queue.as_mut().unwrap().fails = true;
    let pass = healing_pass();
    pass.forge
        .default_run_view(Ok(run(6502, "completed", Some("failure"))));
    let report = pass.run(&mut fake, &read);
    assert!(has(&report, "was not filed in the fix queue"), "{report:?}");
    assert!(report.gave_back[0].contains("halted for a person"));
    assert_eq!(fake.cedes.len(), 1);
    assert_eq!(fake.note(&task("t1")).held_by, None);
    assert_eq!(fake.created.len(), 1, "today's needs-you item");

    fake.queue.as_mut().unwrap().fails = false;
    let next = fake.records.clone();
    let report = healing_pass().run(&mut fake, &next);
    assert_eq!(fake.filed.len(), 1);
    assert_eq!(
        fake.filed[0].0.source,
        StopSource::Health(HealthStop::AttemptsReached)
    );
    let held = fake.note(&task("t1"));
    assert_eq!(held.held_by.as_deref(), Some("fixes#1"));
    assert_eq!(held.attempts, 3);
    assert_eq!(
        fake.body(&task("t1")).unwrap()["state"].as_str(),
        Some("halted")
    );
    assert!(
        has(&report, "halted task t1 is held by fixes#1"),
        "{report:?}"
    );
    assert_eq!(fake.created.len(), 1, "no new inbox item");

    let marked = fake.records.clone();
    healing_pass().run(&mut fake, &marked);
    assert_eq!(fake.filed.len(), 1, "marked once");
    assert_eq!(fake.records, marked);
}

#[test]
fn healing_two_passes_over_one_read_fold_into_one_item_and_write_once() {
    let read = Read::default().claimed("t1", "6502", Some(&prev_note(2))).0;
    let mut fake = healing_fake(&read);
    let pass = healing_pass();
    pass.forge
        .default_run_view(Ok(run(6502, "completed", Some("failure"))));
    pass.run(&mut fake, &read);
    let second = pass.run(&mut fake, &read);
    assert_eq!(fake.cedes.len(), 1, "the cede is at the version read");
    assert_eq!(fake.filed.len(), 2);
    assert_eq!(queue_items(&fake), 1);
    assert!(has(&second, "left for the next pass"), "{second:?}");
    assert_eq!(fake.note(&task("t1")).held_by.as_deref(), Some("fixes#1"));

    // A kept halted record held by no item is marked once, at the version read.
    let read = Read::default().put(task("halted"), HALTED).0;
    let mut fake = healing_fake(&read);
    let pass = healing_pass();
    pass.run(&mut fake, &read);
    let second = pass.run(&mut fake, &read);
    assert_eq!(fake.filed.len(), 2);
    assert_eq!(queue_items(&fake), 1);
    assert!(has(&second, "changed since it was read"), "{second:?}");
    assert_eq!(
        fake.note(&task("halted")).held_by.as_deref(),
        Some("fixes#1")
    );
    assert!(fake.created.is_empty());
}

#[test]
fn healing_off_writes_todays_notes_and_items_and_files_nothing() {
    let read = Read(left_alone_read())
        .claimed("t1", "6502", Some(&prev_note(2)))
        .put(task("halted"), HALTED)
        .0;
    let run_with = |fake: &mut Fake, pass: &Pass| {
        left_alone_forge(pass);
        pass.forge
            .default_run_view(Ok(run(6502, "completed", Some("failure"))));
        pass.run(fake, &read)
    };
    let mut today = Fake::new(&read);
    let expected = run_with(&mut today, &Pass::new(true));
    assert_eq!(
        today.created.len(),
        2,
        "the needs-you items of t1 and halted"
    );

    // Self-healing off with a sink, and on with no sink to file through.
    for (enabled, sink) in [(false, true), (true, false)] {
        let mut fake = Fake::new(&read);
        if sink {
            fake.queue = Some(FakeQueue::default());
        }
        let mut pass = Pass::new(true);
        if enabled {
            pass.settings.self_healing = SelfHealing::on_for_tests("fixes");
        }
        let report = run_with(&mut fake, &pass);
        assert_eq!(report, expected, "enabled {enabled}, sink {sink}");
        assert_eq!(fake.records, today.records);
        assert_eq!(fake.created, today.created);
        assert!(fake.filed.is_empty());
        assert!(!fake.log.iter().any(|line| line.starts_with("file")));
    }
}

#[test]
fn healing_under_report_or_with_health_actions_off_files_nothing() {
    for report_only in [false, true] {
        let probe = healing_pass();
        let read = Read(left_for_a_person_read(grace(&probe)))
            .claimed("t1", "6502", Some(&prev_note(2)))
            .put(task("halted"), HALTED)
            .0;
        let mut fake = healing_fake(&read);
        let mut pass = healing_pass();
        pass.settings.switches.health_actions = report_only;
        pass.report_only = report_only;
        left_for_a_person_forge(&pass);
        pass.forge
            .default_run_view(Ok(run(6502, "completed", Some("failure"))));

        let report = pass.run(&mut fake, &read);

        assert!(fake.filed.is_empty(), "{:?}", fake.filed);
        assert!(fake.writes().is_empty(), "{:?}", fake.log);
        assert_eq!(fake.records, read);
        for text in [
            "would give back task t1",
            "names no hosted run: left for a person",
            "whose lane ref is gone",
            "would deliver a needs-you item for halted task halted",
        ] {
            assert!(has(&report, text), "{text}: {report:?}");
        }
    }
}

#[test]
fn healing_with_an_empty_state_files_nothing() {
    let read = Read::default()
        .put(task("free"), "")
        .put(hosted(PASS_RECORD), &PassRecord::default().to_toml_string())
        .0;
    let mut fake = healing_fake(&read);
    let pass = healing_pass();
    let report = pass.run(&mut fake, &read);
    assert!(fake.log.is_empty(), "{:?}", fake.log);
    assert!(fake.filed.is_empty());
    assert!(report.notes.is_empty(), "{report:?}");
}

#[test]
fn healing_a_person_only_stop_is_filed_and_keeps_todays_note_and_item() {
    let read = Read::default()
        .put(task("no-run"), &claim("hosted-build-3", None, None))
        .claimed("t1", "6502", Some(&prev_note(2)))
        .0;
    let mut fake = healing_fake(&read);
    fake.queue.as_mut().unwrap().person = true;
    let pass = healing_pass();
    pass.forge
        .default_run_view(Ok(run(6502, "completed", Some("failure"))));

    let report = pass.run(&mut fake, &read);

    assert_eq!(fake.filed.len(), 2);
    assert!(fake.filed.iter().all(|(_, filed)| filed.person));
    assert!(
        has(&report, "names no hosted run: left for a person"),
        "{report:?}"
    );
    let item = fake.filed[1].1.item.clone();
    assert_eq!(fake.note(&task("t1")).held_by, Some(item));
    assert_eq!(fake.created.len(), 1, "the needs-you item of t1");
}

#[test]
fn healing_a_failed_rewrite_of_the_mark_leaves_it_for_the_next_pass() {
    let read = Read::default().put(task("halted"), HALTED).0;
    let mut fake = healing_fake(&read);
    fake.rewrite_error = Some(WriteError::Remote("the remote is down".into()));

    let report = healing_pass().run(&mut fake, &read);

    assert!(has(&report, "is marked by the next pass"), "{report:?}");
    assert_eq!(fake.records, read, "nothing written");
    assert!(fake.created.is_empty(), "the step ends: no inbox item");
    assert_eq!(
        fake.writes(),
        vec![
            "file halted".to_string(),
            format!("rewrite {}", task("halted").ref_name())
        ]
    );

    fake.rewrite_error = None;
    healing_pass().run(&mut fake, &read);
    assert_eq!(
        fake.note(&task("halted")).held_by.as_deref(),
        Some("fixes#1")
    );
}

// The release of settled holds: the pass's backstop for the release on settle.

const QUEUE: &str = "fixes";

fn queue_key() -> RecordKey {
    RecordKey::Queue(QUEUE.to_string())
}

/// A kept halted record whose note is held by `item`.
fn held(item: &str) -> String {
    let mut table: toml::Table = HALTED.parse().unwrap();
    let mut note = prev_note(1);
    note.held_by = Some(item.to_string());
    note.ending = Some(Ending::FixQueued {
        item: item.to_string(),
    });
    table.insert("note".into(), toml::Value::try_from(&note).unwrap());
    toml::to_string(&table).unwrap()
}

fn evidence(run: &str) -> RecordKey {
    hosted(&format!("evidence-{run}"))
}

/// `t1` held by `fixes#1`, which ended with the evidence of run `r1`, and that evidence.
fn settled_read() -> Records {
    Read::default()
        .put(task("t1"), &held("fixes#1"))
        .put(queue_key(), "fixes#1 done hosted/evidence-r1\n")
        .put(evidence("r1"), "evidence of r1")
        .0
}

fn release_line(task_id: &str, item: &str) -> String {
    format!("release {task_id} {item}")
}

fn delete_line(key: &RecordKey) -> String {
    format!("delete {}", key.ref_name())
}

/// Whether `id`'s record is released from its hold: no kept state, not held, tries from 0.
fn released_from_hold(fake: &Fake, id: &str) -> bool {
    let body = fake.body(&task(id)).unwrap();
    let note = fake.note(&task(id));
    !body.contains_key("state") && note.held_by.is_none() && note.attempts == 0
}

#[test]
fn healing_an_item_settled_with_the_release_lost_is_released_by_the_next_pass() {
    let read = settled_read();
    let mut fake = healing_fake(&read);

    let report = healing_pass().run(&mut fake, &read);

    assert_eq!(
        fake.writes(),
        vec![release_line("t1", "fixes#1"), delete_line(&evidence("r1"))],
        "the release, then the evidence delete"
    );
    assert!(released_from_hold(&fake, "t1"));
    assert!(!fake.records.contains_key(&evidence("r1")));
    assert!(
        fake.records.contains_key(&queue_key()),
        "the queue is only read"
    );
    assert!(
        has(&report, "released task t1: its fix fixes#1 ended"),
        "{report:?}"
    );
    assert!(has(&report, "deleted hosted/evidence-r1"), "{report:?}");
    assert!(fake.filed.is_empty() && fake.created.is_empty());
}

#[test]
fn healing_under_report_or_with_health_actions_off_only_says_it_would_release() {
    for report_only in [false, true] {
        let read = settled_read();
        let mut fake = healing_fake(&read);
        let mut pass = healing_pass();
        pass.settings.switches.health_actions = report_only;
        pass.report_only = report_only;

        let report = pass.run(&mut fake, &read);

        assert!(fake.writes().is_empty(), "{:?}", fake.log);
        assert_eq!(fake.records, read);
        assert!(
            has(&report, "would release task t1: its fix fixes#1 ended"),
            "{report:?}"
        );
        assert!(
            has(&report, "would delete hosted/evidence-r1"),
            "{report:?}"
        );
    }
}

#[test]
fn healing_a_missing_queue_record_releases_nothing() {
    let mut read = settled_read();
    read.remove(&queue_key());
    let mut fake = healing_fake(&read);

    let report = healing_pass().run(&mut fake, &read);

    assert!(
        fake.log.is_empty(),
        "nothing read or written: {:?}",
        fake.log
    );
    assert_eq!(fake.records, read);
    assert!(report.notes.is_empty(), "{report:?}");
}

#[test]
fn healing_off_reads_no_queue_and_releases_nothing() {
    let read = settled_read();
    for sink in [false, true] {
        let mut fake = Fake::new(&read);
        if sink {
            fake.queue = Some(FakeQueue::default());
        }
        let report = Pass::new(true).run(&mut fake, &read);
        assert!(fake.log.is_empty(), "{:?}", fake.log);
        assert_eq!(fake.records, read);
        assert!(!has(&report, "release"), "{report:?}");
    }
}

#[test]
fn healing_with_no_halted_record_and_an_empty_queue_releases_nothing() {
    let read = Read::default().put(task("free"), "").put(queue_key(), "").0;
    let mut fake = healing_fake(&read);
    let report = healing_pass().run(&mut fake, &read);
    assert!(fake.writes().is_empty(), "{:?}", fake.log);
    assert_eq!(fake.records, read);
    assert!(report.notes.is_empty(), "{report:?}");
}

#[test]
fn healing_a_held_item_still_open_or_claimed_is_not_released() {
    let read = Read::default()
        .put(task("t1"), &held("fixes#1"))
        .put(task("t2"), &held("fixes#2"))
        .put(
            queue_key(),
            "fixes#1 open hosted/evidence-r1\nfixes#2 claimed hosted/evidence-r2\nfixes#3 exhausted\n",
        )
        .put(evidence("r1"), "evidence of r1")
        .put(evidence("r2"), "evidence of r2")
        .0;
    let mut fake = healing_fake(&read);
    let report = healing_pass().run(&mut fake, &read);
    assert!(fake.writes().is_empty(), "{:?}", fake.log);
    assert_eq!(fake.records, read);
    assert!(!has(&report, "release"), "{report:?}");
}

#[test]
fn healing_a_failed_queue_read_leaves_every_hold_for_the_next_pass() {
    let read = settled_read();
    let mut fake = healing_fake(&read);
    fake.queue_read_error = Some("the record is not TOML".into());

    let report = healing_pass().run(&mut fake, &read);

    assert!(
        has(
            &report,
            "could not be read (the record is not TOML); every hold stays"
        ),
        "{report:?}"
    );
    assert!(fake.writes().is_empty(), "{:?}", fake.log);
    assert_eq!(fake.records, read);

    fake.queue_read_error = None;
    healing_pass().run(&mut fake, &read);
    assert!(released_from_hold(&fake, "t1"));
}

#[test]
fn healing_a_failed_release_leaves_every_hold_and_its_evidence_for_the_next_pass() {
    let read = Read(settled_read())
        .put(task("t2"), &held("fixes#2"))
        .put(
            queue_key(),
            "fixes#1 done hosted/evidence-r1\nfixes#2 closed hosted/evidence-r2\n",
        )
        .put(evidence("r2"), "evidence of r2")
        .0;
    let mut fake = healing_fake(&read);
    fake.release_error = Some("the remote is down".into());

    let report = healing_pass().run(&mut fake, &read);

    assert_eq!(
        fake.writes(),
        vec![release_line("t1", "fixes#1")],
        "the first failure ends the releases"
    );
    assert_eq!(fake.records, read);
    assert!(
        has(
            &report,
            "task t1 could not be released from fixes#1 (the remote is down)"
        ),
        "{report:?}"
    );

    fake.release_error = None;
    healing_pass().run(&mut fake, &read);
    assert!(released_from_hold(&fake, "t1") && released_from_hold(&fake, "t2"));
    assert!(!fake.records.contains_key(&evidence("r1")));
    assert!(!fake.records.contains_key(&evidence("r2")));
}

#[test]
fn healing_a_crash_after_the_release_leaves_the_evidence_deleted_by_the_next_pass() {
    let read = settled_read();
    let mut fake = healing_fake(&read);
    fake.delete_error = Some(WriteError::Remote("the runner died".into()));

    let report = healing_pass().run(&mut fake, &read);

    assert!(released_from_hold(&fake, "t1"), "the release came first");
    assert!(fake.records.contains_key(&evidence("r1")));
    assert!(
        has(
            &report,
            "hosted/evidence-r1 was not deleted (the runner died); the next pass deletes it"
        ),
        "{report:?}"
    );

    // The next pass reads the record released, and the item still ended.
    fake.delete_error = None;
    let next = fake.records.clone();
    let before = fake.log.len();
    healing_pass().run(&mut fake, &next);
    let writes: Vec<&String> = fake.log[before..]
        .iter()
        .filter(|line| !line.starts_with("read"))
        .collect();
    assert_eq!(
        writes,
        vec![&delete_line(&evidence("r1"))],
        "no release again"
    );
    assert!(!fake.records.contains_key(&evidence("r1")));
}

#[test]
fn healing_a_record_the_eager_release_freed_first_is_found_released() {
    let read = settled_read();
    let mut fake = healing_fake(&read);
    // The settle's own release won the swap after the pass read.
    assert_eq!(fake.release_held("t1", "fixes#1"), Ok(true));
    let freed = fake.records[&task("t1")].clone();
    fake.log.clear();

    let report = healing_pass().run(&mut fake, &read);

    assert_eq!(
        fake.writes(),
        vec![release_line("t1", "fixes#1"), delete_line(&evidence("r1"))]
    );
    assert_eq!(fake.records[&task("t1")], freed, "written once");
    assert!(
        has(&report, "task t1 was released from fixes#1 already"),
        "{report:?}"
    );
    assert!(!fake.records.contains_key(&evidence("r1")));
}

#[test]
fn healing_a_halted_record_held_by_none_is_marked_and_released_once_its_item_ends() {
    // Its stop folds into fixes#1, which already ended: this pass marks, the next releases.
    let read = Read::default()
        .put(task("halted"), HALTED)
        .put(queue_key(), "fixes#1 done\n")
        .0;
    let mut fake = healing_fake(&read);

    let report = healing_pass().run(&mut fake, &read);

    assert!(
        has(&report, "halted task halted is held by fixes#1"),
        "{report:?}"
    );
    assert_eq!(
        fake.note(&task("halted")).held_by.as_deref(),
        Some("fixes#1")
    );
    assert!(!fake.log.iter().any(|line| line.starts_with("release")));

    let next = fake.records.clone();
    healing_pass().run(&mut fake, &next);
    assert!(released_from_hold(&fake, "halted"));
}

#[test]
fn an_evidence_path_outside_the_evidence_records_is_never_deleted() {
    let read = Read::default()
        .put(task("t1"), &held("fixes#1"))
        .put(
            queue_key(),
            "fixes#1 done hosted/verify hosted/evidence tasks/t1 evidence-r1\n",
        )
        .put(hosted("verify"), "passed = true\n")
        .put(evidence("r1"), "evidence of r1")
        .0;
    let mut fake = healing_fake(&read);
    healing_pass().run(&mut fake, &read);
    assert_eq!(fake.writes(), vec![release_line("t1", "fixes#1")]);
    assert!(fake.records.contains_key(&hosted("verify")));
    assert!(fake.records.contains_key(&evidence("r1")));
}

#[test]
fn healing_a_person_only_items_inbox_write_that_failed_at_the_mark_is_made_by_the_next_pass() {
    let read = Read::default().put(task("halted"), HALTED).0;
    let mut fake = healing_fake(&read);
    fake.queue.as_mut().unwrap().person = true;
    fake.create_error = Some("the remote is down".into());

    let report = healing_pass().run(&mut fake, &read);

    assert_eq!(
        fake.note(&task("halted")).held_by.as_deref(),
        Some("fixes#1")
    );
    assert!(
        has(&report, "the needs-you item of task halted was not written"),
        "{report:?}"
    );
    assert!(fake.created.is_empty());

    fake.create_error = None;
    let marked = fake.records.clone();
    let report = healing_pass().run(&mut fake, &marked);
    assert_eq!(fake.filed.len(), 1, "a held record is not filed again");
    assert_eq!(fake.created.len(), 1, "{:?}", fake.log);
    assert!(
        has(&report, "needs you: task halted is halted"),
        "{report:?}"
    );

    // Delivered once: the pass after finds the item.
    let delivered = fake.records.clone();
    healing_pass().run(&mut fake, &delivered);
    assert_eq!(fake.created.len(), 1);
    assert_eq!(fake.records, delivered);
}

#[test]
fn healing_a_person_only_held_record_whose_item_ended_gets_no_inbox_item() {
    // `t1` held by `fixes#1` at its last attempt, so its inbox item is due while it is held.
    let mut table: toml::Table = held("fixes#1").parse().unwrap();
    let mut note: HostedNote = table["note"].clone().try_into().unwrap();
    note.attempts = 3;
    table.insert("note".into(), toml::Value::try_from(&note).unwrap());
    let last = toml::to_string(&table).unwrap();
    let read = Read(settled_read()).put(task("t1"), &last).0;
    let mut fake = healing_fake(&read);
    fake.queue.as_mut().unwrap().person = true;

    healing_pass().run(&mut fake, &read);

    assert!(released_from_hold(&fake, "t1"));
    assert!(fake.created.is_empty(), "{:?}", fake.created);
    assert!(!fake.log.iter().any(|line| line.starts_with("create")));

    // The same hold on an item still open keeps its inbox item.
    let open = Read(read)
        .put(queue_key(), "fixes#1 open hosted/evidence-r1\n")
        .0;
    let mut fake = healing_fake(&open);
    fake.queue.as_mut().unwrap().person = true;
    healing_pass().run(&mut fake, &open);
    assert_eq!(fake.created.len(), 1, "{:?}", fake.log);
    assert!(!fake.log.iter().any(|line| line.starts_with("release")));
}

#[test]
fn a_halt_fires_the_triggers_once_after_its_cede_self_healing_on_or_off() {
    for healing in [false, true] {
        let read = Read::default().claimed("t1", "6502", Some(&prev_note(2))).0;
        let (pass, mut fake) = if healing {
            (healing_pass(), healing_fake(&read))
        } else {
            (Pass::new(true), Fake::new(&read))
        };
        pass.forge
            .default_run_view(Ok(run(6502, "completed", Some("failure"))));

        let report = pass.run(&mut fake, &read);

        assert_eq!(fake.cedes.len(), 1, "healing {healing}");
        assert_eq!(fake.fired.len(), 1, "healing {healing}: {report:?}");
        let facts = &fake.fired[0];
        assert_eq!(
            facts.source,
            StopSource::Health(HealthStop::AttemptsReached)
        );
        assert_eq!(facts.task.as_deref(), Some("t1"));
        assert_eq!(facts.run.as_deref(), Some("6502"));
        assert!(
            has(&report, "halted task t1: trigger page pushed alerts#1"),
            "{report:?}"
        );

        // The next pass finds the record kept halted: no cede, so nothing fires again.
        let next = fake.records.clone();
        let again = if healing {
            healing_pass()
        } else {
            Pass::new(true)
        };
        again.run(&mut fake, &next);
        assert_eq!(fake.fired.len(), 1, "healing {healing}: fired once");
    }
}

#[test]
fn the_retry_sweep_runs_once_in_a_pass() {
    let read = Read::default().claimed("t1", "6502", Some(&prev_note(2))).0;
    let mut fake = Fake::new(&read);
    let pass = Pass::new(true);
    pass.forge
        .default_run_view(Ok(run(6502, "completed", Some("failure"))));
    pass.run(&mut fake, &read);
    assert_eq!(fake.sweeps, vec![NOW]);
}

#[test]
fn the_retry_sweep_does_not_run_under_report() {
    let read = Read::default().claimed("t1", "6502", Some(&prev_note(2))).0;
    let mut fake = Fake::new(&read);
    let mut pass = Pass::new(true);
    pass.report_only = true;
    pass.forge
        .default_run_view(Ok(run(6502, "completed", Some("failure"))));
    pass.run(&mut fake, &read);
    assert!(fake.sweeps.is_empty());
}

#[test]
fn a_halt_fires_nothing_with_health_actions_off_or_under_report() {
    for report_only in [false, true] {
        let read = Read::default().claimed("t1", "6502", Some(&prev_note(2))).0;
        let mut fake = Fake::new(&read);
        let mut pass = Pass::new(report_only);
        pass.report_only = report_only;
        pass.forge
            .default_run_view(Ok(run(6502, "completed", Some("failure"))));
        let report = pass.run(&mut fake, &read);
        assert!(has(&report, "halted for a person"), "{report:?}");
        assert!(fake.cedes.is_empty());
        assert!(fake.fired.is_empty(), "report_only {report_only}");
    }
}

#[test]
fn a_give_back_that_does_not_halt_fires_nothing() {
    let read = Read::default().claimed("t1", "6502", None).0;
    let mut fake = Fake::new(&read);
    let pass = Pass::new(true);
    pass.forge
        .default_run_view(Ok(run(6502, "completed", Some("failure"))));
    let report = pass.run(&mut fake, &read);
    assert_eq!(report.gave_back.len(), 1);
    assert!(fake.fired.is_empty());
}

#[test]
fn a_halt_whose_triggers_fail_is_a_note_and_the_give_back_stands() {
    let read = Read::default().claimed("t1", "6502", Some(&prev_note(2))).0;
    let mut fake = Fake::new(&read);
    fake.fire_error = Some("the alert queue cannot be reached".into());
    let pass = Pass::new(true);
    pass.forge
        .default_run_view(Ok(run(6502, "completed", Some("failure"))));
    let report = pass.run(&mut fake, &read);
    assert_eq!(report.gave_back.len(), 1, "{report:?}");
    assert!(
        has(
            &report,
            "halted task t1: a halt or alert trigger did not fire (the alert queue cannot be reached)"
        ),
        "{report:?}"
    );
    assert_eq!(fake.created.len(), 1, "the needs-you item is still written");
}

/// The firing record of a trigger job whose hosted run is `run_id`.
fn firing_of(run_id: &str) -> String {
    FiringRecord {
        trigger: "nightly".into(),
        due: NOW - 600,
        inputs: BTreeMap::new(),
        claimed: Some(FiringClaim {
            engine: ENGINE.into(),
            run_id: run_id.into(),
        }),
    }
    .to_toml_string()
}

/// The stop the filing of a trigger run cut at the job time limit makes.
fn trigger_stop(task: Option<&str>) -> StopFacts {
    StopFacts::time_limit(
        "6502",
        true,
        Some("nightly"),
        task,
        StopSource::Trigger {
            trigger: "nightly".into(),
        },
    )
}

/// A healing pass over a provider that says run 6502 timed out.
fn timed_out_pass() -> Pass {
    let pass = healing_pass();
    pass.forge
        .default_run_view(Ok(run(6502, "completed", Some("timed_out"))));
    pass
}

/// `t1` claimed in run 6502 with no lane ref (retained), and the firing record of that run.
fn gone_read() -> Records {
    Read::default()
        .put(task("t1"), &claim(ENGINE, Some("6502"), None))
        .put(hosted("firing-nightly-1"), &firing_of("6502"))
        .0
}

fn limit_fake(read: &Records) -> Fake {
    Fake {
        reports_limits: true,
        ..healing_fake(read)
    }
}

#[test]
fn a_trigger_run_filed_by_health_first_folds_with_the_trigger_filing_into_one_item() {
    let read = gone_read();
    let mut fake = limit_fake(&read);

    timed_out_pass().run(&mut fake, &read);

    assert_eq!(fake.filed.len(), 1);
    let (facts, filed) = &fake.filed[0];
    assert_eq!(
        *facts,
        StopFacts::time_limit(
            "6502",
            true,
            None,
            Some("t1"),
            StopSource::Health(HealthStop::LaneRefGone)
        )
    );
    assert_eq!(facts.task.as_deref(), Some("t1"), "the item names the task");
    assert!(filed.new);
    assert_eq!(fake.records, read, "the claim stays held");

    // The trigger's own filing arrives later: the same item.
    let trigger = trigger_stop(Some("t1"));
    assert_eq!(trigger.signature(), facts.signature());
    let folded = fake.queue.as_mut().unwrap().file(&trigger).unwrap();
    assert_eq!((folded.item.as_str(), folded.new), ("fixes#1", false));
    assert_eq!(queue_items(&fake), 1);
}

#[test]
fn a_trigger_filing_first_is_folded_into_by_the_health_filing() {
    let read = Read::default()
        .put(task("t1"), &claim(ENGINE, Some("6502"), None))
        .put(lane_of(ENGINE), &lane_body("t9"))
        .put(hosted("firing-nightly-1"), &firing_of("6502"))
        .0;
    let mut fake = limit_fake(&read);
    let first = fake
        .queue
        .as_mut()
        .unwrap()
        .file(&trigger_stop(None))
        .unwrap();
    assert!(first.new);

    timed_out_pass().run(&mut fake, &read);

    assert_eq!(fake.filed.len(), 1);
    let (facts, filed) = &fake.filed[0];
    assert_eq!(facts.source, StopSource::Health(HealthStop::LaneRefOther));
    assert_eq!(
        facts.task.as_deref(),
        Some("t1"),
        "the health filing carries the claim's task"
    );
    assert_eq!((filed.item.as_str(), filed.new), ("fixes#1", false));
    assert_eq!(queue_items(&fake), 1, "one item whichever comes first");
}

#[test]
fn the_firing_record_stays_while_the_claim_does_so_a_later_pass_folds_into_the_item() {
    let read = gone_read();
    let mut fake = limit_fake(&read);
    let pass = timed_out_pass();

    let first = pass.run(&mut fake, &read);
    assert_eq!(
        first.keep_firings.iter().copied().collect::<Vec<_>>(),
        [6502]
    );
    assert!(
        finished_firings(&read, &[], &first.keep_firings).is_empty(),
        "the record of the claim that stays is not deleted"
    );

    // The next pass reads the record still, and files the same stop.
    let second = pass.run(&mut fake, &read);
    assert_eq!(second.keep_firings, first.keep_firings);
    assert_eq!(fake.filed.len(), 2);
    assert_eq!(fake.filed[0].0.signature(), fake.filed[1].0.signature());
    assert_eq!(fake.filed[1].0, fake.filed[0].0);
    assert!(!fake.filed[1].1.new);
    assert_eq!(queue_items(&fake), 1, "one item over both passes");
}

#[test]
fn an_unknown_answer_keeps_the_firing_record_so_the_next_pass_ends_with_one_item() {
    let read = Read::default()
        .claimed("t1", "6502", Some(&prev_note(2)))
        .put(hosted("firing-nightly-1"), &firing_of("6502"))
        .0;
    let mut fake = limit_fake(&read);

    // The provider cannot say how run 6502 ended: the claim is held, and so is its firing record.
    let unknown = healing_pass();
    unknown.forge.push_run_view(Err(ForgeError::Offline));
    let first = unknown.run(&mut fake, &read);
    assert!(first.gave_back.is_empty());
    assert!(fake.filed.is_empty());
    assert_eq!(
        first.keep_firings.iter().copied().collect::<Vec<_>>(),
        [6502]
    );
    assert!(
        finished_firings(&read, &[], &first.keep_firings).is_empty(),
        "the record of the held claim is not deleted"
    );

    // The next pass learns the run was cut at the limit: the time limit's facts, one item, a cede.
    let second = timed_out_pass().run(&mut fake, &read);
    assert_eq!(fake.writes(), vec!["file t1", "cede"]);
    assert_eq!(
        fake.filed[0].0.signature(),
        trigger_stop(Some("t1")).signature()
    );
    assert!(second.keep_firings.is_empty());
    let folded = fake
        .queue
        .as_mut()
        .unwrap()
        .file(&trigger_stop(Some("t1")))
        .unwrap();
    assert_eq!((folded.item.as_str(), folded.new), ("fixes#1", false));
    assert_eq!(queue_items(&fake), 1);
}

#[test]
fn the_firing_record_is_released_with_the_claim() {
    let read = Read::default()
        .claimed("t1", "6502", Some(&prev_note(2)))
        .put(hosted("firing-nightly-1"), &firing_of("6502"))
        .0;
    let mut fake = limit_fake(&read);

    let report = timed_out_pass().run(&mut fake, &read);

    assert_eq!(fake.writes(), vec!["file t1", "cede"]);
    assert!(
        report.keep_firings.is_empty(),
        "nothing is kept for a given back claim"
    );
    assert_eq!(
        finished_firings(&read, &[], &report.keep_firings),
        vec![(
            "firing-nightly-1".to_string(),
            read[&hosted("firing-nightly-1")].version.clone()
        )]
    );
}

#[test]
fn a_failed_filing_keeps_the_claim_and_its_firing_record_for_the_next_pass() {
    let read = Read::default()
        .claimed("t1", "6502", Some(&prev_note(2)))
        .put(hosted("firing-nightly-1"), &firing_of("6502"))
        .0;
    let mut fake = limit_fake(&read);
    fake.queue.as_mut().unwrap().fails = true;
    let pass = timed_out_pass();

    let failed = pass.run(&mut fake, &read);

    assert_eq!(
        fake.writes(),
        vec!["file t1"],
        "no cede while the stop is unfiled"
    );
    assert_eq!(fake.records, read, "the claim stays");
    assert_eq!(
        failed.keep_firings.iter().copied().collect::<Vec<_>>(),
        [6502]
    );

    // The queue answers again: the stop is filed with the time limit's facts, then the cede.
    fake.queue.as_mut().unwrap().fails = false;
    let second = pass.run(&mut fake, &read);

    assert_eq!(fake.filed.len(), 1);
    assert_eq!(
        fake.filed[0].0.signature(),
        trigger_stop(Some("t1")).signature()
    );
    assert_eq!(fake.note(&task("t1")).held_by.as_deref(), Some("fixes#1"));
    assert!(second.keep_firings.is_empty());
}

#[test]
fn a_halted_trigger_task_is_held_by_the_one_item_of_the_time_limit() {
    let read = Read::default()
        .claimed("t1", "6502", Some(&prev_note(2)))
        .put(hosted("firing-nightly-1"), &firing_of("6502"))
        .0;
    let mut fake = limit_fake(&read);

    timed_out_pass().run(&mut fake, &read);

    assert_eq!(fake.writes(), vec!["file t1", "cede"], "filed, then ceded");
    let (facts, filed) = &fake.filed[0];
    assert_eq!(
        *facts,
        StopFacts::time_limit(
            "6502",
            true,
            None,
            Some("t1"),
            StopSource::Health(HealthStop::AttemptsReached)
        )
    );
    assert_eq!(
        fake.note(&task("t1")).held_by.as_deref(),
        Some(filed.item.as_str())
    );
    assert_eq!(
        fake.body(&task("t1")).unwrap()["state"].as_str(),
        Some("halted")
    );

    // The trigger's filing finds the item the task is held by.
    let folded = fake
        .queue
        .as_mut()
        .unwrap()
        .file(&trigger_stop(Some("t1")))
        .unwrap();
    assert_eq!((folded.item.as_str(), folded.new), ("fixes#1", false));
    assert_eq!(queue_items(&fake), 1);
}

#[test]
fn a_timed_out_claim_with_no_firing_record_is_filed_as_today() {
    // A firing record of another run is no firing record of this one.
    let stale = Read::default()
        .claimed("t1", "6502", Some(&prev_note(2)))
        .put(hosted("firing-nightly-1"), &firing_of("9999"))
        .0;
    let none = Read::default().claimed("t1", "6502", Some(&prev_note(2))).0;
    for read in [stale, none] {
        let mut fake = limit_fake(&read);

        timed_out_pass().run(&mut fake, &read);

        assert_eq!(fake.filed.len(), 1);
        assert_eq!(
            fake.filed[0].0,
            health_facts(
                "t1",
                Some("6502"),
                HealthStop::AttemptsReached,
                class_word(EndClass::JobTimeLimit)
            )
        );
        assert_ne!(
            fake.filed[0].0.signature(),
            trigger_stop(Some("t1")).signature()
        );
        assert_eq!(fake.note(&task("t1")).held_by.as_deref(), Some("fixes#1"));
    }
}

#[test]
fn a_recorded_cancel_of_a_trigger_run_is_filed_as_today() {
    let mut read = gone_read();
    read.insert(
        hosted("cancel-6502"),
        Stored {
            version: "c1".into(),
            body: "at = 1\n".into(),
        },
    );
    let mut fake = limit_fake(&read);

    timed_out_pass().run(&mut fake, &read);

    assert_eq!(fake.filed.len(), 1);
    assert_eq!(
        fake.filed[0].0,
        health_facts("t1", Some("6502"), HealthStop::LaneRefGone, HEALTH_CLASS)
    );
}

#[test]
fn with_run_reporting_off_a_trigger_run_at_the_time_limit_is_filed_as_today() {
    let read = gone_read();
    let mut fake = healing_fake(&read);
    assert!(!fake.reports_time_limits());

    timed_out_pass().run(&mut fake, &read);

    assert_eq!(fake.filed.len(), 1);
    assert_eq!(
        fake.filed[0].0,
        health_facts("t1", Some("6502"), HealthStop::LaneRefGone, HEALTH_CLASS)
    );
}

#[test]
fn giving_back_a_dead_work_ahead_lane_leaves_the_top_level_tasks_record_untouched() {
    // The top-level task is owned by a PC's lane; a hosted job works its leaf c1 ahead.
    let top = claim("desk", None, None);
    let read = Read::default()
        .put(task("t1"), &top)
        .put(work_ahead("c1"), &ahead_claim(ENGINE, "6502"))
        .put(lane_of(ENGINE), &ahead_lane_body("c1"))
        .0;
    let mut fake = Fake::new(&read);
    let pass = Pass::new(true);
    pass.forge
        .push_run_view(Ok(run(6502, "completed", Some("failure"))));

    let report = pass.run(&mut fake, &read);

    assert_eq!(fake.cedes.len(), 1, "one atomic change: {report:?}");
    let writes = &fake.cedes[0];
    assert_eq!(writes[0].key, work_ahead("c1"));
    assert_eq!(writes[0].expected, read[&work_ahead("c1")].version);
    assert_eq!(writes[1].key, lane_of(ENGINE));
    assert_eq!(writes[1].expected, read[&lane_of(ENGINE)].version);
    assert_eq!(writes[1].body, None, "the lane ref is deleted");
    let released = fake.body(&work_ahead("c1")).unwrap();
    for gone in ["engine", "lane", "runs_on", "run"] {
        assert!(!released.contains_key(gone), "{gone} kept: {released:?}");
    }
    assert_eq!(released["parent"].as_str(), Some("t1"));
    assert_eq!(released["edge"].as_str(), Some("after"));
    assert!(!fake.records.contains_key(&lane_of(ENGINE)));
    assert_eq!(fake.records[&task("t1")], read[&task("t1")], "untouched");
    assert_eq!(report.gave_back.len(), 1, "{report:?}");
    assert!(fake.created.is_empty(), "no item for a work-ahead record");
}

#[test]
fn a_dead_jobs_work_ahead_record_with_its_lane_ref_gone_is_released_by_one_rewrite() {
    let top = claim("desk", None, None);
    let read = Read::default()
        .put(task("t1"), &top)
        .put(work_ahead("c1"), &ahead_claim(ENGINE, "6502"))
        .0;
    let mut fake = Fake::new(&read);
    let pass = Pass::new(true);
    pass.forge
        .push_run_view(Ok(run(6502, "completed", Some("failure"))));

    let report = pass.run(&mut fake, &read);

    assert!(fake.cedes.is_empty(), "no lane ref to delete: {report:?}");
    let rewrites: Vec<&String> = fake
        .log
        .iter()
        .filter(|line| line.starts_with("rewrite"))
        .collect();
    assert_eq!(
        rewrites,
        [&format!("rewrite {}", work_ahead("c1").ref_name())]
    );
    let released = fake.body(&work_ahead("c1")).unwrap();
    for gone in ["engine", "lane", "runs_on", "run"] {
        assert!(!released.contains_key(gone), "{gone} kept: {released:?}");
    }
    assert_eq!(released["parent"].as_str(), Some("t1"));
    assert_eq!(fake.records[&task("t1")], read[&task("t1")], "untouched");
    assert_eq!(report.gave_back.len(), 1, "{report:?}");
}

#[test]
fn a_give_back_of_the_top_level_tasks_claim_touches_no_work_ahead_record() {
    let other = "hosted-build-2";
    let other_lane = lane_of(other);
    let read = Read::default()
        .claimed("t1", "6502", None)
        // A free record, and one another hosted job holds in a live run.
        .put(work_ahead("c1"), "parent = \"t1\"\nedge = \"after\"\n")
        .put(work_ahead("c2"), &ahead_claim(other, "7000"))
        .put(other_lane.clone(), &ahead_lane_body("c2"))
        .0;
    let mut fake = Fake::new(&read);
    let pass = Pass::new(true);
    pass.forge
        .push_run_view(Ok(run(6502, "completed", Some("failure"))));
    pass.forge.push_run_view(Ok(run(7000, "in_progress", None)));

    let report = pass.run(&mut fake, &read);

    assert_eq!(fake.cedes.len(), 1, "{report:?}");
    let keys: Vec<&RecordKey> = fake.cedes[0].iter().map(|write| &write.key).collect();
    assert_eq!(keys, [&task("t1"), &lane_of(ENGINE)]);
    for key in [work_ahead("c1"), work_ahead("c2"), other_lane] {
        assert_eq!(fake.records.get(&key), read.get(&key), "{key:?} touched");
    }
    assert!(
        fake.writes()
            .iter()
            .all(|line| !line.contains("workahead/")),
        "{:?}",
        fake.log
    );
    assert_eq!(report.gave_back.len(), 1, "{report:?}");
}

// The sweep of old and surplus evidence records no live fix item names.

/// An evidence record body made `age` seconds before [`NOW`]; `None` has no `created` field.
fn evidence_body(age: Option<u64>) -> String {
    match age {
        Some(age) => format!("created = {}\nrun = \"x\"\n", NOW - age),
        None => "run = \"x\"\n".to_string(),
    }
}

fn sweep_read(queue: &str, evidence_records: &[(&str, Option<u64>)]) -> Records {
    let mut read = Read::default()
        .put(task("free"), "")
        .put(queue_key(), queue);
    for (run, age) in evidence_records {
        read = read.put(evidence(run), &evidence_body(*age));
    }
    read.0
}

const OLD: u64 = crate::evidence::EVIDENCE_MAX_AGE_SECS + 1;

#[test]
fn healing_deletes_an_unnamed_evidence_record_older_than_the_limit_and_keeps_a_recent_one() {
    let read = sweep_read("", &[("old", Some(OLD)), ("new", Some(60)), ("bare", None)]);
    let mut fake = healing_fake(&read);

    let report = healing_pass().run(&mut fake, &read);

    assert_eq!(fake.writes(), vec![delete_line(&evidence("old"))]);
    assert!(fake.records.contains_key(&evidence("new")));
    assert!(fake.records.contains_key(&evidence("bare")));
    assert!(
        has(&report, "deleted hosted/evidence-old: older than the limit"),
        "{report:?}"
    );
}

#[test]
fn healing_keeps_an_old_evidence_record_a_live_item_names() {
    let read = sweep_read(
        "fixes#1 open hosted/evidence-a\nfixes#2 claimed hosted/evidence-b\nfixes#3 exhausted hosted/evidence-c\nfixes#4 done hosted/evidence-d\n",
        &[
            ("a", Some(OLD)),
            ("b", Some(OLD)),
            ("c", None),
            ("d", Some(OLD)),
            ("e", Some(OLD)),
        ],
    );
    let mut fake = healing_fake(&read);

    healing_pass().run(&mut fake, &read);

    assert_eq!(
        fake.writes(),
        vec![delete_line(&evidence("d")), delete_line(&evidence("e"))]
    );
    for kept in ["a", "b", "c"] {
        assert!(fake.records.contains_key(&evidence(kept)), "{kept}");
    }
}

#[test]
fn healing_deletes_the_oldest_evidence_records_beyond_the_newest_kept() {
    let extra = 5;
    let total = crate::evidence::EVIDENCE_KEPT + extra;
    let runs: Vec<String> = (0..total).map(|n| format!("r{n:04}")).collect();
    // `r0000` is the oldest, a minute apart.
    let records: Vec<(&str, Option<u64>)> = runs
        .iter()
        .enumerate()
        .map(|(n, run)| (run.as_str(), Some(60 + (total - n) as u64 * 60)))
        .collect();
    let read = sweep_read("", &records);
    let mut fake = healing_fake(&read);

    let report = healing_pass().run(&mut fake, &read);

    let deleted: Vec<String> = runs[..extra]
        .iter()
        .map(|run| delete_line(&evidence(run)))
        .collect();
    assert_eq!(fake.writes(), deleted);
    assert_eq!(fake.records.len(), read.len() - extra);
    assert!(
        has(
            &report,
            "deleted hosted/evidence-r0000: beyond the newest 200"
        ),
        "{report:?}"
    );
}

#[test]
fn healing_keeps_an_undated_evidence_record_no_item_names_while_under_the_cap() {
    let read = sweep_read("", &[("bare", None), ("new", Some(60))]);
    let mut fake = healing_fake(&read);

    healing_pass().run(&mut fake, &read);

    assert!(fake.writes().is_empty(), "{:?}", fake.log);
    assert_eq!(fake.records, read);
}

#[test]
fn healing_deletes_undated_evidence_records_first_when_over_the_cap() {
    let extra = 3;
    let total = crate::evidence::EVIDENCE_KEPT + extra;
    let runs: Vec<String> = (0..total).map(|n| format!("r{n:04}")).collect();
    // The first `extra` records are undated; the rest are recent and dated.
    let records: Vec<(&str, Option<u64>)> = runs
        .iter()
        .enumerate()
        .map(|(n, run)| (run.as_str(), (n >= extra).then_some(60 + n as u64)))
        .collect();
    let read = sweep_read("", &records);
    let mut fake = healing_fake(&read);

    let report = healing_pass().run(&mut fake, &read);

    let deleted: Vec<String> = runs[..extra]
        .iter()
        .map(|run| delete_line(&evidence(run)))
        .collect();
    assert_eq!(fake.writes(), deleted);
    assert!(
        has(
            &report,
            "deleted hosted/evidence-r0000: beyond the newest 200"
        ),
        "{report:?}"
    );
}

#[test]
fn healing_report_only_says_it_would_delete_old_evidence_and_deletes_nothing() {
    let read = sweep_read("", &[("old", Some(OLD))]);
    let mut fake = healing_fake(&read);
    let mut pass = healing_pass();
    pass.report_only = true;

    let report = pass.run(&mut fake, &read);

    assert!(fake.writes().is_empty(), "{:?}", fake.log);
    assert_eq!(fake.records, read);
    assert!(
        has(&report, "would delete hosted/evidence-old"),
        "{report:?}"
    );
}

#[test]
fn healing_with_no_queue_record_deletes_no_evidence() {
    let mut read = sweep_read("", &[("old", Some(OLD))]);
    read.remove(&queue_key());
    let mut fake = healing_fake(&read);

    healing_pass().run(&mut fake, &read);

    assert!(fake.writes().is_empty(), "{:?}", fake.log);
    assert_eq!(fake.records, read);
}
