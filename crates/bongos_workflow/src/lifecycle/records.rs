use super::*;

/// The todo a run completes: `index` when it names an open todo, else with no index the first
/// open one.
pub fn open_todo(task: &Task, index: Option<usize>) -> Option<(usize, &bongos_work_model::Todo)> {
    let todos = &task.file.as_ref()?.todos;
    match index {
        Some(index) => todos
            .get(index)
            .filter(|todo| todo.state == TodoState::Open)
            .map(|todo| (index, todo)),
        None => todos
            .iter()
            .enumerate()
            .find(|(_, todo)| todo.state == TodoState::Open),
    }
}

pub(super) fn unsupported(message: &str) -> Refusal {
    Refusal::new(RefusalKind::Unsupported, message, "")
}

/// The repository checkout and group branch of a group run: a task start whose task is a
/// branch-owning group and whose tree is `RunTree::Fresh` on a repository, based on exactly that
/// group's branch, with no branch to merge into. `None` for every other start.
pub(crate) fn group_run_tree(request: &StartRequest, tree: &WorkTree) -> Option<(PathBuf, String)> {
    let (
        RunTree::Fresh {
            repo: Some(repo),
            base: Some(base),
            merge_into: None,
        },
        StartSubject::Task { id, .. },
    ) = (&request.tree, &request.subject)
    else {
        return None;
    };
    let declared = tree
        .task_by_id(id)?
        .file
        .as_ref()?
        .group_branch
        .as_deref()?;
    let name = declared.name.trim();
    (!name.is_empty() && name == base).then(|| (repo.clone(), base.clone()))
}

/// The repository checkout and group branch of a group run's record ([`Lifecycle::start_group`]):
/// a task run with no todo, on a repository tree with no branch to merge into.
pub(crate) fn group_run_of(record: &RunToml) -> Option<(PathBuf, String)> {
    match (&record.subject, &record.tree, &record.todo) {
        (
            RunSubject::Task { .. },
            Some(RunTreeRecord::Repository {
                repo,
                base,
                merge_into: None,
            }),
            None,
        ) => Some((repo.clone(), base.clone())),
        _ => None,
    }
}

/// The refusal of a group run whose tree was not made.
pub(super) fn group_tree_refusal(group_branch: &str, error: WorktreeError) -> Refusal {
    match error {
        WorktreeError::NotStarted => Refusal::new(
            RefusalKind::BadRequest,
            "The group run names a repository that is not a directory here.",
            "Name a checkout of the group's repository this machine has.",
        ),
        WorktreeError::Remote(error) => Refusal::new(
            RefusalKind::Io,
            format!("The group branch {group_branch} could not be read from the remote: {error}."),
            "Check the remote and the group branch, then start the group run again.",
        ),
        other => worktree_refusal(other),
    }
}

/// The slug of the project whose tree holds task `task_id`; `None` for a one-off or an unknown
/// task.
pub(super) fn project_of(tree: &WorkTree, task_id: &str) -> Option<String> {
    tree.projects
        .iter()
        .find(|project| {
            project
                .task
                .walk()
                .iter()
                .any(|task| task.id() == Some(task_id))
        })
        .map(|project| project.slug.clone())
}

/// Whether a node of `definition` uses the rebalancer's verify built-in: such a definition is the
/// rebalancer, however it is named and whoever starts it.
pub(crate) fn is_rebalancer(definition: &Definition) -> bool {
    definition.nodes.iter().any(|node| {
        node.use_node
            .as_ref()
            .is_some_and(|used| used.value == bongos_workflow_model::validate::REBALANCE_VERIFY)
    })
}

/// Whether a node of `definition` uses the `merge` built-in.
pub(super) fn has_merge_node(definition: &Definition) -> bool {
    definition.nodes.iter().any(|node| {
        node.use_node
            .as_ref()
            .is_some_and(|used| used.value == "merge")
    })
}

/// Whether the workflow a project start names is a rebalancer, resolved from `dirs` as the start
/// will resolve it (an unreadable definition is the start's own refusal, so `false` here).
pub(crate) fn names_rebalancer(
    dirs: &LayerDirs,
    request: &StartRequest,
    checks: &dyn StartChecks,
) -> bool {
    request.workflow.as_deref().is_some_and(|name| {
        load_definition(dirs, name, checks.validation(), Some(checks))
            .is_ok_and(|(_, definition)| is_rebalancer(&definition))
    })
}

/// A dispatcher is never started as a task run: it has no nodes for the scheduler to drive, and
/// it starts only as a project run (the lanes' dispatcher run), which does not call this.
pub(super) fn refuse_dispatcher(name: &str, definition: &Definition) -> Result<(), Refusal> {
    if definition.dispatcher {
        return Err(Refusal::new(
            RefusalKind::Unsupported,
            format!("Workflow '{name}' is a dispatcher; it is not started as a run."),
            "Pick another workflow.",
        ));
    }
    Ok(())
}

/// The inputs of a start, resolved for `task` (none for a project subject): refused when one
/// reads a task the run does not have, or when a required one has no value.
pub(super) fn start_inputs(
    name: &str,
    definition: &Definition,
    task: Option<&Task>,
    tree: &WorkTree,
    todo: Option<usize>,
    overrides: &BTreeMap<String, InputValue>,
    merge_method: Option<&str>,
) -> Result<Vec<bongos_workflow_model::inputs::Input>, Refusal> {
    let inputs = bongos_workflow_model::resolve_declared(
        definition,
        task,
        tree,
        todo,
        overrides,
        merge_method,
    )
    .map_err(|error| {
        Refusal::new(
            RefusalKind::NeedsTask,
            error.to_string(),
            "Start it on a task, or pick a workflow that does not read one.",
        )
    })?;
    if let Some(missing) = inputs.iter().find(|input| input.missing) {
        let fix = if task.is_some() {
            "Fill it in on the task, or give it when starting."
        } else {
            "Give it when starting."
        };
        return Err(Refusal::new(
            RefusalKind::MissingInput,
            format!(
                "Workflow '{name}' needs the input '{}' (from {}), which has no value.",
                missing.name, missing.source
            ),
            fix,
        ));
    }
    Ok(inputs)
}

/// Resolves and checks the definition `name` against `base` (the settings' context, so
/// `programs.allow_network = false` refuses a network entry at every start, restart and fresh
/// retry): refused when unknown or when it has errors. With `checks` that know a CLI's MCP
/// servers, validation leaves that CLI's servers to the start's own MCP check, which comes later
/// in the refusal order; otherwise validation reports them.
pub(super) fn load_definition(
    dirs: &LayerDirs,
    name: &str,
    base: ValidationContext,
    checks: Option<&dyn StartChecks>,
) -> Result<(bongos_workflow_model::Resolved, Definition), Refusal> {
    let resolved = definitions::find_definition(dirs, Some(name)).map_err(|error| match error {
        DefinitionError::NotFound(_) | DefinitionError::NoDefinitions => Refusal::new(
            RefusalKind::UnknownWorkflow,
            format!("No workflow is named '{name}'."),
            "Check the name, or create it (workflow: new).",
        ),
        other => Refusal::io(other),
    })?;
    let report = definitions::check_definition_in(&resolved, base, |definition, context| {
        let Some(checks) = checks else {
            return;
        };
        for node in &definition.nodes {
            let kind = agent_of(definition, node);
            if checks.mcp_servers(kind).is_none() {
                continue;
            }
            let tools = allowed_tools(definition, node);
            let servers = context.mcp_servers.entry(kind).or_default();
            servers.extend(
                mcp::allowed_servers(&tools)
                    .into_iter()
                    .map(|(server, _)| server),
            );
        }
    });
    let errors = report.error_count();
    if errors > 0 {
        let first = report.first_error();
        let plural = if errors == 1 { "error" } else { "errors" };
        return Err(Refusal::new(
            RefusalKind::Invalid,
            format!(
                "Workflow '{name}' has {errors} {plural}: {}.",
                first.unwrap_or_default()
            ),
            "Fix the definition (workflow: validate lists them).",
        ));
    }
    let definition = read_definition(&resolved.dir).map_err(Refusal::io)?;
    Ok((resolved, definition))
}

pub(crate) fn read_definition(dir: &Path) -> Result<Definition, String> {
    let file = dir.join(DEFINITION_FILE);
    let text = fs::read_to_string(&file).map_err(|error| format!("{}: {error}", file.display()))?;
    let mut definition = parse(&text).map_err(|error| error.to_string())?;
    // A node with `output_schema` takes its fields and its compiled schema from the file in `dir`.
    for node in &mut definition.nodes {
        if node.output_schema.is_some() && node.output.is_empty() {
            let schema = bongos_workflow_model::document(node, dir)
                .map_err(|diagnostic| diagnostic.message)?;
            node.output = schema.fields().to_vec();
            node.schema = std::sync::Arc::new(schema);
        }
    }
    Ok(definition)
}

/// The agent CLIs, the interpreter and the MCP servers the definition needs, in that order.
pub(super) fn check_machine(
    definition: &Definition,
    checks: &dyn StartChecks,
) -> Result<(), Refusal> {
    let agents: Vec<(&Node, AgentKind)> = definition
        .nodes
        .iter()
        .filter(|node| node.kind.value == NodeKind::Agent)
        .map(|node| (node, agent_of(definition, node)))
        .collect();
    let mut checked = BTreeSet::new();
    for (node, kind) in &agents {
        if !checked.insert(*kind) {
            continue;
        }
        if let Err(fix) = checks.agent(*kind) {
            return Err(Refusal::new(
                RefusalKind::AgentUnavailable,
                format!(
                    "Node '{}' needs {}, which cannot run.",
                    node.name,
                    agent_label(*kind)
                ),
                fix,
            ));
        }
    }
    if let Some(node) = definition
        .nodes
        .iter()
        .find(|node| node.kind.value == NodeKind::Program && node.use_node.is_none())
        && let Err(fix) = checks.interpreter()
    {
        return Err(Refusal::new(
            RefusalKind::InterpreterMissing,
            format!(
                "Node '{}' needs a program interpreter, which is missing.",
                node.name
            ),
            fix,
        ));
    }
    let exclude = checks.mcp_exclude();
    for (node, kind) in &agents {
        let Some(installed) = checks.mcp_servers(*kind) else {
            continue;
        };
        let tools = allowed_tools(definition, node);
        if let Err(failure) = mcp::check_start(*kind, None, &tools, &installed, &exclude) {
            return Err(Refusal::new(
                RefusalKind::McpServerMissing,
                format!("Node '{}' cannot use an MCP server it allows.", node.name),
                failure.detail,
            ));
        }
    }
    Ok(())
}

/// The tools a node allows: its own, else `[defaults]`.
pub(super) fn allowed_tools(definition: &Definition, node: &Node) -> Vec<String> {
    node.settings
        .allowed_tools
        .clone()
        .or_else(|| definition.defaults.allowed_tools.clone())
        .unwrap_or_default()
}

/// The agent a node runs: its own, then `[defaults]`, then Claude.
pub fn agent_of(definition: &Definition, node: &Node) -> AgentKind {
    node.settings
        .agent
        .or(definition.defaults.agent)
        .unwrap_or(AgentKind::Claude)
}

pub(super) fn agent_label(kind: AgentKind) -> &'static str {
    match kind {
        AgentKind::Claude => "Claude Code",
    }
}

pub(super) fn wrong_state(status: RunStatus, verb: &str) -> Refusal {
    Refusal::new(
        RefusalKind::WrongState,
        format!("Cannot {verb} a run that is {}.", status.label()),
        "",
    )
}

pub(super) fn key_list(keys: &[NodeKey]) -> String {
    keys.iter()
        .map(ToString::to_string)
        .collect::<Vec<_>>()
        .join(", ")
}

/// The nodes a run is at, for its chip: the running, interrupted and gated nodes; else the node
/// it failed at; else the last node that finished.
pub fn step_names(state: &RunState) -> String {
    let mut names: Vec<&str> = Vec::new();
    for key in state
        .running
        .keys()
        .chain(state.interrupted.keys())
        .chain(state.open_gates.keys())
    {
        if !names.contains(&key.node.as_str()) {
            names.push(&key.node);
        }
    }
    if names.is_empty() {
        let failed = state
            .ended
            .as_ref()
            .and_then(|(_, failure)| failure.as_ref())
            .and_then(|failure| failure.node.as_ref());
        let last = state.finished.last().map(|finished| &finished.key);
        if let Some(key) = failed.or(last) {
            names.push(&key.node);
        }
    }
    names.join(", ")
}

/// The prompt the next try of `key` gets from `base` in `state`: when the last decision on its
/// gate was a revision, the comment and the previous result follow under "Revision requested:".
pub fn prompt_with_revision(state: &RunState, key: &NodeKey, base: &str) -> String {
    let last_gate = state
        .closed_gates
        .iter()
        .rev()
        .find(|gate| &gate.key == key);
    match last_gate
        .filter(|gate| gate.revises())
        .and_then(|gate| gate.comment.as_deref())
    {
        Some(comment) => {
            let previous = state
                .finished
                .iter()
                .rev()
                .find(|finished| &finished.key == key && finished.succeeded())
                .and_then(|finished| finished.result.as_ref());
            revision_prompt(base, comment, previous)
        }
        None => base.to_string(),
    }
}

/// `base`, then the comment under "Revision requested:" and the previous result.
pub fn revision_prompt(base: &str, comment: &str, previous: Option<&Value>) -> String {
    let mut prompt = base.trim_end().to_string();
    prompt.push_str("\n\n");
    prompt.push_str(REVISION_HEADING);
    prompt.push('\n');
    prompt.push_str(comment.trim());
    prompt.push('\n');
    if let Some(previous) = previous {
        prompt.push_str("\nYour previous result:\n");
        prompt.push_str(
            &serde_json::to_string_pretty(previous).unwrap_or_else(|_| previous.to_string()),
        );
        prompt.push('\n');
    }
    prompt
}

/// `text` in single quotes for a POSIX shell.
pub(super) fn shell_quote(text: &str) -> String {
    format!("'{}'", text.replace('\'', r"'\''"))
}

pub(super) fn write_record(run_dir: &Path, record: &RunToml) -> std::io::Result<()> {
    fs::create_dir_all(run_dir)?;
    let path = run_dir.join(RUN_FILE);
    let partial = run_dir.join(format!("{RUN_FILE}.partial"));
    fs::write(&partial, record.to_toml())?;
    fs::rename(partial, path)
}

/// Copies the directory `from` to `to`, which must not exist yet; symbolic links are skipped.
pub(super) fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    if to.exists() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::AlreadyExists,
            format!("{} already exists", to.display()),
        ));
    }
    fs::create_dir_all(to)?;
    for item in fs::read_dir(from)? {
        let item = item?;
        let kind = item.file_type()?;
        let target = to.join(item.file_name());
        if kind.is_dir() {
            copy_dir(&item.path(), &target)?;
        } else if kind.is_file() {
            fs::copy(item.path(), target)?;
        }
    }
    Ok(())
}

/// A stable hash of the files under `dir` (FNV-1a over their relative paths and contents, in
/// path order), as `fnv1a64:<hex>`.
pub(crate) fn hash_dir(dir: &Path) -> String {
    fn walk(root: &Path, dir: &Path, files: &mut Vec<PathBuf>) {
        for item in fs::read_dir(dir).into_iter().flatten().flatten() {
            let path = item.path();
            if path.is_dir() {
                walk(root, &path, files);
            } else if let Ok(relative) = path.strip_prefix(root) {
                files.push(relative.to_path_buf());
            }
        }
    }
    let mut files = Vec::new();
    walk(dir, dir, &mut files);
    let files = files
        .into_iter()
        .map(|file| {
            let bytes = fs::read(dir.join(&file)).unwrap_or_default();
            (file, bytes)
        })
        .collect();
    hash_files(files)
}

/// [`hash_dir`] of a directory holding `files` (relative paths and contents), in any order.
pub(crate) fn hash_files(mut files: Vec<(PathBuf, Vec<u8>)>) -> String {
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    let mut feed = |bytes: &[u8]| {
        for byte in bytes {
            hash ^= u64::from(*byte);
            hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
        }
    };
    for (file, bytes) in files {
        feed(file.to_string_lossy().as_bytes());
        feed(&[0]);
        feed(&bytes);
        feed(&[0]);
    }
    format!("fnv1a64:{hash:016x}")
}

#[cfg(test)]
#[path = "records_tests.rs"]
mod records_tests;
