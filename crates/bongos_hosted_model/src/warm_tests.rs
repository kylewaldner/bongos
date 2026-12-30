use crate::cache_key::KeyError;
use crate::warm::*;

const NOW: u64 = 1_000_000;
const HOUR: u64 = 3600;

fn key(name: &str, first_budget: bool, has_entry: bool) -> CurrentKey {
    CurrentKey {
        key: format!("bongos.p.{name}.{:032x}", 7),
        first_budget,
        has_entry,
    }
}

fn run_for(keys: &[CurrentKey], hours_ago: u64) -> WarmRun {
    let names: Vec<&str> = keys.iter().map(|k| k.key.as_str()).collect();
    WarmRun {
        key_set: crate::cache_key::key_set(&names),
        started_at: NOW - hours_ago * HOUR,
        outcome: RunOutcome::Succeeded,
    }
}

fn run_with(keys: &[CurrentKey], seconds_ago: u64, outcome: RunOutcome) -> WarmRun {
    WarmRun {
        started_at: NOW - seconds_ago,
        outcome,
        ..run_for(keys, 0)
    }
}

fn changed_key_profile(runs: Vec<WarmRun>) -> ProfileWarm {
    let mut p = profile("p");
    p.current_tip = Ok("bbb".to_string());
    p.keys = Some(Ok(vec![key("target", true, false)]));
    p.completed = runs;
    p
}

fn profile(name: &str) -> ProfileWarm {
    let keys = vec![key("target", true, true)];
    ProfileWarm {
        profile: name.to_string(),
        every_hours: Some(24),
        live: false,
        completed: vec![run_for(&[key("old", true, true)], 2)],
        recorded_tip: Some("aaa".to_string()),
        current_tip: Ok("aaa".to_string()),
        keys: Some(Ok(keys)),
    }
}

fn input(profiles: Vec<ProfileWarm>, free_jobs: u32) -> WarmInput {
    WarmInput {
        profiles,
        free_jobs,
        now: NOW,
    }
}

#[test]
fn warm_unchanged_tip_and_timer_not_due_asks_for_no_keys() {
    let mut p = profile("p");
    p.keys = None;
    assert!(!needs_keys(&p, NOW));
    let out = decide(&input(vec![p], 3));
    assert_eq!(out, WarmDecision::default());
}

#[test]
fn warm_changed_key_without_exact_entry_starts_key_changed() {
    let mut p = profile("p");
    p.current_tip = Ok("bbb".to_string());
    p.keys = Some(Ok(vec![key("target", true, false)]));
    assert!(needs_keys(&p, NOW));
    let out = decide(&input(vec![p], 1));
    assert_eq!(out.starts.len(), 1);
    assert_eq!(out.starts[0].reason, "key changed");
    assert_eq!(out.starts[0].profile, "p");
    assert_eq!(out.tips.get("p").map(String::as_str), Some("bbb"));
}

#[test]
fn warm_readme_only_push_starts_nothing_but_records_the_tip() {
    let mut p = profile("p");
    p.current_tip = Ok("bbb".to_string());
    let out = decide(&input(vec![p], 1));
    assert!(out.starts.is_empty());
    assert_eq!(out.tips.get("p").map(String::as_str), Some("bbb"));
}

#[test]
fn warm_timer_due_starts_timer() {
    let mut p = profile("p");
    p.completed = vec![run_for(&[key("target", true, true)], 25)];
    assert!(needs_keys(&p, NOW));
    // The key set of the old run is the same, but it is older than every_hours.
    let out = decide(&input(vec![p], 1));
    assert_eq!(out.starts.len(), 1);
    assert_eq!(out.starts[0].reason, "timer");
}

#[test]
fn warm_a_live_run_starts_nothing() {
    let mut p = profile("p");
    p.live = true;
    p.current_tip = Ok("bbb".to_string());
    p.keys = Some(Ok(vec![key("target", true, false)]));
    assert!(!needs_keys(&p, NOW));
    assert_eq!(decide(&input(vec![p], 1)), WarmDecision::default());
}

#[test]
fn warm_backoff_holds_only_the_same_key_set() {
    let new_keys = vec![key("target", true, false)];
    let mut p = profile("p");
    p.current_tip = Ok("bbb".to_string());
    p.keys = Some(Ok(new_keys.clone()));
    p.completed = vec![run_for(&new_keys, 3)];
    let out = decide(&input(vec![p.clone()], 1));
    assert!(out.starts.is_empty());
    assert_eq!(out.tips.get("p").map(String::as_str), Some("bbb"));

    // A run of another key set inside every_hours does not hold it back.
    p.completed = vec![run_for(&[key("other", true, true)], 3)];
    let out = decide(&input(vec![p.clone()], 1));
    assert_eq!(out.starts.len(), 1);

    // The same key set older than every_hours does not either.
    p.completed = vec![run_for(&new_keys, 30)];
    assert_eq!(decide(&input(vec![p], 1)).starts.len(), 1);
}

#[test]
fn warm_no_free_job_starts_nothing_and_keeps_the_tip_unrecorded() {
    let mut p = profile("p");
    p.current_tip = Ok("bbb".to_string());
    p.keys = Some(Ok(vec![key("target", true, false)]));
    let out = decide(&input(vec![p], 0));
    assert!(out.starts.is_empty());
    assert!(out.tips.is_empty());
}

#[test]
fn warm_a_missing_key_file_starts_nothing_and_reports() {
    let error = KeyError::MissingFile {
        cache: "target".to_string(),
        file: "Cargo.lock".to_string(),
    };
    let mut p = profile("p");
    p.current_tip = Ok("bbb".to_string());
    p.keys = Some(Err(error.clone()));
    let out = decide(&input(vec![p], 2));
    assert!(out.starts.is_empty());
    assert!(out.tips.is_empty());
    assert_eq!(out.report, vec![error.to_string()]);
}

#[test]
fn warm_a_first_warm_starts_with_that_reason() {
    let mut p = profile("p");
    p.completed.clear();
    p.recorded_tip = None;
    assert!(needs_keys(&p, NOW));
    let out = decide(&input(vec![p], 1));
    assert_eq!(out.starts.len(), 1);
    assert_eq!(out.starts[0].reason, "first warm");
    assert_eq!(out.starts[0].key_set.len(), 12);
}

#[test]
fn warm_two_profiles_compete_for_one_free_job() {
    let mut a = profile("a");
    let mut b = profile("b");
    for p in [&mut a, &mut b] {
        p.current_tip = Ok("bbb".to_string());
        p.keys = Some(Ok(vec![key("target", true, false)]));
    }
    let out = decide(&input(vec![a, b], 1));
    assert_eq!(out.starts.len(), 1);
    assert_eq!(out.starts[0].profile, "a");
    assert!(out.tips.contains_key("a"));
    assert!(!out.tips.contains_key("b"));
}

#[test]
fn warm_default_every_hours_is_a_day() {
    let mut p = profile("p");
    p.every_hours = None;
    p.completed = vec![run_for(&[key("target", true, true)], 23)];
    assert!(!needs_keys(&p, NOW));
    p.completed = vec![run_for(&[key("target", true, true)], 24)];
    assert!(needs_keys(&p, NOW));
}

#[test]
fn warm_parse_run_name_cases() {
    assert_eq!(
        parse_run_name("bongos warm rust abc123def456"),
        Some(("rust", "abc123def456"))
    );
    assert_eq!(parse_run_name("bongos warm rust"), None);
    assert_eq!(parse_run_name("bongos warm rust a b"), None);
    assert_eq!(parse_run_name("bongos warm  abc"), None);
    assert_eq!(parse_run_name("bongos warm rust "), None);
    assert_eq!(parse_run_name("other rust abc"), None);
    assert_eq!(parse_run_name(""), None);
    assert_eq!(run_name("rust", "abc"), "bongos warm rust abc");
    assert_eq!(
        parse_run_name(&run_name("rust", "abc")),
        Some(("rust", "abc"))
    );
}

#[test]
fn warm_a_failed_run_of_the_key_set_is_retried_after_the_delay() {
    let keys = [key("target", true, false)];
    let failed = run_with(&keys, 20 * 60, RunOutcome::Failed);
    let out = decide(&input(vec![changed_key_profile(vec![failed])], 1));
    assert_eq!(out.starts.len(), 1);
    assert_eq!(out.starts[0].reason, "key changed");
    assert_eq!(out.tips.get("p").map(String::as_str), Some("bbb"));
    assert!(out.report.is_empty());

    let ok = run_with(&keys, 20 * 60, RunOutcome::Succeeded);
    let out = decide(&input(vec![changed_key_profile(vec![ok])], 1));
    assert!(out.starts.is_empty());
    assert_eq!(out.tips.get("p").map(String::as_str), Some("bbb"));
}

#[test]
fn warm_a_recent_failed_run_waits_for_the_delay() {
    let keys = [key("target", true, false)];
    let failed = run_with(&keys, 300, RunOutcome::Failed);
    let out = decide(&input(vec![changed_key_profile(vec![failed])], 1));
    assert!(out.starts.is_empty());
    assert!(out.report.is_empty());
    assert_eq!(out.tips.get("p").map(String::as_str), Some("bbb"));
}

#[test]
fn warm_three_failed_runs_stop_retrying_and_report() {
    let keys = [key("target", true, false)];
    let runs = (1..=3)
        .map(|n| run_with(&keys, n * 1200, RunOutcome::Failed))
        .collect();
    let out = decide(&input(vec![changed_key_profile(runs)], 1));
    assert!(out.starts.is_empty());
    assert_eq!(out.tips.get("p").map(String::as_str), Some("bbb"));
    assert_eq!(out.report.len(), 1);
    assert!(out.report[0].contains("warm `p`"), "{:?}", out.report);
    assert!(out.report[0].contains("failed 3 times"), "{:?}", out.report);
}

#[test]
fn warm_a_cancelled_run_backs_off_like_a_success() {
    let keys = [key("target", true, false)];
    let cancelled = run_with(&keys, 20 * 60, RunOutcome::Cancelled);
    let out = decide(&input(vec![changed_key_profile(vec![cancelled])], 1));
    assert!(out.starts.is_empty());
    assert_eq!(out.tips.get("p").map(String::as_str), Some("bbb"));
}

#[test]
fn warm_a_failed_run_does_not_hide_a_due_timer_and_is_retried() {
    // No first-budget keys: only the timer can start a run. The newest non-failed run is old.
    let keys = [key("target", false, false)];
    let mut p = profile("p");
    p.keys = Some(Ok(keys.to_vec()));
    p.completed = vec![
        run_for(&[key("old", true, true)], 30),
        run_with(&keys, 20 * 60, RunOutcome::Failed),
    ];
    assert!(needs_keys(&p, NOW));
    let out = decide(&input(vec![p], 1));
    assert_eq!(out.starts.len(), 1);
    assert_eq!(out.starts[0].reason, "timer");
}

#[test]
fn warm_a_failed_run_is_retried_when_the_tip_is_unchanged() {
    let keys = [key("target", true, false)];
    let mut p = profile("p");
    p.keys = Some(Ok(keys.to_vec()));
    p.completed = vec![
        run_for(&[key("old", true, true)], 2),
        run_with(&keys, 20 * 60, RunOutcome::Failed),
    ];
    assert_eq!(p.recorded_tip, p.current_tip.clone().ok());
    assert!(needs_keys(&p, NOW));
    let out = decide(&input(vec![p], 1));
    assert_eq!(out.starts.len(), 1);
    assert_eq!(out.starts[0].reason, "key changed");
}
