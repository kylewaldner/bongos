//! The check pass: one run over the files of `definitions/` that applies every rule a landing,
//! `workflow: validate` and hosted set-up apply to the definitions alone, through the validators
//! those use. It reads only the bytes it is given and executes nothing: no program node, check,
//! hook script, git, shell or prompt render, and no network.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::path::Path;
use std::sync::{Arc, OnceLock};

use bongos_definitions_check_model::{
    CheckProblem, DEFAULT_MACHINE_NOT_RUN, DEFAULT_NOT_CHECKED, DefinitionFiles, Group, Report,
    split_line,
};
use bongos_hosted::offline::{OfflineInput, Origin, RULES, named_refusals};
use bongos_hosted::set_up::Refusal;
use bongos_hosted_model::generate::GenerateOptions;
use bongos_hosted_model::plan::PlanError;
use bongos_lanes::github_host::{PlanBuildError, PlanSettings, plan_from_files};
use bongos_pools::{NameResolver, OtherWorkflows};
use bongos_project_repo::{
    CheckSettings, DefinitionRuleSet, OwnedTreeFiles, TreeFiles, entry_problems_in_tree,
};
use bongos_project_repo_model::Problem;
use bongos_project_repo_model::checks::{
    SCHEMA_CHECK, approval_policy_problems, landing_declaration_problems, layout_problems,
};
use bongos_project_repo_model::layout::{DEFINITIONS_DIR, PROJECT_FILE, WORKFLOWS_DIR};
use bongos_workflow::definitions::{
    NeedsJudge, Report as WorkflowReport, validate_project_definitions_judging,
};
use bongos_workflow_model::ValidationHook;
use bongos_workflow_model::definition::AgentKind;
use bongos_workflow_model::layers::DEFINITION_FILE;
use bongos_workflow_model::{
    Ceilings, DefinitionSource, MachineContext, Severity, ValidationContext,
};

use crate::machine::{
    MCP_EXCLUDE, MCP_SERVERS, MachineFacts, OPEN_PROJECTS, PROFILE_LAYER, PROTECTED_LOCATIONS,
    SPREAD_LIMIT,
};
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
    let projects_hook = rules.remove_hook(&ValidationHook::new(
        bongos_graph::validate_hook::check_projects,
    ));
    // The pools hook reads the workflow folders the engine set in this process, from disk: it
    // runs below with the resolver of these files instead.
    let pools_hook = rules.remove_hook(&ValidationHook::new(
        bongos_pools::workflow_reference_diagnostics,
    ));
    let resolver = resolver(&tree);
    rules.set_workflow_resolver(resolver.clone());

    let mut found = Found {
        tree: &tree,
        problems: Vec::new(),
        ran: BTreeSet::new(),
    };
    check_one(&view, &rules, &mut found);
    tree_checks(&view, &rules, facts, &mut found);
    let hooks = Hooks {
        projects: projects_hook,
        pools: pools_hook.then_some(resolver),
    };
    workflows(&view, &tree, &rules, facts, settings, hooks, &mut found);
    protected(&view, &tree, facts, &mut found);
    hosted(&tree, settings, &mut found);

    let (ran, not_run): (Vec<&str>, Vec<&str>) = DEFAULT_MACHINE_NOT_RUN
        .into_iter()
        .partition(|name| found.ran.contains(name));
    Report::new(
        "",
        found.problems,
        ran.into_iter().map(str::to_string).collect(),
        not_run.into_iter().map(str::to_string).collect(),
        DEFAULT_NOT_CHECKED.map(str::to_string).to_vec(),
    )
}

/// The validation hooks the pass runs itself rather than through the rule set.
struct Hooks {
    /// Whether the graph's open-projects hook was in the rule set.
    projects: bool,
    /// The resolver the pools reference hook runs with, when that hook was in the rule set.
    pools: Option<bongos_project_repo::WorkflowResolver>,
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
    /// The machine checks that ran.
    ran: BTreeSet<&'static str>,
}

impl Found<'_> {
    /// A `rule` problem that names a workflow the shipped and project workflows do not resolve:
    /// a machine problem, dropped when the profile and user layers (`facts`) hold the name.
    fn unresolved(&mut self, facts: &MachineFacts, rule: &str, mut problem: Problem) {
        match &facts.workflow_layers {
            Some(layers) => {
                if unresolved_name(&problem.reason).is_some_and(|name| layers.contains(name)) {
                    return;
                }
            }
            None => problem.reason = format!("{} ({LAYERS_NOT_READ})", problem.reason),
        }
        self.problem(Group::Machine, rule, &problem);
    }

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
    /// A path may end ` line N` (as `pool-references` names its lines) instead.
    fn problem(&mut self, group: Group, rule: &str, problem: &Problem) {
        let (mut line, reason) = split_line(&problem.reason);
        let mut path = problem
            .path
            .strip_prefix(&format!("{DEFINITIONS_DIR}/"))
            .unwrap_or(&problem.path);
        if let Some((file, number)) = path.rsplit_once(" line ")
            && let Ok(number) = number.parse::<u32>()
            && line.is_none()
        {
            path = file;
            line = Some(number);
        }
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
    // The task files parse once here; the layout, the declarations and the entries all read this.
    let mut problems = layout_problems(paths, &extra);
    match view.parse() {
        Ok(definitions) => {
            if let Some(project) = &definitions.project {
                let amending: Vec<&str> = rules.amending_names().collect();
                problems.extend(landing_declaration_problems(project, &amending));
                problems.extend(approval_policy_problems(project));
            }
            problems.extend(entry_problems_in_tree(&definitions, rules));
        }
        Err(parse) => problems.extend(parse),
    }
    for problem in &problems {
        found.problem(Group::Definitions, SCHEMA_CHECK, problem);
    }
    for (path, bytes) in view.folder_files {
        let folder = path.split('/').next().unwrap_or(path);
        for problem in folder_file_problems(rules, path, bytes) {
            found.problem(Group::Definitions, folder, &problem);
        }
    }
}

/// [`DefinitionRuleSet::folder_file_problems`], with the lane table judged by the keys of
/// `rules` rather than by those the app registered in this process: the check has no app, so
/// `kind.pulls` is accepted exactly when the settings turn on the feature that reads it.
fn folder_file_problems(rules: &DefinitionRuleSet, path: &str, bytes: &[u8]) -> Vec<Problem> {
    let Some((folder, _)) = path.split_once('/') else {
        return Vec::new();
    };
    let text = String::from_utf8_lossy(bytes);
    let lane_table_keys = rules.lane_table_keys();
    rules
        .folders()
        .iter()
        .filter(|(name, _)| name == folder)
        .flat_map(|(name, validator)| {
            if name == bongos_lanes::LANES_FOLDER {
                bongos_lanes::validate_folder_accepting(Path::new(path), &text, &lane_table_keys)
            } else {
                validator(Path::new(path), &text)
            }
        })
        .collect()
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
    if facts.workflow_layers.is_some() {
        found.ran.insert(PROFILE_LAYER);
    }
    for check in rules.tree_checks() {
        for problem in (check.run)(view, rules) {
            if problem.machine_dependent {
                found.unresolved(facts, &check.name, problem.problem);
            } else {
                found.problem(Group::Definitions, &check.name, &problem.problem);
            }
        }
    }
}

/// The workflow name in a `references` problem "... names workflow <name>, which does not exist"
/// or a `pool-references` one "... workflow `<name>` does not resolve in ...".
fn unresolved_name(reason: &str) -> Option<&str> {
    if let Some(name) = bongos_pools::unresolved_workflow(reason) {
        return Some(name);
    }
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
        fan_beside: settings.bool_at("workflows.fan_beside", defaults.fan_beside),
        branch_files: settings.bool_at("workflows.branch_files", defaults.branch_files),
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
    [AgentKind::Claude]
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
/// definitions'), then once for each machine fact given: the installed MCP servers, those
/// servers less `workflows.mcp_exclude`, and the spread limit. Only the problems a run adds to
/// the ones before it are its check's. The graph's open-projects check runs only with the facts'
/// open projects; the pools reference hook runs with the resolver of `hooks`.
fn workflows(
    view: &TreeFiles,
    tree: &BTreeMap<String, Vec<u8>>,
    rules: &DefinitionRuleSet,
    facts: &MachineFacts,
    settings: &CheckSettings,
    hooks: Hooks,
    found: &mut Found,
) {
    let source = TreeSource(tree);
    let context = validation_context(settings);
    let validate = |machine: MachineContext| {
        let context = context.clone().with_machine(machine);
        // The nodes' `needs` are judged as the settings say, not as this process registered.
        let needs = NeedsJudge::Exactly(rules.needs());
        match validate_project_definitions_judging(&source, None, &context, rules, needs) {
            Ok(report) => workflow_errors(&report),
            Err(error) => vec![(
                format!("{DEFINITIONS_DIR}/{WORKFLOWS_DIR}"),
                None,
                error.to_string(),
            )],
        }
    };
    let missing_none = named_servers(tree);
    let definitions = validate(MachineContext {
        mcp_servers: missing_none.clone(),
        spread_limit: None,
    });
    let mut known: BTreeSet<WorkflowError> = definitions.iter().cloned().collect();
    let mut machine = |rule: &'static str, machine: MachineContext, found: &mut Found| {
        found.ran.insert(rule);
        for error in validate(machine) {
            if known.insert(error.clone()) {
                let (file, line, message) = error;
                found.push(Group::Machine, rule, file, line, message);
            }
        }
    };
    if let Some(servers) = &facts.mcp_servers {
        let installed = MachineContext {
            mcp_servers: servers.clone(),
            spread_limit: None,
        };
        machine(MCP_SERVERS, installed, found);
        if let Some(servers) = facts.excluded_servers() {
            let excluded = MachineContext {
                mcp_servers: servers,
                spread_limit: None,
            };
            machine(MCP_EXCLUDE, excluded, found);
        }
    }
    if let Some(limit) = &facts.spread_limit {
        let limited = MachineContext {
            mcp_servers: missing_none,
            spread_limit: Some(limit.clone()),
        };
        machine(SPREAD_LIMIT, limited, found);
    }
    for (file, line, message) in definitions {
        found.push(Group::Definitions, WORKFLOW_RULE, file, line, message);
    }
    if let Some(resolver) = &hooks.pools {
        pool_references(view, &source, resolver, facts, found);
    }
    if let (true, Some(open)) = (hooks.projects, &facts.open_projects) {
        found.ran.insert(OPEN_PROJECTS);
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

/// The pools reference hook over every project workflow, with the workflows outside the project
/// resolved by `resolver` (the shipped and project ones) and nothing read but the files. Its
/// problems are the workflow's, as validation files a hook's; one that names a workflow the
/// resolver does not know is a machine problem, as in the tree checks.
fn pool_references(
    view: &TreeFiles,
    source: &TreeSource,
    resolver: &bongos_project_repo::WorkflowResolver,
    facts: &MachineFacts,
    found: &mut Found,
) {
    if !source.0.contains_key(PROJECT_FILE) {
        return;
    }
    // The inputs and the problems are the whole tree's, read once; each workflow takes its own.
    let shared = resolver.clone();
    let other = OtherWorkflows::Resolver(NameResolver::new(move |name| shared(name)));
    let all = bongos_pools::reference_problems(&bongos_pools::read_inputs(view, other));
    for (dir, text) in workflow_files(source) {
        let Ok(definition) = bongos_workflow_model::parse(&text) else {
            continue;
        };
        let label = bongos_workflow_model::hook_folder(&definition);
        let file = format!("{DEFINITIONS_DIR}/{WORKFLOWS_DIR}/{dir}/{DEFINITION_FILE}");
        for diagnostic in all
            .iter()
            .filter(|problem| problem.file == label)
            .map(|problem| bongos_workflow_model::Diagnostic {
                node: None,
                line: problem.line,
                severity: Severity::Error,
                message: problem.message.clone(),
            })
        {
            let line = u32::try_from(diagnostic.line).ok();
            if bongos_pools::unresolved_workflow(&diagnostic.message).is_some() {
                let reason = match line {
                    Some(line) => format!("line {line}: {}", diagnostic.message),
                    None => diagnostic.message,
                };
                let problem = Problem {
                    path: format!("{WORKFLOWS_DIR}/{dir}/{DEFINITION_FILE}"),
                    reason,
                };
                found.unresolved(facts, WORKFLOW_RULE, problem);
            } else {
                found.push(
                    Group::Definitions,
                    WORKFLOW_RULE,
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
    found.ran.insert(PROTECTED_LOCATIONS);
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
    let warm_setup = settings.bool_at("github_lanes.warm_setup", false);
    let cache_limits = settings.bool_at("github_lanes.cache_limits", false);
    let plan_settings = PlanSettings {
        budget,
        warm_setup,
        cache_limits,
    };
    let plan = match plan_from_files(&inputs, plan_settings) {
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
    for (rule, refusal) in named_refusals(RULES, &input) {
        let file = format!("{DEFINITIONS_DIR}/{}", refusal_file(tree, &refusal));
        found.push(Group::HostedOffline, rule, file, None, refusal.to_string());
    }
}

/// The hosted settings, relative to `definitions/`.
const HOSTED_SETTINGS_FILE: &str = "github/github.toml";

/// The file of `definitions/` a hosted refusal is about, when it says: a code repository's token
/// or URL is the project file's, a profile's binding, cache or warm table is that profile's file
/// (when the tree holds it). Anything else is the hosted settings'.
fn refusal_file(tree: &BTreeMap<String, Vec<u8>>, refusal: &Refusal) -> String {
    let Refusal::Plan(errors) = refusal else {
        return HOSTED_SETTINGS_FILE.to_string();
    };
    let [error] = errors.as_slice() else {
        return HOSTED_SETTINGS_FILE.to_string();
    };
    match error {
        PlanError::RepositoryWithoutToken { .. }
        | PlanError::RepositoryUsesProjectToken { .. }
        | PlanError::WarmRepositoryNotOnGithub { .. } => PROJECT_FILE.to_string(),
        PlanError::EngineOnlySecretBound { profile, .. }
        | PlanError::WarmRepositoryRequired { profile }
        | PlanError::UnknownWarmRepository { profile, .. } => {
            let file = format!("profiles/{profile}/profile.toml");
            if tree.contains_key(&file) {
                file
            } else {
                HOSTED_SETTINGS_FILE.to_string()
            }
        }
        _ => HOSTED_SETTINGS_FILE.to_string(),
    }
}
