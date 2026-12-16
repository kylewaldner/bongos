//! The UI-free half of bongos chat sessions: the `chats` settings, [`ChatStore`] (the global index
//! of chat records, built from the work store's snapshot, and their serial writer), the health of
//! the agent CLIs ([`ChatHealth`]), the launch files of a chat ([`launch`]) and the report server
//! of the chat channel ([`channel_server`]). Nothing here names a window, a pane or a terminal
//! view; the running chats and their views live in `bongos_chat`, which re-exports all of this at
//! its old paths. The file formats and pure rules live in `bongos_chat_model`.

#[cfg(unix)]
pub mod channel_server;
#[cfg(all(unix, any(test, feature = "test-support")))]
pub mod channel_test_support;
pub mod health;
pub mod launch;
pub mod settings;
pub mod store;

use std::path::{Path, PathBuf};

pub use bongos_chat_model as model;
use gpui::{App, Entity, Global};

#[cfg(unix)]
pub use channel_server::{ChannelServer, MAX_SOCKET_PATH_BYTES, ReportHandler, SocketDirInputs};
pub use health::{
    ChatHealth, ChatHealthEvent, Health, HealthState, HealthStats, MIN_REFRESH_INTERVAL,
    PROBE_TIMEOUT, find_program, fix_logged_out, fix_login_unchecked, fix_not_found,
    fix_not_probed,
};
pub use launch::{
    CLAUDE_SETTINGS_FILE, CODEX_INSTRUCTIONS_FILE, CONTEXT_FILE, ChatLaunchExtras, ChatLaunchInfo,
    ContextExtension, LaunchError, LaunchExtras, LaunchRequest, PLUGIN_DIR, SYSTEM_FILE,
    add_context_extension, clear_launch_extras, has_launch_extras, set_context_extension,
    set_launch_extras,
};
pub use settings::{AgentCommand, ChatsSettings};
pub use store::{ChatStats, ChatStore, ChatStoreEvent, ChatWriteError, IndexedChat};

/// Where chats keep their files outside task directories. The app passes the real directories;
/// tests pass temporary ones, so no test touches the real home.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChatDirs {
    /// The session types directory, unless `chats.types_dir` names another.
    pub types_root: PathBuf,
    /// Where each chat's generated launch files go, one directory per chat.
    pub runtime: PathBuf,
}

impl ChatDirs {
    /// `<home>/.bongos/chat-types` and `<data_dir>/chats`.
    pub fn new(home: &Path, data_dir: &Path) -> Self {
        Self {
            types_root: home.join(".bongos").join("chat-types"),
            runtime: data_dir.join("chats"),
        }
    }
}

struct GlobalChatStore(Entity<ChatStore>);

impl Global for GlobalChatStore {}

impl ChatStore {
    /// The global store, once `bongos_chat::init` has run.
    pub fn global(cx: &App) -> Option<Entity<ChatStore>> {
        cx.try_global::<GlobalChatStore>()
            .map(|global| global.0.clone())
    }

    /// Makes `store` the global store; `bongos_chat::init` calls it.
    #[doc(hidden)]
    pub fn set_global(store: Entity<ChatStore>, cx: &mut App) {
        cx.set_global(GlobalChatStore(store));
    }
}

#[cfg(all(test, unix))]
mod channel_server_tests;

#[cfg(test)]
mod health_tests;

#[cfg(test)]
mod store_tests;
