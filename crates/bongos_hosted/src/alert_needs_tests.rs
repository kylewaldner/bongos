use std::collections::BTreeSet;

use bongos_hosted_model::alerts::{AGENT_LOGGED_OUT, NeedKind, PAUSE_OVER_LIMIT, VERIFY_SUBJECT};
use bongos_hosted_model::dispatch::{Hold, KindHold, KindHoldReason, PauseInput};
use bongos_hosted_model::{HostedSettings, SelfHealing};
use bongos_pools_model::ItemState;
use bongos_project_repo_model::authority::RecordKey;

use crate::alert_needs::{
    CANCEL_RUN_ROUTE, Collected, FixItem, HeldView, NeedInputs, QUEUE_CLOSE_ROUTE, SET_UP_ROUTE,
    WINDOW_ROUTES, WatcherLine, clear_pause_route, collect, held_tasks, release_route,
};
use crate::dispatch::{Records, Stored, VERIFY_RECORD, VerifyCheck, VerifyRecord};

/// The pass's injected clock; nothing here reads the wall clock.
const NOW: u64 = 2_000_000_000;

fn settings(healing: bool) -> HostedSettings {
    let mut settings = HostedSettings::default();
    if healing {
        settings.self_healing = SelfHealing::on_for_tests("fixes");
    }
    settings
}

fn put(records: &mut Records, key: RecordKey, body: &str) {
    records.insert(
        key,
        Stored {
            version: "v1".to_string(),
            body: body.to_string(),
        },
    );
}

fn halted_body(held_by: Option<&str>) -> String {
    let held = held_by
        .map(|item| format!("held_by = \"{item}\"\n"))
        .unwrap_or_default();
    format!(
        "state = \"halted\"\n\n[note]\nattempts = 3\nclass = \"runner-lost\"\ntree = \"abc\"\ncancels = 0\n{held}"
    )
}

fn halt(records: &mut Records, task: &str, held_by: Option<&str>) {
    put(
        records,
        RecordKey::Task(task.to_string()),
        &halted_body(held_by),
    );
}

fn item(name: &str, state: ItemState, depth: u32, person: bool) -> FixItem {
    FixItem {
        retry: None,
        parked: false,
        name: name.to_string(),
        state,
        depth,
        person,
        before_tasks: vec!["t1".to_string()],
        reason: "attempts reached".to_string(),
        stop_reason: "stalled".to_string(),
        stops: 2,
        run: None,
        run_name: None,
        claimed_at: None,
        subject: None,
    }
}

/// A fix item whose stop is a run at the job time limit, with `stops` stops folded into it.
fn time_limit_item(name: &str, state: ItemState, stops: u32) -> FixItem {
    FixItem {
        retry: None,
        parked: false,
        stop_reason: "job time limit reached".to_string(),
        stops,
        run: Some("4242".to_string()),
        run_name: Some("nightly".to_string()),
        ..item(name, state, 1, false)
    }
}

fn line(watcher: &str, run: &str, key: &str, hard: bool) -> WatcherLine {
    WatcherLine {
        watcher: watcher.to_string(),
        run: run.to_string(),
        task: Some("t9".to_string()),
        key: key.to_string(),
        text: format!("{watcher} says {key}"),
        hard,
    }
}

fn failed_verify() -> VerifyRecord {
    VerifyRecord {
        passed: false,
        checks: vec![
            VerifyCheck {
                name: "token".to_string(),
                passed: true,
                reason: "ok".to_string(),
            },
            VerifyCheck {
                name: "cache".to_string(),
                passed: false,
                reason: "the cache could not be written".to_string(),
            },
        ],
        ..VerifyRecord::default()
    }
}

fn inputs<'a>(records: &'a Records, settings: &'a HostedSettings) -> NeedInputs<'a> {
    NeedInputs {
        records,
        settings,
        hold: None,
        verify_failed: None,
        pause_seen: None,
        now: NOW,
        watch: &[],
        fix_items: settings.self_healing.enabled.then(|| Ok(Vec::new())),
        runs_complete: true,
        watch_complete: true,
        time_limits: false,
        kind_holds: &[],
    }
}

fn keys(collected: &Collected) -> Vec<String> {
    collected.needs.iter().map(|need| need.key()).collect()
}

fn all_kinds() -> BTreeSet<NeedKind> {
    NeedKind::ALL.into_iter().collect()
}

fn all_but(missing: &[NeedKind]) -> BTreeSet<NeedKind> {
    all_kinds()
        .into_iter()
        .filter(|kind| !missing.contains(kind))
        .collect()
}

#[test]
fn alert_needs_empty_state_has_no_needs_and_every_kind_complete() {
    let records = Records::new();
    for healing in [false, true] {
        let settings = settings(healing);
        let collected = collect(&inputs(&records, &settings));
        assert!(collected.needs.is_empty());
        assert_eq!(collected.complete, all_kinds());
    }
}

#[test]
fn alert_needs_halted_task_with_no_holder_needs_you() {
    let mut records = Records::new();
    halt(&mut records, "t1", None);
    put(
        &mut records,
        RecordKey::Hosted("evidence-77".to_string()),
        "run = \"77\"\ntask = \"t1\"\nreason = \"lane ref gone\"\nevents = [\"e1\", \"e2\", \"e3\", \"e4\"]\n",
    );
    let settings = settings(false);
    let collected = collect(&inputs(&records, &settings));
    assert_eq!(keys(&collected), ["needs-you/t1"]);
    let need = &collected.needs[0];
    assert_eq!(need.clear, "bongos github release t1");
    assert_eq!(
        need.evidence,
        [
            "reason: lane ref gone",
            "class: runner-lost",
            "attempts: 3",
            "e2",
            "e3",
            "e4"
        ]
    );
}

#[test]
fn alert_needs_task_not_kept_halted_is_no_need() {
    let mut records = Records::new();
    put(
        &mut records,
        RecordKey::Task("t1".to_string()),
        "engine = \"hosted-build-1\"\nlane = \"build-1\"\nstate = \"halted\"\n",
    );
    put(
        &mut records,
        RecordKey::Task("t2".to_string()),
        "[note]\nattempts = 1\nclass = \"cancelled\"\ntree = \"abc\"\ncancels = 1\n",
    );
    let settings = settings(false);
    assert!(collect(&inputs(&records, &settings)).needs.is_empty());
}

#[test]
fn alert_needs_task_held_by_a_person_item_needs_you_and_a_healing_one_does_not() {
    let mut records = Records::new();
    halt(&mut records, "t1", Some("fixes#1"));
    halt(&mut records, "t2", Some("fixes#2"));
    let settings = settings(true);
    let mut input = inputs(&records, &settings);
    input.fix_items = Some(Ok(vec![
        item("fixes#1", ItemState::Open, 1, true),
        item("fixes#2", ItemState::Claimed, 1, false),
    ]));
    let collected = collect(&input);
    assert_eq!(keys(&collected), ["needs-you/t1"]);
    assert_eq!(
        collected.needs[0].clear,
        "bongos queue close fixes#1 --reason \"<what you did>\""
    );
}

#[test]
fn alert_needs_exhausted_item_at_full_depth_is_repair_exhausted() {
    let records = Records::new();
    let settings = settings(true);
    let depth = settings.self_healing.repair_depth;
    let mut input = inputs(&records, &settings);
    input.fix_items = Some(Ok(vec![
        item("fixes#1", ItemState::Exhausted, depth, false),
        item("fixes#2", ItemState::Exhausted, depth - 1, false),
        item("fixes#3", ItemState::Open, depth, false),
        item("fixes#4", ItemState::Done, depth, false),
    ]));
    let collected = collect(&input);
    assert_eq!(keys(&collected), ["repair-exhausted/fixes#1"]);
    let need = &collected.needs[0];
    assert_eq!(
        need.clear,
        "bongos queue close fixes#1 --reason \"<what you did>\""
    );
    assert!(
        need.evidence
            .contains(&"reason: attempts reached".to_string())
    );
    assert!(need.evidence.contains(&"stops: 2".to_string()));
}

/// A chain: `fixes#1` (the subject, in `subject_state`, holding t1) and its exhausted repair `fixes#2`.
fn repair_chain(subject_state: ItemState) -> Vec<FixItem> {
    let settings = settings(true);
    let depth = settings.self_healing.repair_depth;
    vec![
        item("fixes#1", subject_state, 1, false),
        FixItem {
            before_tasks: Vec::new(),
            subject: Some("fixes#1".to_string()),
            ..item("fixes#2", ItemState::Exhausted, depth, false)
        },
    ]
}

#[test]
fn alert_needs_exhausted_repair_names_its_subject_and_the_tasks_it_holds() {
    let records = Records::new();
    let settings = settings(true);
    let mut input = inputs(&records, &settings);
    input.fix_items = Some(Ok(repair_chain(ItemState::Exhausted)));
    let collected = collect(&input);
    assert_eq!(keys(&collected), ["repair-exhausted/fixes#2"]);
    let need = &collected.needs[0];
    assert_eq!(
        need.clear,
        "bongos queue close fixes#1 --reason \"<what you did>\""
    );
    assert!(
        need.evidence.contains(&"holds tasks: t1".to_string()),
        "{:?}",
        need.evidence
    );
    assert!(need.reason.contains("fixes#1"), "{}", need.reason);
    assert!(need.reason.contains("t1"), "{}", need.reason);
}

#[test]
fn alert_needs_exhausted_repair_of_a_closed_subject_is_no_need() {
    let records = Records::new();
    let settings = settings(true);
    for state in [ItemState::Closed, ItemState::Done] {
        let mut input = inputs(&records, &settings);
        input.fix_items = Some(Ok(repair_chain(state)));
        let collected = collect(&input);
        assert!(keys(&collected).is_empty(), "{state:?}");
    }
}

#[test]
fn alert_needs_failed_verify_is_one_need_with_failing_checks_and_no_held_dispatch() {
    let mut records = Records::new();
    put(
        &mut records,
        RecordKey::Hosted(VERIFY_RECORD.to_string()),
        "passed = false\n",
    );
    let mut settings = settings(false);
    settings.switches.dispatch = true;
    let verify = failed_verify();
    let mut input = inputs(&records, &settings);
    input.verify_failed = Some(&verify);
    input.hold = Some(Hold::VerifyNotPassed);
    let collected = collect(&input);
    assert_eq!(
        keys(&collected),
        [format!("verify-failed/{VERIFY_SUBJECT}")]
    );
    let need = &collected.needs[0];
    assert_eq!(need.evidence, ["cache: the cache could not be written"]);
    assert_eq!(need.clear, "bongos github set-up");
}

#[test]
fn alert_needs_passed_verify_is_no_need() {
    let records = Records::new();
    let settings = settings(false);
    let verify = VerifyRecord {
        passed: true,
        ..VerifyRecord::default()
    };
    let mut input = inputs(&records, &settings);
    input.verify_failed = Some(&verify);
    assert!(collect(&input).needs.is_empty());
}

#[test]
fn alert_needs_verify_hold_without_a_failure_is_dispatch_held() {
    let records = Records::new();
    let mut settings = settings(false);
    settings.switches.dispatch = true;
    let mut input = inputs(&records, &settings);
    input.hold = Some(Hold::VerifyNotPassed);
    let collected = collect(&input);
    assert_eq!(
        keys(&collected),
        [format!("dispatch-held/{VERIFY_SUBJECT}")]
    );
    assert_eq!(collected.needs[0].clear, "bongos github set-up");
    assert_eq!(collected.needs[0].evidence, ["no verify record"]);

    // A passed record whose file changed holds as well.
    let mut records = Records::new();
    put(
        &mut records,
        RecordKey::Hosted(VERIFY_RECORD.to_string()),
        "passed = true\n",
    );
    let mut input = inputs(&records, &settings);
    input.hold = Some(Hold::VerifyNotPassed);
    let collected = collect(&input);
    assert_eq!(
        keys(&collected),
        [format!("dispatch-held/{VERIFY_SUBJECT}")]
    );
    assert_eq!(
        collected.needs[0].evidence,
        ["a hosted file changed since it was verified"]
    );
}

#[test]
fn alert_needs_other_holds_are_no_need() {
    let records = Records::new();
    let mut settings = settings(false);
    for hold in [
        Hold::DispatchOff,
        Hold::ReportOnly,
        Hold::Paused { until_minutes: 30 },
    ] {
        settings.switches.dispatch = hold != Hold::DispatchOff;
        let mut input = inputs(&records, &settings);
        input.hold = Some(hold);
        assert!(collect(&input).needs.is_empty(), "{hold:?}");
    }
}

#[test]
fn alert_needs_a_stated_reset_pause_past_the_limit_is_not_a_need() {
    let records = Records::new();
    let settings = settings(false);
    let mut input = inputs(&records, &settings);
    input.pause_seen = Some(PauseInput {
        ends_in_minutes: 3 * 24 * 60,
        first_seen_age_minutes: settings.timing.max_pause_minutes + 60,
        stated_reset: true,
        agent_logged_out: false,
    });
    assert!(collect(&input).needs.is_empty());
}

#[test]
fn alert_needs_pause_past_its_limit_is_a_need_and_within_or_ended_is_not() {
    let records = Records::new();
    let settings = settings(false);
    let limit = settings.timing.max_pause_minutes;
    let mut input = inputs(&records, &settings);

    input.pause_seen = Some(PauseInput {
        ends_in_minutes: 30,
        first_seen_age_minutes: limit,
        stated_reset: false,
        agent_logged_out: false,
    });
    assert!(collect(&input).needs.is_empty(), "within its limit");

    input.pause_seen = Some(PauseInput {
        ends_in_minutes: 0,
        first_seen_age_minutes: limit + 100,
        stated_reset: false,
        agent_logged_out: false,
    });
    assert!(collect(&input).needs.is_empty(), "ended");

    input.pause_seen = Some(PauseInput {
        ends_in_minutes: 30,
        first_seen_age_minutes: limit + 1,
        stated_reset: false,
        agent_logged_out: false,
    });
    let collected = collect(&input);
    assert_eq!(
        keys(&collected),
        [format!("dispatch-held/{PAUSE_OVER_LIMIT}")]
    );
    let need = &collected.needs[0];
    assert_eq!(need.title(), "Pause longer than its limit");
    assert_eq!(need.clear, "bongos github clear-pause");
    assert_eq!(need.evidence.len(), 1);
    assert!(need.evidence[0].starts_with("the pause ends in 30 minutes, at "));
}

#[test]
fn alert_needs_hard_line_with_cancel_off_and_deadline_are_watcher_alerts() {
    let records = Records::new();
    let settings = settings(false);
    let lines = [
        line("overrun", "11", "overrun:11:build", true),
        line("overrun", "12", "overrun:12:job", false),
        line("stall", "13", "stall:13", false),
    ];
    let mut input = inputs(&records, &settings);
    input.watch = &lines;
    let collected = collect(&input);
    assert_eq!(
        keys(&collected),
        ["watcher/overrun:11", "watcher/overrun:12"]
    );
    let need = &collected.needs[0];
    assert_eq!(need.clear, "gh run cancel 11");
    assert_eq!(need.evidence, ["task: t9", "overrun says overrun:11:build"]);
    assert_eq!(collected.needs[1].clear, "gh run cancel 12");
}

#[test]
fn alert_needs_hard_line_with_cancel_on_is_no_need() {
    let records = Records::new();
    let mut settings = settings(false);
    settings.switches.cancel = true;
    let lines = [line("overrun", "11", "overrun:11:build", true)];
    let mut input = inputs(&records, &settings);
    input.watch = &lines;
    assert!(collect(&input).needs.is_empty());
}

#[test]
fn alert_needs_several_needs_at_once_sorted_by_kind_then_subject() {
    let mut records = Records::new();
    halt(&mut records, "t2", None);
    halt(&mut records, "t1", None);
    let mut settings = settings(true);
    settings.switches.dispatch = true;
    let depth = settings.self_healing.repair_depth;
    let lines = [
        line("overrun", "22", "overrun:22:job", false),
        line("overrun", "21", "overrun:21:job", false),
    ];
    let mut input = inputs(&records, &settings);
    input.fix_items = Some(Ok(vec![item(
        "fixes#9",
        ItemState::Exhausted,
        depth,
        false,
    )]));
    input.hold = Some(Hold::VerifyNotPassed);
    input.pause_seen = Some(PauseInput {
        ends_in_minutes: 10,
        first_seen_age_minutes: settings.timing.max_pause_minutes + 5,
        stated_reset: false,
        agent_logged_out: false,
    });
    input.watch = &lines;
    let collected = collect(&input);
    assert_eq!(
        keys(&collected),
        [
            "needs-you/t1",
            "needs-you/t2",
            "repair-exhausted/fixes#9",
            "dispatch-held/pause-over-limit",
            "dispatch-held/verify",
            "watcher/overrun:21",
            "watcher/overrun:22",
        ]
    );
    assert_eq!(collected.complete, all_kinds());
}

#[test]
fn alert_needs_unreadable_fix_record_marks_its_kinds_incomplete_and_keeps_visible_needs() {
    let mut records = Records::new();
    halt(&mut records, "t1", None);
    halt(&mut records, "t2", Some("fixes#2"));
    let settings = settings(true);
    let mut input = inputs(&records, &settings);
    input.fix_items = Some(Err("the queue record does not parse".to_string()));
    let collected = collect(&input);
    assert_eq!(keys(&collected), ["needs-you/t1"]);
    assert_eq!(
        collected.complete,
        all_but(&[
            NeedKind::NeedsYou,
            NeedKind::RepairExhausted,
            NeedKind::TimeLimit,
            NeedKind::StaleClaim
        ])
    );
}

#[test]
fn alert_needs_incomplete_runs_with_a_default_plan_mark_hold_and_watchers_incomplete() {
    let records = Records::new();
    let mut settings = settings(false);
    settings.switches.dispatch = true;
    let mut input = inputs(&records, &settings);
    input.runs_complete = false;
    let collected = collect(&input);
    assert!(collected.needs.is_empty());
    assert_eq!(
        collected.complete,
        all_but(&[NeedKind::DispatchHeld, NeedKind::WatcherAlert])
    );
}

#[test]
fn alert_needs_incomplete_watch_with_no_lines_marks_only_watchers_incomplete() {
    let records = Records::new();
    let settings = settings(true);
    let mut input = inputs(&records, &settings);
    input.watch_complete = false;
    let collected = collect(&input);
    assert!(collected.needs.is_empty());
    assert_eq!(collected.complete, all_but(&[NeedKind::WatcherAlert]));
}

#[test]
fn alert_needs_self_healing_off_makes_repair_exhausted_complete_and_empty() {
    let mut records = Records::new();
    halt(&mut records, "t1", None);
    let settings = settings(false);
    let input = inputs(&records, &settings);
    assert!(input.fix_items.is_none());
    let collected = collect(&input);
    assert_eq!(keys(&collected), ["needs-you/t1"]);
    assert!(
        collected
            .needs
            .iter()
            .all(|need| need.kind != NeedKind::RepairExhausted)
    );
    assert_eq!(collected.complete, all_kinds());
}

#[test]
fn alert_needs_automatic_stops_are_never_needs() {
    // A stop self-healing holds, a run the pass cancels, a stall it retries, a pause within its
    // limit and items still being repaired.
    let mut records = Records::new();
    halt(&mut records, "t1", Some("fixes#1"));
    let mut settings = settings(true);
    settings.switches.dispatch = true;
    settings.switches.cancel = true;
    let depth = settings.self_healing.repair_depth;
    let lines = [
        line("overrun", "31", "overrun:31:build", true),
        line("stall", "32", "stall:32", false),
    ];
    let mut input = inputs(&records, &settings);
    input.fix_items = Some(Ok(vec![
        item("fixes#1", ItemState::Claimed, 1, false),
        item("fixes#2", ItemState::Exhausted, depth - 1, false),
        item("fixes#3", ItemState::Closed, depth, false),
    ]));
    input.hold = Some(Hold::Paused { until_minutes: 20 });
    input.pause_seen = Some(PauseInput {
        ends_in_minutes: 20,
        first_seen_age_minutes: 5,
        stated_reset: false,
        agent_logged_out: false,
    });
    input.watch = &lines;
    let collected = collect(&input);
    assert!(collected.needs.is_empty(), "{:?}", keys(&collected));
    assert_eq!(collected.complete, all_kinds());
}

#[test]
fn alert_needs_held_by_item_missing_from_a_readable_list_marks_needs_you_incomplete() {
    let mut records = Records::new();
    halt(&mut records, "t1", Some("fixes#1"));
    halt(&mut records, "t2", None);
    let settings = settings(true);
    let mut input = inputs(&records, &settings);
    input.fix_items = Some(Ok(vec![item("fixes#9", ItemState::Open, 1, true)]));
    let collected = collect(&input);
    assert_eq!(keys(&collected), ["needs-you/t2"]);
    assert_eq!(collected.complete, all_but(&[NeedKind::NeedsYou]));
}

#[test]
fn alert_needs_held_record_with_healing_off_or_no_queue_marks_needs_you_incomplete() {
    let mut records = Records::new();
    halt(&mut records, "t1", Some("fixes#1"));
    let off = settings(false);
    let collected = collect(&inputs(&records, &off));
    assert!(collected.needs.is_empty());
    assert_eq!(collected.complete, all_but(&[NeedKind::NeedsYou]));

    let on = settings(true);
    let mut input = inputs(&records, &on);
    input.fix_items = None;
    let collected = collect(&input);
    assert!(collected.needs.is_empty());
    assert_eq!(collected.complete, all_but(&[NeedKind::NeedsYou]));
}

#[test]
fn alert_needs_unparsable_task_record_marks_needs_you_incomplete() {
    let mut records = Records::new();
    put(&mut records, RecordKey::Task("t1".to_string()), "state = [");
    halt(&mut records, "t2", None);
    let settings = settings(true);
    let collected = collect(&inputs(&records, &settings));
    assert_eq!(keys(&collected), ["needs-you/t2"]);
    assert_eq!(collected.complete, all_but(&[NeedKind::NeedsYou]));
}

#[test]
fn alert_needs_one_open_time_limit_item_is_one_need() {
    let records = Records::new();
    let settings = settings(true);
    let mut input = inputs(&records, &settings);
    input.time_limits = true;
    input.fix_items = Some(Ok(vec![
        time_limit_item("fixes#1", ItemState::Open, 1),
        time_limit_item("fixes#2", ItemState::Claimed, 1),
        time_limit_item("fixes#3", ItemState::Done, 1),
        time_limit_item("fixes#4", ItemState::Closed, 1),
        item("fixes#5", ItemState::Open, 1, false),
    ]));
    let collected = collect(&input);
    assert_eq!(
        keys(&collected),
        ["time-limit/fixes#1", "time-limit/fixes#2"]
    );
    let need = &collected.needs[0];
    assert_eq!(need.title(), "Job time limit: fixes#1");
    assert_eq!(need.reason, "job time limit reached: run nightly (4242)");
    assert_eq!(need.evidence, ["run: 4242", "stops: 1"]);
    assert_eq!(
        need.clear,
        "bongos queue close fixes#1 --reason \"<what you did>\""
    );
    assert_eq!(collected.complete, all_kinds());
}

/// The age past which a claimed fix item is stale: the provider's job limit plus the grace for a
/// run the provider does not list, in seconds.
fn stale_claim_bound(settings: &HostedSettings) -> u64 {
    (u64::from(settings.timing.provider_job_limit_minutes)
        + u64::from(settings.timing.unknown_run_grace_minutes))
        * 60
}

/// A claimed fix item taken `age` seconds before [`NOW`].
fn claimed_for(name: &str, age: u64) -> FixItem {
    FixItem {
        retry: None,
        parked: false,
        claimed_at: Some(NOW - age),
        ..item(name, ItemState::Claimed, 1, false)
    }
}

#[test]
fn alert_needs_an_item_claimed_past_the_bound_is_a_stale_claim_and_a_recent_one_is_not() {
    let records = Records::new();
    let settings = settings(true);
    let bound = stale_claim_bound(&settings);
    let mut input = inputs(&records, &settings);
    input.fix_items = Some(Ok(vec![
        claimed_for("fixes#1", bound + 1),
        claimed_for("fixes#2", bound - 60),
        // Open, and claimed with no known time: never stale.
        item("fixes#3", ItemState::Open, 1, false),
        item("fixes#4", ItemState::Claimed, 1, false),
    ]));

    let collected = collect(&input);

    assert_eq!(keys(&collected), ["stale-claim/fixes#1"]);
    let need = &collected.needs[0];
    assert_eq!(need.title(), "Claimed too long: fixes#1");
    assert_eq!(
        need.clear,
        "bongos queue close fixes#1 --reason \"<what you did>\""
    );
    assert_eq!(collected.complete, all_kinds());
}

#[test]
fn alert_needs_a_stale_claim_is_raised_once_however_often_it_is_collected_or_listed() {
    let records = Records::new();
    let settings = settings(true);
    let bound = stale_claim_bound(&settings);
    let mut input = inputs(&records, &settings);
    input.fix_items = Some(Ok(vec![
        claimed_for("fixes#1", bound + 1),
        claimed_for("fixes#1", bound + 5),
    ]));

    let first = collect(&input);
    let second = collect(&input);

    assert_eq!(keys(&first), ["stale-claim/fixes#1"]);
    assert_eq!(first, second, "the same need on every pass");
}

#[test]
fn alert_needs_two_folded_stops_of_one_item_are_one_need() {
    let records = Records::new();
    let settings = settings(true);
    let mut input = inputs(&records, &settings);
    input.time_limits = true;
    input.fix_items = Some(Ok(vec![time_limit_item("fixes#1", ItemState::Open, 2)]));
    let collected = collect(&input);
    assert_eq!(keys(&collected), ["time-limit/fixes#1"]);
    assert_eq!(collected.needs[0].evidence, ["run: 4242", "stops: 2"]);
}

#[test]
fn alert_needs_time_limits_off_gives_none_and_the_kind_stays_complete() {
    let records = Records::new();
    let settings = settings(true);
    let mut input = inputs(&records, &settings);
    input.time_limits = false;
    input.fix_items = Some(Ok(vec![time_limit_item("fixes#1", ItemState::Open, 1)]));
    let collected = collect(&input);
    assert!(collected.needs.is_empty(), "{:?}", keys(&collected));
    assert_eq!(collected.complete, all_kinds());
}

#[test]
fn alert_needs_no_fix_queue_gives_no_time_limit_needs_and_the_kind_stays_complete() {
    let records = Records::new();
    let settings = settings(false);
    let mut input = inputs(&records, &settings);
    input.time_limits = true;
    let collected = collect(&input);
    assert!(collected.needs.is_empty());
    assert_eq!(collected.complete, all_kinds());
}

#[test]
fn alert_needs_held_task_with_no_fix_may_be_released() {
    let mut records = Records::new();
    halt(&mut records, "t1", None);
    let read = held_tasks(&records, None);
    assert!(!read.unparsable);
    assert_eq!(read.tasks.len(), 1);
    let held = &read.tasks[0];
    assert_eq!(held.task, "t1");
    assert!(held.may_release());
    assert_eq!(held.held_by, None);
    assert_eq!(held.halted_at, None);
}

#[test]
fn alert_needs_held_task_held_by_a_fix_may_not_be_released_and_names_the_item() {
    let mut records = Records::new();
    halt(&mut records, "t1", Some("fixes#1"));
    let items = [item("fixes#1", ItemState::Open, 1, true)];
    let read = held_tasks(&records, Some(&items));
    let held = &read.tasks[0];
    assert!(!held.may_release());
    assert_eq!(held.held_by.as_deref(), Some("fixes#1"));
    assert!(held.person_fix);
    assert!(!held.fix_unseen);
    assert_eq!(held.reason.as_deref(), Some("attempts reached"));
}

/// The held line of task `t1`, held by `fixes#3` whose retry words are `retry`.
fn held_line_with_retry(retry: Option<&str>) -> String {
    let mut records = Records::new();
    halt(&mut records, "t1", Some("fixes#3"));
    let items = [FixItem {
        retry: retry.map(str::to_string),
        ..item("fixes#3", ItemState::Open, 1, false)
    }];
    let view = HeldView::from_records(&records, Some(&items));
    let lines = view.lines(60, 0);
    lines
        .into_iter()
        .find(|line| line.contains("t1:"))
        .expect("the held line")
}

#[test]
fn alert_needs_held_line_shows_the_holding_items_retry_words() {
    let waits = held_line_with_retry(Some("waits for a new release or definitions"));
    assert!(
        waits.contains("held by fix fixes#3, waits for a new release or definitions"),
        "{waits}"
    );
    let timed = held_line_with_retry(Some("next retry at 2027-01-01 14:20 UTC"));
    assert!(
        timed.contains("held by fix fixes#3, next retry at 2027-01-01 14:20 UTC"),
        "{timed}"
    );
}

#[test]
fn alert_needs_held_line_without_a_retry_record_is_unchanged() {
    assert_eq!(
        held_line_with_retry(None),
        "    t1: class runner-lost, attempts 3, reason: attempts reached, held by fix fixes#3"
    );
}

#[test]
fn alert_needs_held_tasks_leave_out_lane_held_and_not_halted_records() {
    let mut records = Records::new();
    put(
        &mut records,
        RecordKey::Task("t1".to_string()),
        "engine = \"hosted-build-1\"\nlane = \"build-1\"\nstate = \"halted\"\n",
    );
    put(
        &mut records,
        RecordKey::Task("t2".to_string()),
        "state = \"running\"\n",
    );
    halt(&mut records, "t3", None);
    let read = held_tasks(&records, None);
    let names: Vec<&str> = read.tasks.iter().map(|held| held.task.as_str()).collect();
    assert_eq!(names, ["t3"]);
}

#[test]
fn alert_needs_held_tasks_flag_an_unparsable_task_record() {
    let mut records = Records::new();
    put(
        &mut records,
        RecordKey::Task("t1".to_string()),
        "state = [unterminated",
    );
    let read = held_tasks(&records, None);
    assert!(read.unparsable);
    assert!(read.tasks.is_empty());
}

#[test]
fn alert_needs_rendered_needs_of_a_fixture_set_are_unchanged() {
    let mut records = Records::new();
    halt(&mut records, "a", None);
    halt(&mut records, "b", Some("fixes#1"));
    halt(&mut records, "c", Some("fixes#2"));
    halt(&mut records, "d", Some("fixes#9"));
    put(
        &mut records,
        RecordKey::Hosted("evidence-5".to_string()),
        "run = \"5\"\ntask = \"a\"\nreason = \"gone\"\nevents = [\"e1\", \"e2\"]\n",
    );
    let settings = settings(true);
    let mut input = inputs(&records, &settings);
    input.fix_items = Some(Ok(vec![
        item("fixes#1", ItemState::Open, 1, true),
        item("fixes#2", ItemState::Claimed, 1, false),
    ]));
    let collected = collect(&input);
    let rendered: Vec<String> = collected
        .needs
        .iter()
        .map(|need| {
            format!(
                "{}|{}|{}|{:?}|{}",
                need.kind.word(),
                need.subject,
                need.reason,
                need.evidence,
                need.clear
            )
        })
        .collect();
    assert_eq!(
        rendered,
        [
            "needs-you|a|Task a is halted on GitHub-hosted lanes and no fix holds it|[\"reason: gone\", \"class: runner-lost\", \"attempts: 3\", \"e1\", \"e2\"]|bongos github release a",
            "needs-you|b|Task b is held by fix fixes#1, which only a person can answer|[\"class: runner-lost\", \"attempts: 3\"]|bongos queue close fixes#1 --reason \"<what you did>\"",
        ]
    );
    assert!(!collected.complete.contains(&NeedKind::NeedsYou));
}

#[test]
fn alert_needs_released_unowned_record_is_listed_and_an_owned_one_is_not() {
    use bongos_hosted_model::acted::{ActedBy, Actor};
    let by = |at: u64| ActedBy {
        actor: Actor::Person {
            name: "kyle".to_string(),
        },
        at,
        reason: "try again".to_string(),
    };
    let body = |lane: Option<&str>, at: u64| {
        let mut table = toml::Table::new();
        if let Some(lane) = lane {
            table.insert("lane".to_string(), toml::Value::String(lane.to_string()));
        }
        table.insert(
            "released".to_string(),
            toml::Value::try_from(by(at)).unwrap(),
        );
        toml::to_string(&table).unwrap()
    };
    let mut records = Records::new();
    put(
        &mut records,
        RecordKey::Task("a".to_string()),
        &body(None, 1_700_000_000),
    );
    put(
        &mut records,
        RecordKey::Task("b".to_string()),
        &body(None, 1_700_000_500),
    );
    put(
        &mut records,
        RecordKey::Task("owned".to_string()),
        &body(Some("build-1"), 1_700_000_900),
    );
    halt(&mut records, "h", None);
    let read = held_tasks(&records, None);
    assert_eq!(
        read.released,
        [
            ("b".to_string(), by(1_700_000_500)),
            ("a".to_string(), by(1_700_000_000))
        ]
    );
    assert_eq!(read.tasks.len(), 1);
    assert_eq!(read.tasks[0].released, None);
}

#[test]
fn alert_needs_window_routes_are_on_in_collect_and_named_in_the_body() {
    assert!(WINDOW_ROUTES);
    assert_eq!(
        release_route(WINDOW_ROUTES),
        Some("`github: release task` (C-c f G l)")
    );
    assert_eq!(
        clear_pause_route(WINDOW_ROUTES),
        Some("`github: clear pause` (C-c f G p)")
    );
    assert_eq!(
        release_route(true),
        Some("`github: release task` (C-c f G l)")
    );
    assert_eq!(
        clear_pause_route(true),
        Some("`github: clear pause` (C-c f G p)")
    );
    assert_eq!(release_route(false), None);
    assert_eq!(clear_pause_route(false), None);

    let mut records = Records::new();
    halt(&mut records, "t1", None);
    let settings = settings(false);
    let mut input = inputs(&records, &settings);
    input.pause_seen = Some(PauseInput {
        ends_in_minutes: 30,
        first_seen_age_minutes: settings.timing.max_pause_minutes + 1,
        stated_reset: false,
        agent_logged_out: false,
    });
    let collected = collect(&input);
    assert_eq!(
        keys(&collected),
        ["needs-you/t1", "dispatch-held/pause-over-limit"]
    );
    let windows: Vec<_> = collected
        .needs
        .iter()
        .map(|need| need.window.as_deref())
        .collect();
    assert_eq!(windows, [release_route(true), clear_pause_route(true)]);
    let scrub = |text: &str| text.to_string();
    let bodies: Vec<String> = collected
        .needs
        .iter()
        .map(|need| {
            bongos_hosted_model::alerts::render_body("p", need, 1, NOW, &scrub).expect("renders")
        })
        .collect();
    assert!(
        bodies[0]
            .contains("To clear it, in the window run `github: release task` (C-c f G l), or run:")
    );
    assert!(bodies[0].contains("bongos github release t1"));
    assert!(
        bodies[1]
            .contains("To clear it, in the window run `github: clear pause` (C-c f G p), or run:")
    );
    assert!(bodies[1].contains("bongos github clear-pause"));
}

#[test]
fn alert_needs_queue_close_set_up_and_cancel_run_window_routes_are_on() {
    let mut records = Records::new();
    halt(&mut records, "t1", Some("fixes#1"));
    let mut settings = settings(true);
    settings.switches.dispatch = true;
    let depth = settings.self_healing.repair_depth;
    let lines = [line("overrun", "12", "overrun:12:job", false)];
    let mut input = inputs(&records, &settings);
    input.fix_items = Some(Ok(vec![
        item("fixes#1", ItemState::Open, 1, true),
        item("fixes#2", ItemState::Exhausted, depth, false),
        time_limit_item("fixes#3", ItemState::Open, 1),
    ]));
    input.time_limits = true;
    input.hold = Some(Hold::VerifyNotPassed);
    input.watch = &lines;
    let windows = |collected: &Collected| -> Vec<(String, Option<String>)> {
        collected
            .needs
            .iter()
            .map(|need| (need.key(), need.window.clone()))
            .collect()
    };
    let route = |text: &str| Some(text.to_string());
    assert_eq!(
        windows(&collect(&input)),
        [
            ("needs-you/t1".to_string(), route(QUEUE_CLOSE_ROUTE)),
            (
                "repair-exhausted/fixes#2".to_string(),
                route(QUEUE_CLOSE_ROUTE)
            ),
            ("dispatch-held/verify".to_string(), route(SET_UP_ROUTE)),
            ("watcher/overrun:12".to_string(), route(CANCEL_RUN_ROUTE)),
            ("time-limit/fixes#3".to_string(), route(QUEUE_CLOSE_ROUTE)),
        ]
    );
    assert_eq!(QUEUE_CLOSE_ROUTE, "`queue: close`");
    assert_eq!(SET_UP_ROUTE, "`github: set up`");
    assert_eq!(CANCEL_RUN_ROUTE, "`github: cancel run`");

    let failed = failed_verify();
    input.verify_failed = Some(&failed);
    let collected = collect(&input);
    let verify = collected
        .needs
        .iter()
        .find(|need| need.key() == "verify-failed/verify")
        .unwrap();
    assert_eq!(verify.window.as_deref(), Some(SET_UP_ROUTE));
}

#[test]
fn needs_a_kind_held_by_failures_before_a_claim_is_one_dispatch_held_need_with_a_steady_key() {
    let records = Records::new();
    let settings = settings(false);
    let holds = vec![
        KindHold {
            kind: "feature".to_string(),
            failed: 3,
            reason: KindHoldReason::FailedBeforeClaim,
            newest_failed_age_minutes: 10,
            probe: false,
        },
        KindHold {
            kind: "feature".to_string(),
            failed: 3,
            reason: KindHoldReason::FailedBeforeClaim,
            newest_failed_age_minutes: 10,
            probe: false,
        },
    ];
    let mut input = inputs(&records, &settings);
    input.kind_holds = &holds;
    let first = collect(&input);
    assert_eq!(keys(&first), vec!["dispatch-held/kind-feature".to_string()]);
    assert_eq!(first.needs[0].kind, NeedKind::DispatchHeld);
    assert!(
        first.needs[0].evidence[0].contains("failed before claiming any work"),
        "{:?}",
        first.needs[0]
    );
    let second = collect(&input);
    assert_eq!(keys(&second), keys(&first));
    assert_eq!(second.needs, first.needs);
    // No hold, no need.
    input.kind_holds = &[];
    assert!(collect(&input).needs.is_empty());
}

#[test]
fn alert_needs_rendered_needs_of_each_fix_state_are_unchanged() {
    let records = Records::new();
    let settings = settings(true);
    let depth = settings.self_healing.repair_depth;
    let bound = stale_claim_bound(&settings);
    let mut rendered: Vec<String> = Vec::new();
    for state in [
        ItemState::Open,
        ItemState::Claimed,
        ItemState::Done,
        ItemState::Exhausted,
        ItemState::Closed,
    ] {
        let mut input = inputs(&records, &settings);
        input.time_limits = true;
        input.fix_items = Some(Ok(vec![
            item("fixes#1", state, depth, false),
            time_limit_item("fixes#2", state, 1),
            FixItem {
                retry: None,
                parked: false,
                claimed_at: Some(NOW - bound - 1),
                ..item("fixes#3", state, 1, false)
            },
        ]));
        let collected = collect(&input);
        for need in &collected.needs {
            rendered.push(format!(
                "{state:?}|{}|{}|{}|{:?}|{}",
                need.kind.word(),
                need.subject,
                need.reason,
                need.evidence,
                need.clear
            ));
        }
    }
    assert_eq!(
        rendered,
        [
            "Open|time-limit|fixes#2|job time limit reached: run nightly (4242)|[\"run: 4242\", \"stops: 1\"]|bongos queue close fixes#2 --reason \"<what you did>\"",
            "Claimed|time-limit|fixes#2|job time limit reached: run nightly (4242)|[\"run: 4242\", \"stops: 1\"]|bongos queue close fixes#2 --reason \"<what you did>\"",
            "Claimed|stale-claim|fixes#3|Fix fixes#3 has been claimed for 420 minutes, longer than a hosted job can run|[\"claimed: 2033-05-17 20:33 UTC\", \"bound: 420 minutes\"]|bongos queue close fixes#3 --reason \"<what you did>\"",
            "Exhausted|repair-exhausted|fixes#1|Fix fixes#1 ran out of repair attempts at depth 2|[\"reason: attempts reached\", \"stops: 2\", \"holds tasks: t1\"]|bongos queue close fixes#1 --reason \"<what you did>\"",
        ]
    );
}

/// The retry words of an exhausted root, as the queue record says them.
const RETRY: &str = "exhausted (fix); next retry at 2027-01-01 14:20 UTC, round 2 of 4, or at the \
                     next release or definitions change";

fn exhausted_with(retry: Option<&str>, parked: bool, depth: u32) -> FixItem {
    FixItem {
        retry: retry.map(str::to_string),
        parked,
        before_tasks: vec!["t1".to_string(), "t2".to_string()],
        ..item("fixes#3", ItemState::Exhausted, depth, false)
    }
}

#[test]
fn alert_needs_repair_exhausted_names_the_next_retry_round_and_change() {
    let records = Records::new();
    let settings = settings(true);
    let depth = settings.self_healing.repair_depth;
    let mut input = inputs(&records, &settings);
    input.fix_items = Some(Ok(vec![exhausted_with(Some(RETRY), false, depth)]));
    let collected = collect(&input);
    assert_eq!(keys(&collected), ["repair-exhausted/fixes#3"]);
    let need = &collected.needs[0];
    assert_eq!(
        need.reason,
        format!("Fix fixes#3 ran out of repair attempts at depth 2; {RETRY}")
    );
    assert!(need.reason.contains("next retry at 2027-01-01 14:20 UTC"));
    assert!(need.reason.contains("round 2 of 4"));
    assert!(
        need.reason
            .contains("or at the next release or definitions change")
    );
    let release = release_route(WINDOW_ROUTES).expect("a route");
    assert_eq!(
        need.evidence,
        [
            "reason: attempts reached".to_string(),
            "stops: 2".to_string(),
            "holds tasks: t1, t2".to_string(),
            format!("retry: {RETRY}"),
            format!("Free it now: {release} or `bongos github release <task>` for each held task"),
        ]
    );
    assert_eq!(
        need.clear,
        "bongos queue close fixes#3 --reason \"<what you did>\""
    );
    assert_eq!(need.window.as_deref(), Some(QUEUE_CLOSE_ROUTE));
}

#[test]
fn alert_needs_a_depth_two_repair_shows_the_retry_record_of_its_root() {
    let records = Records::new();
    let settings = settings(true);
    let depth = settings.self_healing.repair_depth;
    let mut input = inputs(&records, &settings);
    let root = FixItem {
        retry: Some(RETRY.to_string()),
        before_tasks: vec!["t1".to_string()],
        ..item("fixes#1", ItemState::Exhausted, 0, false)
    };
    let repair = FixItem {
        subject: Some("fixes#1".to_string()),
        retry: None,
        ..item("fixes#3", ItemState::Exhausted, depth, false)
    };
    input.fix_items = Some(Ok(vec![root, repair]));
    let collected = collect(&input);
    let need = collected
        .needs
        .iter()
        .find(|need| need.subject == "fixes#3")
        .expect("the repair's need");
    assert!(
        need.reason.ends_with(&format!("; {RETRY}")),
        "{}",
        need.reason
    );
    assert!(need.evidence.contains(&format!("retry: {RETRY}")));
    assert!(
        need.evidence
            .iter()
            .any(|line| line.starts_with("Free it now"))
    );
}

#[test]
fn alert_needs_many_held_tasks_keep_the_free_it_now_line_inside_the_bounded_evidence() {
    let records = Records::new();
    let settings = settings(true);
    let depth = settings.self_healing.repair_depth;
    let mut input = inputs(&records, &settings);
    let tasks: Vec<String> = (1..=7)
        .map(|n| format!("task-with-a-long-name-{n}"))
        .collect();
    input.fix_items = Some(Ok(vec![FixItem {
        before_tasks: tasks,
        ..exhausted_with(Some(RETRY), false, depth)
    }]));
    let collected = collect(&input);
    let evidence = &collected.needs[0].evidence;
    let free: Vec<&String> = evidence
        .iter()
        .filter(|line| line.starts_with("Free it now"))
        .collect();
    assert_eq!(
        free.len(),
        1,
        "one line for all the held tasks: {evidence:?}"
    );
    let bounded = bongos_hosted_model::alerts::bound_evidence(evidence);
    assert_eq!(
        bounded
            .iter()
            .filter(|line| line.starts_with("Free it now"))
            .count(),
        1,
        "{bounded:?}"
    );
    assert_eq!(
        bounded.last().map(String::as_str),
        Some(free[0].as_str()),
        "the route line is whole: {bounded:?}"
    );
}

#[test]
fn alert_needs_a_parked_item_is_repair_exhausted_at_any_depth() {
    let records = Records::new();
    let settings = settings(true);
    let mut input = inputs(&records, &settings);
    input.fix_items = Some(Ok(vec![exhausted_with(
        Some("exhausted (diagnosis); waits for a new release or definitions"),
        true,
        1,
    )]));
    let collected = collect(&input);
    assert_eq!(keys(&collected), ["repair-exhausted/fixes#3"]);
    assert_eq!(
        collected.needs[0].reason,
        "Fix fixes#3 ran out of repair attempts at depth 1; exhausted (diagnosis); waits for a new \
         release or definitions"
    );
    // Not parked and not at full depth: no need.
    input.fix_items = Some(Ok(vec![exhausted_with(Some(RETRY), false, 1)]));
    assert!(collect(&input).needs.is_empty());
}

#[test]
fn alert_needs_with_retries_off_the_repair_exhausted_text_is_today_s() {
    let records = Records::new();
    let settings = settings(true);
    let depth = settings.self_healing.repair_depth;
    let mut input = inputs(&records, &settings);
    input.fix_items = Some(Ok(vec![exhausted_with(None, false, depth)]));
    let collected = collect(&input);
    let need = &collected.needs[0];
    assert_eq!(
        need.reason,
        "Fix fixes#3 ran out of repair attempts at depth 2"
    );
    assert_eq!(
        need.evidence,
        [
            "reason: attempts reached".to_string(),
            "stops: 2".to_string(),
            "holds tasks: t1, t2".to_string(),
        ]
    );
}

#[test]
fn alert_needs_a_logged_out_pause_names_the_agent_token_until_it_ends() {
    let records = Records::new();
    let settings = settings(false);
    let limit = settings.timing.max_pause_minutes;
    let mut input = inputs(&records, &settings);
    let pause = |ends_in_minutes, agent_logged_out| PauseInput {
        ends_in_minutes,
        first_seen_age_minutes: limit + 100,
        stated_reset: false,
        agent_logged_out,
    };

    input.pause_seen = Some(pause(30, true));
    let needs = collect(&input).needs;
    assert_eq!(
        needs.len(),
        1,
        "only the logged-out need, not also over-limit"
    );
    assert_eq!(needs[0].kind, NeedKind::DispatchHeld);
    assert_eq!(needs[0].subject, AGENT_LOGGED_OUT);
    assert!(needs[0].reason.contains("agent token"));
    assert!(needs[0].title().contains("agent token"));

    input.pause_seen = Some(pause(30, false));
    let needs = collect(&input).needs;
    assert_eq!(needs.len(), 1);
    assert_eq!(needs[0].subject, PAUSE_OVER_LIMIT);

    input.pause_seen = Some(pause(0, true));
    assert!(collect(&input).needs.is_empty(), "expired");
}
