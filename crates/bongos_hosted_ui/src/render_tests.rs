//! Tests of the buffers' text, over fixtures.

use std::collections::BTreeMap;

use bongos_hosted::dispatch::{PassRecord, StartEntry, VerifyRecord};
use bongos_hosted_model::HostedSettings;
use bongos_hosted_model::requirements::{Kind, Presence, Requirement};
use bongos_project_repo_model::authority::{Provenance, RecordKey};

use crate::render::{
    FanLive, KindLive, StatusData, SyncData, WorkflowRuns, ago, requirements_text, status_text,
    sync_text,
};

const NOW: u64 = 1_000_000;

fn requirement(kind: Kind, name: &str, presence: Presence) -> Requirement {
    Requirement {
        kind,
        name: name.to_string(),
        purpose: format!("purpose of {name}"),
        scope: "none".to_string(),
        location: "the project repository".to_string(),
        presence,
        nodes: vec!["build as TOKEN".to_string()],
        notes: vec!["check by hand".to_string()],
        gate: None,
    }
}

#[test]
fn the_requirements_buffer_shows_each_row_with_its_provenance_label() {
    let list = vec![
        requirement(Kind::Secret, "BONGOS_TOKEN", Presence::Present),
        requirement(Kind::Environment, "bongos-timer", Presence::NotChecked),
    ];
    let text = requirements_text(&list, &Provenance::Remote { at: NOW - 4 }, NOW);
    assert_eq!(
        text,
        "[pass (remote, 4 s ago)] secret BONGOS_TOKEN\n\
         \x20   purpose: purpose of BONGOS_TOKEN\n\
         \x20   scope: none\n\
         \x20   where: the project repository\n\
         \x20   nodes: build as TOKEN\n\
         \x20   note: check by hand\n\
         [not checked] environment bongos-timer\n\
         \x20   purpose: purpose of bongos-timer\n\
         \x20   scope: none\n\
         \x20   where: the project repository\n\
         \x20   nodes: build as TOKEN\n\
         \x20   note: check by hand\n"
    );
}

#[test]
fn a_live_provenance_adds_no_label_and_an_empty_list_says_nothing_is_required() {
    let list = vec![requirement(Kind::Token, "actions", Presence::Missing)];
    let text = requirements_text(&list, &Provenance::Live, NOW);
    assert!(
        text.starts_with("[fail: missing] token actions\n"),
        "{text}"
    );
    assert_eq!(
        requirements_text(&[], &Provenance::Live, NOW),
        "no hosted lane kind is declared; nothing is required\n"
    );
}

fn status_fixture() -> StatusData {
    let mut settings = HostedSettings::default();
    settings.caps.account_jobs = 20;
    settings.caps.reserve_jobs = 4;
    settings.caps.total = 16;
    settings.switches.dispatch = true;
    let start = StartEntry {
        kind: "build".to_string(),
        slot: 2,
        at: NOW - 100,
        firing: None,
        pick: None,
    };
    StatusData {
        settings,
        kinds: vec![
            KindLive {
                name: "build".to_string(),
                cap: 3,
                live: 2,
            },
            KindLive {
                name: "review".to_string(),
                cap: 1,
                live: 0,
            },
        ],
        fan: None,
        endings: Vec::new(),
        pass: Some(PassRecord {
            at: NOW - 125,
            started: vec![start.clone()],
            pending: vec![start],
            skipped: vec!["review: no work".to_string()],
            failure: Some("HostingRateLimit".to_string()),
            ..PassRecord::default()
        }),
        verify: Some(VerifyRecord {
            nonce: "n".to_string(),
            passed: true,
            checks: Vec::new(),
            hashes: BTreeMap::from([(
                ".github/workflows/bongos-timer.yml".to_string(),
                "abc".to_string(),
            )]),
            ..VerifyRecord::default()
        }),
        provenance: Provenance::Cache {
            at: Some(NOW - 600),
        },
        refresh_error: None,
        job_budget: false,
        held: None,
    }
}

#[test]
fn the_status_buffer_shows_caps_with_live_counts() {
    let text = status_text(&status_fixture(), NOW);
    assert!(text.contains("account_jobs 20, reserve_jobs 4"), "{text}");
    assert!(text.contains("total: 2 of 16 live"), "{text}");
    assert!(text.contains("    build: 2 of 3 live\n"), "{text}");
    assert!(text.contains("    review: 0 of 1 live\n"), "{text}");
}

#[test]
fn the_status_buffer_shows_each_switch_with_what_it_holds_back() {
    let text = status_text(&status_fixture(), NOW);
    assert!(
        text.contains("    dispatch: on, holds back nothing\n"),
        "{text}"
    );
    for (name, held) in [
        (
            "health_actions",
            "no lane is given back or canceled for being unhealthy",
        ),
        ("two_lanes", "a job takes no second lane"),
        (
            "stacking",
            "no work is stacked on a pull request that is not merged",
        ),
        ("cancel", "no run is canceled"),
    ] {
        assert!(
            text.contains(&format!("    {name}: off, holds back: {held}\n")),
            "{name}: {text}"
        );
    }
}

#[test]
fn the_status_buffer_shows_the_last_pass_and_the_last_verify_with_the_provenance_label() {
    let text = status_text(&status_fixture(), NOW);
    assert!(text.contains("last pass (cache, 10 min ago)\n"), "{text}");
    assert!(text.contains("    ran 2 min ago\n"), "{text}");
    assert!(text.contains("    started: build-2\n"), "{text}");
    assert!(text.contains("    pending: build-2\n"), "{text}");
    assert!(text.contains("    skipped: review: no work\n"), "{text}");
    assert!(
        text.contains("    ended early: HostingRateLimit\n"),
        "{text}"
    );
    assert!(
        text.contains("last verify (cache, 10 min ago)\n    passed\n"),
        "{text}"
    );
    assert!(
        text.contains("    .github/workflows/bongos-timer.yml: abc\n"),
        "{text}"
    );
}

#[test]
fn the_status_buffer_says_when_no_pass_or_verify_was_recorded() {
    let mut data = status_fixture();
    data.pass = None;
    data.verify = None;
    data.provenance = Provenance::Live;
    let text = status_text(&data, NOW);
    assert!(
        text.contains("last pass\n    no pass was recorded\n"),
        "{text}"
    );
    assert!(
        text.contains("last verify\n    no verify was recorded\n"),
        "{text}"
    );
}

#[test]
fn a_failed_verify_says_failed() {
    let mut data = status_fixture();
    data.verify = Some(VerifyRecord::default());
    assert!(status_text(&data, NOW).contains("last verify (cache, 10 min ago)\n    failed\n"));
}

#[test]
fn the_sync_buffer_says_what_changed() {
    let data = SyncData {
        changed: vec!["hosted/pass".to_string(), "task/t1".to_string()],
        read_at: Some(NOW - 3),
        runs: vec![
            WorkflowRuns {
                workflow: "bongos-lane-build.yml".to_string(),
                listed: 5,
                live: 2,
                error: None,
            },
            WorkflowRuns {
                workflow: "bongos-timer.yml".to_string(),
                listed: 0,
                live: 0,
                error: Some("rate limited".to_string()),
            },
        ],
    };
    assert_eq!(
        sync_text(&data, NOW),
        "refreshed the remote state (read 3 s ago)\n\
         2 record(s) changed\n\
         \x20   hosted/pass\n\
         \x20   task/t1\n\
         runs\n\
         \x20   bongos-lane-build.yml: 5 listed, 2 live\n\
         \x20   bongos-timer.yml: could not be listed: rate limited\n"
    );
}

#[test]
fn a_sync_that_changed_nothing_says_so() {
    let data = SyncData {
        changed: Vec::new(),
        read_at: None,
        runs: Vec::new(),
    };
    assert_eq!(
        sync_text(&data, NOW),
        "refreshed: nothing was read from the remote\nno record changed\nruns\n    no workflow to list\n"
    );
}

#[test]
fn ages_are_worded_in_the_largest_unit() {
    assert_eq!(ago(NOW, NOW), "0 s ago");
    assert_eq!(ago(NOW - 59, NOW), "59 s ago");
    assert_eq!(ago(NOW - 60, NOW), "1 min ago");
    assert_eq!(ago(NOW - 7200, NOW), "2 h ago");
    assert_eq!(ago(NOW - 200_000, NOW), "2 d ago");
    assert_eq!(ago(NOW + 5, NOW), "0 s ago");
}

#[test]
fn the_status_buffer_counts_fan_jobs_in_the_total_and_lists_them() {
    let mut data = status_fixture();
    data.fan = Some(FanLive { live: 3, cap: 8 });
    let text = status_text(&data, NOW);
    // Two lane runs plus three fan jobs.
    assert!(text.contains("total: 5 of 16 live"), "{text}");
    assert!(text.contains("    fan_out: 3 of 8 live\n"), "{text}");
}

#[test]
fn the_status_buffer_shows_no_fan_line_without_a_fan_cap() {
    let text = status_text(&status_fixture(), NOW);
    assert!(!text.contains("fan_out"), "{text}");
    assert!(text.contains("total: 2 of 16 live"), "{text}");
}

/// One read of the state, as both the word and the window count from it.
fn one_read() -> bongos_hosted::dispatch::Records {
    use bongos_hosted::dispatch::{Records, Stored, lane_key};
    use bongos_hosted_model::fan::{FanRequest, IndexState, branch_list, request_record};
    use bongos_hosted_model::note::HostedRun;
    let mut records = Records::new();
    records.insert(
        lane_key("implement", 1).unwrap(),
        Stored {
            version: "v1".into(),
            body: "task = \"t\"\n".into(),
        },
    );
    let items = vec![serde_json::json!("a"), serde_json::json!("b")];
    let request = FanRequest {
        run: "run-one".into(),
        attempt: 1,
        workflow: "ship".into(),
        layer: "project".into(),
        definition_commit: "d".repeat(40),
        fan: "tests".into(),
        node: "run-suite".into(),
        head: "a".repeat(40),
        repository: "app".into(),
        label: "ubuntu-24.04".into(),
        created_at: NOW,
        class: bongos_hosted_model::dispatch::WorkClass::Step,
        branch_list: branch_list(&items),
        items,
        inputs: BTreeMap::new(),
        upstream: BTreeMap::new(),
        indexes: vec![IndexState::Dispatched(1), IndexState::Dispatched(1)],
        driver: HostedRun {
            run_id: "77".into(),
            attempt: 1,
            url: "https://example.invalid/run/77".into(),
        },
        rounds: Vec::new(),
        started_by: String::new(),
        nodes: Vec::new(),
        sides: Vec::new(),
        task: None,
        results: BTreeMap::new(),
        branch: String::new(),
        run_branch: String::new(),
        base_branch: String::new(),
        frozen: BTreeMap::new(),
        files: Default::default(),
    };
    records.insert(
        request_record(&request.id()),
        Stored {
            version: "v1".into(),
            body: request.to_toml_string(),
        },
    );
    records
}

#[test]
fn the_window_and_the_word_agree_on_one_read() {
    use bongos_hosted::github_words::{LiveCounts, Loaded, status_text as word};
    use bongos_hosted::requirements::PresenceOptions;
    use bongos_hosted_model::plan::fixtures::host_is_project;

    let fixture = host_is_project();
    let plan = fixture.build().unwrap();
    let planned: Vec<(String, u32)> = plan
        .kinds
        .iter()
        .map(|kind| (kind.name.clone(), kind.cap))
        .collect();
    let fan_cap = plan.caps.fan_out;
    let live = LiveCounts::from_records(&planned, fan_cap, &one_read());
    assert_eq!(live.total(), 3, "one lane run and two fan jobs");

    let window = status_text(
        &StatusData {
            settings: fixture.hosted.clone(),
            kinds: live.kinds.clone(),
            fan: live.fan,
            endings: Vec::new(),
            pass: None,
            verify: None,
            provenance: Provenance::Live,
            refresh_error: None,
            job_budget: false,
            held: None,
        },
        NOW,
    );
    let loaded = Loaded {
        enabled: true,
        run_reporting: false,
        hosted: fixture.hosted.clone(),
        plan,
        options: PresenceOptions::default(),
        current_hash: Box::new(|_, _| None),
        live: Some(live),
        limits: Default::default(),
        budget: Default::default(),
        now: 0,
        alerts: None,
        held: None,
        token_section: None,
    };
    let word_text = word(&loaded, false);
    let total = fixture.hosted.caps.total;
    assert!(
        window.contains(&format!("total: 3 of {total} live")),
        "{window}"
    );
    assert!(
        word_text.contains(&format!("live: total 3 of {total} live")),
        "{word_text}"
    );
    assert!(
        window.contains(&format!("fan_out: 2 of {fan_cap} live")),
        "{window}"
    );
    assert!(
        word_text.contains(&format!("live: fan_out: 2 of {fan_cap} live")),
        "{word_text}"
    );
    assert!(window.contains("implement: 1 of 4 live"), "{window}");
    assert!(
        word_text.contains("live: implement: 1 of 4 live"),
        "{word_text}"
    );
}

#[test]
fn the_status_buffer_shows_derived_caps_under_the_budget_and_todays_without() {
    let mut data = status_fixture();
    data.settings = HostedSettings::parse("schema = 1\n[caps]\nhosted_jobs = 40\n").unwrap();
    data.kinds = vec![KindLive {
        name: "build".to_string(),
        cap: 3,
        live: 2,
    }];
    data.job_budget = true;
    let text = status_text(&data, NOW);
    assert!(text.contains("account_jobs 40, reserve_jobs 8"), "{text}");
    assert!(text.contains("total: 2 of 32 live"), "{text}");
    assert!(text.contains("build: 2 of 22 live"), "{text}");

    data.job_budget = false;
    let text = status_text(&data, NOW);
    assert!(text.contains("account_jobs 20, reserve_jobs 4"), "{text}");
    assert!(text.contains("build: 2 of 3 live"), "{text}");
}

#[test]
fn the_window_status_shows_the_held_and_pause_sections() {
    use bongos_hosted::alert_needs::HeldView;
    use bongos_hosted::dispatch::{PAUSE_RECORD, Records, Stored};
    let mut records = Records::new();
    records.insert(
        RecordKey::Task("a".to_string()),
        Stored {
            version: "v1".to_string(),
            body: "state = \"halted\"\n\n[note]\nattempts = 2\nclass = \"usage-limit\"\ntree = \"abc\"\ncancels = 0\n"
                .to_string(),
        },
    );
    records.insert(
        RecordKey::Hosted(PAUSE_RECORD.to_string()),
        Stored {
            version: "v1".to_string(),
            body: format!("until = {}\nsince = {}\n", NOW + 600, NOW - 120),
        },
    );
    let mut data = status_fixture();
    data.settings.timing.max_pause_minutes = 1;
    data.held = Some(HeldView::from_records(&records, None));
    let text = status_text(&data, NOW);
    assert!(
        text.ends_with(
            "held\n    a: class usage-limit, attempts 2, reason: no reason recorded, may be released\npause\n    ends 1970-01-12 13:56 UTC, 10 minutes left\n    age 2 minutes since it was set, past the limit of 1 minutes\n    reason: no reason recorded\n"
        ),
        "{text}"
    );
}

#[test]
fn a_status_read_fresh_from_the_remote_is_not_called_never_fetched() {
    let mut data = status_fixture();
    data.provenance = Provenance::Remote { at: NOW };
    let text = status_text(&data, NOW);
    assert!(text.contains("last pass (remote"), "{text}");
    assert!(!text.contains("never fetched"), "{text}");
}

#[test]
fn a_status_shows_the_last_refresh_failure_and_its_reason_next_to_the_label() {
    let mut data = status_fixture();
    data.provenance = Provenance::Remote { at: NOW };
    data.refresh_error = Some((NOW - 120, "the remote said no".to_string()));
    let text = status_text(&data, NOW);
    let failure = format!(
        "last refresh failed {}: the remote said no",
        ago(NOW - 120, NOW)
    );
    assert!(text.contains(&failure), "{text}");
    assert!(text.contains("last pass (remote"), "{text}");
}
