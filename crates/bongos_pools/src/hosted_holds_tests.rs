//! The dead-hold step of the hosted dispatcher pass, over one in-memory remote.

use std::sync::Arc;

use bongos_forge::{CallOptions, FakeForge, RepoRef, RunInfo};
use bongos_hosted::dispatch::{
    PASS_RECORD, PassRecord, Records, SeamInput, SeamReport, StartEntry,
};
use bongos_hosted_model::HostedSettings;
use bongos_lanes::github_host::PassHolds as _;
use bongos_pools_model::{Hold, RequestId, Timestamp};
use bongos_project_repo_model::authority::RecordKey;

use crate::hosted_pass::{
    PassDeadHolds, RELEASED_KEPT, RELEASED_PREFIX, ReleasedRecord, pass_holds, released_key,
};
use crate::hosted_pass_tests::fix_queue_pass::RemoteStore;
use crate::remote_pools::{PoolRecord, RemoteHold, pool_key};
use crate::remote_test_support::{FakeRemote, engine};
use crate::store_test_support::{holder, host, need};

/// A Unix time for the pass, in seconds; never the wall clock.
const NOW: u64 = 1_800_000_000;
/// When the holds were granted: an hour before the pass, in unix milliseconds.
const SINCE: u64 = (NOW - 3600) * 1000;
const POOL: &str = "gpu";
const DEAD: &str = "hosted-dev-1";

/// Writes pool `pool`'s record with the holds `(engine, ticket)`, each granted at [`SINCE`].
fn put_pool(remote: &FakeRemote, pool: &str, holds: &[(&str, u64)]) {
    let record = PoolRecord {
        holds: holds
            .iter()
            .map(|(name, ticket)| RemoteHold {
                engine: engine(name),
                hold: Hold {
                    ticket: *ticket,
                    request: RequestId(*ticket),
                    holder: holder("p", name, host(1)),
                    need: need(pool, 1),
                    since: Timestamp(SINCE),
                },
            })
            .collect(),
    };
    remote.put(pool_key(pool).unwrap(), &toml::to_string(&record).unwrap());
}

/// The tickets of the holds in pool `pool`'s record, by engine.
fn tickets(remote: &FakeRemote, pool: &str) -> Vec<(String, u64)> {
    let Some(body) = remote.body(&pool_key(pool).unwrap()) else {
        return Vec::new();
    };
    let record: PoolRecord = toml::from_str(&body).unwrap();
    record
        .holds
        .iter()
        .map(|hold| (hold.engine.to_string(), hold.hold.ticket))
        .collect()
}

fn released(remote: &FakeRemote, pool: &str, ticket: u64) -> Option<ReleasedRecord> {
    let body = remote.body(&released_key(pool, ticket).unwrap())?;
    Some(toml::from_str(&body).unwrap())
}

fn released_names(remote: &FakeRemote) -> Vec<String> {
    let mut names: Vec<String> = remote
        .records
        .records
        .lock()
        .unwrap()
        .keys()
        .filter_map(|key| match key {
            RecordKey::Hosted(name) if name.starts_with(RELEASED_PREFIX) => Some(name.clone()),
            _ => None,
        })
        .collect();
    names.sort();
    names
}

/// A lane run of slot `dev-<slot>`, created `ago` seconds before the pass.
fn lane_run(id: u64, slot: u32, status: &str, ago: u64) -> RunInfo {
    let created = chrono::DateTime::<chrono::Utc>::from_timestamp((NOW - ago) as i64, 0).unwrap();
    RunInfo {
        id,
        status: status.to_string(),
        conclusion: (status == "completed").then(|| "failure".to_string()),
        attempt: 1,
        workflow: ".github/workflows/bongos-lane-dev.yml".to_string(),
        url: format!("https://example.invalid/runs/{id}"),
        created_at: created.to_rfc3339(),
        name: format!("bongos dev-{slot}"),
    }
}

fn acting() -> HostedSettings {
    let mut settings = HostedSettings::default();
    settings.switches.health_actions = true;
    settings
}

/// One pass of the step over `remote` with the listing `runs` and the records `records`.
fn pass(
    remote: &Arc<FakeRemote>,
    step: &mut PassDeadHolds,
    settings: &HostedSettings,
    report_only: bool,
    records: &Records,
    runs: Option<&[RunInfo]>,
) -> SeamReport {
    let forge = FakeForge::new();
    let repo = RepoRef::parse("owner/project").unwrap();
    let call = CallOptions::default();
    let input = SeamInput {
        records,
        settings,
        report_only,
        now: NOW,
        engine: "dispatcher",
        forge: &*forge,
        repo: &repo,
        call: &call,
        runs,
    };
    step.release(&RemoteStore(remote.clone()), &input)
}

fn gpu_step() -> PassDeadHolds {
    pass_holds("schema = 1\n\n[[pool]]\nname = \"gpu\"\nkind = \"slots\"\nsize = 2\n")
}

#[test]
fn the_step_judges_the_declared_project_pools() {
    let step = pass_holds(
        "schema = 1\n\n[[pool]]\nname = \"gpu\"\nkind = \"slots\"\nsize = 2\n\n\
         [[pool]]\nname = \"disk\"\nkind = \"mutex\"\nscope = \"machine\"\n",
    );
    assert_eq!(step.pools, ["gpu"]);
    assert!(pass_holds("").pools.is_empty());
}

#[test]
fn a_dead_jobs_hold_is_released_with_its_record_in_one_swap() {
    let remote = Arc::new(FakeRemote::default());
    put_pool(&remote, POOL, &[(DEAD, 1), ("desk", 2)]);
    let runs = [lane_run(7, 1, "completed", 1800)];

    let report = pass(
        &remote,
        &mut gpu_step(),
        &acting(),
        false,
        &Records::new(),
        Some(&runs),
    );

    assert_eq!(remote.swaps(), 1, "{:?}", report.notes);
    assert_eq!(tickets(&remote, POOL), [("desk".to_string(), 2)]);
    assert_eq!(
        report.holds_released,
        ["pool gpu: ticket 1 of hosted-dev-1 (no live run)"]
    );
    assert_eq!(
        released(&remote, POOL, 1),
        Some(ReleasedRecord {
            pool: POOL.to_string(),
            engine: DEAD.to_string(),
            ticket: 1,
            since: SINCE,
            reason: "no live run".to_string(),
            run: "run 7 (completed)".to_string(),
            at: NOW,
        })
    );
}

#[test]
fn a_lost_swap_releases_nothing_and_the_next_pass_does() {
    let remote = Arc::new(FakeRemote::default());
    put_pool(&remote, POOL, &[(DEAD, 1)]);
    // Another engine's change lands between the pass's read and its swap.
    let other = remote.clone();
    remote.before_next_swap(move || put_pool(&other, POOL, &[(DEAD, 1), ("desk", 2)]));
    let mut step = gpu_step();

    let lost = pass(
        &remote,
        &mut step,
        &acting(),
        false,
        &Records::new(),
        Some(&[]),
    );

    assert!(lost.holds_released.is_empty());
    assert_eq!(remote.lost_swaps(), 1);
    assert_eq!(
        tickets(&remote, POOL),
        [(DEAD.to_string(), 1), ("desk".to_string(), 2)]
    );
    assert_eq!(released(&remote, POOL, 1), None);
    assert!(
        lost.notes.iter().any(|note| note.contains("next pass")),
        "{:?}",
        lost.notes
    );

    let next = pass(
        &remote,
        &mut step,
        &acting(),
        false,
        &Records::new(),
        Some(&[]),
    );

    assert_eq!(next.holds_released.len(), 1, "{:?}", next.notes);
    assert_eq!(tickets(&remote, POOL), [("desk".to_string(), 2)]);
    assert_eq!(released(&remote, POOL, 1).unwrap().run, "no run");
}

#[test]
fn report_and_health_actions_off_write_nothing_and_name_the_hold() {
    for (settings, report_only, why) in [
        (acting(), true, "--report"),
        (HostedSettings::default(), false, "health_actions is off"),
    ] {
        let remote = Arc::new(FakeRemote::default());
        put_pool(&remote, POOL, &[(DEAD, 1)]);

        let report = pass(
            &remote,
            &mut gpu_step(),
            &settings,
            report_only,
            &Records::new(),
            Some(&[]),
        );

        assert_eq!(remote.swaps(), 0, "{why}");
        assert!(report.holds_released.is_empty());
        assert_eq!(
            report.notes,
            [format!(
                "health: would release hold pool gpu: ticket 1 of hosted-dev-1 (no live run) ({why})"
            )]
        );
        assert_eq!(tickets(&remote, POOL), [(DEAD.to_string(), 1)]);
        assert!(released_names(&remote).is_empty());
    }
}

#[test]
fn the_51st_record_deletes_the_oldest() {
    let remote = Arc::new(FakeRemote::default());
    for index in 0..RELEASED_KEPT as u64 {
        let record = ReleasedRecord {
            pool: "old".to_string(),
            engine: DEAD.to_string(),
            ticket: index,
            since: SINCE,
            reason: "no live run".to_string(),
            run: "no run".to_string(),
            at: NOW - 1000 + index,
        };
        remote.put(
            released_key("old", index).unwrap(),
            &toml::to_string(&record).unwrap(),
        );
    }
    put_pool(&remote, POOL, &[(DEAD, 1)]);

    let report = pass(
        &remote,
        &mut gpu_step(),
        &acting(),
        false,
        &Records::new(),
        Some(&[]),
    );

    assert_eq!(report.holds_released.len(), 1, "{:?}", report.notes);
    let names = released_names(&remote);
    assert_eq!(names.len(), RELEASED_KEPT);
    assert!(
        !names.contains(&"released-old-0".to_string()),
        "the oldest goes"
    );
    assert!(names.contains(&"released-old-1".to_string()));
    assert!(names.contains(&"released-gpu-1".to_string()));
}

#[test]
fn a_live_jobs_hold_stays() {
    let remote = Arc::new(FakeRemote::default());
    // Slot 1's live run was created with its hold (within the clock skew); slot 2 has no run yet
    // but was started a minute ago, within the start grace; slot 3's run is newer than its hold.
    put_pool(
        &remote,
        POOL,
        &[
            ("hosted-dev-1", 1),
            ("hosted-dev-2", 2),
            ("hosted-dev-3", 3),
        ],
    );
    let runs = [
        lane_run(11, 1, "in_progress", 3600 - 30),
        lane_run(13, 3, "queued", 600),
    ];
    let previous = PassRecord {
        at: NOW - 60,
        pending: vec![StartEntry {
            kind: "dev".to_string(),
            slot: 2,
            at: NOW - 60,
            firing: None,
            pick: None,
        }],
        ..PassRecord::default()
    };
    let mut records = Records::new();
    let stored = bongos_hosted::dispatch::Stored {
        version: "v1".to_string(),
        body: previous.to_toml_string(),
    };
    records.insert(RecordKey::Hosted(PASS_RECORD.to_string()), stored);

    let report = pass(
        &remote,
        &mut gpu_step(),
        &acting(),
        false,
        &records,
        Some(&runs),
    );

    assert_eq!(
        report.holds_released,
        ["pool gpu: ticket 3 of hosted-dev-3 (live run is newer than the hold)"]
    );
    assert_eq!(
        tickets(&remote, POOL),
        [
            ("hosted-dev-1".to_string(), 1),
            ("hosted-dev-2".to_string(), 2)
        ]
    );
    assert_eq!(released(&remote, POOL, 3).unwrap().run, "run 13 (queued)");
}

#[test]
fn nothing_is_judged_without_pools_records_or_a_full_listing() {
    // No declared pool: nothing is read.
    let remote = Arc::new(FakeRemote::default());
    put_pool(&remote, POOL, &[(DEAD, 1)]);
    let mut none = pass_holds("");
    pass(
        &remote,
        &mut none,
        &acting(),
        false,
        &Records::new(),
        Some(&[]),
    );
    assert_eq!((remote.reads(), remote.swaps()), (0, 0));

    // No record: the pools' keys alone are read.
    let empty = Arc::new(FakeRemote::default());
    pass(
        &empty,
        &mut gpu_step(),
        &acting(),
        false,
        &Records::new(),
        Some(&[]),
    );
    assert_eq!((empty.reads(), empty.swaps()), (1, 0));

    // A listing cut short judges nothing.
    let report = pass(
        &remote,
        &mut gpu_step(),
        &acting(),
        false,
        &Records::new(),
        None,
    );
    assert!(report.holds_released.is_empty());
    assert_eq!(remote.swaps(), 0);

    // A failed read judges nothing.
    remote.set_unreachable(true);
    let report = pass(
        &remote,
        &mut gpu_step(),
        &acting(),
        false,
        &Records::new(),
        Some(&[]),
    );
    assert!(report.holds_released.is_empty());
    assert_eq!(remote.swaps(), 0);
    remote.set_unreachable(false);
    assert_eq!(tickets(&remote, POOL), [(DEAD.to_string(), 1)]);
}
