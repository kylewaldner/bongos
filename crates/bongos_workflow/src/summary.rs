//! The pre-run summary of `workflow: run` (feature 20, step 17): what a run of a definition would
//! do, read from the definition and the inputs resolved for the task, before anything starts.
//! Pure: no disk, no engine. The modal shows [`Summary::text`], and the tests read the same dump.
//!
//! It lists the graph outline, per node the kind, agent, model, permission mode, caps, program
//! permissions and sandbox state, and the inputs with their source (an override reads
//! `override`), marking the missing ones. Other features add lines through [`SummaryLines`]
//! (such as the projects whose task graph the run can edit), and hear Enter on Start.

use std::fmt::Write as _;
use std::sync::Arc;

use bongos_work_model::commands::Context as WorkContext;
use bongos_workflow_model::Layer;
use bongos_workflow_model::definition::{AgentKind, Definition, Node, NodeKind, Target};
use bongos_workflow_model::inputs::Input;
use gpui::App;

use crate::extensions::EngineExtensions;
use crate::lifecycle::{StartRequest, agent_of};
use crate::runner_claude::{AgentDefaults, NodeCaps};
use crate::runner_program::{ProgramCaps, ProgramSettings};

/// Whether a program node would run inside the OS sandbox, probed once for the machine.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SandboxState {
    Sandboxed,
    /// The reason the sandbox cannot be created. With no working OS sandbox a program asks or
    /// refuses; it runs unsandboxed only when a person approved or the setting allowed it.
    NotSandboxed(String),
}

impl SandboxState {
    /// `sandboxed`, or `none: <reason> (programs ask or refuse)`. A try's summary says
    /// "unsandboxed (...)" only when a person approved or the setting allowed it.
    pub fn label(&self) -> String {
        match self {
            Self::Sandboxed => "sandboxed".to_string(),
            Self::NotSandboxed(reason) => format!("none: {reason} (programs ask or refuse)"),
        }
    }
}

/// One node of the summary.
#[derive(Debug, Clone, PartialEq)]
pub struct NodeSummary {
    pub name: String,
    pub kind: NodeKind,
    /// The agent of an agent node.
    pub agent: Option<AgentKind>,
    pub model: Option<String>,
    pub permission_mode: Option<String>,
    /// `max_turns`, cost and minutes for an agent node; minutes for a program node.
    pub caps: String,
    /// The tools an agent node may use.
    pub allowed_tools: Vec<String>,
    /// The shipped program (`use`) or script a program node runs.
    pub program: Option<String>,
    pub commands: Vec<String>,
    pub network: Vec<String>,
    pub mcp: Vec<String>,
    /// The sandbox state of a program node that runs a script.
    pub sandbox: Option<SandboxState>,
    /// Where the node leads, in route order.
    pub leads_to: Vec<String>,
}

/// What a run of a definition would do.
#[derive(Debug, Clone, PartialEq)]
pub struct Summary {
    pub workflow: String,
    pub layer: Layer,
    pub description: Option<String>,
    pub start: String,
    pub nodes: Vec<NodeSummary>,
    pub ends: Vec<String>,
    pub inputs: Vec<Input>,
    /// The lines the registered [`SummaryLine`]s add; [`Summary::build`] leaves it empty.
    pub notes: Vec<String>,
    /// The registered yes or no choices, by name; [`Summary::build`] leaves it empty.
    pub choices: Vec<(String, StartChoice)>,
}

/// What a run of a definition would be, as the lines other features add read it.
#[derive(Debug, Clone)]
pub struct SummaryFacts {
    pub definition: Definition,
    pub layer: Layer,
    /// The hash the run's attempt would record ([`crate::definitions::definition_hash`]).
    pub definition_hash: String,
    /// The id of the project repository the run would run in; `None` for a task of an
    /// old-format project.
    pub project_id: Option<String>,
}

/// Lines a feature adds to the summary of `workflow: run`.
pub trait SummaryLine: 'static {
    /// The lines; none adds nothing.
    fn lines(&self, facts: &SummaryFacts, cx: &App) -> Vec<String>;

    /// Enter on Start of the summary, by the person whose context `ctx` is: it was built from a
    /// `PersonAtKeyboard` in the action's window, so the person saw the lines before starting.
    /// Records what starting confirms; the default records nothing.
    fn confirm(&self, facts: &SummaryFacts, ctx: &WorkContext, cx: &mut App) {
        let _ = (facts, ctx, cx);
    }
}

/// The registered summary lines, in the order they were registered, held by
/// [`EngineExtensions::summary_lines`].
pub struct SummaryLines;

impl SummaryLines {
    pub fn register(line: Arc<dyn SummaryLine>, cx: &mut App) {
        EngineExtensions::update(cx, |extensions| extensions.summary_lines.push(line));
    }

    /// Every registered source of lines.
    pub fn all(cx: &App) -> Vec<Arc<dyn SummaryLine>> {
        EngineExtensions::try_read(cx)
            .map(|extensions| extensions.summary_lines.snapshot().to_vec())
            .unwrap_or_default()
    }

    /// The lines every registered source adds for `facts`.
    pub fn lines(facts: &SummaryFacts, cx: &App) -> Vec<String> {
        Self::all(cx)
            .iter()
            .flat_map(|line| line.lines(facts, cx))
            .collect()
    }
}

/// What a choice of the pre-run summary reads of the start it would make.
#[derive(Debug, Clone)]
pub struct StartPreview {
    /// The id of the project repository the run would run in.
    pub project_id: Option<String>,
    /// The value the person toggled this choice to, if they did.
    pub toggled: Option<bool>,
}

/// A yes or no choice shown as a line of the summary, with a row that flips it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StartChoice {
    /// The word before the colon: `unattended`.
    pub label: String,
    pub value: bool,
    /// Where the value comes from, as `project setting` or `your choice`.
    pub source_text: String,
}

impl StartChoice {
    /// The line the summary shows: `unattended: on (project setting)`.
    pub fn line(&self) -> String {
        let value = if self.value { "on" } else { "off" };
        format!("{}: {value} ({})", self.label, self.source_text)
    }
}

/// Reads a choice for a start; `None` shows no line.
pub type ChoiceReader = fn(&StartPreview, &App) -> Option<StartChoice>;
/// Writes a choice's value into the request that starts the run.
pub type ChoiceWriter = fn(&mut StartRequest, bool);

/// The registered choices of the summary, by name, in the order they were registered, held by
/// [`EngineExtensions::summary_choices`].
pub struct SummaryChoices;

impl SummaryChoices {
    /// Registers a choice; one registered again under the same name is removed first, so the new
    /// one goes last.
    pub fn register(name: &str, read: ChoiceReader, write: ChoiceWriter, cx: &mut App) {
        EngineExtensions::update(cx, |extensions| {
            extensions.summary_choices.remove(name);
            extensions
                .summary_choices
                .insert(name, Arc::new((read, write)));
        });
    }

    /// The registered choices, in registration order, with their names.
    fn all(cx: &App) -> Vec<(Arc<str>, Arc<(ChoiceReader, ChoiceWriter)>)> {
        let Some(extensions) = EngineExtensions::try_read(cx) else {
            return Vec::new();
        };
        let choices = &extensions.summary_choices;
        choices
            .names()
            .into_iter()
            .filter_map(|name| choices.get(&name).map(|choice| (name, choice)))
            .collect()
    }

    /// Each registered choice that shows, with its name; `toggled` holds the values the person
    /// flipped, by name.
    pub fn read(
        project_id: Option<&str>,
        toggled: &std::collections::BTreeMap<String, bool>,
        cx: &App,
    ) -> Vec<(String, StartChoice)> {
        Self::all(cx)
            .iter()
            .filter_map(|(name, choice)| {
                let preview = StartPreview {
                    project_id: project_id.map(str::to_string),
                    toggled: toggled.get(&**name).copied(),
                };
                Some((name.to_string(), (choice.0)(&preview, cx)?))
            })
            .collect()
    }

    /// Writes the toggled values into `request`.
    pub fn apply(
        toggled: &std::collections::BTreeMap<String, bool>,
        request: &mut StartRequest,
        cx: &App,
    ) {
        for (name, choice) in Self::all(cx) {
            if let Some(value) = toggled.get(&*name) {
                (choice.1)(request, *value);
            }
        }
    }
}

impl Summary {
    pub fn build(
        definition: &Definition,
        layer: Layer,
        inputs: Vec<Input>,
        sandbox: &SandboxState,
        agents: &AgentDefaults,
        programs: &ProgramSettings,
    ) -> Self {
        Self {
            workflow: definition.name.clone(),
            layer,
            description: definition.description.clone(),
            start: definition.start_node().to_string(),
            nodes: definition
                .nodes
                .iter()
                .map(|node| node_summary(definition, node, sandbox, agents, programs))
                .collect(),
            ends: definition.ends.iter().map(|end| end.name.clone()).collect(),
            inputs,
            notes: Vec::new(),
            choices: Vec::new(),
        }
    }

    /// Adds the line of the flaky tests the checks nodes cleared, from their outputs (one per
    /// node or branch), to the notes; none cleared adds nothing.
    pub fn with_cleared_flakes<'a>(
        mut self,
        outputs: impl IntoIterator<Item = &'a serde_json::Value>,
    ) -> Self {
        if let Some(line) = cleared_flakes_line(outputs) {
            self.notes.push(line);
        }
        self
    }

    /// The inputs that are required and have no value.
    pub fn missing(&self) -> Vec<&Input> {
        self.inputs.iter().filter(|input| input.missing).collect()
    }

    /// Whether Enter may start the run: no input is missing.
    pub fn can_start(&self) -> bool {
        self.inputs.iter().all(|input| !input.missing)
    }

    /// The summary as text, the way the modal shows it.
    pub fn text(&self) -> String {
        let mut out = String::new();
        let _ = writeln!(out, "Workflow {} ({})", self.workflow, self.layer.label());
        if let Some(description) = &self.description {
            let _ = writeln!(out, "{}", description.trim());
        }
        if !self.choices.is_empty() {
            let _ = writeln!(out);
            for (_, choice) in &self.choices {
                let _ = writeln!(out, "{}", choice.line());
            }
        }
        if !self.notes.is_empty() {
            let _ = writeln!(out);
            for note in &self.notes {
                let _ = writeln!(out, "{note}");
            }
        }
        let _ = writeln!(out, "\nGraph (start: {})", self.start);
        for node in &self.nodes {
            let marker = if node.name == self.start { "*" } else { " " };
            let leads = if node.leads_to.is_empty() {
                String::new()
            } else {
                format!(" -> {}", node.leads_to.join(", "))
            };
            let _ = writeln!(out, " {marker} {}{leads}", node.name);
        }
        if !self.ends.is_empty() {
            let _ = writeln!(out, "   ends: {}", self.ends.join(", "));
        }
        let _ = writeln!(out, "\nNodes");
        for node in &self.nodes {
            write_node(&mut out, node);
        }
        let _ = writeln!(out, "\nInputs");
        if self.inputs.is_empty() {
            let _ = writeln!(out, "  none");
        }
        for input in &self.inputs {
            let value = match &input.value {
                Some(value) => one_line(&value.to_text()),
                None => "(no value)".to_string(),
            };
            let missing = if input.missing { " MISSING" } else { "" };
            let _ = writeln!(
                out,
                "  {}: {value} [from {}]{missing}",
                input.name, input.source
            );
        }
        let missing: Vec<&str> = self
            .missing()
            .into_iter()
            .map(|input| input.name.as_str())
            .collect();
        if !missing.is_empty() {
            let _ = writeln!(
                out,
                "\nMissing inputs: {}. Supply them to start.",
                missing.join(", ")
            );
        }
        out
    }
}

/// `flaky tests cleared: N (a; b)` from the `cleared` lists of the outputs of checks nodes (each
/// entry reads `<check>: <key> (<item>)`, or `<check>: <key>` for a whole run), a test cleared
/// in more than one branch counted once;
/// `None` when no output cleared a test.
pub fn cleared_flakes_line<'a>(
    outputs: impl IntoIterator<Item = &'a serde_json::Value>,
) -> Option<String> {
    let mut tests: Vec<&str> = Vec::new();
    for test in outputs
        .into_iter()
        .filter_map(|output| output.get("cleared")?.as_array())
        .flatten()
        .filter_map(|test| test.as_str())
    {
        if !tests.contains(&test) {
            tests.push(test);
        }
    }
    (!tests.is_empty()).then(|| {
        format!(
            "flaky tests cleared: {} ({})",
            tests.len(),
            tests.join("; ")
        )
    })
}

fn node_summary(
    definition: &Definition,
    node: &Node,
    sandbox: &SandboxState,
    agents: &AgentDefaults,
    programs: &ProgramSettings,
) -> NodeSummary {
    let kind = node.kind.value;
    let permissions = node.permissions.clone().unwrap_or_default();
    let mut leads_to = Vec::new();
    for route in &node.routes {
        match &route.to {
            Some(Target::One(to)) => leads_to.push(to.clone()),
            Some(Target::Many(many)) => leads_to.extend(many.iter().cloned()),
            None => {}
        }
        if let Some(fan_out) = &route.fan_out {
            leads_to.push(format!("{} (fan out over {})", fan_out.to, fan_out.over));
        }
    }
    let mut summary = NodeSummary {
        name: node.name.clone(),
        kind,
        agent: None,
        model: None,
        permission_mode: None,
        caps: String::new(),
        allowed_tools: Vec::new(),
        program: None,
        commands: permissions.commands,
        network: permissions.network,
        mcp: permissions.mcp,
        sandbox: None,
        leads_to,
    };
    match kind {
        NodeKind::Agent => {
            let caps = NodeCaps::resolve(definition, node, agents);
            summary.agent = Some(agent_of(definition, node));
            summary.caps = format!(
                "{} turns, ${:.2}, {} min",
                caps.max_turns, caps.max_cost_usd, caps.max_minutes
            );
            summary.model = Some(caps.model);
            summary.permission_mode = Some(caps.permission_mode);
            summary.allowed_tools = caps.allowed_tools;
        }
        NodeKind::Program => {
            let caps = ProgramCaps::resolve(node, programs);
            summary.caps = format!("{} min", caps.max_minutes);
            if let Some(used) = &node.use_node {
                summary.program = Some(format!("built in {}", used.value));
            } else if let Some(script) = &node.script {
                summary.program = Some(format!("script {}", script.value));
                summary.sandbox = Some(sandbox.clone());
            }
        }
    }
    summary
}

fn write_node(out: &mut String, node: &NodeSummary) {
    let kind = match node.kind {
        NodeKind::Agent => "agent",
        NodeKind::Program => "program",
    };
    let _ = writeln!(out, "  {} [{kind}]", node.name);
    if let Some(agent) = node.agent {
        let agent = match agent {
            AgentKind::Claude => "claude",
        };
        let _ = writeln!(out, "    agent: {agent}");
    }
    if let Some(model) = &node.model {
        let _ = writeln!(out, "    model: {model}");
    }
    if let Some(mode) = &node.permission_mode {
        let _ = writeln!(out, "    permission mode: {mode}");
    }
    if !node.allowed_tools.is_empty() {
        let _ = writeln!(out, "    allowed tools: {}", node.allowed_tools.join(", "));
    }
    let _ = writeln!(out, "    caps: {}", node.caps);
    if let Some(program) = &node.program {
        let _ = writeln!(out, "    runs: {program}");
    }
    if node.kind == NodeKind::Program {
        let list = |items: &[String]| {
            if items.is_empty() {
                "none".to_string()
            } else {
                items.join(", ")
            }
        };
        let _ = writeln!(out, "    permissions:");
        let _ = writeln!(out, "      commands: {}", list(&node.commands));
        let _ = writeln!(out, "      network: {}", list(&node.network));
        let _ = writeln!(out, "      mcp: {}", list(&node.mcp));
    }
    if let Some(sandbox) = &node.sandbox {
        let _ = writeln!(out, "    sandbox: {}", sandbox.label());
    }
}

fn one_line(text: &str) -> String {
    let line = text.split_whitespace().collect::<Vec<_>>().join(" ");
    if line.chars().count() > 80 {
        let cut: String = line.chars().take(77).collect();
        format!("{cut}...")
    } else {
        line
    }
}
