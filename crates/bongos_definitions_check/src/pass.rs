//! The check pass: one run over the files of `definitions/` that applies every rule a landing,
//! `workflow: validate` and hosted set-up apply to the definitions alone, through the validators
//! those use. It reads only the bytes it is given and executes nothing: no program node, check,
//! hook script, git, shell or prompt render, and no network.

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::sync::{Arc, OnceLock};

use bongos_definitions_check_model::{
    DEFAULT_MACHINE_NOT_RUN, DEFAULT_NOT_CHECKED, DefinitionFiles, Diagnostic, Group, Report,
};
use bongos_graph::validate_hook::GRAPH_PROJECTS_HOOK;
use bongos_hosted::offline::{OfflineInput, Origin, RULES, named_refusals};
use bongos_hosted::set_up::Refusal;
use bongos_hosted_engine::{PlanBuildError, plan_from_files};
use bongos_hosted_model::generate::GenerateOptions;
use bongos_hosted_model::plan::PlanError;
use bongos_lanes::github_host::PlanSettings;
use bongos_pools::{NameResolver, OtherWorkflows, POOL_REFERENCES_HOOK};
use bongos_project_repo::{
    CheckSettings, DefinitionRuleSet, OwnedTreeFiles, RuleContext, TreeFiles,
    entry_problems_in_tree,
};
use bongos_project_repo_model::MachineDependence;
use bongos_project_repo_model::checks::{
    SCHEMA_CHECK, approval_policy_problems, landing_declaration_problems, layout_problems,
};
use bongos_project_repo_model::layout::{DEFINITIONS_DIR, PROJECT_FILE, WORKFLOWS_DIR};
use bongos_workflow::definitions::{Report as WorkflowReport, validate_project_definitions_from};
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
    let resolver = resolver(&tree);
    // The context holds what the pass has of this machine: the tree's resolver, and the open
    // projects as a fixed list when the facts give them. It gives no workflow layers: nothing
    // is read from this machine's disk.
    let mut context = RuleContext::new(settings.clone()).with_workflow_resolver(resolver.clone());
    if let Some(open) = &facts.open_projects {
        context = context.with_open_projects(fixed_open_projects(open));
    }
    let rules = rule_set(&context);
    // The open projects and the pools references are judged by machine checks below, with the
    // facts and the resolver of these files, not by the definitions' validation.
    let machine_hooks = [GRAPH_PROJECTS_HOOK, POOL_REFERENCES_HOOK];
    let mut definition_rules = rules.clone();
    for name in machine_hooks {
        definition_rules.remove_hook(name);
    }
    debug_assert_eq!(
        definition_rules.hooks().len(),
        rules.hooks_except(&machine_hooks).len()
    );

    let mut found = Found {
        tree: &tree,
        problems: Vec::new(),
        ran: BTreeSet::new(),
    };
    check_one(&view, &rules, &mut found);
    tree_checks(&view, &rules, facts, &mut found);
    let hooks = Hooks {
        projects: rules.hook(GRAPH_PROJECTS_HOOK).cloned(),
        pools: rules
            .hook(POOL_REFERENCES_HOOK)
            .is_some()
            .then_some(resolver),
    };
    workflows(
        &view,
        &tree,
        &definition_rules,
        facts,
        settings,
        hooks,
        &mut found,
    );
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
    /// The graph's open-projects hook, when it was in the rule set.
    projects: Option<bongos_workflow_model::NamedHook>,
    /// The resolver the pools reference hook runs with, when that hook was in the rule set.
    pools: Option<bongos_project_repo::WorkflowResolver>,
}

/// The open projects `open`, `(id, title)`, as a provider that always gives that list.
fn fixed_open_projects(open: &[(String, String)]) -> bongos_project_repo::OpenProjects {
    let list: Vec<bongos_project_repo::OpenProject> = open
        .iter()
        .map(|(id, title)| bongos_project_repo::OpenProject {
            id: id.clone(),
            title: title.clone(),
        })
        .collect();
    Arc::new(move || list.clone())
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
    problems: Vec<(Group, Diagnostic)>,
    /// The machine checks that ran.
    ran: BTreeSet<&'static str>,
}

impl Found<'_> {
    /// A `rule` problem that names a workflow the shipped and project workflows do not resolve:
    /// a machine problem, dropped when the profile and user layers (`facts`) hold the name.
    fn unresolved(
        &mut self,
        facts: &MachineFacts,
        rule: &str,
        name: &str,
        mut diagnostic: Diagnostic,
    ) {
        match &facts.workflow_layers {
            Some(layers) => {
                if layers.contains(name) {
                    return;
                }
            }
            None => diagnostic.message = format!("{} ({LAYERS_NOT_READ})", diagnostic.message),
        }
        self.problem(Group::Machine, rule, diagnostic);
    }

    /// `diagnostic` under `rule`, its file relative to `definitions/` as it is.
    fn push(&mut self, group: Group, rule: &str, mut diagnostic: Diagnostic) {
        diagnostic.rule = rule.to_string();
        self.problems.push((group, diagnostic));
    }

    /// `diagnostic` under `rule`, with a file relative to `definitions/` (a leading
    /// `definitions/` is dropped). A file that names no file of the tree (a task id, say) moves
    /// into the message, and the problem is on the folder.
    fn problem(&mut self, group: Group, rule: &str, mut diagnostic: Diagnostic) {
        let path = diagnostic
            .file
            .strip_prefix(&format!("{DEFINITIONS_DIR}/"))
            .unwrap_or(&diagnostic.file)
            .to_string();
        let is_file = path.contains('/') || self.tree.contains_key(&path);
        if !path.is_empty() && !is_file {
            diagnostic.message = format!("{path}: {}", diagnostic.message);
            diagnostic.file = String::new();
        } else {
            diagnostic.file = path;
        }
        self.push(group, rule, diagnostic);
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
        found.problem(
            Group::Definitions,
            SCHEMA_CHECK,
            Diagnostic::from_problem(problem),
        );
    }
    for (path, bytes) in view.folder_files {
        let folder = path.split('/').next().unwrap_or(path);
        for diagnostic in rules.folder_file_diagnostics(path, bytes) {
            found.problem(Group::Definitions, folder, diagnostic);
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
    if facts.workflow_layers.is_some() {
        found.ran.insert(PROFILE_LAYER);
    }
    for check in rules.tree_checks() {
        for diagnostic in check.diagnostics(view, rules) {
            match diagnostic.machine.clone() {
                Some(MachineDependence::Workflow(name)) => {
                    found.unresolved(facts, &check.name, &name, diagnostic);
                }
                None => found.problem(Group::Definitions, &check.name, diagnostic),
            }
        }
    }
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

/// A workflow error: its file (relative to `definitions/`), line and message.
type WorkflowError = (String, Option<u32>, String);

/// The problem of the workflow error `error`.
fn workflow_problem((file, line, message): WorkflowError) -> Diagnostic {
    let diagnostic = Diagnostic::new(file, message);
    match line {
        Some(line) => diagnostic.at(line),
        None => diagnostic,
    }
}

/// The problem a workflow validation hook's `diagnostic` is, on the workflow file `file`
/// (relative to `definitions/`): its line, and its node before its message.
fn hook_problem(file: &str, diagnostic: &bongos_workflow_model::Diagnostic) -> Diagnostic {
    let message = match &diagnostic.node {
        Some(node) => format!("node {node}: {}", diagnostic.message),
        None => diagnostic.message.clone(),
    };
    workflow_problem((
        file.to_string(),
        u32::try_from(diagnostic.line).ok(),
        message,
    ))
}

/// The errors of `report` (warnings are not problems), each on its `workflow.toml`. A parse
/// error is on the line the parse names.
fn workflow_errors(report: &WorkflowReport) -> Vec<WorkflowError> {
    let mut errors = Vec::new();
    for definition in &report.definitions {
        let file = format!(
            "{WORKFLOWS_DIR}/{}/{DEFINITION_FILE}",
            definition.dir.to_string_lossy()
        );
        if let Some(error) = &definition.load_error {
            let (line, message) = match definition.load_line {
                Some(line) => (
                    u32::try_from(line).ok(),
                    error
                        .strip_prefix(&format!("line {line}:"))
                        .unwrap_or(error)
                        .trim()
                        .to_string(),
                ),
                None => (None, error.clone()),
            };
            errors.push((file.clone(), line, message));
        }
        for diagnostic in &definition.diagnostics {
            if diagnostic.severity != Severity::Error {
                continue;
            }
            let problem = hook_problem(&file, diagnostic);
            errors.push((
                file.clone(),
                problem.span.map(|span| span.line),
                problem.message,
            ));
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
        match validate_project_definitions_from(&source, None, &context, rules) {
            Ok(report) => workflow_errors(&report),
            Err(error) => vec![(WORKFLOWS_DIR.to_string(), None, error.to_string())],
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
                found.push(Group::Machine, rule, workflow_problem(error));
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
    for error in definitions {
        found.push(Group::Definitions, WORKFLOW_RULE, workflow_problem(error));
    }
    if let Some(resolver) = &hooks.pools {
        pool_references(view, &source, resolver, facts, found);
    }
    if let Some(hook) = &hooks.projects {
        found.ran.insert(OPEN_PROJECTS);
        for (dir, text) in workflow_files(&source) {
            let Ok(definition) = bongos_workflow_model::parse(&text) else {
                continue;
            };
            let file = format!("{WORKFLOWS_DIR}/{dir}/{DEFINITION_FILE}");
            for diagnostic in hook.run(&definition, &source) {
                let diagnostic = bongos_workflow_model::Diagnostic {
                    node: None,
                    ..diagnostic
                };
                found.push(
                    Group::Machine,
                    OPEN_PROJECTS,
                    hook_problem(&file, &diagnostic),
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
        let file = format!("{WORKFLOWS_DIR}/{dir}/{DEFINITION_FILE}");
        for found_problem in all.iter().filter(|problem| problem.file == label) {
            let diagnostic = bongos_workflow_model::Diagnostic {
                node: None,
                line: found_problem.line,
                severity: Severity::Error,
                message: found_problem.message.clone(),
            };
            let problem = hook_problem(&file, &diagnostic);
            if let Some(name) = &found_problem.unresolved {
                found.unresolved(facts, WORKFLOW_RULE, name, problem);
            } else {
                found.push(Group::Definitions, WORKFLOW_RULE, problem);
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
        found.problem(Group::Machine, PROTECTED_LOCATIONS, refusal);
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
        scoped_tokens: false,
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
        found.push(Group::HostedOffline, rule, plan_problem(tree, &refusal));
    }
}

/// The problem a hosted refusal of the plan is: on the file it is about, with its text.
fn plan_problem(tree: &BTreeMap<String, Vec<u8>>, refusal: &Refusal) -> Diagnostic {
    Diagnostic::new(refusal_file(tree, refusal), refusal.to_string())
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
