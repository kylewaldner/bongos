//! The facts of the machine the check runs on, as plain values. With [`MachineFacts::none`] no
//! machine rule runs and the report names every one under "Machine checks not run"; a caller
//! that read some facts (read-only) fills the fields it read, and the rules of those facts run.

use std::collections::{BTreeMap, BTreeSet};

use bongos_confine::protected::ProtectedLocation;
use bongos_workflow_model::SpreadLimit;
use bongos_workflow_model::definition::AgentKind;

/// The machine check whose facts are the installed MCP servers.
pub const MCP_SERVERS: &str = "mcp-servers";
/// The machine check whose facts are the names of the profile and user workflow layers.
pub const PROFILE_LAYER: &str = "profile-layer";
/// The machine check whose facts are the protected locations.
pub const PROTECTED_LOCATIONS: &str = "protected-locations";
/// The machine check whose facts are `workflows.mcp_exclude`.
pub const MCP_EXCLUDE: &str = "mcp-exclude";
/// The machine check whose facts are the open projects.
pub const OPEN_PROJECTS: &str = "open-projects";

/// What the check knows about this machine. Every field is `None` until read; a rule runs only
/// when the facts it reads are given.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MachineFacts {
    /// The MCP servers installed for each agent CLI.
    pub mcp_servers: Option<BTreeMap<AgentKind, BTreeSet<String>>>,
    /// `workflows.mcp_exclude`: servers agent nodes never get, taken out of `mcp_servers`.
    pub mcp_exclude: Option<Vec<String>>,
    /// The spread limit of this machine's settings, used with `mcp_servers`.
    pub spread_limit: Option<SpreadLimit>,
    /// The workflow names the profile and user layers hold.
    pub workflow_layers: Option<BTreeSet<String>>,
    /// The slugs of the installed project profiles. No pure rule reads them yet, so
    /// `installed-profiles` is never run.
    pub installed_profiles: Option<Vec<String>>,
    /// The slug of the active project profile, when one is active.
    pub active_profile: Option<String>,
    /// The locations no job may write.
    pub protected_locations: Option<Vec<ProtectedLocation>>,
    /// The open projects, each as `(id, title)`.
    pub open_projects: Option<Vec<(String, String)>>,
}

impl MachineFacts {
    /// No facts: no machine rule runs.
    pub fn none() -> Self {
        Self::default()
    }

    /// The machine checks these facts let run, in the report's order. `repositories-valid`,
    /// `installed-profiles`, `agent-clis` and `program-interpreters` never run here: their
    /// rules need a running engine or a start, not plain facts.
    pub fn checks_run(&self) -> Vec<&'static str> {
        let given = [
            (MCP_SERVERS, self.mcp_servers.is_some()),
            (PROFILE_LAYER, self.workflow_layers.is_some()),
            (PROTECTED_LOCATIONS, self.protected_locations.is_some()),
            (
                MCP_EXCLUDE,
                self.mcp_servers.is_some() && self.mcp_exclude.is_some(),
            ),
            (OPEN_PROJECTS, self.open_projects.is_some()),
        ];
        bongos_definitions_check_model::DEFAULT_MACHINE_NOT_RUN
            .into_iter()
            .filter(|name| given.iter().any(|(check, on)| check == name && *on))
            .collect()
    }

    /// The installed MCP servers with `workflows.mcp_exclude` taken out; `None` when the servers
    /// were not read.
    pub(crate) fn servers(&self) -> Option<BTreeMap<AgentKind, BTreeSet<String>>> {
        let mut servers = self.mcp_servers.clone()?;
        if let Some(exclude) = &self.mcp_exclude {
            for names in servers.values_mut() {
                names.retain(|name| !exclude.contains(name));
            }
        }
        Some(servers)
    }
}
