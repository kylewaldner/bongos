use bongos_forge::{FakeForge, RepoRef};
use bongos_hosted_model::plan::fixtures::host_is_project;
use bongos_hosted_model::requirements::{Kind, Presence};

use std::collections::BTreeMap;

use bongos_hosted_model::fan::{
    FanRequest, FanResult, IndexState, branch_list, request_record, result_record,
};
use bongos_hosted_model::note::HostedRun;
use serde_json::json;

use crate::dispatch::{PassRecord, Records, Stored, Waiting, lane_key};
use crate::github_words::{
    AUTHORITY_REFUSAL, BRANCH_PROCESS, BudgetStatus, ENVIRONMENT_NOTE, FINISH_PROCESS, FanLive,
    HOST_ONLY, JOB_PROCESS, LiveCounts, Loaded, ReleasedRecord, VERBS, VERIFY_JOB_PROCESS, answer,
    requirements_list, status_keys, status_text,
};
use crate::requirements::PresenceOptions;

fn loaded() -> Loaded {
    let fixture = host_is_project();
    Loaded {
        enabled: true,
        run_reporting: false,
        plan: fixture.build().unwrap(),
        hosted: fixture.hosted,
        options: PresenceOptions {
            project_repository: RepoRef::parse("owner/project"),
            ..PresenceOptions::default()
        },
        current_hash: Box::new(|_, _| None),
        live: None,
        limits: Default::default(),
        budget: Default::default(),
        now: NOW,
        alerts: None,
        held: None,
        token_section: None,
    }
}

fn no_args() -> Vec<String> {
    Vec::new()
}

#[test]
fn the_verbs_of_the_word_are_the_listed_github_verbs_in_order() {
    use bongos_hosted_model::github_request::GithubVerb;
    let listed: Vec<&str> = GithubVerb::LISTED
        .iter()
        .map(|verb| verb.as_str())
        .collect();
    assert_eq!(VERBS.to_vec(), listed);
    assert_eq!(
        VERBS,
        [
            "requirements",
            "status",
            "dispatch",
            "job",
            "finish",
            "prepare",
            "verify-job",
            "branch",
            "cache-key",
            "warm",
            "cache-budget",
            "cache-prune",
            "cache-place",
            "cache-fit",
            "release",
            "clear-pause",
        ]
    );
    // A verb only the host serves on its own is not a verb of the word.
    let forge = FakeForge::new();
    for verb in ["evidence", "healing", "run-live", "nope"] {
        let refusal = answer(
            verb,
            &no_args(),
            false,
            || panic!("{verb} loaded"),
            forge.as_ref(),
        )
        .unwrap_err();
        assert_eq!(refusal.code, 2, "{verb}");
        assert_eq!(
            refusal.message,
            format!("github {verb} is not a verb; try {}", VERBS.join(", ")),
            "{verb}"
        );
    }
}

#[test]
fn every_verb_refuses_under_local_authority_before_reading_anything() {
    let forge = FakeForge::new();
    for verb in VERBS {
        let refusal = answer(
            verb,
            &no_args(),
            true,
            || panic!("{verb} loaded the project under local authority"),
            forge.as_ref(),
        )
        .unwrap_err();
        assert_eq!(refusal.code, 1, "{verb}");
        assert_eq!(refusal.message, AUTHORITY_REFUSAL, "{verb}");
    }
}

#[test]
fn the_refusal_text_is_the_one_the_command_line_promises() {
    assert_eq!(
        AUTHORITY_REFUSAL,
        "hosted lanes need GitHub authority; run project: hand over authority first"
    );
}

#[test]
fn verify_job_says_where_it_runs_without_a_host() {
    let forge = FakeForge::new();
    let refusal = answer(
        "verify-job",
        &no_args(),
        false,
        || Ok(loaded()),
        forge.as_ref(),
    )
    .unwrap_err();
    assert_eq!(refusal.code, 1);
    assert!(
        refusal.message.contains(VERIFY_JOB_PROCESS),
        "{}",
        refusal.message
    );
}

#[test]
fn the_verbs_that_are_not_built_yet_say_so_under_github_authority() {
    // Every verb is built now; verify-job runs as a process mode and says where.
    let forge = FakeForge::new();
    let refusal = answer(
        "verify-job",
        &no_args(),
        false,
        || Ok(loaded()),
        forge.as_ref(),
    )
    .unwrap_err();
    assert_eq!(refusal.code, 1);
    assert!(
        refusal.message.contains(VERIFY_JOB_PROCESS),
        "{}",
        refusal.message
    );
}

#[test]
fn cache_key_is_a_verb_and_says_where_it_runs_without_a_host() {
    assert!(VERBS.contains(&"cache-key"));
    let forge = FakeForge::new();
    let refusal = answer(
        "cache-key",
        &no_args(),
        false,
        || Ok(loaded()),
        forge.as_ref(),
    )
    .unwrap_err();
    assert_eq!(refusal.code, 1);
    assert_eq!(
        refusal.message,
        format!("github cache-key {}", crate::cache_words::CACHE_KEY_PROCESS)
    );
}

#[test]
fn warm_is_a_verb_and_says_where_it_runs_without_a_host() {
    assert!(VERBS.contains(&"warm"));
    let forge = FakeForge::new();
    let refusal = answer("warm", &no_args(), false, || Ok(loaded()), forge.as_ref()).unwrap_err();
    assert_eq!(refusal.code, 1);
    assert_eq!(
        refusal.message,
        format!("github warm {}", crate::warm_job::WARM_PROCESS)
    );
}

#[test]
fn cache_budget_and_cache_prune_are_verbs_and_say_where_they_run_without_a_host() {
    for (verb, process) in [
        ("cache-budget", crate::cache_words::CACHE_BUDGET_PROCESS),
        ("cache-prune", crate::cache_words::CACHE_PRUNE_PROCESS),
        ("cache-fit", crate::cache_words::CACHE_FIT_PROCESS),
    ] {
        assert!(VERBS.contains(&verb));
        let forge = FakeForge::new();
        let refusal = answer(verb, &no_args(), false, || Ok(loaded()), forge.as_ref()).unwrap_err();
        assert_eq!(refusal.code, 1);
        assert_eq!(refusal.message, format!("github {verb} {process}"));
    }
}

#[test]
fn finish_says_where_it_runs_without_a_host() {
    let forge = FakeForge::new();
    let refusal = answer("finish", &no_args(), false, || Ok(loaded()), forge.as_ref()).unwrap_err();
    assert_eq!(refusal.code, 1);
    assert!(
        refusal.message.contains(FINISH_PROCESS),
        "{}",
        refusal.message
    );
}

#[test]
fn dispatch_says_where_it_runs_without_a_host() {
    let forge = FakeForge::new();
    let refusal = answer(
        "dispatch",
        &no_args(),
        false,
        || Ok(loaded()),
        forge.as_ref(),
    )
    .unwrap_err();
    assert_eq!(refusal.code, 1);
    assert_eq!(
        refusal.message,
        format!("github dispatch {}", crate::github_words::DISPATCH_PROCESS)
    );
}

#[test]
fn the_host_verbs_and_job_say_where_they_run_without_a_host() {
    let forge = FakeForge::new();
    for verb in [
        "prepare",
        "give-back",
        "preflight",
        "progress",
        "evidence-write",
        "cancel-check",
        "firing",
        "planned-pick",
        "release",
        "clear-pause",
    ] {
        let refusal = answer(verb, &no_args(), false, || Ok(loaded()), forge.as_ref()).unwrap_err();
        assert_eq!(refusal.code, 1, "{verb}");
        assert_eq!(refusal.message, format!("github {verb} {HOST_ONLY}"));
    }
    let refusal = answer("job", &no_args(), false, || Ok(loaded()), forge.as_ref()).unwrap_err();
    assert_eq!(refusal.message, format!("github job {JOB_PROCESS}"));
}

#[test]
fn release_and_clear_pause_are_verbs_the_unknown_verb_message_lists() {
    assert!(VERBS.contains(&"release"));
    assert!(VERBS.contains(&"clear-pause"));
    let forge = FakeForge::new();
    let refusal = answer("nope", &no_args(), false, || Ok(loaded()), forge.as_ref()).unwrap_err();
    assert_eq!(refusal.code, 2);
    assert!(refusal.message.contains("release"), "{}", refusal.message);
    assert!(
        refusal.message.contains("clear-pause"),
        "{}",
        refusal.message
    );
}

#[test]
fn branch_is_a_verb_and_says_where_it_runs_without_a_host() {
    assert!(VERBS.contains(&"branch"));
    let forge = FakeForge::new();
    let refusal = answer("branch", &no_args(), false, || Ok(loaded()), forge.as_ref()).unwrap_err();
    assert_eq!(refusal.code, 1);
    assert_eq!(refusal.message, format!("github branch {BRANCH_PROCESS}"));
    assert!(BRANCH_PROCESS.contains("--request <id> --round <round> --index <index>"));
}

#[test]
fn requirements_json_lists_the_fixture_with_where_keys() {
    let forge = FakeForge::new();
    let text = answer(
        "requirements",
        &["--json".to_string()],
        false,
        || Ok(loaded()),
        forge.as_ref(),
    )
    .unwrap_or_else(|refusal| refusal.message);
    let list: serde_json::Value = serde_json::from_str(&text).unwrap();
    let list = list.as_array().unwrap();
    assert!(!list.is_empty());
    assert!(list.iter().all(|item| item.get("where").is_some()));
    assert!(list.iter().any(|item| item["name"] == "AGENT_TOKEN"));
}

#[test]
fn requirements_text_has_one_block_per_requirement() {
    let forge = FakeForge::new();
    let text = answer(
        "requirements",
        &no_args(),
        false,
        || Ok(loaded()),
        forge.as_ref(),
    )
    .unwrap_or_else(|refusal| refusal.message);
    assert!(text.contains("    where: "));
    assert!(text.contains("AGENT_TOKEN"));
}

#[test]
fn the_timer_environment_is_read_and_fails_when_the_forge_cannot_tell() {
    let forge = FakeForge::new();
    let list = requirements_list(&loaded(), forge.as_ref());
    let environment = list
        .iter()
        .find(|requirement| requirement.kind == Kind::Environment)
        .expect("the fixture needs the timer environment");
    assert!(matches!(environment.presence, Presence::Unknown { .. }));
    assert!(
        !environment
            .notes
            .iter()
            .any(|note| note == ENVIRONMENT_NOTE)
    );
}

#[test]
fn a_gate_rule_whose_workflow_changed_asks_again() {
    let forge = FakeForge::new();
    let mut changed = loaded();
    changed.current_hash = Box::new(|_, _| Some("another hash".to_string()));
    let list = requirements_list(&changed, forge.as_ref());
    let gate = list
        .iter()
        .find(|requirement| requirement.gate.is_some())
        .expect("the fixture has a gate rule");
    assert_eq!(gate.presence, Presence::AsksAgain);
}

#[test]
fn status_names_the_switches_and_caps() {
    let forge = FakeForge::new();
    let text = answer("status", &no_args(), false, || Ok(loaded()), forge.as_ref()).unwrap();
    assert!(text.contains("github lanes: on"));
    assert!(text.contains("dispatch on"));
    assert!(text.contains("cap of implement: 4"));
    let json = answer(
        "status",
        &["--json".to_string()],
        false,
        || Ok(loaded()),
        forge.as_ref(),
    )
    .unwrap();
    let doc: serde_json::Value = serde_json::from_str(&json).unwrap();
    assert_eq!(doc["caps"]["kind"]["implement"], 4);
}

#[test]
fn an_unknown_argument_is_a_usage_error() {
    let forge = FakeForge::new();
    let refusal = answer(
        "status",
        &["--bogus".to_string()],
        false,
        || Ok(loaded()),
        forge.as_ref(),
    )
    .unwrap_err();
    assert_eq!(refusal.code, 2);
}

const NOW: u64 = 1_800_000_000;

/// A fan request of `dispatched` dispatched indexes and `requested` waiting ones.
fn fan_request(dispatched: u32, requested: u32) -> FanRequest {
    let mut indexes: Vec<IndexState> = (0..dispatched).map(|_| IndexState::Dispatched(1)).collect();
    indexes.extend((0..requested).map(|_| IndexState::Requested));
    let items: Vec<_> = (0..indexes.len())
        .map(|i| json!(format!("item {i}")))
        .collect();
    FanRequest {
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
        indexes,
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
    }
}

fn stored(body: &str) -> Stored {
    Stored {
        version: "v1".into(),
        body: body.into(),
    }
}

/// One read of the state: `lanes` implement slots hold a task, and one fan has three branch jobs
/// dispatched, one of which has its result.
pub fn live_records(lanes: u32) -> Records {
    let mut records = Records::new();
    for slot in 1..=lanes {
        records.insert(
            lane_key("implement", slot).unwrap(),
            stored("task = \"t\"\n"),
        );
    }
    let request = fan_request(3, 1);
    let id = request.id();
    records.insert(request_record(&id), stored(&request.to_toml_string()));
    let result = FanResult {
        request: id.clone(),
        index: 0,
        round: 1,
        result: Some(json!("ok")),
        unavailable: None,
        branch_ref: None,
        branch_sha: None,
        cost_usd: 0.0,
        elapsed_ms: 1,
        failure: None,
        evidence: None,
        files: Default::default(),
    };
    records.insert(result_record(&id, 0), stored(&result.to_toml_string()));
    records
}

fn planned(loaded: &Loaded) -> Vec<(String, u32)> {
    loaded
        .plan
        .kinds
        .iter()
        .map(|kind| (kind.name.clone(), kind.cap))
        .collect()
}

#[test]
fn the_total_is_lane_runs_plus_live_fan_jobs() {
    let mut loaded = loaded();
    let counts = LiveCounts::from_records(
        &planned(&loaded),
        loaded.plan.caps.fan_out,
        &live_records(2),
    );
    // Three dispatched, one with a result: two live fan jobs.
    assert_eq!(
        counts.fan,
        Some(FanLive {
            live: 2,
            cap: loaded.plan.caps.fan_out
        })
    );
    assert_eq!(counts.lane_runs(), 2);
    assert_eq!(counts.total(), 4);
    loaded.live = Some(counts);
    let text = status_text(&loaded, false);
    assert!(
        text.contains(&format!(
            "live: total 4 of {} live\n",
            loaded.hosted.caps.total
        )),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            "live: fan_out: 2 of {} live\n",
            loaded.plan.caps.fan_out
        )),
        "{text}"
    );
    assert!(text.contains("live: implement: 2 of 4 live\n"), "{text}");
    let doc: serde_json::Value = serde_json::from_str(&status_text(&loaded, true)).unwrap();
    assert_eq!(doc["live"]["total"], 4);
    assert_eq!(doc["live"]["lane_runs"], 2);
    assert_eq!(doc["live"]["kind"]["implement"], 2);
    assert_eq!(doc["live"]["fan_out"]["live"], 2);
    assert_eq!(doc["live"]["fan_out"]["cap"], loaded.plan.caps.fan_out);
    assert_eq!(doc["caps"]["fan_out"], loaded.plan.caps.fan_out);
}

#[test]
fn without_a_fan_cap_nothing_about_fans_is_counted_or_shown() {
    let mut loaded = loaded();
    loaded.plan.caps.fan_out = 0;
    loaded.hosted.caps.fan_out = 0;
    let counts = LiveCounts::from_records(&planned(&loaded), 0, &live_records(2));
    assert_eq!(counts.fan, None);
    assert_eq!(counts.total(), 2);
    loaded.live = Some(counts);
    let text = status_text(&loaded, false);
    assert!(!text.contains("fan_out"), "{text}");
    assert!(text.contains("live: total 2 of"), "{text}");
    let doc: serde_json::Value = serde_json::from_str(&status_text(&loaded, true)).unwrap();
    assert!(doc["live"].get("fan_out").is_none(), "{doc}");
    assert!(doc["caps"].get("fan_out").is_none(), "{doc}");
    assert_eq!(doc["live"]["total"], 2);
}

#[test]
fn the_status_document_carries_the_heal_wait_the_job_reads() {
    let mut loaded = loaded();
    loaded.hosted.self_healing.heal_wait_minutes = 12;
    let doc: serde_json::Value = serde_json::from_str(&status_text(&loaded, true)).unwrap();
    assert_eq!(doc["self_healing"]["heal_wait_minutes"], 12);
    let timing = crate::job::JobTiming::from_status(&doc);
    assert_eq!(timing.heal_wait, std::time::Duration::from_secs(12 * 60));
}

#[test]
fn a_status_without_a_read_shows_no_live_count() {
    let text = status_text(&loaded(), false);
    assert!(!text.contains("live:"), "{text}");
    let doc: serde_json::Value = serde_json::from_str(&status_text(&loaded(), true)).unwrap();
    assert!(doc.get("live").is_none(), "{doc}");
}

#[test]
fn the_status_document_carries_run_reporting() {
    let mut loaded = loaded();
    for on in [false, true] {
        loaded.run_reporting = on;
        let doc: serde_json::Value = serde_json::from_str(&status_text(&loaded, true)).unwrap();
        assert_eq!(doc["run_reporting"], serde_json::json!(on), "{doc}");
    }
    // A status without the key reads as off.
    let mut doc: serde_json::Value = serde_json::from_str(&status_text(&loaded, true)).unwrap();
    doc.as_object_mut().unwrap().remove("run_reporting");
    assert!(!doc["run_reporting"].as_bool().unwrap_or(false));
}

fn task_record(note: &str) -> Records {
    let mut records = Records::new();
    records.insert(
        bongos_project_repo_model::authority::RecordKey::Task("t1".to_string()),
        stored(&format!(
            "state = \"halted\"\n[note]\nattempts = 1\nclass = \"job-time-limit\"\ntree = \"a\"\ncancels = 0\n{note}"
        )),
    );
    records
}

#[test]
fn status_shows_each_tasks_ending_while_self_healing_is_on() {
    let mut loaded = loaded();
    loaded.hosted.self_healing.enabled = true;
    let planned = planned(&loaded);
    let held = task_record("held_by = \"fixes#3\"\n");
    loaded.live = Some(LiveCounts::from_records(&planned, 0, &held));
    assert!(status_text(&loaded, false).contains("ending: t1: fix queued: fixes#3\n"));
    let healing = task_record("[note.ending]\nkind = \"healing\"\n");
    loaded.live = Some(LiveCounts::from_records(&planned, 0, &healing));
    assert!(status_text(&loaded, false).contains("ending: t1: healing\n"));
    let retried = task_record("[note.ending]\nkind = \"retried\"\nattempt = 2\n");
    loaded.live = Some(LiveCounts::from_records(&planned, 0, &retried));
    assert!(status_text(&loaded, false).contains("ending: t1: retried\n"));
    assert!(status_text(&loaded, true).contains("\"t1\": \"retried\""));
}

#[test]
fn status_is_unchanged_with_self_healing_off_or_no_ending() {
    let mut loaded = loaded();
    let planned = planned(&loaded);
    loaded.live = Some(LiveCounts::from_records(&planned, 0, &Records::new()));
    let plain = status_text(&loaded, false);
    loaded.hosted.self_healing.enabled = false;
    loaded.live = Some(LiveCounts::from_records(
        &planned,
        0,
        &task_record("held_by = \"fixes#3\"\n"),
    ));
    assert_eq!(status_text(&loaded, false), plain);
    loaded.hosted.self_healing.enabled = true;
    loaded.live = Some(LiveCounts::from_records(&planned, 0, &task_record("")));
    assert!(!status_text(&loaded, false).contains("ending:"));
}

fn private_host_loaded() -> Loaded {
    let fixture = bongos_hosted_model::plan::fixtures::private_with_host();
    Loaded {
        enabled: true,
        run_reporting: false,
        plan: fixture.build().unwrap(),
        hosted: fixture.hosted,
        options: PresenceOptions {
            project_repository: RepoRef::parse("owner/hub"),
            ..PresenceOptions::default()
        },
        current_hash: Box::new(|_, _| None),
        live: None,
        limits: Default::default(),
        budget: Default::default(),
        now: NOW,
        alerts: None,
        held: None,
        token_section: None,
    }
}

fn requirements_of(
    loaded: Loaded,
    forge: &FakeForge,
    args: &[&str],
) -> Result<String, crate::github_words::Refusal> {
    let args: Vec<String> = args.iter().map(ToString::to_string).collect();
    answer("requirements", &args, false, || Ok(loaded), forge)
}

#[test]
fn requirements_exit_zero_when_everything_checkable_is_present() {
    let forge = crate::requirements_api_tests::healthy();
    let text = requirements_of(private_host_loaded(), &forge, &[]).unwrap();
    assert!(text.contains("Check by hand"), "{text}");
}

#[test]
fn requirements_exit_one_with_the_report_when_one_is_missing() {
    let forge = crate::requirements_api_tests::healthy();
    forge.default_secret_names(Ok(vec!["PROJECT_TOKEN".to_string()]));
    let refusal = requirements_of(private_host_loaded(), &forge, &[]).unwrap_err();
    assert_eq!(refusal.code, 1);
    assert!(refusal.report);
    assert!(
        refusal.message.contains("fail: missing"),
        "{}",
        refusal.message
    );
    assert!(
        refusal.message.contains("Check by hand"),
        "{}",
        refusal.message
    );
}

#[test]
fn requirements_exit_one_when_a_read_stays_unknown_after_the_retries() {
    let forge = crate::requirements_api_tests::healthy();
    forge.default_repo_view(Err(bongos_forge::ForgeError::Offline));
    let mut loaded = private_host_loaded();
    // One attempt: the real clock must not pause between tries in a test.
    loaded.limits = crate::requirements_api::ApiLimits {
        attempts: 1,
        timeout_seconds: 0,
    };
    let refusal = requirements_of(loaded, &forge, &[]).unwrap_err();
    assert_eq!(refusal.code, 1);
    assert!(refusal.report);
    assert!(refusal.message.contains("unknown"), "{}", refusal.message);
}

#[test]
fn requirements_json_keeps_its_keys_and_adds_by_hand() {
    let forge = crate::requirements_api_tests::healthy();
    let text = requirements_of(private_host_loaded(), &forge, &["--json"]).unwrap();
    let items: Vec<serde_json::Value> = serde_json::from_str(&text).unwrap();
    let plain: Vec<serde_json::Value> = serde_json::from_str(
        &bongos_hosted_model::requirements::render_json(&requirements_list(
            &private_host_loaded(),
            &*crate::requirements_api_tests::healthy(),
        )),
    )
    .unwrap();
    assert_eq!(items.len(), plain.len());
    for (item, old) in items.iter().zip(&plain) {
        let mut without = item.clone();
        let flag = without.as_object_mut().unwrap().remove("by_hand");
        assert!(flag.is_some_and(|flag| flag.is_boolean()), "{item}");
        let keys = |value: &serde_json::Value| -> Vec<String> {
            value.as_object().unwrap().keys().cloned().collect()
        };
        assert_eq!(keys(&without), keys(old));
        assert_eq!(without["kind"], old["kind"]);
    }
    assert!(items.iter().any(|item| item["by_hand"] == true));
    assert!(items.iter().any(|item| item["by_hand"] == false));
}

#[test]
fn requirements_hide_every_other_repository_with_a_workflow_host() {
    let forge = crate::requirements_api_tests::healthy();
    for args in [&[][..], &["--json"][..]] {
        let text = requirements_of(private_host_loaded(), &forge, args).unwrap();
        assert!(!text.contains("owner/app"), "{text}");
        assert!(!text.contains("owner/hub"), "{text}");
        assert!(text.contains("<repository"), "{text}");
        assert!(text.contains("owner/actions-host"), "{text}");
    }
}

#[test]
fn requirements_of_a_plan_without_a_hosted_kind_exit_zero() {
    let mut loaded = loaded();
    loaded.plan = Default::default();
    let forge = FakeForge::new();
    let text = requirements_of(loaded, &forge, &[]).unwrap();
    assert!(text.contains("no hosted declaration"), "{text}");
}

#[test]
fn requirements_of_a_plan_without_a_hosted_kind_still_print_the_token_section() {
    let mut loaded = loaded();
    loaded.plan = Default::default();
    loaded.token_section = Some("tokens: SHIP_TOKEN is required\n".to_string());
    let forge = FakeForge::new();
    let text = requirements_of(loaded, &forge, &[]).unwrap();
    assert!(text.contains("tokens: SHIP_TOKEN is required"), "{text}");
}

/// A loaded project whose hosted file is `caps_text` under `[caps]`, with one plan kind per name
/// in `kinds`, the job budget on and `live` hosted jobs counted by the last pass.
fn budget_loaded(caps_text: &str, kinds: &[&str], live: u32) -> Loaded {
    let mut loaded = loaded();
    loaded.hosted =
        bongos_hosted_model::HostedSettings::parse(&format!("schema = 1\n[caps]\n{caps_text}"))
            .unwrap();
    let template = loaded.plan.kinds[0].clone();
    loaded.plan.kinds = kinds
        .iter()
        .map(|name| {
            let mut kind = template.clone();
            kind.name = name.to_string();
            kind
        })
        .collect();
    loaded.budget = BudgetStatus {
        on: true,
        now: NOW,
        pass: Some(PassRecord {
            live: Some(live),
            waiting: vec![
                Waiting {
                    id: "bugs#12".into(),
                    class: "fix".into(),
                    kind: Some("implement".into()),
                    since: Some(NOW - 14 * 60 - 20),
                    reason: "cap of implement is full".into(),
                },
                Waiting {
                    id: "9f3a".into(),
                    class: "step".into(),
                    kind: None,
                    since: Some(NOW - 41 * 60),
                    reason: "6 of 8 branches started; total is full".into(),
                },
            ],
            ..PassRecord::default()
        }),
        released: vec![ReleasedRecord {
            pool: "db".into(),
            engine: "hosted-implement-2".into(),
            ticket: "7".into(),
            since: "03:10".into(),
            reason: "no live run since 03:10".into(),
            run: "no run".into(),
            at: "1".into(),
        }],
        fan_file_pending: false,
        stale_workflows: Vec::new(),
        sides: Vec::new(),
    };
    loaded
}

fn budget_doc(loaded: &Loaded) -> serde_json::Value {
    let doc: serde_json::Value = serde_json::from_str(&status_text(loaded, true)).unwrap();
    doc["budget"].clone()
}

#[test]
fn status_says_six_over_and_no_new_starts_at_forty_with_46_live() {
    let loaded = budget_loaded("hosted_jobs = 40\n", &["implement"], 46);
    let text = status_text(&loaded, false);
    assert!(
        text.contains(
            "budget: 40 hosted jobs (caps.hosted_jobs), 46 running: 6 over, no new starts\n"
        ),
        "{text}"
    );
    assert!(text.contains("caps: reserve 8 (derived), total 32 (derived), fan room 10 (derived), fan_out 16 (derived), max_branches 32 (derived), spread limit 16 (caps.fan_out)\n"), "{text}");
    let under = budget_loaded("hosted_jobs = 40\n", &["implement"], 30);
    let text = status_text(&under, false);
    assert!(text.contains("30 running: 10 left\n"), "{text}");
    assert!(!text.contains("no new starts"), "{text}");
}

#[test]
fn status_prints_each_share_with_its_form_and_number() {
    let loaded = budget_loaded(
        "hosted_jobs = 40\n[caps.kind]\nreview = { min = 2 }\ndeploy = 1\n",
        &["implement", "review", "deploy"],
        0,
    );
    let text = status_text(&loaded, false);
    assert!(text.contains("share implement: rest, 19 now\n"), "{text}");
    assert!(
        text.contains("share review: min 2 (written), 21 now\n"),
        "{text}"
    );
    assert!(text.contains("share deploy: 1 (written)\n"), "{text}");
}

#[test]
fn status_prints_each_wait_with_class_age_and_reason() {
    let loaded = budget_loaded("hosted_jobs = 40\n", &["implement"], 10);
    let text = status_text(&loaded, false);
    assert!(
        text.contains("waits: fix bugs#12 (fix, 14 min): cap of implement is full\n"),
        "{text}"
    );
    assert!(
        text.contains("waits: fan 9f3a (step, 41 min): 6 of 8 branches started; total is full\n"),
        "{text}"
    );
    assert!(
        text.contains(
            "released: hold of pool db ticket 7 (hosted-implement-2): no live run since 03:10\n"
        ),
        "{text}"
    );
}

#[test]
fn status_names_fan_wait_policy_and_the_order() {
    let loaded = budget_loaded("hosted_jobs = 40\n", &["implement"], 10);
    let text = status_text(&loaded, false);
    assert!(
        text.contains("fan wait: keep waiting after 30 minutes (fan.wait_policy)\n"),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            "order: {}\n",
            bongos_hosted_model::dispatch::fair_rule(60)
        )),
        "{text}"
    );
}

#[test]
fn status_warns_when_written_shares_and_fan_room_pass_the_total() {
    let loaded = budget_loaded(
        "hosted_jobs = 20\n[caps.kind]\nimplement = { min = 12 }\n",
        &["implement"],
        0,
    );
    let text = status_text(&loaded, false);
    assert!(
        text.contains(
            "warning: kind shares 12 and fan room 5 are above total 16; fans may wait on lanes\n"
        ),
        "{text}"
    );
}

#[test]
fn status_names_the_workflows_out_of_date() {
    let mut loaded = budget_loaded("hosted_jobs = 40\n", &["implement", "review"], 10);
    assert!(!status_text(&loaded, false).contains("workflows out of date"));
    loaded.budget.stale_workflows = vec![
        ".github/workflows/a.yml".into(),
        ".github/workflows/b.yml".into(),
    ];
    let text = status_text(&loaded, false);
    assert!(
        text.contains("workflows out of date: .github/workflows/a.yml, .github/workflows/b.yml (github: regenerate workflows)\n"),
        "{text}"
    );
    assert_eq!(
        budget_doc(&loaded)["stale_workflows"][1],
        ".github/workflows/b.yml"
    );
}

#[test]
fn status_json_carries_the_facts_of_the_text_under_budget() {
    let mut loaded = budget_loaded(
        "hosted_jobs = 40\n[caps.kind]\nreview = { min = 2 }\n",
        &["implement", "review"],
        46,
    );
    loaded.budget.fan_file_pending = true;
    let text = status_text(&loaded, false);
    let budget = budget_doc(&loaded);
    assert_eq!(budget["in_effect"], true);
    assert_eq!(budget["hosted_jobs"]["number"], 40);
    assert_eq!(budget["live"], 46);
    assert_eq!(budget["over"], 6);
    assert_eq!(budget["no_new_starts"], true);
    assert_eq!(budget["caps"]["total"]["number"], 32);
    assert_eq!(budget["caps"]["total"]["source"], "derived");
    assert_eq!(budget["caps"]["spread_limit"]["setting"], "caps.fan_out");
    assert_eq!(budget["shares"][1]["kind"], "review");
    assert_eq!(budget["shares"][1]["form"], "min 2");
    assert_eq!(budget["waits"][0]["class"], "fix");
    assert_eq!(budget["waits"][0]["minutes"], 14);
    assert_eq!(budget["waits"][1]["unit"], "fan 9f3a");
    assert_eq!(budget["fan_wait"]["setting"], "fan.wait_policy");
    assert_eq!(budget["released"][0]["ticket"], "7");
    assert_eq!(budget["fan_file"], "regeneration pending");
    assert!(text.contains("fan file: regeneration pending (github: regenerate workflows)\n"));
    let order = budget["order"].as_str().unwrap();
    assert!(text.contains(order), "{text}");
}

#[test]
fn caps_lines_show_derived_totals_under_the_budget_and_todays_numbers_without() {
    let mut loaded = budget_loaded("hosted_jobs = 40\n", &["implement"], 3);
    loaded.live = Some(LiveCounts::from_records(
        &planned(&loaded),
        loaded.plan.caps.fan_out,
        &live_records(2),
    ));
    let text = status_text(&loaded, false);
    assert!(text.contains("cap of implement: 22\n"), "{text}");
    assert!(text.contains("cap of fan_out: 16\n"), "{text}");
    assert!(text.contains("live: total 4 of 32 live\n"), "{text}");
    assert!(text.contains("live: implement: 2 of 22 live\n"), "{text}");
    let doc: serde_json::Value = serde_json::from_str(&status_text(&loaded, true)).unwrap();
    assert_eq!(doc["caps"]["total"], 32);
    assert_eq!(doc["caps"]["kind"]["implement"], 22);

    loaded.budget.on = false;
    let text = status_text(&loaded, false);
    assert!(
        text.contains(&format!(
            "caps: account_jobs {}, reserve_jobs {}, total {}\n",
            loaded.hosted.caps.account_jobs,
            loaded.hosted.caps.reserve_jobs,
            loaded.hosted.caps.total
        )),
        "{text}"
    );
    assert!(
        text.contains(&format!(
            "live: total 4 of {} live\n",
            loaded.hosted.caps.total
        )),
        "{text}"
    );
}

#[test]
fn status_says_the_budget_is_not_in_effect_with_the_flag_off() {
    let mut loaded = budget_loaded("hosted_jobs = 40\n", &["implement"], 46);
    loaded.budget.on = false;
    let text = status_text(&loaded, false);
    assert!(
        text.contains("budget: not in effect: github_lanes.job_budget is off\n"),
        "{text}"
    );
    assert!(!text.contains("no new starts"), "{text}");
    assert!(!text.contains("share implement"), "{text}");
    let budget = budget_doc(&loaded);
    assert_eq!(budget["in_effect"], false);
    assert_eq!(budget["reason"], "github_lanes.job_budget is off");
}

#[test]
fn a_job_above_a_lowered_cap_is_counted_in_the_live_counts() {
    let mut records = Records::new();
    records.insert(lane_key("implement", 1).unwrap(), stored("task = \"a\"\n"));
    records.insert(lane_key("implement", 6).unwrap(), stored("task = \"b\"\n"));
    records.insert(
        bongos_project_repo_model::authority::RecordKey::Task("b".to_string()),
        stored("lane = \"implement-1\"\nengine = \"hosted-implement-6\"\n"),
    );
    let counts = LiveCounts::from_records(&[("implement".to_string(), 2)], 0, &records);
    assert_eq!(counts.kinds[0].cap, 2);
    assert_eq!(counts.kinds[0].live, 2);
    let keys = status_keys(
        &[("implement".to_string(), 2)],
        &BTreeMap::from([("implement".to_string(), 6)]),
    );
    assert!(keys.contains(&lane_key("implement", 6).unwrap()));
    assert!(
        !status_keys(&[("implement".to_string(), 2)], &BTreeMap::new())
            .contains(&lane_key("implement", 6).unwrap())
    );
}

mod alerts {
    use super::{NOW, loaded};
    use crate::github_words::{AlertsView, Loaded, status_text};
    use bongos_hosted_model::Alerts;
    use bongos_hosted_model::alerts::{
        AlertsRecord, OpenIssue, SyncFacts, SyncOutcome, TokenCheck, Visibility,
    };

    const REPO: &str = "owner/alerts";

    fn issue(number: u64, task: &str) -> OpenIssue {
        OpenIssue {
            key: format!("needs-you/{task}"),
            number,
            url: format!("https://github.com/{REPO}/issues/{number}"),
            title: format!("Needs you: task {task}"),
            clear: format!("bongos github release {task}"),
            opened_at: NOW - 3 * 3600 - 120,
            ..OpenIssue::default()
        }
    }

    fn record(outcome: SyncOutcome, reason: &str, open: Vec<OpenIssue>) -> AlertsRecord {
        let at = match outcome {
            SyncOutcome::Unreachable => NOW - 20 * 60,
            _ => NOW - 5 * 60,
        };
        AlertsRecord {
            repository: REPO.to_string(),
            sync: SyncFacts {
                at,
                outcome,
                reason: reason.to_string(),
                ..SyncFacts::default()
            },
            open,
            ..AlertsRecord::default()
        }
    }

    fn with(record: Option<AlertsRecord>) -> Loaded {
        let mut loaded = loaded();
        loaded.hosted.alerts = Alerts::on_for_tests(REPO);
        loaded.alerts = AlertsView::build(&loaded.hosted.alerts, record.as_ref());
        loaded
    }

    fn json_of(loaded: &Loaded) -> serde_json::Value {
        serde_json::from_str(&status_text(loaded, true)).unwrap()
    }

    #[test]
    fn off_without_an_issue_repository() {
        let loaded = loaded();
        let text = status_text(&loaded, false);
        assert!(text.ends_with("alerts: off\n"), "{text}");
        assert!(text.contains("limits: provider job"), "{text}");
        assert_eq!(json_of(&loaded)["alerts"]["state"], "off");
        assert!(json_of(&loaded)["alerts"]["repository"].is_null());
    }

    #[test]
    fn not_synced_yet_without_a_record() {
        let loaded = with(None);
        assert!(status_text(&loaded, false).ends_with("alerts: not synced yet\n"));
        let json = json_of(&loaded);
        assert_eq!(json["alerts"]["state"], "not_synced");
        assert_eq!(json["alerts"]["repository"], REPO);
        assert_eq!(json["alerts"]["open"], serde_json::json!([]));
    }

    #[test]
    fn a_record_for_another_repository_is_ignored() {
        let mut other = record(SyncOutcome::Ok, "", vec![issue(1, "t-1")]);
        other.repository = "owner/elsewhere".to_string();
        let loaded = with(Some(other.clone()));
        assert!(status_text(&loaded, false).ends_with("alerts: not synced yet\n"));
        // Even a view built by hand with the wrong record is not shown.
        let mut loaded = with(None);
        loaded.alerts = Some(AlertsView {
            repository: REPO.to_string(),
            record: Some(other),
        });
        assert!(status_text(&loaded, false).ends_with("alerts: not synced yet\n"));
        assert_eq!(json_of(&loaded)["alerts"]["state"], "not_synced");
    }

    #[test]
    fn none_open() {
        let loaded = with(Some(record(SyncOutcome::Ok, "", Vec::new())));
        let text = status_text(&loaded, false);
        assert!(
            text.ends_with("alerts: none open (owner/alerts, synced 5 min ago)\n"),
            "{text}"
        );
        let json = json_of(&loaded);
        assert_eq!(json["alerts"]["state"], "ok");
        assert_eq!(json["alerts"]["synced_at"], NOW - 300);
        assert_eq!(json["alerts"]["open"], serde_json::json!([]));
        assert!(json["alerts"]["warning"].is_null());
    }

    #[test]
    fn two_open_with_age_link_and_command() {
        let loaded = with(Some(record(
            SyncOutcome::Ok,
            "",
            vec![issue(41, "t-12"), issue(42, "t-13")],
        )));
        let text = status_text(&loaded, false);
        let tail = "alerts: 2 open (owner/alerts, synced 5 min ago)\n\
            alert: Needs you: task t-12, open 3 h, https://github.com/owner/alerts/issues/41, clear: bongos github release t-12\n\
            alert: Needs you: task t-13, open 3 h, https://github.com/owner/alerts/issues/42, clear: bongos github release t-13\n";
        assert!(text.ends_with(tail), "{text}");
        let json = json_of(&loaded);
        let open = json["alerts"]["open"].as_array().unwrap();
        assert_eq!(open.len(), 2);
        assert_eq!(open[0]["title"], "Needs you: task t-12");
        assert_eq!(open[0]["url"], "https://github.com/owner/alerts/issues/41");
        assert_eq!(open[0]["clear"], "bongos github release t-12");
        assert_eq!(open[0]["age_seconds"], 3 * 3600 + 120);
    }

    #[test]
    fn unreachable_lists_the_last_known_alerts() {
        let loaded = with(Some(record(
            SyncOutcome::Unreachable,
            "offline",
            vec![issue(41, "t-12")],
        )));
        let text = status_text(&loaded, false);
        let tail = "alerts: unreachable (owner/alerts, since 20 min ago): offline\n\
            alert: Needs you: task t-12, open 3 h, https://github.com/owner/alerts/issues/41, clear: bongos github release t-12\n";
        assert!(text.ends_with(tail), "{text}");
        let json = json_of(&loaded);
        assert_eq!(json["alerts"]["state"], "unreachable");
        assert_eq!(json["alerts"]["token"], "offline");
        assert_eq!(json["alerts"]["open"].as_array().unwrap().len(), 1);
    }

    #[test]
    fn refused_names_the_token_reason() {
        let reason = "token broader than issues: contents write on <repository 1>";
        let mut refused = record(SyncOutcome::Refused, "refused", vec![issue(41, "t-12")]);
        refused.token = TokenCheck {
            checked_at: NOW,
            ok: false,
            reason: reason.to_string(),
            probed: String::new(),
        };
        let loaded = with(Some(refused));
        let text = status_text(&loaded, false);
        assert!(
            text.ends_with(&format!("alerts: refused (owner/alerts): {reason}\n")),
            "{text}"
        );
        let json = json_of(&loaded);
        assert_eq!(json["alerts"]["state"], "refused");
        assert_eq!(json["alerts"]["token"], reason);
    }

    #[test]
    fn the_warning_needs_a_public_alert_repository_and_a_private_project() {
        let warning = "alerts: warning: owner/alerts is public and the project repository is private; issues show task names\n";
        for (alert_public, project_private) in
            [(true, true), (true, false), (false, true), (false, false)]
        {
            let mut synced = record(SyncOutcome::Ok, "", Vec::new());
            synced.visibility = Visibility {
                checked_at: NOW,
                alert_public,
                project_private,
            };
            let loaded = with(Some(synced));
            let text = status_text(&loaded, false);
            let json = json_of(&loaded);
            if alert_public && project_private {
                assert!(text.ends_with(warning), "{text}");
                assert!(json["alerts"]["warning"].is_string());
            } else {
                assert!(!text.contains("warning"), "{text}");
                assert!(json["alerts"]["warning"].is_null());
            }
        }
    }

    #[test]
    fn ages_come_from_the_loaded_clock() {
        let mut loaded = with(Some(record(SyncOutcome::Ok, "", Vec::new())));
        loaded.now = NOW + 55 * 60;
        let text = status_text(&loaded, false);
        assert!(text.contains("synced 60 min ago"), "{text}");
    }
}

const FIX_WAIT: &str = "fixes#3 waits: waits for task group Invoice export (area billing)";

fn loaded_with_fix_waits(waits: &[&str]) -> Loaded {
    let mut loaded = loaded();
    loaded.budget.pass = Some(PassRecord {
        fix_waits: waits.iter().map(ToString::to_string).collect(),
        ..PassRecord::default()
    });
    loaded
}

#[test]
fn status_names_a_waiting_fix_with_its_group_and_path_and_the_json_mirrors_it() {
    let loaded = loaded_with_fix_waits(&[FIX_WAIT]);
    let text = status_text(&loaded, false);
    assert!(text.contains(&format!("fix {FIX_WAIT}\n")), "{text}");
    let doc: serde_json::Value = serde_json::from_str(&status_text(&loaded, true)).unwrap();
    assert_eq!(doc["fix_waits"], serde_json::json!([FIX_WAIT]));
}

#[test]
fn status_has_no_fix_waits_field_or_line_when_nothing_waits() {
    for loaded in [loaded(), loaded_with_fix_waits(&[])] {
        let text = status_text(&loaded, false);
        assert!(!text.contains("\nfix "), "{text}");
        let doc: serde_json::Value = serde_json::from_str(&status_text(&loaded, true)).unwrap();
        assert!(doc.get("fix_waits").is_none(), "{doc}");
    }
}

#[test]
fn status_names_a_held_kind_with_its_reason_and_the_json_mirrors_it() {
    use bongos_hosted_model::dispatch::{KindHold, KindHoldReason};
    let hold = KindHold {
        kind: "build".to_string(),
        failed: 3,
        reason: KindHoldReason::FailedBeforeClaim,
        newest_failed_age_minutes: 10,
        probe: false,
    };
    let mut loaded = loaded();
    loaded.budget.pass = Some(PassRecord {
        kind_holds: vec![hold.clone()],
        ..PassRecord::default()
    });
    let text = status_text(&loaded, false);
    assert!(text.contains(&format!("held: {}\n", hold.text())), "{text}");
    assert!(text.contains("kind build is held"), "{text}");
    let doc: serde_json::Value = serde_json::from_str(&status_text(&loaded, true)).unwrap();
    assert_eq!(doc["kind_holds"][0]["kind"], "build");
    assert_eq!(doc["kind_holds"][0]["reason"], "failed_before_claim");
    assert_eq!(doc["kind_holds"][0]["failed"], 3);
    // Nothing held: no line and no field.
    let plain = loaded_with_fix_waits(&[]);
    assert!(!status_text(&plain, false).contains("held: kind"));
    let doc: serde_json::Value = serde_json::from_str(&status_text(&plain, true)).unwrap();
    assert!(doc.get("kind_holds").is_none(), "{doc}");
}

#[test]
fn status_lists_a_waiting_side_index() {
    // Two items dispatched and the side node `perf` still waiting for a hosted job.
    let mut request = fan_request(2, 0);
    request.sides = vec!["perf".to_string()];
    request.indexes.push(IndexState::Requested);
    let id = request.id();
    let mut records = Records::new();
    records.insert(request_record(&id), stored(&request.to_toml_string()));
    let mut loaded = loaded();
    loaded.budget = BudgetStatus::read(false, NOW, &records, false, Vec::new());

    let text = status_text(&loaded, false);
    assert!(
        text.contains(&format!("waits: fan {id} side perf (index 2): requested\n")),
        "{text}"
    );
    let doc: serde_json::Value = serde_json::from_str(&status_text(&loaded, true)).unwrap();
    assert_eq!(
        doc["side_waits"],
        json!([{ "request": id, "index": 2, "node": "perf", "state": "requested" }])
    );

    // A request with no sides lists none, and once the side is dispatched it no longer waits.
    let plain = fan_request(2, 1);
    let mut records = Records::new();
    records.insert(request_record(&plain.id()), stored(&plain.to_toml_string()));
    loaded.budget = BudgetStatus::read(false, NOW, &records, false, Vec::new());
    assert!(!status_text(&loaded, false).contains("waits: fan"));
    request.indexes[2] = IndexState::Dispatched(2);
    let mut records = Records::new();
    records.insert(request_record(&id), stored(&request.to_toml_string()));
    loaded.budget = BudgetStatus::read(false, NOW, &records, false, Vec::new());
    assert!(!status_text(&loaded, false).contains("waits: fan"));
}

mod held_and_pause {
    use bongos_hosted_model::acted::{ActedBy, Actor};
    use bongos_pools_model::ItemState;
    use bongos_project_repo_model::authority::RecordKey;

    use super::{Loaded, NOW, loaded, status_text};
    use crate::alert_needs::{FixItem, HeldView};
    use crate::dispatch::{PAUSE_CLEARED_RECORD, PAUSE_RECORD, Records, Stored};

    fn put(records: &mut Records, key: RecordKey, body: &str) {
        records.insert(
            key,
            Stored {
                version: "v1".to_string(),
                body: body.to_string(),
            },
        );
    }

    fn halted(records: &mut Records, task: &str, held_by: Option<&str>) {
        let held = held_by
            .map(|item| format!("held_by = \"{item}\"\n"))
            .unwrap_or_default();
        put(
            records,
            RecordKey::Task(task.to_string()),
            &format!(
                "state = \"halted\"\n\n[note]\nattempts = 3\nclass = \"runner-lost\"\ntree = \"abc\"\ncancels = 0\n{held}"
            ),
        );
    }

    fn person(at: u64, reason: &str) -> ActedBy {
        ActedBy {
            actor: Actor::Person {
                name: "kyle".to_string(),
            },
            at,
            reason: reason.to_string(),
        }
    }

    fn fix_item() -> FixItem {
        FixItem {
            retry: None,
            parked: false,
            name: "fixes#1".to_string(),
            state: ItemState::Open,
            depth: 1,
            person: true,
            before_tasks: vec!["b".to_string()],
            reason: "attempts reached".to_string(),
            stop_reason: String::new(),
            stops: 1,
            run: None,
            run_name: None,
            claimed_at: None,
            subject: None,
        }
    }

    fn with_held(records: &Records) -> Loaded {
        let mut loaded = loaded();
        loaded.hosted.timing.max_pause_minutes = 30;
        loaded.held = Some(HeldView::from_records(records, Some(&[fix_item()])));
        loaded
    }

    fn pause_body(until: u64, since: Option<u64>, reason: Option<&str>) -> String {
        let mut table = toml::Table::new();
        table.insert("until".to_string(), toml::Value::Integer(until as i64));
        if let Some(since) = since {
            table.insert("since".to_string(), toml::Value::Integer(since as i64));
        }
        if let Some(reason) = reason {
            table.insert("reason".to_string(), reason.to_string().into());
        }
        toml::to_string(&table).unwrap()
    }

    fn pause_records(until: u64, since: Option<u64>, reason: Option<&str>) -> Records {
        let mut records = Records::new();
        put(
            &mut records,
            RecordKey::Hosted(PAUSE_RECORD.to_string()),
            &pause_body(until, since, reason),
        );
        records
    }

    fn json_of(loaded: &Loaded) -> serde_json::Value {
        serde_json::from_str(&status_text(loaded, true)).unwrap()
    }

    #[test]
    fn a_releasable_and_a_fix_held_task_each_get_a_held_line() {
        let mut records = Records::new();
        halted(&mut records, "a", None);
        halted(&mut records, "b", Some("fixes#1"));
        let text = status_text(&with_held(&records), false);
        assert!(
            text.contains(
                "held\n    a: class runner-lost, attempts 3, reason: no reason recorded, may be released\n    b: class runner-lost, attempts 3, reason: attempts reached, held by fix fixes#1\n"
            ),
            "{text}"
        );
    }

    #[test]
    fn a_released_task_shows_its_actor_in_the_released_list() {
        let mut records = Records::new();
        let mut table = toml::Table::new();
        table.insert(
            "released".to_string(),
            toml::Value::try_from(person(NOW - 3600, "runner was lost")).unwrap(),
        );
        put(
            &mut records,
            RecordKey::Task("c".to_string()),
            &toml::to_string(&table).unwrap(),
        );
        let text = status_text(&with_held(&records), false);
        assert!(
            text.contains("held\n    no task is kept halted\nreleased\n"),
            "{text}"
        );
        assert!(
            text.contains("    c released by kyle at 2027-01-15 07:00 UTC (runner was lost)\n"),
            "{text}"
        );
    }

    #[test]
    fn a_pause_shows_its_end_age_limit_and_reason() {
        let records = pause_records(NOW + 12 * 60, Some(NOW - 10 * 60), Some("usage limit"));
        let text = status_text(&with_held(&records), false);
        assert!(
            text.contains(
                "pause\n    ends 2027-01-15 08:12 UTC, 12 minutes left\n    age 10 minutes since it was set, within the limit of 30 minutes\n    reason: usage limit\n"
            ),
            "{text}"
        );
    }

    #[test]
    fn a_pause_without_a_reason_says_none_was_recorded() {
        let records = pause_records(NOW + 12 * 60, Some(NOW - 10 * 60), None);
        let text = status_text(&with_held(&records), false);
        assert!(text.ends_with("    reason: no reason recorded\n"), "{text}");
    }

    #[test]
    fn a_pause_older_than_the_limit_says_it_is_past_it() {
        let records = pause_records(NOW + 12 * 60, Some(NOW - 45 * 60), Some("usage limit"));
        let text = status_text(&with_held(&records), false);
        assert!(
            text.contains("    age 45 minutes since it was set, past the limit of 30 minutes\n"),
            "{text}"
        );
    }

    #[test]
    fn no_pause_shows_the_last_cleared_one() {
        let mut records = Records::new();
        let cleared = format!(
            "until = {}\nreason = \"usage limit\"\n\n{}",
            NOW - 60,
            toml::to_string(&toml::Table::from_iter([(
                "cleared_by".to_string(),
                toml::Value::try_from(person(NOW - 120, "limit lifted")).unwrap()
            )]))
            .unwrap()
        );
        put(
            &mut records,
            RecordKey::Hosted(PAUSE_CLEARED_RECORD.to_string()),
            &cleared,
        );
        let text = status_text(&with_held(&records), false);
        assert!(
            text.ends_with(
                "pause\n    no pause recorded\n    last cleared: the pause until 2027-01-15 07:59 UTC (usage limit), cleared by kyle at 2027-01-15 07:58 UTC (limit lifted)\n"
            ),
            "{text}"
        );
    }

    #[test]
    fn json_keeps_every_old_key_and_appends_the_four() {
        let mut records = pause_records(NOW + 12 * 60, Some(NOW - 45 * 60), Some("usage limit"));
        halted(&mut records, "a", None);
        let mut plain = loaded();
        plain.hosted.timing.max_pause_minutes = 30;
        let old = json_of(&plain);
        let new = json_of(&with_held(&records));
        let old = old.as_object().unwrap();
        let new = new.as_object().unwrap();
        for (key, value) in old {
            assert_eq!(new.get(key), Some(value), "{key}");
        }
        let added: Vec<&str> = new
            .keys()
            .filter(|key| !old.contains_key(*key))
            .map(String::as_str)
            .collect();
        assert_eq!(added, ["held", "released", "pause", "pause_cleared"]);
        assert_eq!(new["held"][0]["task"], "a");
        assert_eq!(new["held"][0]["may_release"], true);
        assert_eq!(new["pause"]["minutes_left"], 12);
        assert_eq!(new["pause"]["past_limit"], true);
        assert!(new["pause_cleared"].is_null());
        assert_eq!(new["released"], serde_json::json!([]));
    }
}

/// What `answer` says for every name of the word, with one unknown argument (which the two read
/// verbs refuse and the rest never look at): the exit code and the text, as they are today.
#[test]
fn every_github_verb_name_gets_its_pinned_refusal() {
    let forge = FakeForge::new();
    let pinned: [(&str, i32, &str); 26] = [
        (
            "requirements",
            2,
            "github requirements: unknown argument --nope",
        ),
        ("status", 2, "github status: unknown argument --nope"),
        (
            "dispatch",
            1,
            "github dispatch runs as bongos-headless github dispatch --project <checkout> [--report]",
        ),
        (
            "job",
            1,
            "github job runs as bongos-headless github job --project <checkout> --kind <kind>",
        ),
        (
            "finish",
            1,
            "github finish runs as bongos-headless github finish --project <checkout> [--kind <kind>] [--class <class>]",
        ),
        (
            "prepare",
            1,
            "github prepare runs inside the project's engine host; start one with lanes start --project <checkout>",
        ),
        (
            "verify-job",
            1,
            "github verify-job runs as bongos-headless github verify-job --project <checkout> --nonce <nonce>",
        ),
        (
            "branch",
            1,
            "github branch runs as bongos-headless github branch --project <checkout> --request <id> --round <round> --index <index>",
        ),
        (
            "cache-key",
            1,
            "github cache-key runs as bongos-headless github cache-key --project <checkout> --profile <profile>",
        ),
        (
            "warm",
            1,
            "github warm runs as bongos-headless github warm --project <checkout> --profile <profile> --phase checkout|install|build",
        ),
        (
            "cache-budget",
            1,
            "github cache-budget runs as bongos-headless github cache-budget --project <checkout> --profile <profile>",
        ),
        (
            "cache-prune",
            1,
            "github cache-prune runs as bongos-headless github cache-prune --project <checkout> --profile <profile>",
        ),
        (
            "cache-place",
            1,
            "github cache-place runs as bongos-headless github cache-place --project <checkout> --profile <profile> --index <n>",
        ),
        (
            "cache-fit",
            1,
            "github cache-fit runs as bongos-headless github cache-fit --project <checkout> --profile <profile> --index <n>",
        ),
        (
            "release",
            1,
            "github release runs inside the project's engine host; start one with lanes start --project <checkout>",
        ),
        (
            "clear-pause",
            1,
            "github clear-pause runs inside the project's engine host; start one with lanes start --project <checkout>",
        ),
        (
            "evidence",
            2,
            "github evidence is not a verb; try requirements, status, dispatch, job, finish, prepare, verify-job, branch, cache-key, warm, cache-budget, cache-prune, cache-place, cache-fit, release, clear-pause",
        ),
        (
            "give-back",
            1,
            "github give-back runs inside the project's engine host; start one with lanes start --project <checkout>",
        ),
        (
            "preflight",
            1,
            "github preflight runs inside the project's engine host; start one with lanes start --project <checkout>",
        ),
        (
            "progress",
            1,
            "github progress runs inside the project's engine host; start one with lanes start --project <checkout>",
        ),
        (
            "evidence-write",
            1,
            "github evidence-write runs inside the project's engine host; start one with lanes start --project <checkout>",
        ),
        (
            "healing",
            2,
            "github healing is not a verb; try requirements, status, dispatch, job, finish, prepare, verify-job, branch, cache-key, warm, cache-budget, cache-prune, cache-place, cache-fit, release, clear-pause",
        ),
        (
            "cancel-check",
            1,
            "github cancel-check runs inside the project's engine host; start one with lanes start --project <checkout>",
        ),
        (
            "run-live",
            2,
            "github run-live is not a verb; try requirements, status, dispatch, job, finish, prepare, verify-job, branch, cache-key, warm, cache-budget, cache-prune, cache-place, cache-fit, release, clear-pause",
        ),
        (
            "firing",
            1,
            "github firing runs inside the project's engine host; start one with lanes start --project <checkout>",
        ),
        (
            "planned-pick",
            1,
            "github planned-pick runs inside the project's engine host; start one with lanes start --project <checkout>",
        ),
    ];
    let names: Vec<&str> = bongos_hosted_model::github_request::GithubVerb::NAMES
        .iter()
        .map(|verb| verb.as_str())
        .collect();
    let pinned_names: Vec<&str> = pinned.iter().map(|row| row.0).collect();
    assert_eq!(names, pinned_names);
    for (verb, code, message) in pinned {
        let refusal = answer(
            verb,
            &["--nope".to_string()],
            false,
            || Ok(loaded()),
            forge.as_ref(),
        )
        .unwrap_err();
        assert_eq!(refusal.code, code, "{verb}");
        assert_eq!(refusal.message, message, "{verb}");
        assert!(!refusal.report, "{verb}");
    }
}

#[test]
fn an_unknown_verb_lists_the_verbs_of_the_word() {
    let forge = FakeForge::new();
    let refusal = answer("bogus", &no_args(), false, || Ok(loaded()), forge.as_ref()).unwrap_err();
    assert_eq!(refusal.code, 2);
    assert_eq!(
        refusal.message,
        "github bogus is not a verb; try requirements, status, dispatch, job, finish, prepare, verify-job, branch, cache-key, warm, cache-budget, cache-prune, cache-place, cache-fit, release, clear-pause"
    );
}
