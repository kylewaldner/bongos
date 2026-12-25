/// The help text of the `--agent-attach` flag.
pub const HELP: &str = "Start an app an agent can attach to. Everything on screen, including secrets, reaches the agent and through it the model provider.";

/// The command that registers the attach bridge with an agent.
pub const SETUP_LINE: &str = "claude mcp add bongos-app -- bongos --attach-bridge";

/// Shown when no bongos is running.
pub const NOT_ATTACHABLE: &str =
    "No attachable bongos is running. Quit bongos and start it with `bongos --agent-attach`.";

/// Shown when a bongos is running but did not start with attach.
pub const NOT_ATTACHABLE_RUNNING: &str = "A bongos is already running and is not attachable. Quit it and start `bongos --agent-attach`, or start a second one with `bongos --agent-attach --user-data-dir <dir>`.";
