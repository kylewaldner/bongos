use serde_json::json;

use crate::context::*;
use crate::heal::HealLine;

fn assistant(input: u64, read: u64, write: u64) -> String {
    json!({"type": "assistant", "message": {"content": [], "usage": {
        "input_tokens": input, "output_tokens": 9,
        "cache_read_input_tokens": read, "cache_creation_input_tokens": write}}})
    .to_string()
}

#[test]
fn context_percent_needs_the_tier_window() {
    assert_eq!(context_percent(60_000, Some(200_000)), Some(30));
    assert_eq!(context_percent(199_999, Some(200_000)), Some(99));
    assert_eq!(context_percent(60_000, None), None);
    assert_eq!(context_percent(60_000, Some(0)), None);
}

#[test]
fn hand_off_needs_a_percent_past_the_limit_and_a_next_step() {
    assert!(should_hand_off(Some(61), 60, true));
    assert!(!should_hand_off(Some(60), 60, true));
    assert!(!should_hand_off(Some(90), 60, false));
    assert!(!should_hand_off(None, 60, true));
}

#[test]
fn the_generation_bump_resets_the_context() {
    let line = HealLine {
        generation: 2,
        assigned_at: 10,
        notes_lines: 40,
        context_peak: 75,
        last_heal: Some(5),
    };
    let next = next_generation(&line, 99);
    assert_eq!(next.generation, 3);
    assert_eq!(next.assigned_at, 99);
    assert_eq!(next.context_peak, 0);
    assert_eq!(next.notes_lines, 40);
    assert_eq!(next.last_heal, Some(5));
}

#[test]
fn the_peak_is_the_largest_turn() {
    let lines = [
        assistant(10, 100, 5),
        "not json".to_string(),
        json!({"type": "user"}).to_string(),
        assistant(20, 400, 0),
        assistant(5, 50, 1),
        json!({"type": "result", "usage": {"input_tokens": 999, "cache_read_input_tokens": 9999}})
            .to_string(),
    ];
    assert_eq!(
        peak_prompt_tokens(lines.iter().map(String::as_str)),
        Some(420)
    );
    assert_eq!(peak_prompt_tokens(["{}"]), None);
}

#[test]
fn without_per_turn_usage_the_totals_are_the_upper_bound() {
    let totals = bongos_workflow_model::Tokens {
        input: 120,
        output: 45,
        cache_read: 300,
        cache_write: 60,
    };
    assert_eq!(peak_or_upper_bound(["{}"], Some(&totals)), Some(480));
    assert_eq!(peak_or_upper_bound(["{}"], None), None);
    let lines = [assistant(1, 2, 3)];
    assert_eq!(
        peak_or_upper_bound(lines.iter().map(String::as_str), Some(&totals)),
        Some(6)
    );
}
