use super::*;

const EXAMPLE: &str = r#"schema = 1
workflow_host = "app"
release_source = "https://example.com/owner/repo/releases"
trigger_kind = "implement"

[switches]
dispatch = true
health_actions = true
two_lanes = false
stacking = true
cancel = true

[caps]
account_jobs = 20
reserve_jobs = 4
total = 16
kind = { implement = 8, finish = 2 }

[tokens]
project = "PROJECT_TOKEN"
project_repository = "PROJECT_REPOSITORY"
actions = "job"
wake = "WAKE_TOKEN"
agent = "AGENT_TOKEN"

[timing]
timer_minutes = 10
provider_job_limit_minutes = 360
job_minutes = 330
stop_new_work_minutes = 210
push_interval_minutes = 15
progress_seconds = 300
unknown_run_grace_minutes = 60
start_grace_minutes = 10
queued_grace_minutes = 30
idle_exit_seconds = 120
max_pause_minutes = 360
max_attempts = 3
max_limit_ends = 6
unit_minutes = 0
"#;

fn errors(text: &str) -> Vec<Diagnostic> {
    HostedSettings::parse(text).expect_err("the text should be refused")
}

fn assert_error_at(text: &str, line: usize, needle: &str) {
    let found = errors(text);
    assert!(
        found
            .iter()
            .any(|d| d.line == line && d.message.contains(needle)),
        "no error at line {line} containing {needle:?} in {found:?}"
    );
}

#[test]
fn hosted_the_example_parses_to_the_expected_value() {
    let parsed = HostedSettings::parse(EXAMPLE).unwrap();
    let expected = HostedSettings {
        schema: 1,
        workflow_host: Some("app".into()),
        release_source: Some("https://example.com/owner/repo/releases".into()),
        trigger_kind: Some("implement".into()),
        switches: Switches {
            dispatch: true,
            health_actions: true,
            two_lanes: false,
            stacking: true,
            cancel: true,
        },
        caps: Caps {
            account_jobs: 20,
            reserve_jobs: 4,
            total: 16,
            fan_out: 8,
            kinds: BTreeMap::from([("implement".to_string(), 8), ("finish".to_string(), 2)]),
            shares: BTreeMap::from([
                ("implement".to_string(), KindShare::Fixed(8)),
                ("finish".to_string(), KindShare::Fixed(2)),
            ]),
            ..Caps::default()
        },
        tokens: Tokens {
            project: Some("PROJECT_TOKEN".into()),
            project_repository: Some("PROJECT_REPOSITORY".into()),
            actions: Some("job".into()),
            wake: Some("WAKE_TOKEN".into()),
            agent: Some("AGENT_TOKEN".into()),
        },
        timing: Timing::default(),
        fan: FanSettings::default(),
        self_healing: SelfHealing::default(),
        approvals: Approvals::default(),
        cache: CacheSettings::default(),
        alerts: Alerts::default(),
        lines: KeyLines::default(),
    };
    assert_eq!(parsed, expected);
    assert!(parsed.tokens.actions_uses_job_token());
    assert_eq!(parsed.caps.kind_cap("implement"), 8);
    assert_eq!(parsed.caps.kind_cap("finish"), 2);
    assert_eq!(parsed.caps.kind_cap("anything"), 1);
    assert!(parsed.validate().is_empty());
}

#[test]
fn hosted_budget_keys_absent_keep_today_s_values() {
    let parsed = HostedSettings::parse("schema = 1\n").unwrap();
    assert_eq!(parsed.caps.hosted_jobs, None);
    assert_eq!(parsed.caps.fan_room, None);
    assert_eq!(parsed.caps.aging_minutes, 60);
    assert!(parsed.caps.shares.is_empty());
    assert_eq!(parsed.fan.wait_policy, WaitPolicy::Wait);
    assert!(!parsed.fan.allow_local);
    assert!(!parsed.written("caps.hosted_jobs"));
}

#[test]
fn hosted_each_form_of_kind_parses() {
    let text = "schema = 1\n[caps]\nhosted_jobs = 10\nfan_room = 2\naging_minutes = 5\n[caps.kind]\na = 3\nb = { min = 2 }\nc = \"rest\"\n";
    let parsed = HostedSettings::parse(text).unwrap();
    assert_eq!(parsed.caps.shares["a"], KindShare::Fixed(3));
    assert_eq!(parsed.caps.shares["b"], KindShare::Min(2));
    assert_eq!(parsed.caps.shares["c"], KindShare::Rest);
    assert_eq!(parsed.caps.kind_cap("a"), 3);
    assert_eq!(parsed.caps.kind_cap("b"), 2);
    assert_eq!(parsed.caps.kind_cap("c"), 1);
    assert_eq!(parsed.caps.hosted_jobs, Some(10));
    assert_eq!(parsed.caps.fan_room, Some(2));
    assert_eq!(parsed.caps.aging_minutes, 5);
    assert!(parsed.written("caps.hosted_jobs"));
    assert!(parsed.written("caps.kind.b"));
    assert!(!parsed.written("caps.fan_room_x"));
}

#[test]
fn hosted_bad_budget_values_are_refused_at_their_line() {
    assert_error_at(
        "schema = 1\n[caps.kind]\nb = { min = 0 }\n",
        3,
        "at least 1",
    );
    assert_error_at("schema = 1\n[caps.kind]\nb = \"half\"\n", 3, "\"half\"");
    assert_error_at("schema = 1\n[caps]\nhosted_jobs = 0\n", 3, "hosted_jobs");
    assert_error_at(
        "schema = 1\n[fan]\nwait_policy = \"sometimes\"\n",
        3,
        "wait_policy",
    );
}

#[test]
fn hosted_local_wait_policy_needs_allow_local() {
    assert_error_at(
        "schema = 1\n[fan]\nwait_policy = \"local\"\n",
        3,
        "allow_local",
    );
    let ok = "schema = 1\n[fan]\nwait_policy = \"local\"\nallow_local = true\n";
    assert_eq!(
        HostedSettings::parse(ok).unwrap().fan.wait_policy,
        WaitPolicy::Local
    );
}

#[test]
fn hosted_jobs_above_a_written_account_jobs_is_refused() {
    let over = "schema = 1\n[caps]\naccount_jobs = 40\nreserve_jobs = 0\nhosted_jobs = 60\n";
    assert_error_at(over, 5, "hosted_jobs (60) is above account_jobs (40)");
    let unwritten = "schema = 1\n[caps]\nhosted_jobs = 60\n";
    assert!(HostedSettings::parse(unwritten).is_ok());
}

#[test]
fn hosted_an_empty_file_with_the_schema_has_the_defaults_and_no_names() {
    let parsed = HostedSettings::parse("schema = 1\n").unwrap();
    assert_eq!(parsed, HostedSettings::default());
    assert_eq!(parsed.switches, Switches::default());
    assert_eq!(parsed.timing.job_minutes, 330);
    assert_eq!(parsed.caps.account_jobs, 20);
    assert_eq!(parsed.workflow_host, None);
    assert_eq!(parsed.release_source, None);
    assert_eq!(parsed.tokens, Tokens::default());
}

#[test]
fn hosted_absent_switches_are_all_false() {
    let parsed = HostedSettings::parse("schema = 1\n[caps]\ntotal = 2\n").unwrap();
    assert_eq!(
        parsed.switches,
        Switches {
            dispatch: false,
            health_actions: false,
            two_lanes: false,
            stacking: false,
            cancel: false,
        }
    );
}

#[test]
fn hosted_unknown_keys_name_their_line_at_every_level() {
    assert_error_at("schema = 1\nbogus = 1\n", 2, "unknown key \"bogus\"");
    assert_error_at(
        "schema = 1\n\n[switches]\ndispatch = true\nbogus = true\n",
        5,
        "[switches]",
    );
    assert_error_at("schema = 1\n[caps]\ntotal = 4\nbogus = 1\n", 4, "[caps]");
    assert_error_at("schema = 1\n[tokens]\n\nbogus = \"X\"\n", 4, "[tokens]");
    assert_error_at("schema = 1\n[timing]\nbogus = 1\n", 3, "[timing]");
}

#[test]
fn hosted_wrong_types_name_their_line() {
    assert_error_at("schema = \"1\"\n", 1, "wrong type");
    assert_error_at("schema = 1\nworkflow_host = 4\n", 2, "must be a string");
    assert_error_at(
        "schema = 1\n[switches]\n\ncancel = \"yes\"\n",
        4,
        "true or false",
    );
    assert_error_at("schema = 1\n[caps]\ntotal = \"x\"\n", 3, "whole number");
    assert_error_at(
        "schema = 1\n[caps]\nkind = { implement = \"x\" }\n",
        3,
        "whole number",
    );
    assert_error_at("schema = 1\n[tokens]\nwake = true\n", 3, "string");
    assert_error_at(
        "schema = 1\n[timing]\n\ntimer_minutes = 1.5\n",
        4,
        "whole number",
    );
    assert_error_at("schema = 1\ntiming = 3\n", 2, "must be a table");
}

#[test]
fn hosted_max_failed_starts_defaults_to_3_parses_and_must_be_at_least_1() {
    assert_eq!(Timing::default().max_failed_starts, 3);
    let parsed = HostedSettings::parse("schema = 1\n[timing]\nmax_failed_starts = 5\n").unwrap();
    assert_eq!(parsed.timing.max_failed_starts, 5);
    assert_error_at(
        "schema = 1\n[timing]\nmax_failed_starts = 0\n",
        3,
        "at least 1",
    );
}

#[test]
fn hosted_out_of_range_numbers_name_their_line() {
    assert_error_at("schema = 1\n[timing]\ntimer_minutes = 0\n", 3, "at least 1");
    assert_error_at("schema = 1\n[timing]\n\njob_minutes = 0\n", 4, "at least 1");
    assert_error_at("schema = 1\n[timing]\nmax_attempts = 0\n", 3, "at least 1");
    assert_error_at(
        "schema = 1\n[timing]\npush_interval_minutes = 0\n",
        3,
        "at least 1",
    );
    assert_error_at(
        "schema = 1\n[timing]\n\nprogress_seconds = 0\n",
        4,
        "at least 1",
    );
    assert_error_at(
        "schema = 1\n[timing]\nprogress_seconds = -5\n",
        3,
        "out of range",
    );
    assert_error_at(
        "schema = 1\n[timing]\nmax_attempts = 99999999999\n",
        3,
        "out of range",
    );
    assert_error_at("schema = 1\n[caps]\ntotal = 0\n", 3, "at least 1");
    assert_error_at(
        "schema = 1\n[caps]\nkind = { implement = -1 }\n",
        3,
        "out of range",
    );
}

#[test]
fn hosted_an_empty_name_is_refused() {
    assert_error_at("schema = 1\n[tokens]\nagent = \"\"\n", 3, "empty");
}

#[test]
fn hosted_verify_minutes_defaults_to_60_and_parses() {
    assert_eq!(HostedSettings::default().timing.verify_minutes, 60);
    let parsed = HostedSettings::parse("schema = 1\n[timing]\nverify_minutes = 90\n").unwrap();
    assert_eq!(parsed.timing.verify_minutes, 90);
}

#[test]
fn hosted_no_reset_pause_minutes_defaults_to_30_and_parses() {
    assert_eq!(HostedSettings::default().timing.no_reset_pause_minutes, 30);
    let parsed =
        HostedSettings::parse("schema = 1\n[timing]\nno_reset_pause_minutes = 45\n").unwrap();
    assert_eq!(parsed.timing.no_reset_pause_minutes, 45);
}

#[test]
fn hosted_no_reset_pause_minutes_zero_is_refused() {
    assert_error_at(
        "schema = 1\n[timing]\nno_reset_pause_minutes = 0\n",
        3,
        "no_reset_pause_minutes is out of range: it must be at least 1",
    );
}

#[test]
fn hosted_no_reset_pause_minutes_above_the_max_pause_is_kept_for_the_give_back_to_clamp() {
    // A file with a short longest pause and no `no_reset_pause_minutes` still parses.
    let parsed = HostedSettings::parse("schema = 1\n[timing]\nmax_pause_minutes = 20\n").unwrap();
    assert_eq!(
        (
            parsed.timing.max_pause_minutes,
            parsed.timing.no_reset_pause_minutes
        ),
        (20, 30)
    );
    let parsed = HostedSettings::parse(
        "schema = 1\n[timing]\nmax_pause_minutes = 60\nno_reset_pause_minutes = 61\n",
    )
    .unwrap();
    assert_eq!(parsed.timing.no_reset_pause_minutes, 61);
}

#[test]
fn hosted_verify_minutes_below_one_is_refused() {
    assert_error_at(
        "schema = 1\n[timing]\nverify_minutes = 0\n",
        3,
        "verify_minutes is out of range: it must be at least 1",
    );
}

#[test]
fn hosted_verify_minutes_above_the_provider_limit_is_refused() {
    let text = "schema = 1\n[timing]\nprovider_job_limit_minutes = 120\njob_minutes = 100\nstop_new_work_minutes = 60\nverify_minutes = 121\n";
    assert_error_at(
        text,
        6,
        "verify_minutes (121) is above provider_job_limit_minutes (120)",
    );
    let ok = "schema = 1\n[timing]\nprovider_job_limit_minutes = 120\njob_minutes = 100\nstop_new_work_minutes = 60\nverify_minutes = 120\n";
    assert!(HostedSettings::parse(ok).is_ok());
}

#[test]
fn hosted_dispatch_job_minutes_defaults_to_15_and_parses() {
    assert_eq!(HostedSettings::default().timing.dispatch_job_minutes, 15);
    let parsed =
        HostedSettings::parse("schema = 1\n[timing]\ndispatch_job_minutes = 20\n").unwrap();
    assert_eq!(parsed.timing.dispatch_job_minutes, 20);
}

#[test]
fn hosted_dispatch_job_minutes_below_one_is_refused() {
    assert_error_at(
        "schema = 1\n[timing]\ndispatch_job_minutes = 0\n",
        3,
        "dispatch_job_minutes is out of range: it must be at least 1",
    );
}

#[test]
fn hosted_dispatch_job_minutes_above_the_provider_limit_is_refused() {
    let text = "schema = 1\n[timing]\nprovider_job_limit_minutes = 120\njob_minutes = 100\nstop_new_work_minutes = 60\ndispatch_job_minutes = 121\n";
    assert_error_at(
        text,
        6,
        "dispatch_job_minutes (121) is above provider_job_limit_minutes (120)",
    );
    let ok = "schema = 1\n[timing]\nprovider_job_limit_minutes = 120\njob_minutes = 100\nstop_new_work_minutes = 60\ndispatch_job_minutes = 120\n";
    assert!(HostedSettings::parse(ok).is_ok());
}

#[test]
fn hosted_a_job_longer_than_the_provider_limit_is_refused() {
    let text = "schema = 1\n[timing]\nprovider_job_limit_minutes = 120\njob_minutes = 121\nstop_new_work_minutes = 60\n";
    assert_error_at(text, 4, "above provider_job_limit_minutes");
    let ok = "schema = 1\n[timing]\nprovider_job_limit_minutes = 120\njob_minutes = 120\nstop_new_work_minutes = 60\n";
    assert!(HostedSettings::parse(ok).is_ok());
    // The default job length is above a smaller declared limit.
    assert_error_at(
        "schema = 1\n[timing]\nprovider_job_limit_minutes = 100\n",
        3,
        "provider_job_limit_minutes",
    );
}

#[test]
fn hosted_a_total_above_the_account_less_the_reserve_is_refused() {
    let over = "schema = 1\n[caps]\naccount_jobs = 10\nreserve_jobs = 4\ntotal = 7\n";
    assert_error_at(over, 5, "above account_jobs");
    let exact = "schema = 1\n[caps]\naccount_jobs = 10\nreserve_jobs = 4\ntotal = 6\n";
    assert!(HostedSettings::parse(exact).is_ok());
}

#[test]
fn hosted_stop_new_work_must_be_before_the_job_ends() {
    let equal = "schema = 1\n[timing]\njob_minutes = 100\nstop_new_work_minutes = 100\n";
    assert_error_at(equal, 4, "must be below job_minutes");
    let above = "schema = 1\n[timing]\njob_minutes = 100\nstop_new_work_minutes = 150\n";
    assert_error_at(above, 4, "must be below job_minutes");
    let below = "schema = 1\n[timing]\njob_minutes = 100\nstop_new_work_minutes = 99\n";
    assert!(HostedSettings::parse(below).is_ok());
}

#[test]
fn hosted_unit_minutes_by_kind_parses_and_is_checked_like_unit_minutes() {
    let head = "schema = 1\n[timing]\njob_minutes = 100\nstop_new_work_minutes = 50\n";
    let ok = format!("{head}[timing.unit_minutes_by_kind]\nstep = 45\nfinish = 79\n");
    let settings = HostedSettings::parse(&ok).expect("a kind below job_minutes minus 20 is fine");
    assert_eq!(settings.timing.unit_minutes_by_kind.get("step"), Some(&45));
    assert_eq!(
        settings.timing.unit_minutes_by_kind.get("finish"),
        Some(&79)
    );
    assert!(
        HostedSettings::parse(head)
            .unwrap()
            .timing
            .unit_minutes_by_kind
            .is_empty()
    );
    let too_long = format!("{head}[timing.unit_minutes_by_kind]\nfinish = 80\n");
    assert_error_at(&too_long, 6, "must be below job_minutes");
    let negative = format!("{head}[timing.unit_minutes_by_kind]\nfinish = -1\n");
    assert!(!errors(&negative).is_empty());
}

#[test]
fn hosted_the_schema_must_be_present_and_one() {
    assert_error_at("", 1, "missing key \"schema\"");
    assert_error_at("workflow_host = \"app\"\n", 1, "missing key \"schema\"");
    assert_error_at("\nschema = 2\n", 2, "unsupported schema 2");
}

#[test]
fn hosted_a_syntax_error_names_its_line() {
    assert_error_at("schema = 1\n[timing\n", 2, "");
}

fn with_fan(extra: &str) -> String {
    format!("{EXAMPLE}{extra}")
}

#[test]
fn hosted_fan_settings_parse_to_their_values() {
    let text = EXAMPLE.replace("total = 16\n", "total = 16\nfan_out = 6\n")
        + "\n[fan]\nmax_branches = 12\nwait_minutes = 20\nretries = 2\njob_minutes = 45\npoll_seconds = 30\nevidence_bytes = 1000\ncache = \"none\"\n";
    let parsed = HostedSettings::parse(&text).unwrap();
    assert_eq!(parsed.caps.fan_out, 6);
    assert_eq!(
        parsed.fan,
        FanSettings {
            max_branches: 12,
            wait_minutes: 20,
            retries: 2,
            job_minutes: 45,
            poll_seconds: 30,
            evidence_bytes: 1000,
            cache: FanCache::None,
            ..FanSettings::default()
        }
    );
    let restore = with_fan("\n[fan]\ncache = \"restore\"\n");
    assert_eq!(
        HostedSettings::parse(&restore).unwrap().fan.cache,
        FanCache::Restore
    );
}

#[test]
fn hosted_cache_defaults_apply_when_absent() {
    let parsed = HostedSettings::parse(EXAMPLE).unwrap();
    assert_eq!(
        parsed.cache,
        CacheSettings {
            keyed: true,
            quota_gb: 10,
            restore_minutes: 5,
            write_roots: Vec::new(),
        }
    );
    let parsed = HostedSettings::parse(
        "schema = 1\n[cache]\nkeyed = true\nquota_gb = 20\nrestore_minutes = 7\n",
    )
    .unwrap();
    assert_eq!(
        parsed.cache,
        CacheSettings {
            keyed: true,
            quota_gb: 20,
            restore_minutes: 7,
            write_roots: Vec::new(),
        }
    );
}

#[test]
fn cache_keyed_defaults_to_true() {
    assert!(HostedSettings::parse("schema = 1\n").unwrap().cache.keyed);
    assert!(
        HostedSettings::parse("schema = 1\n[cache]\n")
            .unwrap()
            .cache
            .keyed
    );
    assert!(
        !HostedSettings::parse("schema = 1\n[cache]\nkeyed = false\n")
            .unwrap()
            .cache
            .keyed
    );
}

#[test]
fn hosted_an_unknown_key_and_a_wrong_type_come_back_together_in_line_order() {
    let found = errors("schema = 1\nbogus = 1\n[cache]\nkeyed = 3\n");
    let found: Vec<(usize, &str)> = found.iter().map(|d| (d.line, d.message.as_str())).collect();
    assert_eq!(
        found,
        vec![
            (2, "unknown key \"bogus\" in the hosted settings"),
            (4, "wrong type: keyed must be true or false"),
        ]
    );
}

#[test]
fn hosted_cache_unknown_keys_are_errors() {
    assert_error_at(
        "schema = 1\n[cache]\nbogus = 1\n",
        3,
        "unknown key \"bogus\"",
    );
    assert_error_at("schema = 1\n[cache]\nkeyed = 3\n", 3, "wrong type");
}

#[test]
fn hosted_fan_defaults_apply_when_absent() {
    let parsed = HostedSettings::parse(EXAMPLE).unwrap();
    assert_eq!(parsed.caps.fan_out, 8);
    assert_eq!(
        parsed.fan,
        FanSettings {
            max_branches: 16,
            wait_minutes: 30,
            retries: 1,
            job_minutes: 60,
            poll_seconds: 60,
            evidence_bytes: 262_144,
            cache: FanCache::Restore,
            wait_policy: WaitPolicy::Wait,
            allow_local: false,
        }
    );
}

#[test]
fn hosted_fan_evidence_bytes_bounds() {
    let base = "schema = 1\n[fan]\n";
    assert_error_at(
        &format!("{base}evidence_bytes = 0\n"),
        3,
        "evidence_bytes is out of range",
    );
    assert_error_at(
        &format!("{base}evidence_bytes = {}\n", FAN_EVIDENCE_BYTES_MAX + 1),
        3,
        "above the fan evidence record budget",
    );
    let at_max = format!("{base}evidence_bytes = {FAN_EVIDENCE_BYTES_MAX}\n");
    assert_eq!(
        HostedSettings::parse(&at_max).unwrap().fan.evidence_bytes,
        FAN_EVIDENCE_BYTES_MAX
    );
}

#[test]
fn hosted_fan_unknown_keys_and_bad_values_name_their_line() {
    let base = "schema = 1\n[fan]\n";
    assert_error_at(&format!("{base}bogus = 1\n"), 3, "unknown key \"bogus\"");
    assert_error_at(
        "schema = 1\n[caps]\nfan_outs = 3\n",
        3,
        "unknown key \"fan_outs\"",
    );
    for key in [
        "max_branches",
        "wait_minutes",
        "retries",
        "job_minutes",
        "poll_seconds",
        "evidence_bytes",
    ] {
        assert_error_at(&format!("{base}{key} = \"x\"\n"), 3, "wrong type");
        assert_error_at(&format!("{base}{key} = -1\n"), 3, "out of range");
    }
    assert_error_at("schema = 1\n[caps]\nfan_out = true\n", 3, "wrong type");
    assert_error_at(&format!("{base}cache = 3\n"), 3, "wrong type");
    assert_error_at(
        &format!("{base}cache = \"warm\"\n"),
        3,
        "\"restore\" or \"none\"",
    );
    assert_error_at("schema = 1\nfan = 3\n", 2, "[fan] must be a table");
}

#[test]
fn hosted_fan_refusals() {
    assert_error_at(
        "schema = 1\n[caps]\ntotal = 4\nfan_out = 5\n",
        4,
        "fan_out (5) is above total (4)",
    );
    assert!(HostedSettings::parse("schema = 1\n[caps]\ntotal = 4\nfan_out = 4\n").is_ok());
    assert_error_at(
        "schema = 1\n[timing]\nprovider_job_limit_minutes = 100\njob_minutes = 90\nstop_new_work_minutes = 50\n[fan]\njob_minutes = 101\n",
        7,
        "above provider_job_limit_minutes",
    );
    assert_error_at("schema = 1\n[fan]\nmax_branches = 0\n", 3, "at least 1");
}

const HEALING_ALL: &str = "schema = 1\n[self_healing]\nqueue = \"heals\"\nmax_heals = 5\nheal_wait_minutes = 30\nrepair_depth = 3\nevidence_every_minutes = 15\nevidence_max_kib = 512\nstops_kept = 7\n";

#[test]
fn hosted_self_healing_is_off_with_defaults_when_absent() {
    let parsed = HostedSettings::parse(EXAMPLE).unwrap();
    assert_eq!(parsed.self_healing, SelfHealing::default());
    assert!(!parsed.self_healing.enabled);
    assert_eq!(parsed.self_healing.queue, None);
    assert_eq!(parsed.self_healing.max_heals, 2);
    assert_eq!(parsed.self_healing.heal_wait_minutes, 45);
    assert_eq!(parsed.self_healing.repair_depth, 2);
    assert_eq!(parsed.self_healing.evidence_every_minutes, 10);
    assert_eq!(parsed.self_healing.evidence_max_kib, 256);
    assert_eq!(parsed.self_healing.stops_kept, 20);
}

#[test]
fn hosted_self_healing_keys_parse_to_their_values() {
    let parsed = HostedSettings::parse(HEALING_ALL).unwrap();
    assert_eq!(
        parsed.self_healing,
        SelfHealing {
            enabled: false,
            queue: Some("heals".into()),
            max_heals: 5,
            heal_wait_minutes: 30,
            repair_depth: 3,
            evidence_every_minutes: 15,
            evidence_max_kib: 512,
            stops_kept: 7,
            ..SelfHealing::default()
        }
    );
}

#[test]
fn hosted_self_healing_enabled_parses_with_a_queue_and_is_refused_without() {
    let text = "schema = 1\n[self_healing]\nqueue = \"heals\"\nenabled = true\n";
    let parsed = HostedSettings::parse(text).unwrap();
    assert!(parsed.self_healing.enabled);
    assert_eq!(parsed.self_healing.queue.as_deref(), Some("heals"));
    let found = errors("schema = 1\n[self_healing]\nenabled = true\n");
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].message.contains("queue is required"), "{found:?}");
    assert!(HostedSettings::parse("schema = 1\n[self_healing]\nenabled = false\n").is_ok());
}

#[test]
fn hosted_self_healing_unknown_keys_and_wrong_types_name_their_line() {
    let base = "schema = 1\n[self_healing]\n";
    assert_error_at(&format!("{base}bogus = 1\n"), 3, "unknown key \"bogus\"");
    assert_error_at(&format!("{base}enabled = 1\n"), 3, "wrong type");
    assert_error_at(&format!("{base}queue = 3\n"), 3, "wrong type");
    for key in [
        "max_heals",
        "heal_wait_minutes",
        "repair_depth",
        "evidence_every_minutes",
        "evidence_max_kib",
        "stops_kept",
    ] {
        assert_error_at(&format!("{base}{key} = \"x\"\n"), 3, "wrong type");
        assert_error_at(&format!("{base}{key} = -1\n"), 3, "out of range");
    }
    assert_error_at(
        "schema = 1\nself_healing = 3\n",
        2,
        "[self_healing] must be a table",
    );
}

#[test]
fn hosted_self_healing_validation_refuses_on_without_queue_and_zero_depth() {
    let mut settings = HostedSettings::default();
    settings.self_healing = SelfHealing::on_for_tests("heals");
    assert!(settings.validate().is_empty());
    settings.self_healing.queue = None;
    let found = settings.validate();
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].message.contains("queue is required"), "{found:?}");

    let mut settings = HostedSettings::default();
    settings.self_healing.repair_depth = 0;
    assert!(settings.validate()[0].message.contains("at least 1"));
    assert_error_at(
        "schema = 1\n[self_healing]\nrepair_depth = 0\n",
        3,
        "at least 1",
    );
}

fn healing_text(line: &str) -> String {
    format!("schema = 1\n[self_healing]\n{line}\n")
}

#[test]
fn hosted_self_healing_retry_keys_default_when_absent() {
    let healing = HostedSettings::parse(EXAMPLE).unwrap().self_healing;
    assert!(healing.retries);
    assert!(!healing.retries_on(), "self-healing itself is off");
    assert_eq!(healing.environment_failures, 5);
    assert_eq!(healing.retry_first_delay_minutes, 60);
    assert_eq!(healing.retry_factor, 2);
    assert_eq!(healing.retry_rounds, 4);
    assert!(healing.retry_on_release);
    assert!(healing.retry_on_definitions);
    assert_eq!(healing.change_rounds, 8);
    assert_eq!(healing.engine_queue, None);
}

#[test]
fn hosted_self_healing_retry_ranges_are_refused_and_boundaries_accepted() {
    for (key, bad, good) in [
        ("environment_failures", vec![0], vec![1]),
        ("retry_first_delay_minutes", vec![4], vec![5]),
        ("retry_factor", vec![0, 11], vec![1, 10]),
        ("retry_rounds", vec![21], vec![0, 20]),
        ("change_rounds", vec![51], vec![0, 50]),
    ] {
        for value in bad {
            assert_error_at(&healing_text(&format!("{key} = {value}")), 3, key);
            assert_error_at(
                &healing_text(&format!("{key} = {value}")),
                3,
                "out of range",
            );
        }
        for value in good {
            let text = healing_text(&format!("{key} = {value}"));
            assert!(HostedSettings::parse(&text).is_ok(), "{key} = {value}");
        }
    }
}

#[test]
fn hosted_self_healing_retry_keys_parse_and_check_types() {
    let parsed = HostedSettings::parse(
        "schema = 1\n[self_healing]\nretry_on_release = false\nretry_on_definitions = false\nengine_queue = \"engine\"\nretries = false\n",
    )
    .unwrap();
    assert!(!parsed.self_healing.retry_on_release);
    assert!(!parsed.self_healing.retry_on_definitions);
    assert_eq!(parsed.self_healing.engine_queue.as_deref(), Some("engine"));
    assert_error_at(&healing_text("engine_queue = \"\""), 3, "must not be empty");
    assert_error_at(&healing_text("retry_on_release = 1"), 3, "wrong type");
}

#[test]
fn hosted_self_healing_retries_default_on_under_enabled() {
    let parsed = HostedSettings::parse(&healing_text("enabled = true\nqueue = \"heals\"")).unwrap();
    assert!(parsed.self_healing.retries);
    assert!(parsed.self_healing.retries_on());
    let explicit = HostedSettings::parse(&healing_text(
        "enabled = true\nqueue = \"heals\"\nretries = true",
    ))
    .unwrap();
    assert!(explicit.self_healing.retries_on());
}

#[test]
fn hosted_self_healing_retries_false_is_honored() {
    let parsed = HostedSettings::parse(&healing_text(
        "enabled = true\nqueue = \"heals\"\nretries = false",
    ))
    .unwrap();
    assert!(!parsed.self_healing.retries);
    assert!(!parsed.self_healing.retries_on());
}

#[test]
fn hosted_self_healing_retries_are_off_while_self_healing_is_off() {
    let parsed = HostedSettings::parse(&healing_text("retries = true")).unwrap();
    assert!(!parsed.self_healing.enabled);
    assert!(!parsed.self_healing.retries_on());
    assert!(
        !HostedSettings::parse(EXAMPLE)
            .unwrap()
            .self_healing
            .retries_on()
    );
}

#[test]
fn hosted_an_old_self_healing_table_parses_unchanged_with_the_new_defaults() {
    let parsed = HostedSettings::parse(HEALING_ALL).unwrap();
    let expected = SelfHealing {
        queue: Some("heals".into()),
        max_heals: 5,
        heal_wait_minutes: 30,
        repair_depth: 3,
        evidence_every_minutes: 15,
        evidence_max_kib: 512,
        stops_kept: 7,
        ..SelfHealing::default()
    };
    assert_eq!(parsed.self_healing, expected);
    assert!(parsed.self_healing.retries);
    assert!(!parsed.self_healing.retries_on());
}

#[test]
fn self_healing_retries_on_needs_enabled_and_retries() {
    let off = SelfHealing::default();
    assert!(!off.retries_on());
    let retries_only = SelfHealing {
        retries: true,
        ..SelfHealing::default()
    };
    assert!(!retries_only.retries_on());
    assert!(!retries_only.enabled);
    assert!(SelfHealing::on_for_tests("heals").retries_on());
    let retries_off = SelfHealing {
        retries: false,
        ..SelfHealing::on_for_tests("heals")
    };
    assert!(!retries_off.retries_on());
    assert!(
        SelfHealing::on_for_tests("heals")
            .with_retries()
            .retries_on()
    );
}

#[test]
fn definitions_at_constructs_and_compares() {
    let at = DefinitionsAt {
        commit: "abc".into(),
        tree: "def".into(),
    };
    assert_eq!(at.clone(), at);
    assert_ne!(
        at,
        DefinitionsAt {
            commit: "abc".into(),
            tree: "other".into(),
        }
    );
}

#[test]
fn hosted_approvals_are_off_when_absent() {
    let parsed = HostedSettings::parse(EXAMPLE).unwrap();
    assert_eq!(parsed.approvals, Approvals::default());
    assert!(!parsed.approvals.unattended);
    let parsed = HostedSettings::parse("schema = 1\n[approvals]\nunattended = false\n").unwrap();
    assert!(!parsed.approvals.unattended);
}

#[test]
fn hosted_approvals_unknown_keys_and_wrong_types_name_their_line() {
    let base = "schema = 1\n[approvals]\n";
    assert_error_at(&format!("{base}bogus = 1\n"), 3, "unknown key \"bogus\"");
    assert_error_at(&format!("{base}unattended = 1\n"), 3, "wrong type");
    assert_error_at(
        "schema = 1\napprovals = 3\n",
        2,
        "[approvals] must be a table",
    );
}

#[test]
fn hosted_unattended_approvals_need_self_healing_on() {
    let mut settings = HostedSettings::default();
    settings.approvals.unattended = true;
    let found = settings.validate();
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(
        found[0]
            .message
            .contains("unattended approvals need self-healing on"),
        "{found:?}"
    );
    settings.self_healing = SelfHealing::on_for_tests("heals");
    assert!(settings.validate().is_empty());
    assert_error_at(
        "schema = 1\n[self_healing]\nenabled = false\n[approvals]\nunattended = true\n",
        5,
        "need self-healing on",
    );
}

#[test]
fn hosted_spread_limit_names_the_smallest() {
    let mut settings = HostedSettings::default();
    settings.fan.max_branches = 3;
    assert_eq!(settings.spread_limit(), (3, "fan.max_branches"));
    settings.fan.max_branches = 16;
    settings.caps.fan_out = 4;
    assert_eq!(settings.spread_limit(), (4, "caps.fan_out"));
    settings.caps.fan_out = 8;
    settings.caps.total = 5;
    assert_eq!(settings.spread_limit(), (5, "caps.total"));
}

#[test]
fn hosted_spread_limit_prefers_the_first_name_on_a_tie() {
    let mut settings = HostedSettings::default();
    settings.fan.max_branches = 5;
    settings.caps.fan_out = 5;
    settings.caps.total = 5;
    assert_eq!(settings.spread_limit(), (5, "fan.max_branches"));
    settings.fan.max_branches = 9;
    assert_eq!(settings.spread_limit(), (5, "caps.fan_out"));
}

#[test]
fn hosted_validate_checks_a_value_built_in_code() {
    let mut settings = HostedSettings::default();
    assert!(settings.validate().is_empty());
    settings.timing.job_minutes = 400;
    assert_eq!(settings.validate().len(), 1);
}

fn alerts_text(body: &str) -> String {
    format!("schema = 1\n[alerts]\n{body}")
}

#[test]
fn hosted_absent_alerts_table_is_off_with_defaults() {
    let parsed = HostedSettings::parse("schema = 1\n").unwrap();
    assert_eq!(parsed.alerts, Alerts::default());
    assert!(!parsed.alerts.is_on());
    assert_eq!(parsed.alerts.update_every_hours, 24);
    assert!(parsed.alerts.assignees.is_empty());
}

#[test]
fn hosted_alerts_keys_without_a_repository_parse() {
    let parsed = HostedSettings::parse(&alerts_text(
        "assignees = [\"octocat\", \"a-b\"]\ntoken = \"ALERTS\"\nupdate_every_hours = 6\n",
    ))
    .unwrap();
    assert_eq!(parsed.alerts.assignees, ["octocat", "a-b"]);
    assert_eq!(parsed.alerts.token.as_deref(), Some("ALERTS"));
    assert_eq!(parsed.alerts.update_every_hours, 6);
    assert!(!parsed.alerts.is_on());
}

#[test]
fn hosted_alerts_on_for_tests_is_on_and_valid() {
    let alerts = Alerts::on_for_tests("owner/issues");
    assert!(alerts.is_on());
    let settings = HostedSettings {
        alerts,
        ..HostedSettings::default()
    };
    assert_eq!(settings.validate(), Vec::new());
    assert!(settings.alerts.token_is_any_of(["X", "ALERTS_TOKEN"]));
    assert!(!settings.alerts.token_is_any_of(["X"]));
}

#[test]
fn hosted_a_set_issue_repository_is_accepted_and_carried_through() {
    let parsed = HostedSettings::parse(&alerts_text(
        "\nissue_repository = \"owner/issues\"\ntoken = \"ALERTS\"\n",
    ))
    .unwrap();
    assert_eq!(
        parsed.alerts.issue_repository.as_deref(),
        Some("owner/issues")
    );
    assert!(parsed.alerts.is_on());
}

#[test]
fn hosted_a_bad_alert_slug_is_refused_with_its_line() {
    assert_error_at(
        &alerts_text("issue_repository = \"no-slash\"\ntoken = \"ALERTS\"\n"),
        3,
        "owner/name",
    );
}

#[test]
fn hosted_write_roots_are_normalized_and_system_folders_refused() {
    let with = |entry: &str| format!("schema = 1\n[cache]\nwrite_roots = [\"{entry}\"]\n");
    let parsed = HostedSettings::parse(&with("/mnt//data/")).unwrap();
    assert_eq!(parsed.cache.write_roots, ["/mnt/data"]);
    assert_eq!(
        HostedSettings::parse(&with("/mnt"))
            .unwrap()
            .cache
            .write_roots,
        ["/mnt"]
    );
    for entry in [
        "/",
        "//",
        "/etc/x",
        "/usr",
        "/var/",
        "rel/x",
        "/mnt/../etc",
        "/a/./b",
    ] {
        assert_error_at(&with(entry), 3, &format!("write_roots entry \"{entry}\""));
    }
}

#[test]
fn hosted_a_bad_assignee_login_is_refused_with_its_line() {
    for login in ["-lead", "has space", "", "under_score", &"a".repeat(40)] {
        assert_error_at(
            &alerts_text(&format!("\nassignees = [\"{login}\"]\n")),
            4,
            "not a GitHub login",
        );
    }
}

#[test]
fn hosted_a_missing_alert_token_is_refused_with_a_line() {
    assert_error_at(
        &alerts_text("issue_repository = \"owner/issues\"\n"),
        3,
        "token is required",
    );
}

#[test]
fn hosted_an_alert_token_equal_to_another_token_name_is_refused() {
    assert_error_at(
        "schema = 1\n[tokens]\nwake = \"WAKE\"\n[alerts]\nissue_repository = \"owner/issues\"\ntoken = \"WAKE\"\n",
        6,
        "already a name in [tokens]",
    );
}

#[test]
fn hosted_zero_update_every_hours_is_refused_with_its_line() {
    assert_error_at(&alerts_text("\nupdate_every_hours = 0\n"), 4, "at least 1");
}

#[test]
fn hosted_an_unknown_alerts_key_is_refused_with_its_line() {
    assert_error_at(&alerts_text("\nbogus = 1\n"), 4, "[alerts]");
}

const BRANCH_FIX_KEYS: [&str; 6] = [
    "branch_fix",
    "branch_retries",
    "base_failures",
    "base_wait_hours",
    "evidence_file_kib",
    "evidence_value_kib",
];

#[test]
fn branch_fix_settings_default_off() {
    let healing = HostedSettings::parse("schema = 1\n").unwrap().self_healing;
    assert!(!healing.branch_fix);
    assert_eq!(healing.branch_retries, 3);
    assert_eq!(healing.base_failures, BaseFailures::Wait);
    assert_eq!(healing.base_wait_hours, 4);
    assert_eq!(healing.evidence_file_kib, 32);
    assert_eq!(healing.evidence_value_kib, 8);
    assert!(!SelfHealing::on_for_tests("heals").branch_fix_on());
    assert!(!SelfHealing::default().branch_fix_on());
    for key in BRANCH_FIX_KEYS {
        assert!(SELF_HEALING_KEYS.contains(&key), "{key}");
    }
}

#[test]
fn branch_fix_range_errors() {
    let cases = [
        (
            "branch_retries = 0",
            "branch_retries is out of range: it must be 1 to 10",
        ),
        (
            "branch_retries = 11",
            "branch_retries is out of range: it must be 1 to 10",
        ),
        (
            "base_wait_hours = 0",
            "base_wait_hours is out of range: it must be 1 to 72",
        ),
        (
            "base_wait_hours = 73",
            "base_wait_hours is out of range: it must be 1 to 72",
        ),
        (
            "evidence_file_kib = 0",
            "evidence_file_kib is out of range: it must be 1 to 256",
        ),
        (
            "evidence_file_kib = 257",
            "evidence_file_kib is out of range: it must be 1 to 256",
        ),
        (
            "evidence_value_kib = 0",
            "evidence_value_kib is out of range: it must be 1 to 64",
        ),
        (
            "evidence_value_kib = 65",
            "evidence_value_kib is out of range: it must be 1 to 64",
        ),
        (
            "evidence_file_kib = 4\nevidence_value_kib = 5",
            "evidence_value_kib (5) is above evidence_file_kib (4)",
        ),
    ];
    for (lines, message) in cases {
        let found = errors(&healing_text(lines));
        assert!(
            found.iter().any(|d| d.message.contains(message)),
            "{lines}: {found:?}"
        );
    }
    let edges = "branch_retries = 10\nbase_wait_hours = 72\nevidence_file_kib = 256\nevidence_value_kib = 64\n";
    let healing = HostedSettings::parse(&healing_text(edges))
        .unwrap()
        .self_healing;
    assert_eq!(healing.evidence_value_kib, 64);
    assert!(HostedSettings::parse(&healing_text("evidence_file_kib = 8\n")).is_ok());
}

#[test]
fn branch_fix_true_is_refused() {
    let found = errors(&healing_text("branch_fix = true\n"));
    assert!(
        found.iter().any(|d| d
            .message
            .contains("fixing on the task branch is not yet available in this release")),
        "{found:?}"
    );
    assert!(HostedSettings::parse(&healing_text("branch_fix = false\n")).is_ok());
    let on = SelfHealing::on_for_tests("heals").with_branch_fix();
    assert!(on.branch_fix);
    assert!(on.branch_fix_on());
    assert!(!SelfHealing::default().with_branch_fix().branch_fix_on());
}

#[test]
fn base_failures_unknown_word_is_refused() {
    let found = errors(&healing_text("base_failures = \"ignore\"\n"));
    assert!(
        found
            .iter()
            .any(|d| d.message.contains("\"wait\"") && d.message.contains("\"pass\"")),
        "{found:?}"
    );
    let wait = HostedSettings::parse(&healing_text("base_failures = \"wait\"\n")).unwrap();
    assert_eq!(wait.self_healing.base_failures, BaseFailures::Wait);
    let pass = HostedSettings::parse(&healing_text("base_failures = \"pass\"\n")).unwrap();
    assert_eq!(pass.self_healing.base_failures, BaseFailures::Pass);
}

#[test]
fn old_self_healing_table_parses_unchanged() {
    let text = healing_text(
        "enabled = true\nqueue = \"heals\"\nmax_heals = 5\nretries = false\nretry_factor = 3\nchange_rounds = 9\n",
    );
    let parsed = HostedSettings::parse(&text).unwrap();
    assert_eq!(
        parsed.self_healing,
        SelfHealing {
            enabled: true,
            queue: Some("heals".into()),
            max_heals: 5,
            retries: false,
            retry_factor: 3,
            change_rounds: 9,
            ..SelfHealing::default()
        }
    );
    let healing = parsed.self_healing;
    assert!(!healing.branch_fix);
    assert_eq!(healing.branch_retries, 3);
    assert_eq!(healing.base_failures, BaseFailures::Wait);
    assert_eq!(healing.base_wait_hours, 4);
    assert_eq!(healing.evidence_file_kib, 32);
    assert_eq!(healing.evidence_value_kib, 8);
}
