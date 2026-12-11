use std::path::PathBuf;

use serde_json::json;

/// The name the server goes by in a client's configuration.
pub const SERVER_NAME: &str = "bongos";
/// The command-line flag that makes the executable act as the stdio bridge.
pub const BRIDGE_FLAG: &str = "--mcp-bridge";
/// The environment variable holding the socket path.
pub const SOCKET_ENV: &str = "BONGOS_MCP_SOCKET";
/// The environment variable holding the session token.
pub const TOKEN_ENV: &str = "BONGOS_MCP_TOKEN";

/// What a client needs to reach the server.
#[derive(Clone, PartialEq)]
pub struct McpConfig {
    pub socket: PathBuf,
    pub token: String,
    pub exe: PathBuf,
}

impl std::fmt::Debug for McpConfig {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("McpConfig")
            .field("socket", &self.socket)
            .field("token", &"<redacted>")
            .field("exe", &self.exe)
            .finish()
    }
}

impl McpConfig {
    /// The `mcpServers` JSON a client reads.
    pub fn render(&self) -> String {
        let config = json!({
            "mcpServers": {
                SERVER_NAME: {
                    "command": self.exe.to_string_lossy(),
                    "args": [BRIDGE_FLAG],
                    "env": {
                        SOCKET_ENV: self.socket.to_string_lossy(),
                        TOKEN_ENV: self.token,
                    },
                },
            },
        });
        serde_json::to_string_pretty(&config).expect("a JSON value serializes")
    }
}
