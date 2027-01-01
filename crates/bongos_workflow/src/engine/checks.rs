use super::*;

/// The start checks of the app: 04's agent health, the program interpreter lookup and the MCP
/// servers the background discovery found (`None`, which skips the check, for a CLI that was
/// never discovered or whose discovery timed out).
pub(crate) struct AppChecks {
    validation: ValidationContext,
    agents: BTreeMap<AgentKind, Result<(), String>>,
    python: Option<String>,
    env: BTreeMap<String, String>,
    /// The servers each discovered CLI has, less `workflows.mcp_exclude`.
    mcp: BTreeMap<AgentKind, BTreeSet<String>>,
    mcp_exclude: Vec<String>,
    /// `work.repositories` and the project's declarations, for `task.merge_method`.
    repositories: Vec<bongos_work::settings::Repository>,
}

impl AppChecks {
    /// The checks over what `cache` holds at `now`, in the directory `cwd`.
    pub(crate) fn from_cache(
        validation: ValidationContext,
        cache: &Mutex<McpCache>,
        cwd: &Path,
        now: Instant,
        mcp_exclude: Vec<String>,
    ) -> Self {
        let cache = cache.lock().unwrap_or_else(PoisonError::into_inner);
        let mcp = [AgentKind::Claude]
            .into_iter()
            .filter_map(|kind| {
                let found = cache.get(kind, cwd, now)?;
                Some((kind, mcp::available(found, &mcp_exclude)))
            })
            .collect();
        Self {
            validation,
            agents: BTreeMap::new(),
            python: None,
            env: BTreeMap::new(),
            mcp,
            mcp_exclude,
            repositories: Vec::new(),
        }
    }

    pub(super) fn read(cache: &Mutex<McpCache>, cx: &App) -> Self {
        let mut agents = BTreeMap::new();
        let mut env: BTreeMap<String, String> = std::env::vars().collect();
        if let Some(health) = ChatHealth::global(cx) {
            let health = health.read(cx);
            env = health.env().clone();
            let claude = health.health(Agent::Claude);
            let verdict = match claude.state {
                HealthState::NotFound | HealthState::LoggedOut => Err(claude.fix.clone()),
                HealthState::Ready { .. } | HealthState::Unchecked | HealthState::Waiting => Ok(()),
            };
            agents.insert(AgentKind::Claude, verdict);
        }
        let repositories = known_repositories(cx);
        let settings = WorkflowsSettings::get_global(cx);
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("/"));
        Self {
            agents,
            python: settings.programs.python.clone(),
            env,
            repositories,
            ..Self::from_cache(
                settings.validation_context(),
                cache,
                &cwd,
                Instant::now(),
                settings.mcp_exclude.clone(),
            )
        }
    }
}

impl StartChecks for AppChecks {
    fn agent(&self, kind: AgentKind) -> Result<(), String> {
        self.agents.get(&kind).cloned().unwrap_or(Ok(()))
    }

    fn mcp_exclude(&self) -> Vec<String> {
        self.mcp_exclude.clone()
    }

    fn interpreter(&self) -> Result<(), String> {
        Interpreter::find(self.python.as_deref(), &self.env)
            .map(|_| ())
            .map_err(|failure| failure.detail)
    }

    fn mcp_servers(&self, kind: AgentKind) -> Option<BTreeSet<String>> {
        self.mcp.get(&kind).cloned()
    }

    fn validation(&self) -> ValidationContext {
        self.validation.clone()
    }

    fn merge_method(&self, tree: &WorkTree, task_id: &str) -> Option<String> {
        repository_merge_method(tree, task_id, &self.repositories)
    }
}
