//! Model routing: which tier (runner, model, effort) a step runs on.
//!
//! A routing table is a TOML text: `[tiers.<name>]` tables declared lightest first, `[[rules]]`
//! that pick a tier from the step's kind, risk and task, and the table-level `ceiling` and
//! `escalate` settings. [`resolve`] is pure: it names no model of its own; every model comes
//! from the table or the node.
//!
//! Choices made here:
//! - A node's explicit `tier` (not `auto`) that the table declares wins over the rules.
//! - A step no rule matches, or a rule that names `auto`, gets the node's own runner and model
//!   (tier empty, rule `no matching rule` or the rule's id).
//! - `escalate` unset in every layer means off.
//! - A named tier above the ceiling is held down to the ceiling.
//! - `pass_rate_below` reads the first-try pass rate of the table's lightest tier for the step's
//!   kind; with no history it never matches.

use std::collections::BTreeMap;

pub use bongos_workflow_model::{Risk, Route, StepKind};
use toml_edit::{ImDocument, Item, Table};

/// The tier value that lets the rules choose.
pub const AUTO: &str = "auto";
/// The rule of a route made with no routing table.
pub const NO_TABLE_RULE: &str = "no routing table";
/// The rule of a route no rule matched.
pub const NO_MATCH_RULE: &str = "no matching rule";

/// A price per million tokens.
#[derive(Debug, Clone, PartialEq)]
pub struct Price {
    pub input_per_mtok: f64,
    pub output_per_mtok: f64,
}

/// One tier of the table.
#[derive(Debug, Clone, PartialEq)]
pub struct Tier {
    pub name: String,
    pub runner: String,
    /// The model; an empty string in the table means the runner's default, held here as `None`.
    pub model: Option<String>,
    pub effort: Option<String>,
    pub price: Option<Price>,
    /// The size of the tier's context window in tokens, when the table states it. No default: the
    /// app names none.
    pub context_tokens: Option<u64>,
}

/// The conditions of a rule; every one set must match.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct When {
    pub step_kind: Option<String>,
    pub risk: Option<String>,
    pub task_kind: Option<String>,
    /// Matches when the task touches any of these areas.
    pub areas: Option<Vec<String>>,
    pub pass_rate_below: Option<f64>,
}

/// What a rule picks.
#[derive(Debug, Clone, PartialEq)]
pub enum RuleTier {
    /// A tier name (or `auto`).
    Named(String),
    /// A `<node>.<field>` whose value, read from the run, names the tier.
    From(String),
}

#[derive(Debug, Clone, PartialEq)]
pub struct Rule {
    pub id: String,
    pub when: When,
    pub tier: RuleTier,
}

/// The `ceiling` and `escalate` settings, in the table, the project and the app.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Settings {
    /// The heaviest tier allowed; `None` is the heaviest declared.
    pub ceiling: Option<String>,
    pub escalate: Option<bool>,
}

/// The settings that apply: a layer's value wins over the layers after it (table, then project,
/// then app).
pub fn effective(table: &Settings, project: &Settings, app: &Settings) -> Settings {
    Settings {
        ceiling: table
            .ceiling
            .clone()
            .or_else(|| project.ceiling.clone())
            .or_else(|| app.ceiling.clone()),
        escalate: table.escalate.or(project.escalate).or(app.escalate),
    }
}

/// A routing table, parsed.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RoutingTable {
    pub settings: Settings,
    /// Declaration order, lightest first.
    pub tiers: Vec<Tier>,
    pub rules: Vec<Rule>,
}

/// A problem of a routing table text, on a 1-based line.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RoutingProblem {
    pub line: usize,
    pub message: String,
}

/// The first-try pass rate and the mean cost of a try per tier and step kind, read from the
/// ledger; empty by default.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct History {
    rates: BTreeMap<(String, String), f64>,
    costs: BTreeMap<(String, String), f64>,
}

impl History {
    pub fn set(&mut self, tier: &str, step_kind: &str, rate: f64) {
        self.rates
            .insert((tier.to_string(), step_kind.to_string()), rate);
    }

    pub fn pass_rate(&self, tier: &str, step_kind: &str) -> Option<f64> {
        self.rates
            .get(&(tier.to_string(), step_kind.to_string()))
            .copied()
    }

    /// Sets the mean cost in dollars of one try of `step_kind` on `tier`.
    pub fn set_cost(&mut self, tier: &str, step_kind: &str, usd: f64) {
        self.costs
            .insert((tier.to_string(), step_kind.to_string()), usd);
    }

    pub fn mean_cost(&self, tier: &str, step_kind: &str) -> Option<f64> {
        self.costs
            .get(&(tier.to_string(), step_kind.to_string()))
            .copied()
    }
}

/// What routing reads about one try of a step.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RouteInput {
    pub node: String,
    pub step_kind: Option<StepKind>,
    pub risk: Option<Risk>,
    pub task_kind: Option<String>,
    pub task_size: Option<String>,
    pub areas: Vec<String>,
    /// How many fix rounds have failed so far.
    pub fix_round: u32,
    /// The node's (or the default) runner.
    pub runner: String,
    pub node_model: Option<String>,
    /// The node's explicit `tier`; may be `auto`.
    pub tier_hint: Option<String>,
    pub history: History,
}

const TOP_KEYS: &[&str] = &["ceiling", "escalate", "tiers", "rules"];
const TIER_KEYS: &[&str] = &["runner", "model", "effort", "price", "context_tokens"];
const RULE_KEYS: &[&str] = &["id", "when", "tier", "tier_from"];
const WHEN_KEYS: &[&str] = &["step_kind", "risk", "task_kind", "areas", "pass_rate_below"];

struct Collector<'a> {
    text: &'a str,
    problems: Vec<RoutingProblem>,
}

impl Collector<'_> {
    fn line_at(&self, offset: usize) -> usize {
        let end = offset.min(self.text.len());
        self.text.as_bytes()[..end]
            .iter()
            .filter(|byte| **byte == b'\n')
            .count()
            + 1
    }

    fn add(&mut self, span: Option<std::ops::Range<usize>>, fallback: usize, message: String) {
        let line = span.map_or(fallback, |span| self.line_at(span.start));
        self.problems.push(RoutingProblem { line, message });
    }

    fn string(&mut self, item: &Item, what: &str, fallback: usize) -> Option<String> {
        match item.as_str() {
            Some(value) => Some(value.to_string()),
            None => {
                self.add(item.span(), fallback, format!("{what} must be a string"));
                None
            }
        }
    }

    fn unknown_keys(&mut self, table: &Table, known: &[&str], what: &str, fallback: usize) {
        for (key, item) in table.iter() {
            if !known.contains(&key) {
                let span = table
                    .key(key)
                    .and_then(|key| key.span())
                    .or_else(|| item.span());
                self.add(span, fallback, format!("unknown key '{key}' in {what}"));
            }
        }
    }
}

impl RoutingTable {
    /// The context window of the tier called `tier`, `None` when the tier is not declared or
    /// states no `context_tokens`.
    pub fn context_tokens_for(&self, tier: &str) -> Option<u64> {
        self.tiers
            .iter()
            .find(|candidate| candidate.name == tier)
            .and_then(|candidate| candidate.context_tokens)
    }

    /// Parse a routing table, or every problem found.
    pub fn parse(text: &str) -> Result<RoutingTable, Vec<RoutingProblem>> {
        let document = match ImDocument::parse(text) {
            Ok(document) => document,
            Err(error) => {
                let line = error.span().map_or(1, |span| {
                    Collector {
                        text,
                        problems: Vec::new(),
                    }
                    .line_at(span.start)
                });
                return Err(vec![RoutingProblem {
                    line,
                    message: error.message().to_string(),
                }]);
            }
        };
        let mut collector = Collector {
            text,
            problems: Vec::new(),
        };
        let root = document.as_table();
        let mut table = RoutingTable::default();
        collector.unknown_keys(root, TOP_KEYS, "the routing table", 1);

        if let Some(item) = root.get("ceiling")
            && let Some(name) = collector.string(item, "ceiling", 1)
            && !name.is_empty()
        {
            table.settings.ceiling = Some(name);
        }
        if let Some(item) = root.get("escalate") {
            match item.as_bool() {
                Some(value) => table.settings.escalate = Some(value),
                None => collector.add(item.span(), 1, "escalate must be true or false".into()),
            }
        }
        if let Some(item) = root.get("tiers") {
            match item.as_table() {
                Some(tiers) => {
                    for (name, tier) in tiers.iter() {
                        if let Some(tier) = parse_tier(&mut collector, name, tier) {
                            table.tiers.push(tier);
                        }
                    }
                }
                None => collector.add(item.span(), 1, "tiers must be a table".into()),
            }
        }
        if let Some(item) = root.get("rules") {
            match item.as_array_of_tables() {
                Some(rules) => {
                    for rule in rules.iter() {
                        if let Some(rule) = parse_rule(&mut collector, rule) {
                            table.rules.push(rule);
                        }
                    }
                }
                None => collector.add(item.span(), 1, "rules must be an array of tables".into()),
            }
        }

        if let Some(ceiling) = &table.settings.ceiling
            && !table.tiers.iter().any(|tier| &tier.name == ceiling)
        {
            let span = root.get("ceiling").and_then(|item| item.span());
            collector.add(span, 1, format!("ceiling names no tier: '{ceiling}'"));
        }
        let mut seen: Vec<&str> = Vec::new();
        for rule in &table.rules {
            if seen.contains(&rule.id.as_str()) {
                let line = line_of_rule(&collector, root, &rule.id);
                collector.problems.push(RoutingProblem {
                    line,
                    message: format!("duplicate rule id '{}'", rule.id),
                });
            }
            seen.push(&rule.id);
            if let RuleTier::Named(name) = &rule.tier
                && name != AUTO
                && !table.tiers.iter().any(|tier| &tier.name == name)
            {
                let line = line_of_rule(&collector, root, &rule.id);
                collector.problems.push(RoutingProblem {
                    line,
                    message: format!("rule '{}' names an unknown tier '{name}'", rule.id),
                });
            }
        }

        if collector.problems.is_empty() {
            Ok(table)
        } else {
            collector.problems.sort_by_key(|problem| problem.line);
            Err(collector.problems)
        }
    }
}

/// The line of the rule with `id` (the first with it after the first duplicate is not told apart),
/// or 1.
fn line_of_rule(collector: &Collector, root: &Table, id: &str) -> usize {
    let mut found = 1;
    if let Some(rules) = root.get("rules").and_then(Item::as_array_of_tables) {
        for rule in rules.iter() {
            if rule.get("id").and_then(Item::as_str) == Some(id) {
                found = rule
                    .span()
                    .map_or(found, |span| collector.line_at(span.start));
            }
        }
    }
    found
}

/// Every problem of a routing table text; empty when it is sound.
pub fn validate_routing_table(text: &str) -> Vec<RoutingProblem> {
    match RoutingTable::parse(text) {
        Ok(_) => Vec::new(),
        Err(problems) => problems,
    }
}

fn parse_tier(collector: &mut Collector, name: &str, item: &Item) -> Option<Tier> {
    let Some(table) = item.as_table() else {
        collector.add(item.span(), 1, format!("tier '{name}' must be a table"));
        return None;
    };
    let line = table.span().map_or(1, |span| collector.line_at(span.start));
    collector.unknown_keys(table, TIER_KEYS, &format!("tier '{name}'"), line);
    let mut ok = true;
    let runner = match table.get("runner") {
        Some(item) => collector.string(item, "runner", line),
        None => {
            collector.add(None, line, format!("tier '{name}' needs a runner"));
            None
        }
    };
    ok &= runner.is_some();
    let optional = |collector: &mut Collector, key: &str| -> Option<String> {
        let value = collector.string(table.get(key)?, key, line)?;
        (!value.is_empty()).then_some(value)
    };
    let model = optional(collector, "model");
    let effort = optional(collector, "effort");
    let context_tokens = match table.get("context_tokens") {
        None => None,
        Some(item) => match item
            .as_integer()
            .and_then(|value| u64::try_from(value).ok())
        {
            Some(value) if value > 0 => Some(value),
            _ => {
                collector.add(
                    item.span(),
                    line,
                    "context_tokens must be a positive whole number".into(),
                );
                None
            }
        },
    };
    let mut price = None;
    if let Some(item) = table.get("price") {
        let fields = item
            .as_table_like()
            .map(|fields| {
                collector.unknown_keys_like(
                    fields,
                    &["input_per_mtok", "output_per_mtok"],
                    "price",
                    line,
                );
                (
                    fields.get("input_per_mtok").and_then(number),
                    fields.get("output_per_mtok").and_then(number),
                )
            })
            .unwrap_or((None, None));
        match fields {
            (Some(input_per_mtok), Some(output_per_mtok)) => {
                price = Some(Price {
                    input_per_mtok,
                    output_per_mtok,
                });
            }
            _ => collector.add(
                item.span(),
                line,
                "price needs input_per_mtok and output_per_mtok numbers".into(),
            ),
        }
    }
    Some(Tier {
        name: name.to_string(),
        runner: runner.filter(|_| ok)?,
        model,
        effort,
        price,
        context_tokens,
    })
}

fn number(item: &Item) -> Option<f64> {
    item.as_float()
        .or_else(|| item.as_integer().map(|value| value as f64))
}

impl Collector<'_> {
    fn unknown_keys_like(
        &mut self,
        table: &dyn toml_edit::TableLike,
        known: &[&str],
        what: &str,
        fallback: usize,
    ) {
        for (key, item) in table.iter() {
            if !known.contains(&key) {
                self.add(
                    item.span(),
                    fallback,
                    format!("unknown key '{key}' in {what}"),
                );
            }
        }
    }
}

fn parse_rule(collector: &mut Collector, table: &Table) -> Option<Rule> {
    let line = table.span().map_or(1, |span| collector.line_at(span.start));
    collector.unknown_keys(table, RULE_KEYS, "a rule", line);
    let id = match table.get("id") {
        Some(item) => collector.string(item, "id", line),
        None => {
            collector.add(None, line, "a rule needs an id".into());
            None
        }
    }?;
    let mut when = When::default();
    if let Some(item) = table.get("when") {
        match item.as_table_like() {
            Some(fields) => {
                collector.unknown_keys_like(
                    fields,
                    WHEN_KEYS,
                    &format!("the when of rule '{id}'"),
                    line,
                );
                let mut text =
                    |key: &str| -> Option<String> { collector.string(fields.get(key)?, key, line) };
                when.step_kind = text("step_kind");
                when.risk = text("risk");
                when.task_kind = text("task_kind");
                if let Some(item) = fields.get("areas") {
                    match item.as_array() {
                        Some(array) => {
                            when.areas = Some(
                                array
                                    .iter()
                                    .filter_map(|value| value.as_str().map(str::to_string))
                                    .collect(),
                            )
                        }
                        None => collector.add(item.span(), line, "areas must be an array".into()),
                    }
                }
                if let Some(item) = fields.get("pass_rate_below") {
                    match number(item) {
                        Some(value) => when.pass_rate_below = Some(value),
                        None => collector.add(
                            item.span(),
                            line,
                            "pass_rate_below must be a number".into(),
                        ),
                    }
                }
            }
            None => collector.add(item.span(), line, "when must be a table".into()),
        }
    }
    let named = table
        .get("tier")
        .and_then(|item| collector.string(item, "tier", line));
    let from = table
        .get("tier_from")
        .and_then(|item| collector.string(item, "tier_from", line));
    let tier = match (named, from) {
        (Some(name), None) => RuleTier::Named(name),
        (None, Some(path)) => RuleTier::From(path),
        (Some(_), Some(_)) => {
            collector.add(
                None,
                line,
                format!("rule '{id}' sets both tier and tier_from"),
            );
            return None;
        }
        (None, None) => {
            if table.get("tier").is_none() && table.get("tier_from").is_none() {
                collector.add(None, line, format!("rule '{id}' needs tier or tier_from"));
            }
            return None;
        }
    };
    Some(Rule { id, when, tier })
}

fn matches(when: &When, table: &RoutingTable, input: &RouteInput) -> bool {
    if let Some(wanted) = &when.step_kind
        && input.step_kind.map(StepKind::as_str) != Some(wanted.as_str())
    {
        return false;
    }
    if let Some(wanted) = &when.risk
        && input.risk.map(Risk::as_str) != Some(wanted.as_str())
    {
        return false;
    }
    if let Some(wanted) = &when.task_kind
        && input.task_kind.as_deref() != Some(wanted.as_str())
    {
        return false;
    }
    if let Some(areas) = &when.areas
        && !areas.iter().any(|area| input.areas.contains(area))
    {
        return false;
    }
    if let Some(limit) = when.pass_rate_below {
        let rate = table.tiers.first().and_then(|lightest| {
            let kind = input.step_kind?.as_str();
            input.history.pass_rate(&lightest.name, kind)
        });
        if !rate.is_some_and(|rate| rate < limit) {
            return false;
        }
    }
    true
}

fn fallback(input: &RouteInput, rule: &str) -> Route {
    Route {
        tier: String::new(),
        runner: input.runner.clone(),
        model: input.node_model.clone(),
        effort: None,
        rule: rule.to_string(),
        escalated_from: None,
    }
}

/// Choose the route of one try of a step.
///
/// `tier_from_values` reads a `<node>.<field>` of a `tier_from` rule from the run. `defaults` are
/// the project and app layers, already merged; the table's own settings win over them.
pub fn resolve(
    table: Option<&RoutingTable>,
    input: &RouteInput,
    tier_from_values: &impl Fn(&str) -> Option<String>,
    defaults: &Settings,
) -> Route {
    let Some(table) = table.filter(|table| !table.tiers.is_empty()) else {
        return Route {
            rule: NO_TABLE_RULE.to_string(),
            ..fallback(input, NO_TABLE_RULE)
        };
    };
    let declared = |name: &str| table.tiers.iter().position(|tier| tier.name == name);

    let mut chosen: Option<(usize, String)> = None;
    let mut auto_rule: Option<String> = None;
    if let Some(hint) = input.tier_hint.as_deref()
        && hint != AUTO
        && let Some(index) = declared(hint)
    {
        chosen = Some((index, "node tier".to_string()));
    }
    if chosen.is_none() {
        for rule in &table.rules {
            if !matches(&rule.when, table, input) {
                continue;
            }
            let name = match &rule.tier {
                RuleTier::Named(name) => Some(name.clone()),
                RuleTier::From(path) => tier_from_values(path),
            };
            match name {
                Some(name) if name == AUTO => {
                    auto_rule = Some(rule.id.clone());
                    break;
                }
                Some(name) => {
                    if let Some(index) = declared(&name) {
                        chosen = Some((index, rule.id.clone()));
                        break;
                    }
                }
                None => {}
            }
        }
    }
    let Some((declared_index, rule)) = chosen else {
        return fallback(input, auto_rule.as_deref().unwrap_or(NO_MATCH_RULE));
    };

    let settings = effective(&table.settings, &Settings::default(), defaults);
    let heaviest = table.tiers.len() - 1;
    let ceiling = settings
        .ceiling
        .as_deref()
        .and_then(declared)
        .unwrap_or(heaviest);
    let mut index = declared_index;
    if settings.escalate == Some(true) {
        index = index.saturating_add(input.fix_round as usize);
    }
    index = index.min(ceiling);
    let tier = &table.tiers[index];
    Route {
        tier: tier.name.clone(),
        runner: tier.runner.clone(),
        model: tier.model.clone(),
        effort: tier.effort.clone(),
        rule,
        escalated_from: (index > declared_index).then(|| table.tiers[declared_index].name.clone()),
    }
}
