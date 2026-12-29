//! The references between folders that a landing checks (`pool-references`): every pool a lane
//! binding, a hook, a workflow node or a check names is declared; every queue, workflow, task and
//! item field a `pulls` entry or a trigger names exists; and a workflow that may run with no task
//! reads no task input and merges only where the run has a tree and a branch to merge into.
//!
//! [`reference_problems`] is pure over the texts of the change's definitions; [`read_inputs`]
//! reads them from a materialized tree.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use bongos_checks_model::decl::{NeedEntry, parse_file as parse_check_file};
use bongos_hosted_model::{HostedSettings, SelfHealing};
use bongos_lanes_model::parse_accepting as parse_lane_table;
use bongos_pools_model::{
    Action, AllDone, On, PoolDecl, QueueDecl, TriggerDecl, lane_fields, parse_need, parse_pools,
    parse_queues, parse_triggers,
};
use bongos_project_repo::TreeFiles;
use bongos_project_repo_model::declared_repositories;
use bongos_project_repo_model::layout::{
    DEFINITIONS_DIR, PROJECT_FILE, TASK_FILE, WORKFLOW_FILE, WORKFLOWS_DIR,
};
use bongos_workflow_model::{Definition, LayerDirs, parse as parse_workflow};

pub const POOLS_FOLDER: &str = "pools";
pub const QUEUES_FOLDER: &str = "queues";
pub const TRIGGERS_FOLDER: &str = "triggers";
pub const POOLS_FILE: &str = "pools/pools.toml";
pub const QUEUES_FILE: &str = "queues/queues.toml";
pub const TRIGGERS_FILE: &str = "triggers/triggers.toml";
pub const LANE_TABLE: &str = "lanes/lanes.toml";
/// The hosted settings file, relative to `definitions/`.
pub const HOSTED_FILE: &str = "github/github.toml";
/// The lane table keys this feature reads.
pub const LANE_TABLE_KEYS: [&str; 3] = ["kind.pulls", "kind.binding.pools", "kind.binding.hooks"];

/// The text of one workflow definition and the name its problems are reported under
/// (`workflows/<folder>` for the project's own).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkflowText {
    pub label: String,
    pub text: String,
}

/// What the references are checked against: the texts of one tree of definitions. A missing file
/// is the empty text.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ReferenceInputs {
    pub pools: String,
    pub queues: String,
    pub triggers: String,
    pub lanes: String,
    /// The project's workflows (`workflows/*/workflow.toml`) in the tree.
    pub project_workflows: Vec<WorkflowText>,
    /// The user's and the shipped workflows by name; `None` when they are not known, and then
    /// every name the project does not define resolves.
    pub other_workflows: Option<BTreeMap<String, WorkflowText>>,
    /// Whether a name resolves outside the project, when only that is known (and
    /// `other_workflows` is `None`): a name that does not resolve is missing, one that does
    /// resolves with a definition that cannot be read here.
    pub other_resolves: Option<NameResolver>,
    /// Files with check declarations, by path relative to `definitions/`: the `task.toml` of each
    /// task with checks, and the named sets.
    pub check_files: Vec<(String, String)>,
    /// The ids of the tasks in the tree; `None` when the tasks do not parse.
    pub task_ids: Option<BTreeSet<String>>,
    /// The project's declared code repositories (`[code_repository.<name>]`), each with whether
    /// it names a `url`; `None` when they are not known, and then a `push` trigger's repository
    /// is not judged.
    pub repositories: Option<BTreeMap<String, bool>>,
    /// The hosted settings' `[self_healing]` table; `None` when the file is missing or does not
    /// parse (the hosted check reports that), and then its queue is not judged.
    pub self_healing: Option<HealingReference>,
}

/// The `[self_healing]` table of the hosted settings, and the line its `queue` key is on.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealingReference {
    pub settings: SelfHealing,
    pub queue_line: usize,
}

/// How a reference problem's message ends when the workflow it names does not resolve.
pub const UNRESOLVED_WORKFLOW: &str = "does not resolve in the project, user or shipped workflows";

/// One problem of the references: where it is and what it says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Problem {
    pub file: String,
    pub line: usize,
    pub message: String,
    /// The workflow name that did not resolve, when that is the problem.
    pub unresolved: Option<String>,
}

impl std::fmt::Display for Problem {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} line {}: {}", self.file, self.line, self.message)
    }
}

fn problem(file: &str, line: usize, message: impl Into<String>) -> Problem {
    Problem {
        file: file.to_string(),
        line,
        message: message.into(),
        unresolved: None,
    }
}

/// A problem of the workflow `name` not resolving.
fn unresolved_problem(file: &str, line: usize, name: &str, message: impl Into<String>) -> Problem {
    Problem {
        unresolved: Some(name.to_string()),
        ..problem(file, line, message)
    }
}

/// How a workflow name resolves.
enum Resolution<'a> {
    Missing,
    /// It resolves, but its definition cannot be read here.
    Unread,
    Found(&'a str, &'a Definition),
}

struct Workflows {
    project: BTreeMap<String, (String, Option<Definition>)>,
    others: Option<BTreeMap<String, (String, Option<Definition>)>>,
    other_resolves: Option<NameResolver>,
}

impl Workflows {
    fn new(inputs: &ReferenceInputs) -> Self {
        let read = |workflow: &WorkflowText| match parse_workflow(&workflow.text) {
            Ok(definition) => (
                definition.name.clone(),
                (workflow.label.clone(), Some(definition)),
            ),
            // A definition that does not parse is refused by the workflow check; its folder
            // name keeps the names that point at it from being reported as well.
            Err(_) => (
                workflow
                    .label
                    .rsplit('/')
                    .next()
                    .unwrap_or_default()
                    .to_string(),
                (workflow.label.clone(), None),
            ),
        };
        Self {
            project: inputs.project_workflows.iter().map(read).collect(),
            others: inputs.other_workflows.as_ref().map(|others| {
                others
                    .iter()
                    .map(|(name, workflow)| {
                        let (_, entry) = read(workflow);
                        (name.clone(), entry)
                    })
                    .collect()
            }),
            other_resolves: inputs.other_resolves.clone(),
        }
    }

    fn resolve(&self, name: &str) -> Resolution<'_> {
        fn found(entry: &(String, Option<Definition>)) -> Resolution<'_> {
            match entry {
                (label, Some(definition)) => Resolution::Found(label.as_str(), definition),
                (_, None) => Resolution::Unread,
            }
        }
        if let Some(entry) = self.project.get(name) {
            return found(entry);
        }
        match &self.others {
            None => match &self.other_resolves {
                Some(resolver) if !resolver.resolves(name) => Resolution::Missing,
                _ => Resolution::Unread,
            },
            Some(others) => others.get(name).map_or(Resolution::Missing, found),
        }
    }
}

/// Whether an item of `queue` may have no task: it has no `task_field`, or that field is optional.
pub fn items_may_lack_task(queue: &QueueDecl) -> bool {
    match &queue.task_field {
        None => true,
        Some(field) => queue
            .item
            .iter()
            .find(|item| &item.name == field)
            .is_none_or(|item| item.optional),
    }
}

/// The checks against the declared pools: each `needs` entry names a declared pool and asks for
/// what that pool can give.
struct Pools(Option<BTreeMap<String, PoolDecl>>);

impl Pools {
    fn check(&self, file: &str, line: usize, entry: &toml::Value, out: &mut Vec<Problem>) {
        let Some(pools) = &self.0 else {
            return;
        };
        let need = match parse_need(entry) {
            Ok(need) => need,
            Err(message) => {
                out.push(problem(file, line, message));
                return;
            }
        };
        match pools.get(&need.pool) {
            None => out.push(problem(
                file,
                line,
                format!("pool `{}` is not declared in {POOLS_FILE}", need.pool),
            )),
            Some(pool) => {
                if let Err(message) = need.check_against(pool) {
                    out.push(problem(file, line, message));
                }
            }
        }
    }

    /// Each entry of a `needs` value: an array of entries, or one entry.
    fn check_all(&self, file: &str, line: usize, needs: &toml::Value, out: &mut Vec<Problem>) {
        match needs {
            toml::Value::Array(entries) => {
                for entry in entries {
                    self.check(file, line, entry, out);
                }
            }
            entry => self.check(file, line, entry, out),
        }
    }
}

struct Queues(Option<BTreeMap<String, QueueDecl>>);

impl Queues {
    /// The queue `name`, or a problem when it is not declared. `Ok(None)` when the queues are not
    /// known (their file does not parse).
    fn get(
        &self,
        file: &str,
        line: usize,
        name: &str,
        out: &mut Vec<Problem>,
    ) -> Option<&QueueDecl> {
        let queues = self.0.as_ref()?;
        let queue = queues.get(name);
        if queue.is_none() {
            out.push(problem(
                file,
                line,
                format!("queue `{name}` is not declared in {QUEUES_FILE}"),
            ));
        }
        queue
    }
}

fn check_task(
    task_ids: Option<&BTreeSet<String>>,
    file: &str,
    line: usize,
    trigger: &str,
    task: &str,
    out: &mut Vec<Problem>,
) {
    if let Some(ids) = task_ids
        && !ids.contains(task)
    {
        out.push(problem(
            file,
            line,
            format!("trigger `{trigger}`: task `{task}` is not in the definitions"),
        ));
    }
}

/// The item field an input source reads (`item.<field>`), if it reads one.
fn item_field(source: &str) -> Option<&str> {
    source.strip_prefix("item.")
}

/// Checks the inputs that read item fields against `queue`'s fields. With `only_items` (a lane
/// kind's `pulls` entry) every input must read an item field.
fn check_item_inputs<'a>(
    inputs: impl Iterator<Item = (&'a str, &'a str)>,
    queue: Option<&QueueDecl>,
    only_items: bool,
    file: &str,
    line: usize,
    out: &mut Vec<Problem>,
) {
    for (input, source) in inputs {
        let Some(field) = item_field(source) else {
            if only_items {
                out.push(problem(
                    file,
                    line,
                    format!(
                        "input `{input}` of a pulls entry reads \"{source}\"; a pulls entry's inputs read item.<field> only"
                    ),
                ));
            }
            continue;
        };
        match queue {
            Some(queue) if !queue.item.iter().any(|item| item.name == field) => {
                out.push(problem(
                    file,
                    line,
                    format!(
                        "input `{input}` reads item.{field}, which is not an item field of queue `{}`",
                        queue.name
                    ),
                ));
            }
            _ => {}
        }
    }
}

/// Refuses each source of a trigger's `inputs` or push `fields` that a trigger cannot set: a
/// trigger sets `literal:<text>`, on a queue `item.<field>`, on a push `push.sha` and on a halt or
/// alert the `run.*` fields of the stop; a task or todo source would silently fall back to the
/// workflow's own.
#[allow(clippy::too_many_arguments)]
fn check_trigger_sources(
    trigger: &str,
    what: &str,
    sources: &BTreeMap<String, String>,
    on_push: bool,
    on_stop: bool,
    file: &str,
    line: usize,
    out: &mut Vec<Problem>,
) {
    for (name, source) in sources {
        let tip = on_push && source == crate::triggers::PUSH_SHA_SOURCE;
        let stop = on_stop && bongos_pools_model::decl::RUN_SOURCES.contains(&source.as_str());
        if tip || stop || source.starts_with("literal:") || item_field(source).is_some() {
            continue;
        }
        out.push(problem(
            file,
            line,
            format!(
                "trigger `{trigger}`: {what} `{name}` reads \"{source}\"; a trigger sets only literal:<text> and item.<field>"
            ),
        ));
    }
}

/// Where a run with no task comes from, for the messages of [`check_project_subject`].
struct NoTaskRun<'a> {
    file: &'a str,
    line: usize,
    /// The inputs the entry sets itself; a task input it sets is not read from the task.
    inputs: BTreeSet<&'a str>,
    /// Whether the run has a code tree: a trigger's run without a task has one only with `repo`;
    /// a lane job runs in its lane's tree or in a fresh one for `repo`.
    has_tree: bool,
    merge_into: bool,
    /// Why the run may have no task, ending the problem of a task input.
    why: String,
    /// What a merge node without `merge_into` lacks.
    no_branch: &'static str,
}

fn check_project_subject(
    label: &str,
    definition: &Definition,
    run: &NoTaskRun,
    out: &mut Vec<Problem>,
) {
    // One problem per input that reads the task, in declaration order.
    let task_inputs = definition
        .inputs
        .iter()
        .filter(|input| bongos_workflow_model::inputs::reads_task(&input.from));
    for (input, diagnostic) in
        task_inputs.zip(bongos_workflow_model::project_subject_problems(definition))
    {
        if !run.inputs.contains(input.name.as_str()) {
            out.push(problem(
                label,
                diagnostic.line,
                format!("{}; {}", diagnostic.message, run.why),
            ));
        }
    }
    for node in &definition.nodes {
        let Some(use_node) = &node.use_node else {
            continue;
        };
        if use_node.value != "merge" {
            continue;
        }
        if !run.has_tree {
            out.push(problem(
                label,
                use_node.line,
                "a run with no task and no repo has no tree to merge",
            ));
        } else if !run.merge_into {
            out.push(problem(
                label,
                use_node.line,
                format!(
                    "a merge node needs merge_into on {} line {}, because {}",
                    run.file, run.line, run.no_branch
                ),
            ));
        }
    }
}

fn text_of<'a>(table: &'a toml::Table, key: &str) -> Option<&'a str> {
    table.get(key).and_then(toml::Value::as_str)
}

fn check_lane_table(
    inputs: &ReferenceInputs,
    pools: &Pools,
    queues: &Queues,
    workflows: &Workflows,
    out: &mut Vec<Problem>,
) {
    if inputs.lanes.trim().is_empty() {
        return;
    }
    // A table that does not parse is refused by the lanes folder check.
    let Ok(kinds) = lane_fields(&inputs.lanes) else {
        return;
    };
    let trees: BTreeMap<String, bool> = parse_lane_table(&inputs.lanes, &LANE_TABLE_KEYS)
        .map(|table| {
            table
                .kinds
                .iter()
                .map(|kind| {
                    let has_trees = kind
                        .binding
                        .as_ref()
                        .is_some_and(|binding| !binding.trees.is_empty());
                    (kind.name.clone(), has_trees)
                })
                .collect()
        })
        .unwrap_or_default();
    for (kind, fields) in &kinds {
        for entry in &fields.pools {
            pools.check(LANE_TABLE, entry.line, &entry.value, out);
        }
        for (hook, entry) in &fields.hooks {
            match entry.value.as_table() {
                Some(table) => {
                    if let Some(needs) = table.get("needs") {
                        pools.check_all(LANE_TABLE, entry.line, needs, out);
                    }
                }
                None => out.push(problem(
                    LANE_TABLE,
                    entry.line,
                    format!(
                        "hook {hook} must be a table like {{ run = \"lanes/hooks/<script>\" }}"
                    ),
                )),
            }
        }
        for entry in &fields.pulls {
            let has_trees = trees.get(kind).copied().unwrap_or(false);
            check_pulls_entry(
                kind,
                has_trees,
                entry.line,
                &entry.value,
                queues,
                workflows,
                out,
            );
        }
    }
}

fn check_pulls_entry(
    kind: &str,
    has_trees: bool,
    line: usize,
    value: &toml::Value,
    queues: &Queues,
    workflows: &Workflows,
    out: &mut Vec<Problem>,
) {
    let Some(table) = value.as_table() else {
        out.push(problem(
            LANE_TABLE,
            line,
            "a pulls entry is a table like { queue = \"<queue>\", workflow = \"<workflow>\" }",
        ));
        return;
    };
    let Some(queue_name) = text_of(table, "queue") else {
        out.push(problem(LANE_TABLE, line, "a pulls entry needs a queue"));
        return;
    };
    let queue = queues.get(LANE_TABLE, line, queue_name, out);
    let inputs: Vec<(&str, &str)> = table
        .get("inputs")
        .and_then(toml::Value::as_table)
        .map(|inputs| {
            inputs
                .iter()
                .filter_map(|(input, source)| Some((input.as_str(), source.as_str()?)))
                .collect()
        })
        .unwrap_or_default();
    check_item_inputs(inputs.iter().copied(), queue, true, LANE_TABLE, line, out);

    let resolved =
        text_of(table, "workflow").map(|workflow| (workflow, workflows.resolve(workflow)));
    if let Some((workflow, Resolution::Missing)) = &resolved {
        out.push(unresolved_problem(
            LANE_TABLE,
            line,
            workflow,
            format!("workflow `{workflow}` {UNRESOLVED_WORKFLOW}"),
        ));
    }
    let Some(queue) = queue else {
        return;
    };
    if !items_may_lack_task(queue) {
        return;
    }
    let repo = text_of(table, "repo").is_some();
    if !has_trees && !repo {
        out.push(problem(
            LANE_TABLE,
            line,
            format!("kind {kind} has no lane tree; this pulls entry needs repo"),
        ));
    }
    if let Some((_, Resolution::Found(label, definition))) = resolved {
        let run = NoTaskRun {
            file: LANE_TABLE,
            line,
            inputs: inputs.iter().map(|(input, _)| *input).collect(),
            has_tree: true,
            merge_into: text_of(table, "merge_into").is_some(),
            why: format!(
                "{LANE_TABLE} line {line} runs it for items of queue `{}`, which may have no task",
                queue.name
            ),
            no_branch: "an item without a task has no task branch",
        };
        check_project_subject(label, definition, &run, out);
    }
}

/// A `push` trigger's repository must be a declared code repository with a `url`.
fn check_push_repository(
    repositories: Option<&BTreeMap<String, bool>>,
    trigger: &str,
    line: usize,
    repository: &str,
    out: &mut Vec<Problem>,
) {
    let Some(repositories) = repositories else {
        return;
    };
    match repositories.get(repository) {
        None => out.push(problem(
            TRIGGERS_FILE,
            line,
            format!(
                "trigger `{trigger}`: repository `{repository}` is not a declared code repository"
            ),
        )),
        Some(false) => out.push(problem(
            TRIGGERS_FILE,
            line,
            format!("trigger `{trigger}`: repository `{repository}` has no url"),
        )),
        Some(true) => {}
    }
}

fn check_trigger(
    trigger: &TriggerDecl,
    queues: &Queues,
    workflows: &Workflows,
    task_ids: Option<&BTreeSet<String>>,
    repositories: Option<&BTreeMap<String, bool>>,
    out: &mut Vec<Problem>,
) {
    let on_line = trigger.key_line("on");
    let action_line = trigger.key_line("action");
    let name = trigger.name.as_str();
    let mut on_queue = None;
    let on_push = matches!(trigger.on, On::Push { .. });
    let on_stop = matches!(trigger.on, On::Halt | On::Alert { .. });
    match &trigger.on {
        On::Queue { queue, consume } => {
            on_queue = queues
                .get(TRIGGERS_FILE, on_line, queue, out)
                .map(|queue| (queue, *consume));
        }
        On::TaskDone(task) | On::AllDone(AllDone::Under(task)) => {
            check_task(task_ids, TRIGGERS_FILE, on_line, name, task, out);
        }
        On::Push { repository, .. } => {
            check_push_repository(repositories, name, on_line, repository, out);
        }
        On::Timer(_)
        | On::AllDone(AllDone::WorkKind(_))
        | On::RunEnded { .. }
        | On::Halt
        | On::Alert { .. } => {}
    }
    match &trigger.action {
        Action::Dispatcher => {}
        Action::Push { queue, fields, .. } => {
            check_trigger_sources(
                name,
                "field",
                fields,
                on_push,
                on_stop,
                TRIGGERS_FILE,
                action_line,
                out,
            );
            if let Some(queue) = queues.get(TRIGGERS_FILE, action_line, queue, out) {
                for field in fields.keys() {
                    if !queue.item.iter().any(|item| &item.name == field) {
                        out.push(problem(
                            TRIGGERS_FILE,
                            action_line,
                            format!(
                                "trigger `{name}`: push field `{field}` is not an item field of queue `{}`",
                                queue.name
                            ),
                        ));
                    }
                }
            }
        }
        Action::Workflow {
            workflow,
            task,
            repo,
            base,
            merge_into,
            inputs,
        } => {
            if let Some(task) = task {
                check_task(task_ids, TRIGGERS_FILE, action_line, name, task, out);
            }
            check_trigger_sources(
                name,
                "input",
                inputs,
                on_push,
                on_stop,
                TRIGGERS_FILE,
                action_line,
                out,
            );
            if repo.is_none() && (base.is_some() || merge_into.is_some()) {
                out.push(problem(
                    TRIGGERS_FILE,
                    action_line,
                    "base and merge_into need repo",
                ));
            }
            let reads_item = inputs
                .iter()
                .filter(|(_, source)| item_field(source).is_some());
            match on_queue {
                Some((queue, _)) => check_item_inputs(
                    inputs
                        .iter()
                        .map(|(input, source)| (input.as_str(), source.as_str())),
                    Some(queue),
                    false,
                    TRIGGERS_FILE,
                    action_line,
                    out,
                ),
                None if matches!(trigger.on, On::Queue { .. }) => {}
                None => {
                    for (input, source) in reads_item {
                        out.push(problem(
                            TRIGGERS_FILE,
                            action_line,
                            format!(
                                "trigger `{name}`: input `{input}` reads {source}, but the trigger is not on a queue"
                            ),
                        ));
                    }
                }
            }
            let resolution = workflows.resolve(workflow);
            if let Resolution::Missing = resolution {
                out.push(unresolved_problem(
                    TRIGGERS_FILE,
                    action_line,
                    workflow,
                    format!("trigger `{name}`: workflow `{workflow}` {UNRESOLVED_WORKFLOW}"),
                ));
            }
            // A consuming trigger on a queue whose items always have a task runs on that task.
            let item_task = matches!(
                on_queue,
                Some((queue, true)) if !items_may_lack_task(queue)
            );
            if task.is_some() || item_task {
                return;
            }
            if let Resolution::Found(label, definition) = resolution {
                let run = NoTaskRun {
                    file: TRIGGERS_FILE,
                    line: action_line,
                    inputs: inputs.keys().map(String::as_str).collect(),
                    has_tree: repo.is_some(),
                    merge_into: merge_into.is_some(),
                    why: format!(
                        "trigger `{name}` on {TRIGGERS_FILE} line {action_line} runs it with no task"
                    ),
                    no_branch: "a run without a task has no task branch",
                };
                check_project_subject(label, definition, &run, out);
            }
        }
    }
}

fn check_entry_value(entry: &NeedEntry) -> Option<toml::Value> {
    match entry {
        NeedEntry::Pool(pool) => Some(toml::Value::String(pool.clone())),
        NeedEntry::Request { pool, rest } => {
            let mut table = rest.clone();
            table.insert("pool".to_string(), toml::Value::String(pool.clone()));
            Some(toml::Value::Table(table))
        }
        // The checks' own validation reports an entry of neither form.
        NeedEntry::Invalid(_) => None,
    }
}

/// Every problem of the references in `inputs`, sorted by file and line. Nothing declared and
/// nothing named is no problem. A declaration file that does not parse is the per-folder check's
/// to report; the references to what it would declare are not judged.
pub fn reference_problems(inputs: &ReferenceInputs) -> Vec<Problem> {
    let pools = Pools(parse_pools(&inputs.pools).ok().map(|parsed| {
        parsed
            .decls
            .into_iter()
            .map(|pool| (pool.name.clone(), pool))
            .collect()
    }));
    let queues = Queues(parse_queues(&inputs.queues).ok().map(|parsed| {
        parsed
            .decls
            .into_iter()
            .map(|queue| (queue.name.clone(), queue))
            .collect()
    }));
    let triggers = parse_triggers(&inputs.triggers)
        .map(|parsed| parsed.decls)
        .unwrap_or_default();
    let workflows = Workflows::new(inputs);
    let mut out = Vec::new();

    check_lane_table(inputs, &pools, &queues, &workflows, &mut out);

    for (label, definition) in workflows.project.values() {
        let Some(definition) = definition else {
            continue;
        };
        for node in &definition.nodes {
            if let Some(needs) = &node.needs {
                pools.check_all(label, needs.line, &needs.value, &mut out);
            }
        }
    }

    for (path, text) in &inputs.check_files {
        // A file that does not parse is refused by the checks' own validation.
        let Ok(table) = parse_check_file(path, text) else {
            continue;
        };
        for decl in table.check.iter().chain(&table.closing) {
            let line = decl.line.unwrap_or(1);
            for entry in &decl.needs {
                if let Some(value) = check_entry_value(entry) {
                    pools.check(path, line, &value, &mut out);
                }
            }
        }
    }

    for trigger in &triggers {
        check_trigger(
            trigger,
            &queues,
            &workflows,
            inputs.task_ids.as_ref(),
            inputs.repositories.as_ref(),
            &mut out,
        );
    }

    if let Some(healing) = &inputs.self_healing
        && healing.settings.enabled
        && let Some(name) = &healing.settings.queue
    {
        queues.get(HOSTED_FILE, healing.queue_line, name, &mut out);
    }

    out.sort_by(|a, b| {
        a.file
            .cmp(&b.file)
            .then(a.line.cmp(&b.line))
            .then_with(|| a.message.cmp(&b.message))
    });
    out.dedup();
    out
}

/// The workflow folders among `files`, sorted, as `(folder name, text of workflow.toml)`. A
/// folder whose file is only named by `paths` (a tree that holds no workflow files) has the
/// empty text, which does not parse and so resolves its name without a definition.
fn workflow_folders(files: &TreeFiles) -> Vec<(String, String)> {
    let prefix = format!("{WORKFLOWS_DIR}/");
    let suffix = format!("/{WORKFLOW_FILE}");
    let rooted = format!("{DEFINITIONS_DIR}/{prefix}");
    let mut found: BTreeMap<String, String> = files
        .paths
        .iter()
        .filter_map(|path| path.strip_prefix(&rooted)?.strip_suffix(&suffix))
        .filter(|folder| !folder.contains('/'))
        .map(|folder| (folder.to_string(), String::new()))
        .collect();
    for (path, _) in files.all_relative() {
        let Some(folder) = path
            .strip_prefix(&prefix)
            .and_then(|rest| rest.strip_suffix(&suffix))
            .filter(|folder| !folder.contains('/'))
        else {
            continue;
        };
        if let Some(text) = files.text(path) {
            found.insert(folder.to_string(), text);
        }
    }
    found.into_iter().collect()
}

/// What the workflows outside the project are read from.
pub enum OtherWorkflows {
    /// Not known: every name the project does not define resolves.
    Unknown,
    /// The user's and shipped workflow folders; their project layer is ignored, since the
    /// project's workflows are read from the files.
    Layers(LayerDirs),
    /// Only whether a name resolves; the definitions cannot be read.
    Resolver(NameResolver),
}

/// Whether a workflow name resolves outside the project.
#[derive(Clone)]
pub struct NameResolver(Arc<dyn Fn(&str) -> bool + Send + Sync>);

impl NameResolver {
    pub fn new(resolves: impl Fn(&str) -> bool + Send + Sync + 'static) -> Self {
        Self(Arc::new(resolves))
    }

    fn resolves(&self, name: &str) -> bool {
        (self.0)(name)
    }
}

impl std::fmt::Debug for NameResolver {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("NameResolver")
    }
}

impl PartialEq for NameResolver {
    fn eq(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl Eq for NameResolver {}

/// Reads the inputs of [`reference_problems`] from the files of a tree of definitions.
/// `other` says where the user's and shipped workflows come from.
pub fn read_inputs(files: &TreeFiles, other: OtherWorkflows) -> ReferenceInputs {
    let project_workflows = workflow_folders(files)
        .into_iter()
        .map(|(folder, text)| WorkflowText {
            label: format!("{WORKFLOWS_DIR}/{folder}"),
            text,
        })
        .collect();
    let mut other_resolves = None;
    let other_workflows = match other {
        OtherWorkflows::Unknown => None,
        OtherWorkflows::Resolver(resolver) => {
            other_resolves = Some(resolver);
            None
        }
        OtherWorkflows::Layers(mut dirs) => {
            dirs.project = None;
            Some(
                bongos_workflow_model::layers::resolve(&dirs)
                    .resolved
                    .into_iter()
                    .filter_map(|resolved| {
                        let text =
                            std::fs::read_to_string(resolved.dir.join(WORKFLOW_FILE)).ok()?;
                        let label = resolved.dir.to_string_lossy().into_owned();
                        Some((resolved.name, WorkflowText { label, text }))
                    })
                    .collect(),
            )
        }
    };

    let mut check_files: Vec<(String, String)> = files
        .all_relative()
        .filter(|(path, _)| {
            path.strip_prefix("checks/sets/")
                .is_some_and(|name| !name.contains('/') && name.ends_with(".toml"))
        })
        .filter_map(|(path, bytes)| {
            Some((path.to_string(), String::from_utf8(bytes.to_vec()).ok()?))
        })
        .collect();
    let tree = files.definitions();
    let task_ids = tree.as_ref().map(|tree| {
        tree.nodes()
            .into_iter()
            .map(|node| node.definition.id.clone())
            .collect()
    });
    if let Some(tree) = &tree {
        for node in tree.nodes() {
            if !node.definition.extra.contains_key("checks") {
                continue;
            }
            let file = if node.folder.is_empty() {
                TASK_FILE.to_string()
            } else {
                format!("{}/{TASK_FILE}", node.folder)
            };
            if let Some(text) = files.text(&file) {
                check_files.push((file, text));
            }
        }
    }
    check_files.sort();

    let text_of = |path: &str| files.text(path).unwrap_or_default();
    ReferenceInputs {
        pools: text_of(POOLS_FILE),
        queues: text_of(QUEUES_FILE),
        triggers: text_of(TRIGGERS_FILE),
        lanes: text_of(LANE_TABLE),
        project_workflows,
        other_workflows,
        other_resolves,
        check_files,
        task_ids,
        repositories: files
            .text(PROJECT_FILE)
            .and_then(|text| declared_repositories_of(&text)),
        self_healing: files
            .text(HOSTED_FILE)
            .and_then(|text| healing_reference_in(&text)),
    }
}

pub(crate) fn healing_reference_in(text: &str) -> Option<HealingReference> {
    let settings = HostedSettings::parse(text).ok()?.self_healing;
    let mut in_table = false;
    let mut queue_line = 1;
    for (index, line) in text.lines().enumerate() {
        let line = line.trim();
        if line.starts_with('[') {
            in_table = line == "[self_healing]";
        } else if in_table
            && line
                .split('=')
                .next()
                .is_some_and(|key| key.trim() == "queue")
        {
            queue_line = index + 1;
        }
    }
    Some(HealingReference {
        settings,
        queue_line,
    })
}

/// The project's declared code repositories (`[code_repository.<name>]` of the text of its
/// project file), each with whether it names a `url`. `None` when the text does not parse: then a
/// `push` trigger's repository is not judged.
pub fn declared_repositories_of(text: &str) -> Option<BTreeMap<String, bool>> {
    let project: bongos_work_model::ProjectFile = toml::from_str(text).ok()?;
    Some(
        declared_repositories(&project)
            .into_iter()
            .map(|repository| (repository.name, !repository.url.trim().is_empty()))
            .collect(),
    )
}
