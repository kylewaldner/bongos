//! The check pass: one run over the files of `definitions/` that applies every rule a landing,
//! `workflow: validate` and hosted set-up apply to the definitions alone, through the validators
//! those use. It reads only the bytes it is given and executes nothing: no program node, check,
//! hook script, git, shell or prompt render, and no network.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::sync::{Arc, OnceLock};

use bongos_definitions_check_model::{
    CheckProblem, DEFAULT_MACHINE_NOT_RUN, DEFAULT_NOT_CHECKED, DefinitionFiles, Group, Report,
    split_line,
};
use bongos_hosted::offline::{OfflineInput, Origin, RULES, named_refusals};
use bongos_hosted_model::generate::GenerateOptions;
use bongos_lanes::github_host::{PlanBuildError, plan_from_files};
use bongos_project_repo::{
    CheckSettings, DefinitionRuleSet, OwnedTreeFiles, TreeFiles, entry_problems_in_files,
};
use bongos_project_repo_model::checks::{
    SCHEMA_CHECK, approval_policy_problems, landing_declaration_problems, schema_problems,
};
use bongos_project_repo_model::layout::{DEFINITIONS_DIR, PROJECT_FILE, WORKFLOWS_DIR};
use bongos_project_repo_model::{DefinitionTree, Problem};
use bongos_workflow::definitions::{Report as WorkflowReport, validate_project_definitions_from};
use bongos_workflow_model::definition::AgentKind;
use bongos_workflow_model::layers::DEFINITION_FILE;
use bongos_workflow_model::{
    Ceilings, DefinitionSource, MachineContext, Severity, ValidationContext,
};

use crate::machine::{MCP_SERVERS, MachineFacts, OPEN_PROJECTS, PROTECTED_LOCATIONS};
use crate::rules::rule_set;

/// The rule of a workflow's own problems.
pub const WORKFLOW_RULE: &str = "workflow";

/// What a message adds to an unresolved workflow name when the profile and user layers were not
/// read.
const LAYERS_NOT_READ: &str = "the profile and user workflow layers were not read";

/// A commit the offline hosted rules accept, standing for the one set up would write: the
/// definitions here are a checkout, not a commit.
const OFFLINE_COMMIT: &str = "0000000000000000000000000000000000000000";

/// Checks `files` (checkout-relative paths, as the loader gives them) with the rules `settings`
/// turn on and the machine facts `facts`. The report's `checkout` is empty; the caller names it.
/// Each file is read once.
pub fn check(files: &DefinitionFiles, facts: &MachineFacts, settings: &CheckSettings) -> Report {
    let tree = read_tree(files);
    let owned = OwnedTreeFiles::from_files(
        tree.iter()
            .map(|(path, bytes)| (path.clone(), bytes.clone())),
    );
    let view = owned.view();
    let mut rules = rule_set(settings);
    // The open projects are this machine's: the hook runs below only with the facts.
    let projects_hook = rules.remove_hook(bongos_graph::validate_hook::check_projects);
    rules.set_workflow_resolver(resolver(&tree));

    let mut found = Found {
        tree: &tree,
        problems: Vec::new(),
    };
    check_one(&view, &rules, &mut found);
    tree_checks(&view, &rules, facts, &mut found);
    workflows(&tree, &rules, facts, settings, projects_hook, &mut found);
    protected(&view, &tree, facts, &mut found);
    hosted(&tree, settings, &mut found);

    let ran = facts.checks_run();
    let not_run = DEFAULT_MACHINE_NOT_RUN
        .into_iter()
        .filter(|name| !ran.contains(name))
        .map(str::to_string)
        .collect();
    Report::new(
        "",
        found.problems,
        ran.into_iter().map(str::to_string).collect(),
        not_run,
        DEFAULT_NOT_CHECKED.map(str::to_string).to_vec(),
    )
}

/// The files under `definitions/`, by path relative to it, each read once.
fn read_tree(files: &DefinitionFiles) -> BTreeMap<String, Vec<u8>> {
    let prefix = format!("{DEFINITIONS_DIR}/");
    files
        .paths()
        .into_iter()
        .filter_map(|path| {
            let relative = path.strip_prefix(&prefix)?;
            Some((relative.to_string(), files.read(path)?.to_vec()))
        })
        .collect()
}

/// The problems found so far, with the files they may name.
struct Found<'a> {
    tree: &'a BTreeMap<String, Vec<u8>>,
    problems: Vec<CheckProblem>,
}

impl Found<'_> {
    fn push(&mut self, group: Group, rule: &str, file: String, line: Option<u32>, message: String) {
        self.problems.push(CheckProblem {
            file,
            line,
            rule: rule.to_string(),
            message,
            group,
        });
    }

    /// `problem` (a path relative to `definitions/` and a reason that may start `line N: `).
    /// A path that names no file of the tree (a task id, say) stays in the message.
    fn problem(&mut self, group: Group, rule: &str, problem: &Problem) {
        let (line, reason) = split_line(&problem.reason);
        let path = problem
            .path
            .strip_prefix(&format!("{DEFINITIONS_DIR}/"))
            .unwrap_or(&problem.path);
        let is_file = path.contains('/') || self.tree.contains_key(path);
        let (file, message) = if path.is_empty() {
            (DEFINITIONS_DIR.to_string(), reason)
        } else if is_file {
            (format!("{DEFINITIONS_DIR}/{path}"), reason)
        } else {
            (DEFINITIONS_DIR.to_string(), format!("{path}: {reason}"))
        };
        self.push(group, rule, file, line, message);
    }
}

/// Check 1 (`schema`): the layout (an unknown file under `definitions/` among it), the project
/// and task parse, the project's landing declarations and approval policy, its
/// `[[landing.checks]]` entries, and every folder validator, under the folder's name.
fn check_one(view: &TreeFiles, rules: &DefinitionRuleSet, found: &mut Found) {
    let extra: Vec<String> = rules
        .stamp_paths()
        .into_iter()
        .chain(rules.folder_names().map(|name| format!("{name}/")))
        .collect();
    let paths = view.paths.iter().map(String::as_str);
    let mut problems = schema_problems(paths, view.files.to_vec(), &extra);
    if let Ok(definitions) = DefinitionTree::parse_files(view.files.iter().cloned())
        && let Some(project) = &definitions.project
    {
        let amending: Vec<&str> = rules.amending_names().collect();
        problems.extend(landing_declaration_problems(project, &amending));
        problems.extend(approval_policy_problems(project));
    }
    problems.extend(entry_problems_in_files(view.files, rules));
    for problem in &problems {
        found.problem(Group::Definitions, SCHEMA_CHECK, problem);
    }
    for (path, bytes) in view.folder_files {
        let folder = path.split('/').next().unwrap_or(path);
        for problem in rules.folder_file_problems(path, bytes) {
            found.problem(Group::Definitions, folder, &problem);
        }
    }
}

/// Every tree check of `rules`, under its name. A workflow name the shipped and project
/// workflows do not resolve depends on this machine's layers: a machine problem, dropped when
/// the layers' names (`facts`) hold it.
fn tree_checks(
    view: &TreeFiles,
    rules: &DefinitionRuleSet,
    facts: &MachineFacts,
    found: &mut Found,
) {
    for check in rules.tree_checks() {
        for problem in (check.run)(view, rules) {
            if !problem.machine_dependent {
                found.problem(Group::Definitions, &check.name, &problem.problem);
                continue;
            }
            let mut problem = problem.problem;
            match &facts.workflow_layers {
                Some(layers) => {
                    if unresolved_name(&problem.reason).is_some_and(|name| layers.contains(name)) {
                        continue;
                    }
                }
                None => problem.reason = format!("{} ({LAYERS_NOT_READ})", problem.reason),
            }
            found.problem(Group::Machine, &check.name, &problem);
        }
    }
}

/// The workflow name in a `references` problem "... names workflow <name>, which does not exist".
fn unresolved_name(reason: &str) -> Option<&str> {
    let (_, rest) = reason.rsplit_once("names workflow ")?;
    rest.strip_suffix(", which does not exist")
}

/// Whether a workflow `name` resolves in the shipped or the project workflows of `tree`.
fn resolver(tree: &BTreeMap<String, Vec<u8>>) -> bongos_project_repo::WorkflowResolver {
    let mut names: BTreeSet<String> = shipped_names().clone();
    let source = TreeSource(tree);
    for (dir, text) in workflow_files(&source) {
        names.insert(dir.to_string());
        if let Ok(definition) = bongos_workflow_model::parse(&text) {
            names.insert(definition.name);
        }
    }
    Arc::new(move |name: &str| names.contains(name))
}

/// The names of the shipped workflows, by their directory and their `name`.
fn shipped_names() -> &'static BTreeSet<String> {
    static NAMES: OnceLock<BTreeSet<String>> = OnceLock::new();
    NAMES.get_or_init(|| {
        let suffix = format!("/{DEFINITION_FILE}");
        let mut names = BTreeSet::new();
        for file in bongos_workflow::shipped::FILES {
            let Some(dir) = file.path.strip_suffix(&suffix) else {
                continue;
            };
            names.insert(dir.to_string());
            if let Ok(definition) = bongos_workflow_model::parse(file.contents) {
                names.insert(definition.name);
            }
        }
        names
    })
}

/// Each `workflows/<dir>/workflow.toml` of `source`, as its directory and text.
fn workflow_files(source: &TreeSource) -> Vec<(String, String)> {
    let suffix = format!("/{DEFINITION_FILE}");
    source
        .0
        .iter()
        .filter_map(|(path, bytes)| {
            let dir = path
                .strip_prefix(&format!("{WORKFLOWS_DIR}/"))?
                .strip_suffix(&suffix)?;
            (!dir.contains('/')).then_some(())?;
            Some((dir.to_string(), String::from_utf8(bytes.clone()).ok()?))
        })
        .collect()
}

/// The files of `definitions/`, as a workflow source rooted there.
struct TreeSource<'a>(&'a BTreeMap<String, Vec<u8>>);

impl DefinitionSource for TreeSource<'_> {
    fn read(&self, path: &str) -> io::Result<Vec<u8>> {
        self.0
            .get(path)
            .cloned()
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
    }

    fn list(&self, dir: &str) -> io::Result<Vec<String>> {
        let prefix = if dir.is_empty() {
            String::new()
        } else {
            format!("{}/", dir.trim_end_matches('/'))
        };
        Ok(self
            .0
            .keys()
            .filter_map(|path| path.strip_prefix(prefix.as_str()))
            .map(str::to_string)
            .collect())
    }
}

/// The validation context of `settings` (`workflows.ceilings`, `workflows.fan_out_width`,
/// `workflows.programs.allow_network`, `github_lanes.fan_out_checks`), with no loop bound, as the
/// landing check judges a loop, and an empty machine part.
fn validation_context(settings: &CheckSettings) -> ValidationContext {
    let defaults = ValidationContext::default();
    let ceilings = Ceilings::default();
    let number = |path: &str, default: u32| {
        u32::try_from(settings.u64_at(path, u64::from(default))).unwrap_or(default)
    };
    let ceiling = |key: &str, default: u32| number(&format!("workflows.ceilings.{key}"), default);
    ValidationContext {
        ceilings: Ceilings {
            max_turns: ceiling("max_turns", ceilings.max_turns),
            max_cost_usd: settings
                .value_at("workflows.ceilings.max_cost_usd")
                .and_then(serde_json::Value::as_f64)
                .unwrap_or(ceilings.max_cost_usd),
            max_minutes: ceiling("max_minutes", ceilings.max_minutes),
            max_passes: ceiling("max_passes", ceilings.max_passes),
            retries: ceiling("retries", ceilings.retries),
            program_max_minutes: ceiling("program_max_minutes", ceilings.program_max_minutes),
            spread_max_minutes: ceiling("spread_max_minutes", ceilings.spread_max_minutes),
            allow_bypass_permissions: settings.bool_at(
                "workflows.ceilings.allow_bypass_permissions",
                ceilings.allow_bypass_permissions,
            ),
        },
        fan_out_width: number("workflows.fan_out_width", defaults.fan_out_width).max(1),
        loop_bound: None,
        allow_network: settings.bool_at("workflows.programs.allow_network", defaults.allow_network),
        spread_kinds: settings.bool_at("github_lanes.fan_out_checks", defaults.spread_kinds),
        ..defaults
    }
}

/// Every MCP server a workflow file names (`mcp__<server>__...`), for each agent CLI: the
/// machine part under which no server is missing, so what remains depends on the definitions.
fn named_servers(tree: &BTreeMap<String, Vec<u8>>) -> BTreeMap<AgentKind, BTreeSet<String>> {
    let mut servers = BTreeSet::new();
    let prefix = format!("{WORKFLOWS_DIR}/");
    for (_, bytes) in tree.iter().filter(|(path, _)| path.starts_with(&prefix)) {
        let text = String::from_utf8_lossy(bytes);
        for (at, _) in text.match_indices("mcp__") {
            let rest = &text[at + "mcp__".len()..];
            let end = rest
                .find(|c: char| !(c.is_ascii_alphanumeric() || matches!(c, '_' | '-' | '.')))
                .unwrap_or(rest.len());
            let token = &rest[..end];
            let server = token.split_once("__").map_or(token, |(server, _)| server);
            if !server.is_empty() {
                servers.insert(server.to_string());
            }
        }
    }
    [AgentKind::Claude, AgentKind::Codex]
        .into_iter()
        .map(|agent| (agent, servers.clone()))
        .collect()
}

/// A workflow error: its file, line and message.
type WorkflowError = (String, Option<u32>, String);

/// The errors of `report` (warnings are not problems), each on its `workflow.toml`.
fn workflow_errors(report: &WorkflowReport) -> Vec<WorkflowError> {
    let mut errors = Vec::new();
    for definition in &report.definitions {
        let file = format!(
            "{DEFINITIONS_DIR}/{WORKFLOWS_DIR}/{}/{DEFINITION_FILE}",
            definition.dir.to_string_lossy()
        );
        if let Some(error) = &definition.load_error {
            let (line, message) = split_line(error);
            errors.push((file.clone(), line, message));
        }
        for diagnostic in &definition.diagnostics {
            if diagnostic.severity != Severity::Error {
                continue;
            }
            let message = match &diagnostic.node {
                Some(node) => format!("node {node}: {}", diagnostic.message),
                None => diagnostic.message.clone(),
            };
            let line = u32::try_from(diagnostic.line).ok();
            errors.push((file.clone(), line, message));
        }
    }
    errors
}

/// Every project workflow through workflow validation with the hooks of `rules`, which read the
/// whole definitions: once under a machine part that misses nothing (the problems are the
/// definitions'), once with the facts' MCP servers (only the new problems are the machine's).
/// The graph's open-projects check runs only with the facts' open projects.
fn workflows(
    tree: &BTreeMap<String, Vec<u8>>,
    rules: &DefinitionRuleSet,
    facts: &MachineFacts,
    settings: &CheckSettings,
    projects_hook: bool,
    found: &mut Found,
) {
    let source = TreeSource(tree);
    let context = validation_context(settings);
    let validate = |machine: MachineContext| {
        let context = context.clone().with_machine(machine);
        match validate_project_definitions_from(&source, None, &context, rules) {
            Ok(report) => workflow_errors(&report),
            Err(error) => vec![(
                format!("{DEFINITIONS_DIR}/{WORKFLOWS_DIR}"),
                None,
                error.to_string(),
            )],
        }
    };
    let definitions = validate(MachineContext {
        mcp_servers: named_servers(tree),
        spread_limit: None,
    });
    if let Some(servers) = facts.servers() {
        let known: BTreeSet<&WorkflowError> = definitions.iter().collect();
        let machine = validate(MachineContext {
            mcp_servers: servers,
            spread_limit: facts.spread_limit.clone(),
        });
        for (file, line, message) in machine {
            if !known.contains(&(file.clone(), line, message.clone())) {
                found.push(Group::Machine, MCP_SERVERS, file, line, message);
            }
        }
    }
    for (file, line, message) in definitions {
        found.push(Group::Definitions, WORKFLOW_RULE, file, line, message);
    }
    if let (true, Some(open)) = (projects_hook, &facts.open_projects) {
        for (dir, text) in workflow_files(&source) {
            let Ok(definition) = bongos_workflow_model::parse(&text) else {
                continue;
            };
            let file = format!("{DEFINITIONS_DIR}/{WORKFLOWS_DIR}/{dir}/{DEFINITION_FILE}");
            for diagnostic in bongos_graph::validate_hook::check_projects_against(&definition, open)
            {
                let line = u32::try_from(diagnostic.line).ok();
                found.push(
                    Group::Machine,
                    OPEN_PROJECTS,
                    file.clone(),
                    line,
                    diagnostic.message,
                );
            }
        }
    }
}

/// `project-profile`'s protected-location refusals, with the facts' protected locations: every
/// profile counts as touched, since the tree is judged alone.
fn protected(
    view: &TreeFiles,
    tree: &BTreeMap<String, Vec<u8>>,
    facts: &MachineFacts,
    found: &mut Found,
) {
    let Some(locations) = &facts.protected_locations else {
        return;
    };
    let profiles = bongos_project_profile::landing::definition_files_of(view);
    let changed: Vec<String> = tree.keys().cloned().collect();
    for refusal in
        bongos_project_profile::landing::protected_refusals(&profiles, &changed, locations)
    {
        found.problem(
            Group::Machine,
            PROTECTED_LOCATIONS,
            &refusal.to_repo_problem(),
        );
    }
}

/// The folders and files the hosted plan reads.
const HOSTED_INPUTS: [&str; 4] = ["github/", "lanes/", "triggers/", "profiles/"];

/// The hosted offline rules (`bongos_hosted::offline`) over the plan of the files, each under
/// its rule's name. The project repository's part of `hosted-repository` needs the checkout's
/// `origin` and is skipped. A plan that fails for another reason than its own rules (a file
/// that does not parse) has nothing to say here: check 1 reports the file.
fn hosted(tree: &BTreeMap<String, Vec<u8>>, settings: &CheckSettings, found: &mut Found) {
    // The plan reads a copy, so each of the caller's files is still read once.
    let mut inputs = DefinitionFiles::new();
    for (path, bytes) in tree {
        if path == PROJECT_FILE || HOSTED_INPUTS.iter().any(|folder| path.starts_with(folder)) {
            inputs.insert(format!("{DEFINITIONS_DIR}/{path}"), bytes.clone());
        }
    }
    let budget = settings.bool_at("github_lanes.job_budget", false);
    let warm = settings.bool_at("github_lanes.warm_setup", false);
    let plan = match plan_from_files(&inputs, budget, warm) {
        Ok(plan) => Ok(plan),
        Err(error) => match error.downcast_ref::<PlanBuildError>() {
            Some(PlanBuildError(errors)) => Err(errors.clone()),
            None => return,
        },
    };
    let options = GenerateOptions {
        definitions_commit: OFFLINE_COMMIT.to_string(),
    };
    let input = OfflineInput {
        local_authority: false,
        plan: &plan,
        options: &options,
        origin: Origin::NotGiven,
    };
    let file = format!("{DEFINITIONS_DIR}/{}", HOSTED_SETTINGS_FILE);
    for (rule, refusal) in named_refusals(RULES, &input) {
        found.push(
            Group::HostedOffline,
            rule,
            file.clone(),
            None,
            refusal.to_string(),
        );
    }
}

/// The hosted settings, relative to `definitions/`.
const HOSTED_SETTINGS_FILE: &str = "github/github.toml";
