//! The texts the show actions open: `trigger: show`, `hook: show` and `pool: dump` are plain
//! functions of the facts the Lanes view's sections read (and, for a trigger's next slot, of the
//! writer's `trigger list` answer), so what they say can be checked without a window. The time
//! each is measured to is in the facts.

use std::collections::BTreeMap;
use std::time::Duration;

use bongos_pools_model::{Action, On, effective_schedule, lane_fields};
use serde_json::Value;

use crate::hooks::{HookRecord, hook_decls};
use crate::lanes_sections::{
    ViewFacts, duration_text, last_firing, layer_text, next_firing, on_text, pool_rows,
};
use crate::trigger_scheduler::slot_label;
use crate::triggers::{FiringKind, HistoryEntry, parse_stamp};

/// How many of a trigger's last firings `trigger: show` lists.
pub const HISTORY_SHOWN: usize = 10;

/// How many lines of a hook's output `hook: show` keeps.
const OUTPUT_LINES: usize = 12;

fn action_text(action: &Action) -> String {
    match action {
        Action::Workflow { workflow, task, .. } => match task {
            Some(task) => format!("run workflow {workflow} on task {task}"),
            None => format!("run workflow {workflow}"),
        },
        Action::Push { queue, .. } => format!("push an item onto queue {queue}"),
        Action::Dispatcher => "start the lanes".to_string(),
    }
}

fn kind_word(kind: FiringKind) -> &'static str {
    match kind {
        FiringKind::Scheduled => "scheduled",
        FiringKind::Event => "event",
        FiringKind::Manual => "manual",
        FiringKind::Missed => "missed",
    }
}

fn history_line(entry: &HistoryEntry, facts: &ViewFacts) -> String {
    let mut line = format!("    {}  {}", entry.at, kind_word(entry.firing));
    if let Some(slot) = entry.slot.as_deref().and_then(parse_stamp) {
        line.push_str(&format!(" slot {}", slot_label(&slot, facts.zone)));
    }
    if let Some(by) = &entry.by {
        line.push_str(&format!(" by {by}"));
    }
    if let Some(key) = &entry.key {
        line.push_str(&format!(" key {key}"));
    }
    match (&entry.result, &entry.note) {
        (Some(result), _) => line.push_str(&format!(": {}", result.text())),
        (None, Some(note)) => line.push_str(&format!(": {note}")),
        (None, None) => line.push_str(": in flight"),
    }
    line
}

/// The text of `trigger: show`: each trigger's title, `on`, action, next firing with the layer of
/// its schedule, last firing and result, and its last ten history entries. `host_next` is what the
/// writer's `trigger list` says of each timer's next slot; without it (no writer reached) the next
/// slot is worked out from the facts.
pub fn trigger_show_text(
    facts: &ViewFacts,
    host_next: Option<&BTreeMap<String, Option<String>>>,
) -> String {
    let decls = facts.trigger_decls();
    if decls.is_empty() {
        return "No trigger is declared.\n".to_string();
    }
    let mut text = String::new();
    for decl in &decls {
        match &decl.title {
            Some(title) => text.push_str(&format!("{}: {title}\n", decl.name)),
            None => text.push_str(&format!("{}\n", decl.name)),
        }
        text.push_str(&format!("  on: {}\n", on_text(&decl.on)));
        text.push_str(&format!("  action: {}\n", action_text(&decl.action)));
        let next = match (&decl.on, host_next.and_then(|next| next.get(&decl.name))) {
            (On::Timer(default), Some(slot)) => {
                let layer = layer_text(
                    facts
                        .effective
                        .get(&decl.name)
                        .cloned()
                        .unwrap_or_else(|| effective_schedule(None, default, decl.catch_up))
                        .layer,
                );
                match slot.as_deref().and_then(parse_stamp) {
                    Some(slot) => format!("next {} ({layer})", slot_label(&slot, facts.zone)),
                    None => format!("no next slot ({layer})"),
                }
            }
            _ => next_firing(decl, facts).unwrap_or_else(|| "next: when it happens".to_string()),
        };
        text.push_str(&format!("  {next}\n"));
        text.push_str(&format!("  {}\n", last_firing(decl, facts)));
        let history = facts
            .records
            .get(&decl.name)
            .map(|record| record.history.as_slice())
            .unwrap_or_default();
        if history.is_empty() {
            text.push_str("  no firings yet\n");
        } else {
            text.push_str(&format!("  last {HISTORY_SHOWN} firings, oldest first:\n"));
            let skip = history.len().saturating_sub(HISTORY_SHOWN);
            for entry in &history[skip..] {
                text.push_str(&history_line(entry, facts));
                text.push('\n');
            }
        }
        text.push('\n');
    }
    text
}

/// The text of `hook: show`: each lane kind's hooks by point, and for each lane of the kind the
/// last run of each hook (when it ended, its exit, how long it took) with the tail of its output.
pub fn hook_show_text(facts: &ViewFacts, records: &BTreeMap<String, HookRecord>) -> String {
    let Some(table) = facts.lane_table() else {
        return "No lane kind declares a hook.\n".to_string();
    };
    let Ok(kinds) = lane_fields(table) else {
        return "The lane table cannot be read.\n".to_string();
    };
    let mut text = String::new();
    for (kind, fields) in &kinds {
        if fields.hooks.is_empty() {
            continue;
        }
        let Ok(hooks) = hook_decls(table, kind) else {
            continue;
        };
        text.push_str(&format!("lane kind {kind}\n"));
        for hook in hooks.values() {
            match hook.every {
                Some(every) => text.push_str(&format!(
                    "  {}  {}  every {}\n",
                    hook.point,
                    hook.run,
                    duration_text(every)
                )),
                None => text.push_str(&format!("  {}  {}\n", hook.point, hook.run)),
            }
            let mut ran = false;
            for (key, record) in records {
                let Some((lane, point)) = key.split_once('/') else {
                    continue;
                };
                let of_kind = lane
                    .rsplit_once('-')
                    .is_some_and(|(lane_kind, _)| lane_kind == kind);
                if point != hook.point || !of_kind {
                    continue;
                }
                ran = true;
                text.push_str(&format!("    {lane}: {}\n", run_text(record, facts)));
                for line in tail_lines(&record.output_tail) {
                    text.push_str(&format!("      | {line}\n"));
                }
            }
            if !ran {
                text.push_str("    never ran\n");
            }
        }
        text.push('\n');
    }
    if text.is_empty() {
        text.push_str("No lane kind declares a hook.\n");
    }
    text
}

fn run_text(record: &HookRecord, facts: &ViewFacts) -> String {
    let ended = parse_stamp(&record.ended);
    let took = match (parse_stamp(&record.started), ended) {
        (Some(started), Some(ended)) => Some((ended - started).to_std().unwrap_or(Duration::ZERO)),
        _ => None,
    };
    let when = match ended {
        Some(ended) => format!(
            "ran {} ago",
            duration_text((facts.now - ended).to_std().unwrap_or(Duration::ZERO))
        ),
        None => format!("ran at {}", record.ended),
    };
    let exit = match (record.timed_out, record.exit) {
        (true, _) => "timed out".to_string(),
        (false, Some(code)) => format!("exit {code}"),
        (false, None) => "no exit code".to_string(),
    };
    match took {
        Some(took) => format!("{when}, {exit}, took {}", duration_text(took)),
        None => format!("{when}, {exit}"),
    }
}

fn tail_lines(output: &str) -> Vec<&str> {
    let lines: Vec<&str> = output.lines().collect();
    lines[lines.len().saturating_sub(OUTPUT_LINES)..].to_vec()
}

/// The text `pool: dump` writes: the rows of the Pools section as of the facts' time.
pub fn pools_dump_text(facts: &ViewFacts) -> String {
    let mut text = format!("pools as of {}\n", facts.now.to_rfc3339());
    let rows = pool_rows(facts);
    if rows.is_empty() {
        text.push_str("no pool is declared\n");
    }
    for row in rows {
        text.push_str(&row.text);
        text.push('\n');
    }
    text
}

/// A hold of a pool, as the `pool status` document names it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HoldFacts {
    /// `pool#ticket`, which `release` takes.
    pub id: String,
    pub pool: String,
    pub holder: String,
    pub held: Duration,
}

impl HoldFacts {
    /// The line the picker offers.
    pub fn label(&self) -> String {
        format!(
            "{}  held by {} for {}",
            self.id,
            self.holder,
            duration_text(self.held)
        )
    }
}

/// The holds of a `pools-status 1` document, as of `now_ms` (milliseconds since the epoch).
pub fn holds_of(status: &Value, now_ms: u64) -> Vec<HoldFacts> {
    let mut holds = Vec::new();
    for pool in status["pools"].as_array().into_iter().flatten() {
        let name = pool["name"].as_str().unwrap_or_default();
        for hold in pool["holds"].as_array().into_iter().flatten() {
            let Some(id) = hold["id"].as_str() else {
                continue;
            };
            let since = hold["since"].as_u64().unwrap_or(now_ms);
            holds.push(HoldFacts {
                id: id.to_string(),
                pool: name.to_string(),
                holder: hold["holder"].as_str().unwrap_or("unknown").to_string(),
                held: Duration::from_millis(now_ms.saturating_sub(since)),
            });
        }
    }
    holds
}

/// What `pool: release` asks before it frees a hold.
pub fn release_question(hold: &HoldFacts) -> String {
    format!(
        "Release {} held by {} for {}? The holder keeps running.",
        hold.pool,
        hold.holder,
        duration_text(hold.held)
    )
}

/// The writer's next slot of each trigger, by name, from a `triggers 1` document.
pub fn next_slots(doc: &Value) -> BTreeMap<String, Option<String>> {
    doc["triggers"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|trigger| {
            Some((
                trigger["name"].as_str()?.to_string(),
                trigger["next_slot"].as_str().map(str::to_string),
            ))
        })
        .collect()
}

/// What the settings page shows of the focused project under "Pools", "Queues" and "Triggers":
/// each effective value with the layer it comes from (the project's definitions, or the user's
/// settings). The project's own values are read-only there; only the user's are edited.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EffectiveLines {
    pub project: String,
    pub pools: Vec<String>,
    pub queues: Vec<String>,
    pub triggers: Vec<String>,
    /// The project's `[pipeline] enabled` in its lanes.toml (off with no table or no file).
    pub pipeline: bool,
    /// The user setting `lanes.pipelining` is off, so the `[pipeline]` table is read and ignored.
    /// Set by the settings page, which reads the setting; `effective_lines` leaves it false.
    pub pipelining_ignored: bool,
}

/// The effective values of `facts`' project. `queue_max_attempts` is the user's
/// `queues.max_attempts`, which a queue's own `max_attempts` wins over.
pub fn effective_lines(
    project: &str,
    facts: &ViewFacts,
    queue_max_attempts: u32,
) -> EffectiveLines {
    let mut pools = crate::lanes_sections::pool_summary(facts);
    for decl in facts.pool_decls() {
        let own = decl
            .max_hold
            .as_deref()
            .and_then(|text| bongos_pools_model::parse_duration(text).ok());
        let line = match (own, facts.max_hold) {
            (Some(limit), _) => format!(
                "{}: max hold {} (definition)",
                decl.name,
                duration_text(limit)
            ),
            (None, Some(limit)) => format!(
                "{}: max hold {} (user setting pools.max_hold)",
                decl.name,
                duration_text(limit)
            ),
            (None, None) => format!("{}: no max hold", decl.name),
        };
        pools.push(line);
    }
    let queues = facts
        .queue_decls()
        .iter()
        .map(|decl| match decl.max_attempts {
            Some(max) => format!("{}: {max} attempts (definition)", decl.name),
            None => format!(
                "{}: {queue_max_attempts} attempts (user setting queues.max_attempts)",
                decl.name
            ),
        })
        .collect();
    EffectiveLines {
        project: project.to_string(),
        pools,
        queues,
        triggers: crate::lanes_sections::trigger_summary(facts),
        pipeline: facts
            .lane_table()
            .and_then(|text| bongos_lanes_model::parse(text).ok())
            .is_some_and(|table| table.pipeline.enabled),
        pipelining_ignored: false,
    }
}
