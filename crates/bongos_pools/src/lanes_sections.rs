//! What the Lanes view and the `lanes: start` summary show of this feature: the Pools, Queues and
//! Triggers sections of the view (key contexts `LanesPoolsSection`, `LanesQueuesSection` and
//! `LanesTriggersSection`, each with its own focus handle, deeper than the view's `LanesView`) and
//! the summary's sections (declared pools, queues, triggers and hooks).
//!
//! Both read one [`ViewFacts`] a [`PoolsViewSource`] gives. The production source
//! ([`StoreViewSource`]) reads the project's state store and the machine file, which a client
//! window can open, plus the definitions of the verified commit (read in the background, kept
//! until the commit changes), so no broker or scheduler of this process is needed. Rows are made
//! by plain functions of the facts, with the time they are measured to inside them.
//!
//! - Pools: a row per pool (name, kind, scope, size and the layer that set it, the guard's reading
//!   against its threshold, how many hold and wait), then a row per holder (label, level, time
//!   held, flagged past the pool's `max_hold`), a row per waiter in line (place and time waited)
//!   and a row per warning of a machine pool. `enter` on a pool or a holder row opens the holder's
//!   run; on a waiter row, the waiter's run. `z` (`pool: release`) on a holder row asks to release that hold.
//! - Queues: a row per queue with its counts by state and the age of its oldest open item;
//!   `enter` asks for `queue: show`.
//! - Triggers: a row per trigger with its kind, its next firing and the layer of the schedule,
//!   its last firing and the result; `enter` asks for `trigger: show`.
//!
//! `queue: show`, `trigger: show` and `pool: release` are carried out by the handlers registered
//! with [`SectionActions`], which the feature's actions register; without one the view says the
//! action is not available.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::{Context as _, Result, bail};
use bongos_lanes::{SummarySection, SummarySections};
use bongos_lanes_ui::{LanesViewSection, LanesViewSections, SectionActions, SectionCommand};
use bongos_pools_model::{
    EffectiveSchedule, GuardCheck, GuardState, GuardValue, Item, ItemState, Level, Need, NeedMode,
    On, PoolDecl, PoolKind, PoolScope, PoolState, PoolTable, QUEUES_NAMESPACE, QueueDecl,
    ScheduleLayer, TriggerDecl, Waiter, effective_schedule, lane_fields, parse_duration,
    parse_need, parse_pools, parse_pulls, parse_queues, parse_triggers,
};
use bongos_project_repo::ProjectRepo;
use bongos_wait_graph::{ItemRef, WaitGraph};
use bongos_work::OpenProjectRepos;
use chrono::{DateTime, Utc};
use gpui::{App, Div, InteractiveElement as _, Stateful, Task};
use settings::Settings as _;

use crate::hooks::hook_decls;
use crate::machine_store::{LockWait, MACHINE_FILE, MachineFile, MachineStore, machine_store_dir};
use crate::participant::read_commit;
use crate::project_store::read_project_table;
use crate::queues::read_all_items;
use crate::store::StoreContext;
use crate::trigger_scheduler::{Zone, slot_after, slot_label};
use crate::triggers::{TriggerRecord, parse_stamp, read_all_records};
use crate::{PoolsSettings, trigger_book};

/// The key context of the Pools section.
pub const POOLS_CONTEXT: &str = "LanesPoolsSection";
/// The key context of the Queues section.
pub const QUEUES_CONTEXT: &str = "LanesQueuesSection";
/// The key context of the Triggers section.
pub const TRIGGERS_CONTEXT: &str = "LanesTriggersSection";

/// The action `enter` on a queue row asks for.
pub const QUEUE_SHOW: &str = "queue: show";
/// The action `enter` on a trigger row asks for.
pub const TRIGGER_SHOW: &str = "trigger: show";
/// The action `z` on a hold asks for.
pub const POOL_RELEASE: &str = "pool: release";

/// The texts of a verified commit's definitions the sections read.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct DefinitionTexts {
    pub pools: String,
    pub lanes: Option<String>,
    pub queues: String,
    pub triggers: String,
}

/// Everything the sections show, as of `now`.
#[derive(Debug, Clone)]
pub struct ViewFacts {
    pub now: DateTime<Utc>,
    /// The time zone the `at` times of timers are read in.
    pub zone: Zone,
    pub project_pools: PoolTable,
    pub machine: MachineFile,
    /// `pools.max_hold`, which a pool's own `max_hold` wins over.
    pub max_hold: Option<Duration>,
    pub items: Vec<Item>,
    pub records: BTreeMap<String, TriggerRecord>,
    /// The effective schedule of a timer trigger, where its project profile is known (the writer
    /// of this process); the declaration's own otherwise.
    pub effective: BTreeMap<String, EffectiveSchedule>,
    /// The commit's definitions; `None` until they are read.
    pub texts: Option<Arc<DefinitionTexts>>,
    /// Where the rows come from and how old they are, under a remote authority; `None` under
    /// local authority, where nothing is added to a row.
    pub source_note: Option<String>,
}

impl ViewFacts {
    pub(crate) fn pool_decls(&self) -> Vec<PoolDecl> {
        self.texts
            .as_ref()
            .and_then(|texts| parse_pools(&texts.pools).ok())
            .map(|parsed| parsed.decls)
            .unwrap_or_default()
    }

    pub(crate) fn queue_decls(&self) -> Vec<QueueDecl> {
        self.texts
            .as_ref()
            .and_then(|texts| parse_queues(&texts.queues).ok())
            .map(|parsed| parsed.decls)
            .unwrap_or_default()
    }

    pub(crate) fn trigger_decls(&self) -> Vec<TriggerDecl> {
        self.texts
            .as_ref()
            .and_then(|texts| parse_triggers(&texts.triggers).ok())
            .map(|parsed| parsed.decls)
            .unwrap_or_default()
    }

    pub(crate) fn lane_table(&self) -> Option<&str> {
        self.texts.as_ref().and_then(|texts| texts.lanes.as_deref())
    }
}

/// Where the sections read their facts from. It is asked at each refresh of the view and each
/// time the summary is made.
pub trait PoolsViewSource: Send + Sync {
    fn facts(&self, cx: &App) -> Result<ViewFacts>;

    /// The facts with the definitions in them: waits for the commit's files when they are not
    /// read yet. The actions, which show once, use it.
    fn load(&self, cx: &mut App) -> Task<Result<ViewFacts>> {
        Task::ready(self.facts(cx))
    }
}

/// What a key on a row asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    None,
    /// The run of a holder or a waiter.
    Run(String),
    /// A hold (`pool#ticket`, which `pool: release` takes) and its holder's run.
    Hold {
        id: String,
        run: Option<String>,
    },
    Queue(String),
    Trigger(String),
}

impl Target {
    /// What `enter` does on a row with this target.
    pub fn enter(&self) -> Option<SectionCommand> {
        match self {
            Target::None | Target::Hold { run: None, .. } => None,
            Target::Run(run) | Target::Hold { run: Some(run), .. } => {
                Some(SectionCommand::OpenRun(run.clone()))
            }
            Target::Queue(name) => Some(SectionCommand::Action {
                action: QUEUE_SHOW.to_string(),
                subject: name.clone(),
            }),
            Target::Trigger(name) => Some(SectionCommand::Action {
                action: TRIGGER_SHOW.to_string(),
                subject: name.clone(),
            }),
        }
    }
}

/// One row of a section: its text and what a key on it asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Row {
    pub text: String,
    pub target: Target,
    /// The key of the wait-graph item the row stands for (`wait: explain` takes it).
    pub item: Option<String>,
}

impl Row {
    fn new(text: String, target: Target) -> Row {
        Row {
            text,
            target,
            item: None,
        }
    }

    fn explaining(mut self, item: &ItemRef) -> Row {
        self.item = Some(item.key());
        self
    }
}

/// A time span as the views write it: `45s`, `12m`, `1h 20m`, `2d 3h`.
pub fn duration_text(span: Duration) -> String {
    let seconds = span.as_secs();
    let (big, small, big_unit, small_unit) = match seconds {
        0..=59 => return format!("{seconds}s"),
        60..=3599 => return format!("{}m", seconds / 60),
        3600..=86_399 => (seconds / 3600, seconds % 3600 / 60, 'h', 'm'),
        _ => (seconds / 86_400, seconds % 86_400 / 3600, 'd', 'h'),
    };
    if small == 0 {
        format!("{big}{big_unit}")
    } else {
        format!("{big}{big_unit} {small}{small_unit}")
    }
}

fn figure(value: f64) -> String {
    if value.fract() == 0.0 {
        format!("{value:.0}")
    } else {
        format!("{value:.1}")
    }
}

/// The guard's last reading against its threshold ("free memory 9 GB, needs 12").
pub fn guard_text(guard: &GuardState) -> String {
    let reading = guard.reading.map(|reading| reading.value);
    match &guard.check {
        GuardCheck::FreeMemoryGb(needed) => match reading {
            Some(GuardValue::FreeMemoryGb(free)) => {
                format!("free memory {} GB, needs {}", figure(free), figure(*needed))
            }
            _ => format!("free memory not read yet, needs {}", figure(*needed)),
        },
        GuardCheck::FreeDiskGb { gb, path } => {
            let place = path
                .as_deref()
                .map(|path| format!(" on {path}"))
                .unwrap_or_default();
            match reading {
                Some(GuardValue::FreeDiskGb(free)) => format!(
                    "free disk{place} {} GB, needs {}",
                    figure(free),
                    figure(*gb)
                ),
                _ => format!("free disk{place} not read yet, needs {}", figure(*gb)),
            }
        }
        GuardCheck::Script(script) => match reading {
            Some(GuardValue::ScriptExit(0)) => format!("script {script} passed"),
            Some(GuardValue::ScriptExit(code)) => format!("script {script} exited {code}"),
            _ => format!("script {script} not run yet"),
        },
    }
}

fn level_text(level: &Level) -> String {
    match level {
        Level::Job => "job".to_string(),
        Level::Run => "run".to_string(),
        Level::Step { key } => format!("step {key}"),
        Level::Part { key, part } => format!("step {key}, part {part}"),
        Level::Hook { point } => format!("hook {point}"),
    }
}

/// The run an owner key names; a check's or a hook's key names none.
fn run_of(owner: &str) -> Option<String> {
    (!owner.is_empty() && !owner.contains('/')).then(|| owner.to_string())
}

fn scope_word(scope: PoolScope) -> &'static str {
    match scope {
        PoolScope::Project => "project",
        PoolScope::Machine => "machine",
    }
}

/// A pool as the views list it.
struct ShownPool {
    name: String,
    scope: PoolScope,
    state: PoolState,
    decl: Option<PoolDecl>,
    /// "declaration", or "set by project Invoicing" for a machine pool another project sized.
    layer: String,
    warnings: Vec<String>,
}

fn shown_pools(facts: &ViewFacts) -> Vec<ShownPool> {
    let decls = facts.pool_decls();
    let decl_of = |name: &str| decls.iter().find(|decl| decl.name == name).cloned();
    let mut shown = Vec::new();
    for (scope, table) in [
        (PoolScope::Project, &facts.project_pools),
        (PoolScope::Machine, &facts.machine.table),
    ] {
        for (name, state) in &table.pools {
            let meta = (scope == PoolScope::Machine)
                .then(|| facts.machine.meta.get(name))
                .flatten();
            let layer = match meta.and_then(|meta| meta.set_by.as_ref()) {
                Some(set_by) => format!("set by project {}", set_by.name),
                None => "declaration".to_string(),
            };
            let warnings = meta
                .map(|meta| {
                    meta.declared
                        .iter()
                        .filter(|declared| {
                            meta.set_by
                                .as_ref()
                                .is_none_or(|set_by| set_by.id != declared.project.id)
                        })
                        .filter_map(|declared| {
                            let setter = meta.set_by.as_ref().map_or("none", |s| s.name.as_str());
                            if declared.kind != state.kind {
                                Some(format!(
                                    "machine pool {name}: project {} declares it {}, project {setter} set {}",
                                    declared.project.name,
                                    declared.kind.word(),
                                    state.kind.word()
                                ))
                            } else if declared.size != state.size
                                && matches!(state.kind, PoolKind::Slots)
                            {
                                Some(format!(
                                    "machine pool {name}: project {} declares {}, project {setter} set {}",
                                    declared.project.name, declared.size, state.size
                                ))
                            } else {
                                None
                            }
                        })
                        .collect()
                })
                .unwrap_or_default();
            shown.push(ShownPool {
                name: name.clone(),
                scope,
                state: state.clone(),
                decl: decl_of(name),
                layer,
                warnings,
            });
        }
    }
    // Declared and not in a store yet (a window that is not the writer sees them first here).
    for decl in &decls {
        let known = shown
            .iter()
            .any(|pool| pool.name == decl.name && pool.scope == decl.scope);
        if !known {
            shown.push(ShownPool {
                name: decl.name.clone(),
                scope: decl.scope,
                state: PoolState::new(decl.kind, decl.size.unwrap_or(1)),
                decl: Some(decl.clone()),
                layer: "declaration".to_string(),
                warnings: Vec::new(),
            });
        }
    }
    shown
}

fn size_text(pool: &ShownPool) -> String {
    match pool.state.kind {
        PoolKind::Slots | PoolKind::Mutex => {
            format!("size {} ({})", pool.state.size, pool.layer)
        }
        PoolKind::Rw | PoolKind::Guard => "size n/a".to_string(),
    }
}

/// The rows of the Pools section.
pub fn pool_rows(facts: &ViewFacts) -> Vec<Row> {
    pool_rows_with(facts, &|_| None)
}

/// The rows of the Pools section, with `arrival`'s text (what the waiter's wait comes to, when
/// the wait graph knows) after each waiter's row.
pub fn pool_rows_with(facts: &ViewFacts, arrival: &dyn Fn(&Waiter) -> Option<String>) -> Vec<Row> {
    let now = u64::try_from(facts.now.timestamp_millis()).unwrap_or(0);
    let since = |at: u64| Duration::from_millis(now.saturating_sub(at));
    let mut rows = Vec::new();
    if let Some(note) = &facts.source_note {
        rows.push(Row::new(note.clone(), Target::None));
    }
    for pool in shown_pools(facts) {
        let state = &pool.state;
        let limit = pool
            .decl
            .as_ref()
            .and_then(|decl| decl.max_hold.as_deref())
            .and_then(|text| parse_duration(text).ok())
            .or(facts.max_hold);
        let mut head = format!(
            "{}  {}  {}  {}",
            pool.name,
            state.kind.word(),
            scope_word(pool.scope),
            size_text(&pool)
        );
        if let Some(guard) = &state.guard {
            head.push_str(&format!("  guard: {}", guard_text(guard)));
        }
        head.push_str(&format!(
            "  {} held, {} waiting",
            state.holds.len(),
            state.waiters.len()
        ));
        if let Some(note) = bongos_project_repo_model::authority::machine_only_note(
            pool.scope == PoolScope::Machine,
            facts.source_note.is_some(),
        ) {
            head.push_str(&format!("  {note}"));
        }
        let first_run = state
            .holds
            .first()
            .and_then(|hold| run_of(&hold.holder.path.owner.0));
        rows.push(Row::new(head, first_run.map_or(Target::None, Target::Run)));
        for hold in &state.holds {
            let held = since(hold.since.0);
            let mut text = format!(
                "    holds: {} ({}), held {}",
                hold.holder.label.0,
                level_text(&hold.holder.path.level),
                duration_text(held)
            );
            if let Some(limit) = limit
                && held > limit
            {
                text.push_str(&format!(", over max hold {}", duration_text(limit)));
            }
            rows.push(Row::new(
                text,
                Target::Hold {
                    id: format!("{}#{}", pool.name, hold.ticket),
                    run: run_of(&hold.holder.path.owner.0),
                },
            ));
        }
        let mut waiters: Vec<_> = state.waiters.iter().collect();
        waiters.sort_by_key(|waiter| waiter.ticket);
        for (index, waiter) in waiters.into_iter().enumerate() {
            let mut text = format!(
                "    waits, place {}: {}, waited {}",
                index + 1,
                waiter.holder.label.0,
                duration_text(since(waiter.since.0))
            );
            if let Some(arrival) = arrival(waiter) {
                text.push_str(&format!(" ({arrival})"));
            }
            let item = ItemRef::PoolRequest {
                host: waiter.holder.host,
                id: waiter.request,
            };
            rows.push(
                Row::new(
                    text,
                    run_of(&waiter.holder.path.owner.0).map_or(Target::None, Target::Run),
                )
                .explaining(&item),
            );
        }
        for warning in &pool.warnings {
            rows.push(Row::new(format!("    warning: {warning}"), Target::None));
        }
    }
    rows
}

fn count_text(items: &[&Item]) -> String {
    let states = [
        (ItemState::Open, "open"),
        (ItemState::Claimed, "claimed"),
        (ItemState::Done, "done"),
        (ItemState::Exhausted, "exhausted"),
        (ItemState::Closed, "closed"),
    ];
    let counts: Vec<String> = states
        .iter()
        .filter_map(|(state, word)| {
            let count = items.iter().filter(|item| item.state == *state).count();
            (count > 0).then(|| format!("{count} {word}"))
        })
        .collect();
    if counts.is_empty() {
        "no items".to_string()
    } else {
        counts.join(", ")
    }
}

fn oldest_open_age(items: &[&Item], now: DateTime<Utc>) -> Option<Duration> {
    items
        .iter()
        .filter(|item| item.state == ItemState::Open)
        .filter_map(|item| parse_stamp(&item.pushed.at))
        .min()
        .map(|oldest| (now - oldest).to_std().unwrap_or(Duration::ZERO))
}

/// The queues the views list: the declared ones, and any with items.
pub(crate) fn queue_names(facts: &ViewFacts) -> BTreeSet<String> {
    facts
        .queue_decls()
        .into_iter()
        .map(|decl| decl.name)
        .chain(facts.items.iter().map(|item| item.queue.clone()))
        .collect()
}

/// The rows of the Queues section.
pub fn queue_rows(facts: &ViewFacts) -> Vec<Row> {
    queue_names(facts)
        .into_iter()
        .map(|name| {
            let items: Vec<&Item> = facts
                .items
                .iter()
                .filter(|item| item.queue == name)
                .collect();
            let mut text = format!("{name}  {}", count_text(&items));
            if let Some(age) = oldest_open_age(&items, facts.now) {
                text.push_str(&format!("  oldest open {}", duration_text(age)));
            }
            Row::new(text, Target::Queue(name))
        })
        .collect()
}

pub(crate) fn on_text(on: &On) -> String {
    match on {
        On::Timer(_) => "timer".to_string(),
        On::Queue { queue, .. } => format!("queue {queue}"),
        On::AllDone(_) => "all done".to_string(),
        On::TaskDone(task) => format!("task {task} done"),
        On::RunEnded { workflow, .. } => match workflow {
            Some(workflow) => format!("run of {workflow} ended"),
            None => "run ended".to_string(),
        },
    }
}

pub(crate) fn layer_text(layer: ScheduleLayer) -> &'static str {
    match layer {
        ScheduleLayer::Profile => "project profile",
        ScheduleLayer::Definition => "definition",
    }
}

/// A timer trigger's next slot, with the layer the schedule comes from; `None` for another kind
/// of trigger.
pub(crate) fn next_firing(decl: &TriggerDecl, facts: &ViewFacts) -> Option<String> {
    let On::Timer(default) = &decl.on else {
        return None;
    };
    let effective = facts
        .effective
        .get(&decl.name)
        .cloned()
        .unwrap_or_else(|| effective_schedule(None, default, decl.catch_up));
    let record = facts.records.get(&decl.name).cloned().unwrap_or_default();
    let anchor = record
        .last_fired()
        .or(record.first_evaluated())
        .unwrap_or(facts.now);
    let layer = layer_text(effective.layer);
    Some(
        match slot_after(&effective.schedule, &facts.now, &anchor, facts.zone) {
            Some(slot) => format!("next {} ({layer})", slot_label(&slot, facts.zone)),
            None => format!("no next slot ({layer})"),
        },
    )
}

fn trigger_head(decl: &TriggerDecl, facts: &ViewFacts) -> String {
    let next = next_firing(decl, facts).unwrap_or_else(|| "next: when it happens".to_string());
    format!("{}  {}  {next}", decl.name, on_text(&decl.on))
}

pub(crate) fn last_firing(decl: &TriggerDecl, facts: &ViewFacts) -> String {
    let record = facts.records.get(&decl.name);
    let fired = record.and_then(TriggerRecord::last_fired);
    match (fired, record.and_then(|record| record.last_result.as_ref())) {
        (Some(at), result) => {
            let ago = (facts.now - at).to_std().unwrap_or(Duration::ZERO);
            let result = result.map(|result| result.text());
            format!(
                "last {} ago{}",
                duration_text(ago),
                result.map(|text| format!(", {text}")).unwrap_or_default()
            )
        }
        (None, _) => "never fired".to_string(),
    }
}

/// The rows of the Triggers section.
pub fn trigger_rows(facts: &ViewFacts) -> Vec<Row> {
    facts
        .trigger_decls()
        .iter()
        .map(|decl| {
            Row::new(
                format!(
                    "{}  {}",
                    trigger_head(decl, facts),
                    last_firing(decl, facts)
                ),
                Target::Trigger(decl.name.clone()),
            )
        })
        .collect()
}

/// The needs of each lane kind's binding, by kind; kinds with none are left out.
fn kind_needs(facts: &ViewFacts) -> Vec<(String, Vec<Need>)> {
    let Some(table) = facts.lane_table() else {
        return Vec::new();
    };
    let Ok(kinds) = lane_fields(table) else {
        return Vec::new();
    };
    kinds
        .iter()
        .filter_map(|(kind, fields)| {
            let needs: Vec<Need> = fields
                .pools
                .iter()
                .filter_map(|entry| parse_need(&entry.value).ok())
                .collect();
            (!needs.is_empty()).then(|| (kind.clone(), needs))
        })
        .collect()
}

pub(crate) fn need_text(need: &Need) -> String {
    let mut text = need.pool.clone();
    if need.count() > 1 {
        text.push_str(&format!(" x{}", need.count()));
    }
    if need.mode == Some(NeedMode::Exclusive) {
        text.push_str(" exclusive");
    }
    text
}

/// The lines of the summary's Pools section: each declared pool with its size and layer, then
/// which lane kinds hold which pools per job.
pub fn pool_summary(facts: &ViewFacts) -> Vec<String> {
    let mut lines: Vec<String> = shown_pools(facts)
        .into_iter()
        .filter(|pool| pool.decl.is_some())
        .map(|pool| {
            format!(
                "{}: {}, {}, {}",
                pool.name,
                pool.state.kind.word(),
                scope_word(pool.scope),
                size_text(&pool)
            )
        })
        .collect();
    for (kind, needs) in kind_needs(facts) {
        let needs: Vec<String> = needs.iter().map(need_text).collect();
        lines.push(format!(
            "lane kind {kind} holds {} per job",
            needs.join(", ")
        ));
    }
    lines
}

/// The lines of the summary's Queues section: open counts and the lane kinds that pull each.
pub fn queue_summary(facts: &ViewFacts) -> Vec<String> {
    let decls = facts.queue_decls();
    let mut pulls: BTreeMap<String, Vec<String>> = BTreeMap::new();
    if let Some(Ok(kinds)) = facts.lane_table().map(lane_fields) {
        for (kind, fields) in &kinds {
            for entry in &fields.pulls {
                for pulled in parse_pulls(&entry.value, entry.line).into_iter().flatten() {
                    let kinds = pulls.entry(pulled.queue).or_default();
                    if !kinds.contains(kind) {
                        kinds.push(kind.clone());
                    }
                }
            }
        }
    }
    decls
        .iter()
        .map(|decl| {
            let open = facts
                .items
                .iter()
                .filter(|item| item.queue == decl.name && item.state == ItemState::Open)
                .count();
            let pulled = match pulls.get(&decl.name) {
                Some(kinds) => format!("pulled by {}", kinds.join(", ")),
                None => "pulled by no lane kind".to_string(),
            };
            format!("{}: {open} open, {pulled}", decl.name)
        })
        .collect()
}

/// The lines of the summary's Triggers section: each trigger's kind and next firing.
pub fn trigger_summary(facts: &ViewFacts) -> Vec<String> {
    facts
        .trigger_decls()
        .iter()
        .map(|decl| trigger_head(decl, facts))
        .collect()
}

/// The lines of the summary's Hooks section: the hooks of each lane kind, by point.
pub fn hook_summary(facts: &ViewFacts) -> Vec<String> {
    let Some(table) = facts.lane_table() else {
        return Vec::new();
    };
    let Ok(kinds) = lane_fields(table) else {
        return Vec::new();
    };
    kinds
        .iter()
        .filter(|(_, fields)| !fields.hooks.is_empty())
        .filter_map(|(kind, _)| {
            let hooks = hook_decls(table, kind).ok()?;
            let points: Vec<String> = hooks
                .values()
                .map(|hook| match hook.every {
                    Some(every) => {
                        format!("{} {} every {}", hook.point, hook.run, duration_text(every))
                    }
                    None => format!("{} {}", hook.point, hook.run),
                })
                .collect();
            Some(format!("lane kind {kind}: {}", points.join(", ")))
        })
        .collect()
}

#[derive(Default)]
struct SectionState {
    rows: Vec<Row>,
    point: Option<usize>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Which {
    Pools,
    Queues,
    Triggers,
}

/// One of the three sections of the Lanes view.
pub struct FactsSection {
    which: Which,
    source: Arc<dyn PoolsViewSource>,
    state: Arc<Mutex<SectionState>>,
}

impl FactsSection {
    fn new(which: Which, source: Arc<dyn PoolsViewSource>) -> FactsSection {
        FactsSection {
            which,
            source,
            state: Arc::default(),
        }
    }

    /// The Pools section.
    pub fn pools(source: Arc<dyn PoolsViewSource>) -> FactsSection {
        Self::new(Which::Pools, source)
    }

    /// The Queues section.
    pub fn queues(source: Arc<dyn PoolsViewSource>) -> FactsSection {
        Self::new(Which::Queues, source)
    }

    /// The Triggers section.
    pub fn triggers(source: Arc<dyn PoolsViewSource>) -> FactsSection {
        Self::new(Which::Triggers, source)
    }
}

impl LanesViewSection for FactsSection {
    fn key_context(&self) -> &'static str {
        match self.which {
            Which::Pools => POOLS_CONTEXT,
            Which::Queues => QUEUES_CONTEXT,
            Which::Triggers => TRIGGERS_CONTEXT,
        }
    }

    fn title(&self) -> String {
        match self.which {
            Which::Pools => "Pools",
            Which::Queues => "Queues",
            Which::Triggers => "Triggers",
        }
        .to_string()
    }

    fn rows(&self, cx: &App) -> Vec<String> {
        let rows = match self.source.facts(cx) {
            Ok(facts) => match self.which {
                Which::Pools => {
                    let now = facts.now.timestamp_millis();
                    pool_rows_with(&facts, &|waiter| {
                        let item = ItemRef::PoolRequest {
                            host: waiter.holder.host,
                            id: waiter.request,
                        };
                        WaitGraph::arrival_text(&waiter.holder.project, &item, now, cx)
                    })
                }
                Which::Queues => queue_rows(&facts),
                Which::Triggers => trigger_rows(&facts),
            },
            Err(error) => {
                log::debug!("lanes view: {} are not shown: {error:#}", self.title());
                Vec::new()
            }
        };
        let texts = rows.iter().map(|row| row.text.clone()).collect();
        self.state.lock().unwrap().rows = rows;
        texts
    }

    fn decorate(&self, element: Stateful<Div>) -> Stateful<Div> {
        if self.which != Which::Pools {
            return element;
        }
        let state = self.state.clone();
        element.on_action(move |_: &crate::pool::Release, window, cx| {
            let hold = {
                let state = state.lock().unwrap();
                state
                    .point
                    .and_then(|row| state.rows.get(row))
                    .and_then(|row| match &row.target {
                        Target::Hold { id, .. } => Some(id.clone()),
                        _ => None,
                    })
            };
            match hold {
                Some(hold) => {
                    SectionActions::run(POOL_RELEASE, &hold, window, cx);
                }
                // Not on a hold: the workspace's `pool: release` offers the holds.
                None => cx.propagate(),
            }
        })
    }

    fn enter(&self, row: usize, _cx: &App) -> Option<SectionCommand> {
        self.state.lock().unwrap().rows.get(row)?.target.enter()
    }

    fn point_at(&self, row: Option<usize>) {
        self.state.lock().unwrap().point = row;
    }

    fn explain_item(&self, row: usize) -> Option<String> {
        self.state.lock().unwrap().rows.get(row)?.item.clone()
    }
}

/// One section of the `lanes: start` summary.
pub struct SummaryPart {
    title: &'static str,
    lines: fn(&ViewFacts) -> Vec<String>,
    source: Arc<dyn PoolsViewSource>,
}

impl SummaryPart {
    /// A summary section called `title` whose lines `lines` makes of the facts `source` gives.
    pub fn new(
        title: &'static str,
        lines: fn(&ViewFacts) -> Vec<String>,
        source: Arc<dyn PoolsViewSource>,
    ) -> SummaryPart {
        SummaryPart {
            title,
            lines,
            source,
        }
    }
}

impl SummarySection for SummaryPart {
    fn title(&self) -> String {
        self.title.to_string()
    }

    fn lines(&self, cx: &App) -> Vec<String> {
        match self.source.facts(cx) {
            Ok(facts) => (self.lines)(&facts),
            Err(error) => {
                log::debug!("lanes: the {} summary is left out: {error:#}", self.title);
                Vec::new()
            }
        }
    }
}

/// Registers the three sections of the Lanes view and the summary's four, all reading `source`.
pub fn register_sections(source: Arc<dyn PoolsViewSource>, cx: &mut App) {
    LanesViewSections::register(Arc::new(FactsSection::pools(source.clone())), cx);
    LanesViewSections::register(Arc::new(FactsSection::queues(source.clone())), cx);
    LanesViewSections::register(Arc::new(FactsSection::triggers(source.clone())), cx);
    let parts: [(&'static str, fn(&ViewFacts) -> Vec<String>); 4] = [
        ("Pools", pool_summary),
        ("Queues", queue_summary),
        ("Triggers", trigger_summary),
        ("Hooks", hook_summary),
    ];
    for (title, lines) in parts {
        SummarySections::register(Arc::new(SummaryPart::new(title, lines, source.clone())), cx);
    }
}

#[derive(Default)]
struct TextsCache {
    /// The commit `texts` were read at, or whose reading failed.
    commit: Option<String>,
    /// The commit being read.
    loading: Option<String>,
    texts: Option<Arc<DefinitionTexts>>,
}

/// The facts of the only open project, from its state store, the machine file and the verified
/// commit's definitions. The definitions are read in the background; the open views read again
/// when they are in.
#[derive(Default)]
pub struct StoreViewSource {
    cache: Arc<Mutex<TextsCache>>,
}

impl StoreViewSource {
    fn texts(&self, repo: &ProjectRepo, cx: &App) -> Option<Arc<DefinitionTexts>> {
        let commit = repo.verified_commit().ok().flatten()?.0;
        let mut cache = self.cache.lock().unwrap();
        let known = cache.commit.as_deref() == Some(commit.as_str())
            || cache.loading.as_deref() == Some(commit.as_str());
        if !known {
            cache.loading = Some(commit.clone());
            let shared = self.cache.clone();
            let read = read_commit(repo.clone(), cx.background_executor().clone());
            cx.spawn(async move |cx| {
                let loaded = read(commit.clone()).await;
                {
                    let mut cache = shared.lock().unwrap();
                    cache.loading = None;
                    cache.commit = Some(commit.clone());
                    match loaded {
                        Ok(texts) => {
                            cache.texts = Some(Arc::new(DefinitionTexts {
                                pools: texts.pools,
                                lanes: texts.lanes,
                                queues: texts.queues,
                                triggers: texts.triggers,
                            }));
                        }
                        Err(error) => {
                            log::warn!("lanes view: reading the definitions of {commit}: {error}")
                        }
                    }
                }
                cx.update(LanesViewSections::changed);
            })
            .detach();
        }
        cache.texts.clone()
    }
}

/// The machine file; none when the machine has no store yet or it cannot be read.
fn machine_file(cx: &App) -> MachineFile {
    let dir = machine_store_dir(PoolsSettings::get_global(cx));
    if !dir.join(MACHINE_FILE).exists() {
        return MachineFile::default();
    }
    let read = || -> Result<MachineFile> {
        let context =
            StoreContext::this_process().context("this process's start time is unknown")?;
        MachineStore::open(dir, context, LockWait::once())?.read_file()
    };
    read().unwrap_or_else(|error| {
        log::warn!("lanes view: reading the machine pools: {error:#}");
        MachineFile::default()
    })
}

impl PoolsViewSource for StoreViewSource {
    fn load(&self, cx: &mut App) -> Task<Result<ViewFacts>> {
        let mut facts = match self.facts(cx) {
            Ok(facts) => facts,
            Err(error) => return Task::ready(Err(error)),
        };
        let repos = OpenProjectRepos::listed(cx);
        let [loaded] = repos.as_slice() else {
            return Task::ready(Ok(facts));
        };
        let repo = loaded.repo().clone();
        let commit = repo.verified_commit().ok().flatten().map(|commit| commit.0);
        let Some(commit) = commit.filter(|_| facts.texts.is_none()) else {
            return Task::ready(Ok(facts));
        };
        let read = read_commit(repo, cx.background_executor().clone());
        cx.spawn(async move |_| {
            let texts = read(commit).await.map_err(|error| anyhow::anyhow!(error))?;
            facts.texts = Some(Arc::new(DefinitionTexts {
                pools: texts.pools,
                lanes: texts.lanes,
                queues: texts.queues,
                triggers: texts.triggers,
            }));
            Ok(facts)
        })
    }

    fn facts(&self, cx: &App) -> Result<ViewFacts> {
        let repos = OpenProjectRepos::listed(cx);
        let [loaded] = repos.as_slice() else {
            bail!("open exactly one project repository");
        };
        let repo = loaded.repo().clone();
        let project = repo.location().id.clone();
        let (project_pools, items, records) = repo
            .state()
            .context("the project's state is not open")?
            .read(|read| {
                Ok((
                    read_project_table(read)?.0,
                    read_all_items(&read.kv(QUEUES_NAMESPACE))?,
                    read_all_records(read)?,
                ))
            })?;
        let mut effective = BTreeMap::new();
        if let Some(triggers) = trigger_book(cx).and_then(|book| book.get(&project)) {
            for decl in triggers.decls().iter() {
                if let Some(schedule) = triggers.effective(decl) {
                    effective.insert(decl.name.clone(), schedule);
                }
            }
        }
        let now = Utc::now();
        Ok(ViewFacts {
            source_note: repo.source_note(u64::try_from(now.timestamp()).unwrap_or(0)),
            now,
            zone: Zone::Local,
            project_pools,
            machine: machine_file(cx),
            max_hold: PoolsSettings::get_global(cx).max_hold,
            items,
            records: records.into_iter().collect(),
            effective,
            texts: self.texts(&repo, cx),
        })
    }
}
