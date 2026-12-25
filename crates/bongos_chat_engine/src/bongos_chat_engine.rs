//! The UI-free half of bongos chat sessions: the `chats` settings, [`ChatStore`] (the global index
//! of chat records, built from the work store's snapshot, and their serial writer), the health of
//! the agent CLIs ([`ChatHealth`]), the launch files of a chat ([`launch`]), the report server
//! of the chat channel ([`channel_server`]) and the seam the running chats are read through
//! ([`ChatSessions`]). Nothing here names a window, a pane or a terminal
//! view; the running chats and their views live in `bongos_chat`, which re-exports all of this at
//! its old paths. The file formats and pure rules live in `bongos_chat_model`.

#[cfg(unix)]
pub mod channel_server;
#[cfg(all(unix, any(test, feature = "test-support")))]
pub mod channel_test_support;
pub mod health;
pub mod launch;
pub mod sessions;
pub mod settings;
pub mod store;

use std::path::{Path, PathBuf};

use ::settings::Settings as _;
pub use bongos_chat_model as model;
use bongos_work::WorkStore;
use gpui::{App, AppContext as _, Entity, Global};

#[cfg(unix)]
pub use channel_server::{ChannelServer, MAX_SOCKET_PATH_BYTES, ReportHandler, SocketDirInputs};
pub use health::{
    ChatHealth, ChatHealthEvent, Health, HealthState, HealthStats, MIN_REFRESH_INTERVAL,
    PROBE_TIMEOUT, find_program, fix_logged_out, fix_login_unchecked, fix_not_found,
    fix_not_probed, wait_for_probe,
};
pub use launch::{
    CLAUDE_SETTINGS_FILE, CODEX_INSTRUCTIONS_FILE, CONTEXT_FILE, ChatLaunchExtras, ChatLaunchInfo,
    ContextExtension, LaunchError, LaunchExtras, LaunchRequest, PLUGIN_DIR, SYSTEM_FILE,
    add_context_extension, clear_launch_extras, has_launch_extras, set_context_extension,
    set_launch_extras,
};
pub use sessions::ChatSessions;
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
    /// The global store, once [`init`] has run.
    pub fn global(cx: &App) -> Option<Entity<ChatStore>> {
        cx.try_global::<GlobalChatStore>()
            .map(|global| global.0.clone())
    }

    /// Makes `store` the global store; [`init`] calls it.
    #[doc(hidden)]
    pub fn set_global(store: Entity<ChatStore>, cx: &mut App) {
        cx.set_global(GlobalChatStore(store));
    }
}

/// Registers the `chats` settings and creates the global [`ChatHealth`] alone, for a process
/// that runs agents but no chats (the engine host with no window): the workflow engine reads its
/// Claude check from it, and the agents' base environment from `env`. It probes only while
/// `chats.enabled` is on, as in a window. Nothing happens when the health exists already.
pub fn init_health(env: std::collections::BTreeMap<String, String>, cx: &mut App) {
    if ChatHealth::global(cx).is_some() {
        return;
    }
    ChatsSettings::register(cx);
    let health = cx.new(|cx| ChatHealth::new(env, cx));
    ChatHealth::set_global(health, cx);
}

/// The engine half of the chats' init, with no view: registers the `chats` settings and creates
/// the global [`ChatHealth`] (with `env` added to the CLI probes and launches) and [`ChatStore`].
/// Call after the work store's init. Returns the store, or `None` (chats stay off) when the work
/// store is missing. The store reads and writes nothing until `chats.enabled` is true.
pub fn init(
    env: std::collections::BTreeMap<String, String>,
    dirs: ChatDirs,
    cx: &mut App,
) -> Option<Entity<ChatStore>> {
    ChatsSettings::register(cx);
    let health = cx.new(|cx| ChatHealth::new(env, cx));
    ChatHealth::set_global(health, cx);
    let Some(work) = WorkStore::global(cx) else {
        log::error!("chats: the work store is missing; chats stay off");
        return None;
    };
    let store = cx.new(|cx| ChatStore::new(work, dirs, cx));
    ChatStore::set_global(store.clone(), cx);
    Some(store)
}

#[cfg(all(test, unix))]
mod channel_server_tests;

#[cfg(test)]
mod health_tests;

#[cfg(test)]
mod sessions_tests;

#[cfg(test)]
mod store_tests;
