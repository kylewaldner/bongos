//! The seam through which a Claude node's launch is given the `bongos` MCP server (design D10).
//!
//! Optional and global: with no seam registered ([`set_node_launch_extras`]) the answer is an
//! error saying so, which a node without an outcome channel treats as "no server" and launches
//! normally. The runner asks at every launch, so an error is never cached.

use std::any::Any;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

use bongos_workflow_model::NodeKey;

/// The server name, as the allowed-tools rule and `workflows.mcp_exclude` spell it.
pub const BONGOS_SERVER: &str = "bongos";

/// The permission rule that lets a node use every tool of the `bongos` MCP server.
pub const MCP_ALLOW: &str = "mcp__bongos__*";

/// The flag that hands the CLI its MCP configuration.
pub const MCP_CONFIG_FLAG: &str = "--mcp-config";

/// The file in the try's record directory that holds the MCP configuration (mode 0600).
pub const MCP_CONFIG_FILE: &str = "mcp-config.json";

/// What a launch tells the seam about the node it is about to start.
#[derive(Clone, Debug, PartialEq)]
pub struct NodeLaunchInfo {
    pub run: String,
    pub node: NodeKey,
    pub workflow: String,
    pub task: String,
    /// The project's files folder, for a run on a project.
    pub project: Option<PathBuf>,
    /// The task directory the node's server is scoped to.
    pub mcp_scope: PathBuf,
    /// The workflow's `mcp_scope`: how far the node's tools reach.
    pub scope: bongos_workflow_model::McpScope,
    /// The workflow declares graph edits of scope `own-subtree`.
    pub own_subtree_edits: bool,
    /// The try's record directory, where the configuration file is written. It is never one of a
    /// confined node's writable roots.
    pub try_dir: PathBuf,
}

/// What the seam adds to one launch.
#[derive(Default)]
pub struct NodeLaunchExtrasOutput {
    /// The contents of the configuration file `--mcp-config` names.
    pub config: String,
    /// Appended to the CLI's arguments.
    pub args: Vec<String>,
    /// Added to the CLI's environment, over the launch's own variables.
    pub env: Vec<(String, String)>,
    /// Kept for as long as the node's process runs and dropped when its try ends (or the launch
    /// fails).
    pub guard: Option<Box<dyn Any + Send>>,
}

/// The seam. It answers per launch, and two concurrent launches get distinct answers (distinct
/// tokens).
pub trait NodeLaunchExtras: Send + Sync {
    /// What to add to the launch of `node`, or why the `bongos` server is not available (the node
    /// then launches without it, or fails when it declares an outcome channel).
    fn prepare(&self, node: &NodeLaunchInfo) -> Result<NodeLaunchExtrasOutput, String>;
}

static SEAM: Mutex<Option<Arc<dyn NodeLaunchExtras>>> = Mutex::new(None);

/// Installs the global seam. Replaces an earlier one.
pub fn set_node_launch_extras(extras: impl NodeLaunchExtras + 'static) {
    *SEAM.lock().unwrap_or_else(|poison| poison.into_inner()) = Some(Arc::new(extras));
}

/// Removes the global seam.
pub fn clear_node_launch_extras() {
    *SEAM.lock().unwrap_or_else(|poison| poison.into_inner()) = None;
}

pub(crate) fn global() -> Option<Arc<dyn NodeLaunchExtras>> {
    SEAM.lock()
        .unwrap_or_else(|poison| poison.into_inner())
        .clone()
}

/// The reason given when no seam is registered.
pub const NOT_REGISTERED: &str = "the bongos MCP server is not registered";
