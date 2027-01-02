//! The dead-hold step of the hosted dispatcher pass, over one in-memory remote.

use std::sync::Arc;

use bongos_forge::{CallOptions, FakeForge, RepoRef, RunInfo};
use bongos_hosted::dispatch::{
    PASS_RECORD, PassRecord, Records, SeamInput, SeamReport, StartEntry,
};
use bongos_hosted_model::HostedSettings;
use bongos_pools_model::{Hold, RequestId, Timestamp};
use bongos_project_repo_model::authority::RecordKey;

use crate::hosted_pass::{
    PassDeadHolds, PassHolds, PassHoldsRequest, RELEASED_KEPT, RELEASED_PREFIX, ReleasedRecord,
    pass_holds, released_key,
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

/// The decision record of `engine`'s hold `ticket` of `pool`, granted at [`SINCE`].
fn released(remote: &FakeRemote, pool: &str, engine: &str, ticket: u64) -> Option<ReleasedRecord> {
    let body = remote.body(&released_key(pool, engine, ticket, SINCE).unwrap())?;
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

/// One pass of the step over `remote` with the listing `runs` of kind `dev` and the records
/// `records`.
fn pass(
    remote: &Arc<FakeRemote>,
    step: &mut dyn PassHolds,
    settings: &HostedSettings,
    report_only: bool,
    records: &Records,
    runs: Option<&[RunInfo]>,
) -> SeamReport {
    pass_kinds(
        remote,
        step,
        settings,
        report_only,
        records,
        runs,
        &["dev".to_string()],
    )
}

/// One pass of the step, as [`pass`], whose listing is of the hosted kinds `kinds`.
fn pass_kinds(
    remote: &Arc<FakeRemote>,
    step: &mut dyn PassHolds,
    settings: &HostedSettings,
    report_only: bool,
    records: &Records,
    runs: Option<&[RunInfo]>,
    kinds: &[String],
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
        kinds,
    };
    step.release(&RemoteStore(remote.clone()), &input)
}

/// A pools file declaring the project pool [`POOL`].
const GPU_POOLS: &str = "schema = 1\n\n[[pool]]\nname = \"gpu\"\nkind = \"slots\"\nsize = 2\n";

fn gpu_step() -> PassDeadHolds {
    pass_holds(GPU_POOLS)
}

/// The gated dead-hold step of a request whose pools file is `pools_text`.
fn gated(
    pools_text: &str,
    cx: &mut gpui::TestAppContext,
) -> bongos_hosted_model::parts::Gated<Box<dyn PassHolds>> {
    let request = PassHoldsRequest {
        project: "p".to_string(),
        pools_text: pools_text.to_string(),
    };
    cx.update(|cx| crate::hosted_pass::gated_pass_holds(request, cx))
}

// With `pools.enabled` off (or the pools settings not registered) the pass has no dead-hold step,
// so a dead job's hold stays.
#[gpui::test]
fn with_pools_off_the_pass_has_no_dead_hold_step(cx: &mut gpui::TestAppContext) {
    use bongos_hosted_model::parts::Gate;
    let remote = Arc::new(FakeRemote::default());
    put_pool(&remote, POOL, &[(DEAD, 1)]);
    let unregistered = gated(GPU_POOLS, cx);
    assert_eq!(unregistered.gate(), Some(Gate::PoolsOff));

    crate::hosted_pass_tests::fix_queue_pass::set_pools(cx, false);
    let off = gated(GPU_POOLS, cx);
    assert_eq!(off.gate(), Some(Gate::PoolsOff));
    assert!(off.on().is_none(), "no dead-hold step");
    assert_eq!((remote.reads(), remote.swaps()), (0, 0));
    assert_eq!(tickets(&remote, POOL), [(DEAD.to_string(), 1)]);
}

// With pools on the dead-hold step is built over the declared pools and releases a dead job's
// hold.
#[gpui::test]
fn with_pools_on_the_dead_hold_step_releases_a_dead_hold(cx: &mut gpui::TestAppContext) {
    crate::hosted_pass_tests::fix_queue_pass::set_pools(cx, true);
    let remote = Arc::new(FakeRemote::default());
    put_pool(&remote, POOL, &[(DEAD, 1), ("desk", 2)]);
    let mut step = gated(GPU_POOLS, cx).on().expect("the dead-hold step is on");
    let runs = [lane_run(7, 1, "completed", 1800)];

    let report = pass(
        &remote,
        &mut *step,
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
    assert!(released(&remote, POOL, DEAD, 1).is_some());
}

// With no pools file the dead-hold step is on and releases nothing: it reads no record.
#[gpui::test]
fn with_no_pools_file_the_dead_hold_step_releases_nothing(cx: &mut gpui::TestAppContext) {
    crate::hosted_pass_tests::fix_queue_pass::set_pools(cx, true);
    let remote = Arc::new(FakeRemote::default());
    put_pool(&remote, POOL, &[(DEAD, 1)]);
    let mut step = gated("", cx).on().expect("the dead-hold step is on");
    let runs = [lane_run(7, 1, "completed", 1800)];

    let report = pass(
        &remote,
        &mut *step,
        &acting(),
        false,
        &Records::new(),
        Some(&runs),
    );

    assert!(report.holds_released.is_empty());
    assert!(report.notes.is_empty(), "{:?}", report.notes);
    assert_eq!((remote.reads(), remote.swaps()), (0, 0));
    assert_eq!(tickets(&remote, POOL), [(DEAD.to_string(), 1)]);
}

// With pools on a failed read of the pool records is reported and judges nothing.
#[gpui::test]
fn with_pools_on_a_failed_read_is_reported(cx: &mut gpui::TestAppContext) {
    crate::hosted_pass_tests::fix_queue_pass::set_pools(cx, true);
    let remote = Arc::new(FakeRemote::default());
    put_pool(&remote, POOL, &[(DEAD, 1)]);
    let mut step = gated(GPU_POOLS, cx).on().expect("the dead-hold step is on");
    let runs = [lane_run(7, 1, "completed", 1800)];
    remote.set_unreachable(true);

    let report = pass(
        &remote,
        &mut *step,
        &acting(),
        false,
        &Records::new(),
        Some(&runs),
    );

    assert!(report.holds_released.is_empty());
    assert!(
        report
            .notes
            .iter()
            .any(|note| note.starts_with("health: reading the pool records failed")),
        "{:?}",
        report.notes
    );
    remote.set_unreachable(false);
    assert_eq!(remote.swaps(), 0);
    assert_eq!(tickets(&remote, POOL), [(DEAD.to_string(), 1)]);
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
        released(&remote, POOL, DEAD, 1),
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
fn a_hold_whose_run_may_be_older_than_a_full_listing_stays() {
    let remote = Arc::new(FakeRemote::default());
    put_pool(&remote, POOL, &[(DEAD, 1)]);
    // The newest runs of the workflow, all of slot 2, reach back one hour only.
    let runs: Vec<RunInfo> = (0..u64::from(bongos_hosted::dispatch::RUNS_LIMIT))
        .map(|i| lane_run(100 + i, 2, "completed", 60 + i * 60))
        .collect();

    let report = pass(
        &remote,
        &mut gpu_step(),
        &acting(),
        false,
        &Records::new(),
        Some(&runs),
    );

    assert!(report.holds_released.is_empty(), "{:?}", report.notes);
    assert_eq!(tickets(&remote, POOL), [(DEAD.to_string(), 1)]);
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
    assert_eq!(released(&remote, POOL, DEAD, 1), None);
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
    assert_eq!(released(&remote, POOL, DEAD, 1).unwrap().run, "no run");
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
            released_key("old", DEAD, index, SINCE).unwrap(),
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
        !names.contains(&format!("released-old-{DEAD}-0-{SINCE}")),
        "the oldest goes"
    );
    assert!(names.contains(&format!("released-old-{DEAD}-1-{SINCE}")));
    assert!(names.contains(&format!("released-gpu-{DEAD}-1-{SINCE}")));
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
    assert_eq!(
        released(&remote, POOL, "hosted-dev-3", 3).unwrap().run,
        "run 13 (queued)"
    );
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

#[test]
fn two_engines_holding_the_same_ticket_are_both_released() {
    let remote = Arc::new(FakeRemote::default());
    // Each engine counts its own tickets, so two slots can hold ticket 1 of one pool.
    put_pool(&remote, POOL, &[("hosted-dev-1", 1), ("hosted-dev-2", 1)]);

    let report = pass(
        &remote,
        &mut gpu_step(),
        &acting(),
        false,
        &Records::new(),
        Some(&[]),
    );

    assert_eq!(report.holds_released.len(), 2, "{:?}", report.notes);
    assert!(tickets(&remote, POOL).is_empty());
    assert_eq!(
        released(&remote, POOL, "hosted-dev-1", 1).unwrap().ticket,
        1
    );
    assert_eq!(
        released(&remote, POOL, "hosted-dev-2", 1).unwrap().ticket,
        1
    );
}

#[test]
fn two_dead_holds_of_one_pool_are_released_in_one_pass() {
    let remote = Arc::new(FakeRemote::default());
    put_pool(&remote, POOL, &[(DEAD, 1), (DEAD, 2), ("desk", 3)]);

    let report = pass(
        &remote,
        &mut gpu_step(),
        &acting(),
        false,
        &Records::new(),
        Some(&[]),
    );

    // The second swap is made from the record as the first left it, at its new version.
    assert_eq!(
        (remote.swaps(), remote.lost_swaps()),
        (2, 0),
        "{:?}",
        report.notes
    );
    assert_eq!(
        report.holds_released,
        [
            "pool gpu: ticket 1 of hosted-dev-1 (no live run)",
            "pool gpu: ticket 2 of hosted-dev-1 (no live run)"
        ]
    );
    assert_eq!(tickets(&remote, POOL), [("desk".to_string(), 3)]);
    assert!(released(&remote, POOL, DEAD, 1).is_some());
    assert!(released(&remote, POOL, DEAD, 2).is_some());
}

#[test]
fn a_later_job_of_the_slot_with_the_same_ticket_is_released_again() {
    let remote = Arc::new(FakeRemote::default());
    // An earlier job of the slot held ticket 1 and was released; the next job counts from 1 again.
    let earlier = ReleasedRecord {
        pool: POOL.to_string(),
        engine: DEAD.to_string(),
        ticket: 1,
        since: SINCE - 86_400_000,
        reason: "no live run".to_string(),
        run: "no run".to_string(),
        at: NOW - 86_000,
    };
    remote.put(
        released_key(POOL, DEAD, 1, earlier.since).unwrap(),
        &toml::to_string(&earlier).unwrap(),
    );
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
    assert!(tickets(&remote, POOL).is_empty());
    assert_eq!(released(&remote, POOL, DEAD, 1).unwrap().since, SINCE);
    assert_eq!(released_names(&remote).len(), 2);
}

#[test]
fn a_failed_swap_leaves_the_hold_and_writes_no_record() {
    let remote = Arc::new(FakeRemote::default());
    put_pool(&remote, POOL, &[(DEAD, 1)]);
    // The remote stops answering as the swap is sent.
    let other = remote.clone();
    remote.before_next_swap(move || other.set_unreachable(true));

    let report = pass(
        &remote,
        &mut gpu_step(),
        &acting(),
        false,
        &Records::new(),
        Some(&[]),
    );
    remote.set_unreachable(false);

    assert_eq!((remote.swaps(), remote.lost_swaps()), (1, 0));
    assert!(report.holds_released.is_empty());
    assert!(
        report
            .notes
            .iter()
            .any(|note| note.contains("was not released") && note.contains("next pass")),
        "{:?}",
        report.notes
    );
    assert_eq!(tickets(&remote, POOL), [(DEAD.to_string(), 1)]);
    assert!(released_names(&remote).is_empty());
}

#[test]
fn a_hold_of_a_kind_the_pass_does_not_list_is_not_judged() {
    for (settings, report_only) in [(acting(), false), (acting(), true)] {
        let remote = Arc::new(FakeRemote::default());
        // No `docs` run is listed, so the `docs` slot's hold cannot be judged dead.
        put_pool(&remote, POOL, &[("hosted-docs-1", 1), (DEAD, 2)]);

        let report = pass(
            &remote,
            &mut gpu_step(),
            &settings,
            report_only,
            &Records::new(),
            Some(&[]),
        );

        let docs = |line: &String| line.contains("hosted-docs-1");
        assert!(!report.holds_released.iter().any(docs), "{report:?}");
        assert!(!report.notes.iter().any(docs), "{report:?}");
        assert!(tickets(&remote, POOL).contains(&("hosted-docs-1".to_string(), 1)));
    }

    // Listed, the same hold is judged dead and released.
    let remote = Arc::new(FakeRemote::default());
    put_pool(&remote, POOL, &[("hosted-docs-1", 1)]);
    let report = pass_kinds(
        &remote,
        &mut gpu_step(),
        &acting(),
        false,
        &Records::new(),
        Some(&[]),
        &["dev".to_string(), "docs".to_string()],
    );
    assert_eq!(
        report.holds_released,
        ["pool gpu: ticket 1 of hosted-docs-1 (no live run)"]
    );
}
