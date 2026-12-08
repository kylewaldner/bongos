//! The size of a heal's context and the fresh healer: pure functions.
//!
//! Per-turn usage in the Claude stream: an `assistant` event carries `message.usage` with
//! `input_tokens`, `cache_read_input_tokens` and `cache_creation_input_tokens` (the same names the
//! `result` event's `usage` has, which the runner's fixtures do show). The prompt of a turn is
//! the sum of the three. Only the `result` event's names are checked against fixtures here;
//! the per-turn `assistant` shape is not, so [`peak_or_upper_bound`] falls back to the try's
//! token totals when a stream shows no per-turn usage.

use serde_json::Value;

use crate::heal::HealLine;
use crate::snapshot::Timestamp;

/// The prompt tokens of one `usage` object: input plus both cache fields. `None` when it is not
/// an object or has none of the three fields.
pub fn prompt_tokens(usage: &Value) -> Option<u64> {
    let object = usage.as_object()?;
    let fields = [
        "input_tokens",
        "cache_read_input_tokens",
        "cache_creation_input_tokens",
    ];
    let mut seen = false;
    let mut total = 0u64;
    for field in fields {
        if let Some(value) = object.get(field).and_then(Value::as_u64) {
            seen = true;
            total = total.saturating_add(value);
        }
    }
    seen.then_some(total)
}

/// The largest per-turn prompt size in a try's stream (`stream.jsonl` lines). `None` when no
/// `assistant` event carries usage.
pub fn peak_prompt_tokens<'a>(lines: impl IntoIterator<Item = &'a str>) -> Option<u64> {
    lines
        .into_iter()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .filter(|event| event.get("type").and_then(Value::as_str) == Some("assistant"))
        .filter_map(|event| prompt_tokens(event.get("message")?.get("usage")?))
        .max()
}

/// An upper bound of the peak from the try's token totals (`NodeFinished.tokens`): the totals
/// add every turn, so no single turn's prompt is larger.
pub fn upper_bound_from_totals(tokens: &bongos_workflow_model::Tokens) -> u64 {
    tokens
        .input
        .saturating_add(tokens.cache_read)
        .saturating_add(tokens.cache_write)
}

/// The peak of the stream when it shows per-turn usage, else the upper bound from the totals,
/// else `None`.
pub fn peak_or_upper_bound<'a>(
    lines: impl IntoIterator<Item = &'a str>,
    totals: Option<&bongos_workflow_model::Tokens>,
) -> Option<u64> {
    peak_prompt_tokens(lines).or_else(|| totals.map(upper_bound_from_totals))
}

/// The percent of the tier's context window a prompt of `peak_tokens` fills, rounded down. `None`
/// when the tier states no `context_tokens` (or states 0): the view then shows tokens.
pub fn context_percent(peak_tokens: u64, context_tokens: Option<u64>) -> Option<u32> {
    let window = context_tokens.filter(|window| *window > 0)?;
    let percent = u128::from(peak_tokens) * 100 / u128::from(window);
    Some(u32::try_from(percent).unwrap_or(u32::MAX))
}

/// Whether the coordinator hands the heal to a fresh healer: the try ended past the limit and
/// the heal goes on to another agent step. With no percent there is no hand-off.
pub fn should_hand_off(percent: Option<u32>, limit_percent: u32, heal_continues: bool) -> bool {
    heal_continues && percent.is_some_and(|percent| percent > limit_percent)
}

/// The line after a heal ended or handed off: one generation up, assigned `now`, no context
/// used. No session starts; the next heal starts from the brief.
pub fn next_generation(line: &HealLine, now: Timestamp) -> HealLine {
    HealLine {
        generation: line.generation + 1,
        assigned_at: now,
        context_peak: 0,
        ..line.clone()
    }
}
