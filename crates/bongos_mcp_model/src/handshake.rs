use std::fmt;

use serde::{Deserialize, Serialize};

/// The protocol version a client announces in its hello.
pub const PROTOCOL_VERSION: u32 = 1;

/// The first line a client sends on the socket.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
pub struct Hello {
    pub bongos_mcp: u32,
    pub token: String,
    #[serde(default)]
    pub resume: bool,
}

impl Hello {
    pub fn new(token: impl Into<String>, resume: bool) -> Self {
        Self {
            bongos_mcp: PROTOCOL_VERSION,
            token: token.into(),
            resume,
        }
    }
}

impl fmt::Debug for Hello {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Hello")
            .field("bongos_mcp", &self.bongos_mcp)
            .field("token", &"<redacted>")
            .field("resume", &self.resume)
            .finish()
    }
}

/// The server's one-line answer to a hello.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HelloReply {
    pub ok: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

impl HelloReply {
    pub fn accepted() -> Self {
        Self {
            ok: true,
            error: None,
        }
    }

    pub fn refused(reason: impl Into<String>) -> Self {
        Self {
            ok: false,
            error: Some(reason.into()),
        }
    }
}
