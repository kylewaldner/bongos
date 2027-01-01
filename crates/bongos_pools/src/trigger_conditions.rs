//! On-completion triggers (`all_done`, `task_done`): their edges, found in the transaction that
//! causes them.
//!
//! - The `trigger-conditions` state apply hook runs at the end of every writer transaction that
//!   writes task rows or moves the verified commit, of a project that declares a condition
//!   trigger. For each such trigger it evaluates the condition on the before-images and on the
//!   after-images of the tasks (`bongos_pools_model::condition::evaluate`, a task held by owed
//!   checks counting as not Done) and compares with the value stored on the trigger's record:
//!   when the stored value is `false` and either image is `true` it writes a pending row
//!   `pending/<name>/<generation>` in the `triggers` namespace, in the same transaction; then it
//!   stores the after-image. So a condition that turns true and false again between two events is
//!   not lost (the transaction that turned it false still sees the true before-image), and it
//!   fires again only once it was stored `false`. A newly declared trigger (no stored value)
//!   stores its value without firing.
//! - The before-images of the `checks.owed` and `checks.done` rows are read by a second hook,
//!   registered just before the `checks-owed` hook (which deletes them when a task reopens), and
//!   handed to the `trigger-conditions` hook, registered after it, within the transaction.
//! - A done record that task checks write in a transaction of `kv` rows only runs no hook, so on
//!   a change of `checks.owed` or `checks.done` (and at each writer start, and when the
//!   declarations change) the writer re-evaluates every condition against its stored value in one
//!   transaction ([`Triggers::evaluate_conditions`]), writing only when something changes.
//! - The writer fires each pending row ([`Triggers::fire_pending`]) and deletes it in the
//!   transaction that records the firing's result; a firing handed back leaves it, so the
//!   condition fires again.
//! - A `run_ended` trigger whose run ended while the writer was drained is not refused for good:
//!   the end is kept as a pending row `pending/<name>/run-<run id>`, and the next writer start or
//!   take-back fires it, keyed `run <run id>` as a live end is, so it fires once, never twice.

use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap};
use std::sync::{Arc, Mutex};

use anyhow::Result;
use bongos_checks::{CHECKS_OWED_HOOK, DONE_NAMESPACE, DoneRecord, OWED_NAMESPACE, done_looking};
use bongos_pools_model::condition::{Edge, TaskFacts, evaluate, observe};
use bongos_pools_model::{AllDone, On, TriggerDecl};
use bongos_project_repo::{
    StateApplyChange, StateApplyHook, StateApplyHooks, StateApplyHooksExt, StateTx,
};
use bongos_project_repo_model::{DefinitionNode, DefinitionTree, TaskStateRecord};
use bongos_work_model::Status;
use gpui::{App, Global};

use crate::triggers::{
    FireWith, TRIGGERS_NAMESPACE, TriggerRecord, Triggers, get_record, put_record,
};
use crate::{FireOutcome, Firing};

/// The name of the hook that finds the edges.
pub const TRIGGER_CONDITIONS_HOOK: &str = "trigger-conditions";

/// The name of the hook that reads the before-images of the checks rows for it.
pub const TRIGGER_CONDITIONS_BEFORE_HOOK: &str = "trigger-conditions-before";

/// The prefix of the pending condition rows in the `triggers` namespace.
pub const PENDING_PREFIX: &str = "pending/";

/// The key of trigger `name`'s pending row of the transaction that commits as `generation`.
pub fn pending_key(name: &str, generation: u64) -> String {
    format!("{PENDING_PREFIX}{name}/{generation:020}")
}

/// The key of trigger `name`'s pending row for the end of run `run` (`run_ended` triggers), kept
/// while a drain refuses the firing; the run's id follows `run-` in the last segment.
pub fn run_ended_key(name: &str, run: &str) -> String {
    format!("{PENDING_PREFIX}{name}/run-{run}")
}

/// The run a pending row key names, when it is a `run_ended` trigger's row.
fn run_of_pending(key: &str) -> Option<&str> {
    key.rsplit('/').next()?.strip_prefix("run-")
}

/// The condition triggers each project declares, by project id. Cheap to clone; clones share.
/// One per context: [`ConditionDecls::install`] puts it in the globals of an app, where the hooks
/// registered by [`register_hooks`] and the writers' triggers read it.
#[derive(Clone, Default)]
pub struct ConditionDecls(Arc<Mutex<BTreeMap<String, Arc<Vec<TriggerDecl>>>>>);

impl Global for ConditionDecls {}

impl ConditionDecls {
    /// No declarations.
    pub fn new() -> ConditionDecls {
        ConditionDecls::default()
    }

    /// The declarations of `cx`, made empty on first use.
    pub fn install(cx: &mut App) -> ConditionDecls {
        cx.default_global::<ConditionDecls>().clone()
    }

    /// The declarations of `cx`; empty ones, shared with nobody, when none are installed.
    pub fn of(cx: &App) -> ConditionDecls {
        cx.try_global::<ConditionDecls>()
            .cloned()
            .unwrap_or_default()
    }

    /// Keeps the condition triggers of `decls` as `project`'s.
    pub fn set(&self, project: &str, decls: &[TriggerDecl]) {
        let conditions: Vec<TriggerDecl> = decls
            .iter()
            .filter(|decl| is_condition(&decl.on))
            .cloned()
            .collect();
        let mut map = self.0.lock().unwrap_or_else(|poison| poison.into_inner());
        if conditions.is_empty() {
            map.remove(project);
        } else {
            map.insert(project.to_string(), Arc::new(conditions));
        }
    }

    pub fn get(&self, project: &str) -> Arc<Vec<TriggerDecl>> {
        self.0
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
            .get(project)
            .cloned()
            .unwrap_or_default()
    }
}

/// Whether `on` is an on-completion condition.
pub fn is_condition(on: &On) -> bool {
    matches!(on, On::AllDone(_) | On::TaskDone(_))
}

/// Registers the two hooks, over the declarations [`ConditionDecls::install`] keeps in `cx`, on
/// the state apply hooks of the project hooks of `cx`, unless an earlier call already did. Must
/// run before the first project opens.
pub fn register_hooks(cx: &mut App) {
    let decls = ConditionDecls::install(cx);
    let hooks = bongos_project_repo::project_hooks_or_install(cx);
    if hooks
        .state_apply_hooks
        .get(TRIGGER_CONDITIONS_HOOK)
        .is_none()
    {
        register_hooks_on(&hooks.state_apply_hooks, decls);
    }
}

/// Registers the two hooks on `hooks`, the registry every writer of a context runs: the one that
/// reads the before-images just before `checks-owed`, the one that finds the edges last. A
/// registration again replaces the hooks in place. Must run before the first project opens.
pub fn register_hooks_on(hooks: &StateApplyHooks, decls: ConditionDecls) {
    hooks.register_before(
        CHECKS_OWED_HOOK,
        Arc::new(ConditionsHook {
            decls: decls.clone(),
            phase: Phase::Before,
        }),
    );
    hooks.register(Arc::new(ConditionsHook {
        decls,
        phase: Phase::After,
    }));
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Phase {
    Before,
    After,
}

thread_local! {
    /// The before-images the `Before` hook read in the transaction under way on this thread:
    /// its project, its generation and each condition's value.
    static BEFORE: RefCell<Option<(String, u64, BTreeMap<String, bool>)>> =
        const { RefCell::new(None) };
}

/// The trigger-conditions hooks.
pub struct ConditionsHook {
    decls: ConditionDecls,
    phase: Phase,
}

fn project_of(definitions: &DefinitionTree) -> Option<String> {
    definitions.project.as_ref()?.id.clone()
}

impl StateApplyHook for ConditionsHook {
    fn name(&self) -> &str {
        match self.phase {
            Phase::Before => TRIGGER_CONDITIONS_BEFORE_HOOK,
            Phase::After => TRIGGER_CONDITIONS_HOOK,
        }
    }

    fn wants(&self, change: &StateApplyChange) -> bool {
        if change.touched.is_empty() && change.old_definitions.is_none() {
            return false;
        }
        project_of(change.definitions).is_some_and(|project| !self.decls.get(&project).is_empty())
    }

    fn apply(&self, tx: &mut StateTx, change: &StateApplyChange) -> Result<()> {
        let Some(project) = project_of(change.definitions) else {
            return Ok(());
        };
        let decls = self.decls.get(&project);
        if decls.is_empty() || change.definitions.top.is_none() {
            return Ok(());
        }
        let generation = tx.generation()?;
        match self.phase {
            Phase::Before => {
                let mut view = View::new(change);
                let mut values = BTreeMap::new();
                for decl in decls.iter() {
                    values.insert(decl.name.clone(), view.value(tx, Side::Before, &decl.on)?);
                }
                BEFORE.with(|before| *before.borrow_mut() = Some((project, generation, values)));
                Ok(())
            }
            Phase::After => {
                let stashed = BEFORE.with(|before| before.borrow_mut().take());
                let before = stashed
                    .filter(|(of, at, _)| *of == project && *at == generation)
                    .map(|(_, _, values)| values);
                let mut view = View::new(change);
                for decl in decls.iter() {
                    let before = match before.as_ref().and_then(|values| values.get(&decl.name)) {
                        Some(value) => *value,
                        // No before-hook ran (a registry without it): the rows as they are now.
                        None => view.value(tx, Side::Before, &decl.on)?,
                    };
                    let after = view.value(tx, Side::After, &decl.on)?;
                    store_edge(tx, &decl.name, before, after, generation + 1)?;
                }
                Ok(())
            }
        }
    }
}

/// Compares `before` and `after` with trigger `name`'s stored value in `tx`: writes the pending
/// row of the transaction committing as `generation` on an edge, and stores `after`. Writes
/// nothing when neither changes anything. Whether it wrote a pending row.
fn store_edge(
    tx: &mut StateTx,
    name: &str,
    before: bool,
    after: bool,
    generation: u64,
) -> Result<bool> {
    let record = get_record(tx, name)?;
    let stored = record.as_ref().and_then(|record| record.condition);
    let observed = observe(stored, before, after);
    let fires = observed.edge == Edge::Fire;
    if fires {
        let mut row = toml::Table::new();
        row.insert(
            "generation".to_string(),
            toml::Value::Integer(i64::try_from(generation).unwrap_or(i64::MAX)),
        );
        tx.kv(TRIGGERS_NAMESPACE)
            .put(&pending_key(name, generation), toml::Value::Table(row))?;
        log::info!("triggers: {name}: its condition turned true");
    }
    if stored != Some(observed.store) {
        let mut record: TriggerRecord = record.unwrap_or_default();
        record.condition = Some(observed.store);
        put_record(tx, name, &record)?;
    }
    Ok(fires)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum Side {
    Before,
    After,
}

/// The nodes of one definitions tree by id, with each one's ancestors.
#[derive(Default)]
struct TreeIndex<'a> {
    nodes: Vec<(&'a DefinitionNode, Vec<String>)>,
    by_id: HashMap<&'a str, usize>,
}

impl<'a> TreeIndex<'a> {
    fn new(tree: &'a DefinitionTree) -> Self {
        let mut index = TreeIndex::default();
        if let Some(top) = &tree.top {
            index.add(top, &mut Vec::new());
        }
        index
    }

    fn add(&mut self, node: &'a DefinitionNode, ancestors: &mut Vec<String>) {
        self.by_id
            .insert(node.definition.id.as_str(), self.nodes.len());
        self.nodes.push((node, ancestors.clone()));
        ancestors.push(node.definition.id.clone());
        for child in &node.children {
            self.add(child, ancestors);
        }
        ancestors.pop();
    }

    fn node(&self, id: &str) -> Option<&'a DefinitionNode> {
        self.by_id.get(id).map(|index| self.nodes[*index].0)
    }
}

/// A transaction's tasks before and after it, as the conditions see them: a touched task's
/// records from the change, any other task's through the transaction (the same on both sides).
struct View<'a> {
    before: TreeIndex<'a>,
    after: TreeIndex<'a>,
    touched: HashMap<&'a str, (Option<TaskStateRecord>, Option<TaskStateRecord>)>,
    looks: HashMap<(Side, String), bool>,
}

impl<'a> View<'a> {
    fn new(change: &StateApplyChange<'a>) -> Self {
        View {
            before: TreeIndex::new(change.old_definitions.unwrap_or(change.definitions)),
            after: TreeIndex::new(change.definitions),
            touched: change
                .touched
                .iter()
                .map(|touch| {
                    (
                        touch.id.as_str(),
                        (touch.before.clone(), touch.after.clone()),
                    )
                })
                .collect(),
            looks: HashMap::new(),
        }
    }

    /// The tasks of the definitions `definitions` alone, with nothing touched.
    fn of(definitions: &'a DefinitionTree) -> Self {
        View {
            before: TreeIndex::new(definitions),
            after: TreeIndex::new(definitions),
            touched: HashMap::new(),
            looks: HashMap::new(),
        }
    }

    fn index(&self, side: Side) -> &TreeIndex<'a> {
        match side {
            Side::Before => &self.before,
            Side::After => &self.after,
        }
    }

    fn record(&self, tx: &StateTx, side: Side, id: &str) -> Result<Option<TaskStateRecord>> {
        if let Some((before, after)) = self.touched.get(id) {
            return Ok(match side {
                Side::Before => before.clone(),
                Side::After => after.clone(),
            });
        }
        tx.task(id)
    }

    fn cancelled(&self, tx: &StateTx, side: Side, id: &str) -> Result<bool> {
        let Some(node) = self.index(side).node(id) else {
            return Ok(false);
        };
        if self
            .record(tx, side, id)?
            .is_some_and(|record| record.status == Status::Cancelled)
        {
            return Ok(true);
        }
        if node.children.is_empty() {
            return Ok(false);
        }
        for child in &node.children {
            if !self.cancelled(tx, side, &child.definition.id)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Whether `id` looks Done on `side`, ignoring holds: a leaf as the Work view derives it, a
    /// group not cancelled whose status is Done or whose live children all look Done.
    fn looks_done(&mut self, tx: &StateTx, side: Side, id: &str) -> Result<bool> {
        if let Some(looks) = self.looks.get(&(side, id.to_string())) {
            return Ok(*looks);
        }
        let Some(node) = self.index(side).node(id) else {
            return Ok(false);
        };
        let record = self.record(tx, side, id)?;
        let looks = if node.folder.is_empty() || !node.children.is_empty() {
            if self.cancelled(tx, side, id)? {
                false
            } else if record.is_some_and(|record| record.status == Status::Done) {
                true
            } else {
                let mut live = false;
                let mut all = true;
                for child in &node.children {
                    let child = child.definition.id.as_str();
                    if self.cancelled(tx, side, child)? {
                        continue;
                    }
                    live = true;
                    if !self.looks_done(tx, side, child)? {
                        all = false;
                        break;
                    }
                }
                live && all
            }
        } else {
            done_looking(Some(&node.definition), record.as_ref())
        };
        self.looks.insert((side, id.to_string()), looks);
        Ok(looks)
    }

    /// The value of condition `on` on `side`: the facts of the tasks it matches, a task held by
    /// owed checks (a `checks.owed` marker and no valid `checks.done` record, read through `tx`)
    /// counting as not Done.
    fn value(&mut self, tx: &mut StateTx, side: Side, on: &On) -> Result<bool> {
        let matching: Vec<(String, Option<String>, Vec<String>)> = self
            .index(side)
            .nodes
            .iter()
            .filter(|(node, ancestors)| match on {
                On::TaskDone(id) => node.definition.id == *id,
                On::AllDone(AllDone::WorkKind(kind)) => {
                    node.definition.work_kind.as_deref() == Some(kind.as_str())
                }
                On::AllDone(AllDone::Under(under)) => ancestors.contains(under),
                _ => false,
            })
            .map(|(node, ancestors)| {
                (
                    node.definition.id.clone(),
                    node.definition.work_kind.clone(),
                    ancestors.clone(),
                )
            })
            .collect();
        let mut facts = Vec::new();
        for (id, work_kind, ancestors) in matching {
            let state_done = self.looks_done(tx, side, &id)?;
            let checks_owed = tx.kv(OWED_NAMESPACE).get(&id)?.is_some();
            let checks_done = tx
                .kv(DONE_NAMESPACE)
                .get(&id)?
                .is_some_and(|value| value.try_into::<DoneRecord>().is_ok());
            facts.push(TaskFacts {
                id,
                work_kind,
                ancestors,
                state_done,
                checks_owed,
                checks_done,
            });
        }
        Ok(evaluate(on, &facts))
    }
}

impl Triggers {
    /// Keeps the condition triggers of these triggers' declarations in `decls`, which the hooks
    /// read, from now on.
    pub fn set_conditions(&self, decls: ConditionDecls) {
        decls.set(self.project(), &self.decls());
        *self.0.conditions.borrow_mut() = Some(decls);
    }

    /// Evaluates every condition trigger against its stored value in one transaction, with the
    /// tasks as they are (no before-image): a newly declared one stores its value without firing,
    /// one stored `false` and now `true` gets its pending row. Writes nothing when nothing
    /// changes. The triggers whose pending row it wrote.
    pub fn evaluate_conditions(&self) -> Vec<String> {
        let decls: Vec<TriggerDecl> = self
            .decls()
            .iter()
            .filter(|decl| is_condition(&decl.on))
            .cloned()
            .collect();
        let Some(writer) = self.writer() else {
            return Vec::new();
        };
        if decls.is_empty() || writer.definitions().top.is_none() {
            return Vec::new();
        }
        let definitions = writer.definitions();
        let values = |tx: &mut StateTx| -> Result<Vec<(String, bool, Option<bool>)>> {
            let mut view = View::of(&definitions);
            let mut out = Vec::new();
            for decl in &decls {
                let value = view.value(tx, Side::After, &decl.on)?;
                let stored = get_record(tx, &decl.name)?.and_then(|record| record.condition);
                out.push((decl.name.clone(), value, stored));
            }
            Ok(out)
        };
        // A transaction that writes nothing is not made.
        let changes = writer.transact(|tx| {
            let found = values(tx)?;
            anyhow::Ok(
                found
                    .iter()
                    .any(|(_, value, stored)| *stored != Some(*value)),
            )
        });
        match changes {
            Ok(true) => {}
            Ok(false) => return Vec::new(),
            Err(error) => {
                log::error!(
                    "triggers: {}: evaluating the conditions: {error:#}",
                    self.project()
                );
                return Vec::new();
            }
        }
        let fired = writer.transact(|tx| {
            let generation = tx.generation()? + 1;
            let mut fired = Vec::new();
            for (name, value, _) in values(tx)? {
                if store_edge(tx, &name, value, value, generation)? {
                    fired.push(name);
                }
            }
            Ok(fired)
        });
        fired.unwrap_or_else(|error| {
            log::error!(
                "triggers: {}: storing the conditions: {error:#}",
                self.project()
            );
            Vec::new()
        })
    }

    /// The pending condition rows, oldest first: `(trigger, key)`.
    fn pending_rows(&self) -> Vec<(String, String)> {
        let Some(writer) = self.writer() else {
            return Vec::new();
        };
        let rows = writer.read(|read| read.kv(TRIGGERS_NAMESPACE).scan(PENDING_PREFIX));
        match rows {
            Ok(rows) => rows
                .into_iter()
                .filter_map(|(key, _)| {
                    let name = key.strip_prefix(PENDING_PREFIX)?.split('/').next()?;
                    Some((name.to_string(), key.clone()))
                })
                .collect(),
            Err(error) => {
                log::error!(
                    "triggers: {}: reading the pending conditions: {error:#}",
                    self.project()
                );
                Vec::new()
            }
        }
    }

    /// Keeps the end of run `run` for `run_ended` trigger `name`, which a drain refuses to fire
    /// now, as a pending row that [`Triggers::fire_pending`] fires once the drain is over. Writes
    /// nothing when the trigger fired for that run already.
    pub(crate) fn defer_run_ended(&self, name: &str, run: &str) {
        let Some(writer) = self.writer() else {
            return;
        };
        let key = run_ended_key(name, run);
        let fired = format!("run {run}");
        let written = writer.transact(|tx| {
            let done = get_record(tx, name)?.is_some_and(|record| {
                record
                    .history
                    .iter()
                    .any(|entry| entry.key.as_deref() == Some(fired.as_str()))
            });
            if done {
                return Ok(false);
            }
            let mut row = toml::Table::new();
            row.insert("run".to_string(), toml::Value::String(run.to_string()));
            tx.kv(TRIGGERS_NAMESPACE)
                .put(&key, toml::Value::Table(row))?;
            Ok(true)
        });
        match written {
            Ok(true) => log::info!(
                "triggers: {}: {name}: the end of run {run} came while the writer drains; it fires                  after the drain",
                self.project()
            ),
            Ok(false) => {}
            Err(error) => log::error!(
                "triggers: {}: {name}: keeping the end of run {run}: {error:#}",
                self.project()
            ),
        }
    }

    /// Fires the oldest pending row of each condition trigger whose last firing is settled: the
    /// row is deleted in the transaction that records the firing's result (or at once when the
    /// firing is a duplicate or skipped). A trigger no longer declared keeps its rows.
    pub fn fire_pending(&self, cx: &mut App) {
        if self.is_drained() {
            return;
        }
        let in_flight: Vec<String> = self
            .starts()
            .runs()
            .into_iter()
            .map(|(trigger, _)| trigger)
            .collect();
        let mut seen = Vec::new();
        for (name, key) in self.pending_rows() {
            if seen.contains(&name) || in_flight.contains(&name) {
                continue;
            }
            seen.push(name.clone());
            let Some(decl) = self
                .decl(&name)
                .filter(|decl| is_condition(&decl.on) || matches!(decl.on, On::RunEnded { .. }))
            else {
                log::debug!(
                    "triggers: {}: the pending row {key} names no condition trigger",
                    self.project()
                );
                continue;
            };
            if self
                .record(&name)
                .ok()
                .flatten()
                .is_some_and(|record| record.firing.is_some())
            {
                continue;
            }
            let generation = key.rsplit('/').next().unwrap_or_default().to_string();
            let firing = Firing::Event {
                key: match run_of_pending(&key) {
                    Some(run) if matches!(decl.on, On::RunEnded { .. }) => format!("run {run}"),
                    _ => format!("condition {generation}"),
                },
            };
            let with = FireWith {
                pending: Some(key.clone()),
                ..FireWith::default()
            };
            match self.fire_with(&decl.name, firing, with, cx) {
                FireOutcome::Refused { why } | FireOutcome::Failed { why } => log::warn!(
                    "triggers: {}: {name}: firing its condition: {why}",
                    self.project()
                ),
                _ => {}
            }
        }
    }
}
