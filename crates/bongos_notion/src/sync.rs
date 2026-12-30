//! The state of the Notion sync: the API, whether a token exists and the documents with a command
//! in flight. Nothing here runs on a timer or in the background; every request belongs to a
//! command, and the gate is open only inside one.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use bongos_integration_core::{BusyGuards, IntegrationStatus, Link, TokenFact};
use bongos_integration_gpui::IntegrationStatuses;
use bongos_notion_model::{
    ApiError, BlockId, ChildrenPage, NewBlock, NotionApi, PageId, types::Block, types::Page,
};
use futures::FutureExt as _;
use futures::future::BoxFuture;
use gpui::{App, AppContext as _, Entity, Global};
use thiserror::Error;

use crate::settings::notion_enabled;

/// The commands of the sync, which each open the gate for their own duration.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CommandKind {
    SetToken,
    ClearToken,
    Pull,
    Push,
    NewPage,
    DumpState,
    SetDocsHome,
}

/// Why the gate refused a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Error)]
pub enum GateError {
    #[error("Notion sync is off (notion.enabled)")]
    Disabled,
    #[error("there is no Notion token; run notion: set token")]
    NoToken,
    #[error("Notion is only reached from a command")]
    OutsideCommand,
}

/// A document that already has a command in flight.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
#[error("{title} is already being synced.")]
pub struct Busy {
    pub title: String,
}

#[derive(Default)]
struct Shared {
    commands: Mutex<Vec<CommandKind>>,
}

/// While alive, the gate is open. Dropping it closes the command's scope.
pub struct CommandGuard {
    shared: Arc<Shared>,
    kind: CommandKind,
}

impl CommandGuard {
    pub fn kind(&self) -> CommandKind {
        self.kind
    }
}

impl Drop for CommandGuard {
    fn drop(&mut self) {
        let mut commands = self.shared.commands.lock().unwrap();
        if let Some(index) = commands.iter().position(|kind| *kind == self.kind) {
            commands.remove(index);
        }
    }
}

/// Marks a document as having a command in flight until dropped.
pub type BusyGuard = bongos_integration_core::BusyGuard<PathBuf>;

pub struct NotionSync {
    api: Arc<dyn NotionApi>,
    link: Link,
    busy: BusyGuards<PathBuf>,
    shared: Arc<Shared>,
}

struct GlobalNotionSync(Entity<NotionSync>);

impl Global for GlobalNotionSync {}

impl NotionSync {
    /// Creates the global sync around `api`. Without a token until [`NotionSync::set_has_token`].
    pub fn init(cx: &mut App, api: Arc<dyn NotionApi>) {
        let entity = cx.new(|_| NotionSync {
            api,
            link: Link::default(),
            busy: BusyGuards::new(),
            shared: Arc::default(),
        });
        cx.set_global(GlobalNotionSync(entity.clone()));
        let status = entity.read(cx).status();
        publish_status_value(status, cx);
    }

    pub fn link(&self) -> &Link {
        &self.link
    }

    /// What the integrations list shows for Notion.
    pub fn status(&self) -> IntegrationStatus {
        IntegrationStatus {
            name: "notion",
            state: self.link.state(),
            detail: None,
            chips: Vec::new(),
            counters: Default::default(),
        }
    }

    /// Publishes [`NotionSync::status`] to the shared statuses.
    pub fn publish_status(&self, cx: &mut App) {
        publish_status_value(self.status(), cx);
    }

    pub fn global(cx: &App) -> Entity<NotionSync> {
        cx.global::<GlobalNotionSync>().0.clone()
    }

    pub fn try_global(cx: &App) -> Option<Entity<NotionSync>> {
        cx.try_global::<GlobalNotionSync>()
            .map(|global| global.0.clone())
    }

    pub fn api(&self) -> Arc<dyn NotionApi> {
        self.api.clone()
    }

    pub fn has_token(&self) -> bool {
        self.link.token != TokenFact::Absent
    }

    /// Records whether a token is stored.
    pub fn set_has_token(&mut self, has_token: bool) {
        if has_token {
            self.link.accept_token();
        } else {
            self.link.clear_token();
        }
    }

    /// Whether a command is in flight on `path`.
    pub fn is_busy(&self, path: &Path) -> bool {
        self.busy.is_busy(&path.to_path_buf())
    }

    /// Refuses while the sync is off, without a token, and outside a command.
    pub fn gate(&self, cx: &App) -> Result<(), GateError> {
        if !notion_enabled(cx) {
            return Err(GateError::Disabled);
        }
        if !self.has_token() {
            return Err(GateError::NoToken);
        }
        if self.shared.commands.lock().unwrap().is_empty() {
            return Err(GateError::OutsideCommand);
        }
        Ok(())
    }

    /// Opens a command scope. Refuses while the sync is off or without a token. The gate stays
    /// open until the guard drops.
    pub fn begin_command(&self, cx: &App, kind: CommandKind) -> Result<CommandGuard, GateError> {
        if !notion_enabled(cx) {
            return Err(GateError::Disabled);
        }
        if !self.has_token() {
            return Err(GateError::NoToken);
        }
        self.shared.commands.lock().unwrap().push(kind);
        Ok(CommandGuard {
            shared: self.shared.clone(),
            kind,
        })
    }

    /// Claims the document at `path` (its canonical markdown path) for one command. A second claim
    /// while the first guard lives is refused; `title` words the refusal.
    pub fn claim_document(&self, path: &Path, title: &str) -> Result<BusyGuard, Busy> {
        self.busy.try_acquire(path.to_path_buf()).map_err(|_| Busy {
            title: title.to_string(),
        })
    }
}

/// The status last handed to [`IntegrationStatuses`], so an unchanged one is not sent again.
#[derive(Default)]
struct PublishedStatus(Option<IntegrationStatus>);

impl Global for PublishedStatus {}

pub(crate) fn publish_status_value(status: IntegrationStatus, cx: &mut App) {
    let published = cx.default_global::<PublishedStatus>();
    if published.0.as_ref() == Some(&status) {
        return;
    }
    published.0 = Some(status.clone());
    IntegrationStatuses::init(cx);
    IntegrationStatuses::global(cx).update(cx, |statuses, cx| statuses.publish(status, cx));
}

/// The API until a client is installed: every request is refused as unauthorized.
pub struct UnconfiguredNotion;

fn refused<T: Send + 'static>() -> BoxFuture<'static, Result<T, ApiError>> {
    futures::future::ready(Err(ApiError::Unauthorized)).boxed()
}

impl NotionApi for UnconfiguredNotion {
    fn me(&self) -> BoxFuture<'static, Result<String, ApiError>> {
        refused()
    }

    fn page(&self, _id: &PageId) -> BoxFuture<'static, Result<Page, ApiError>> {
        refused()
    }

    fn children(
        &self,
        _id: &BlockId,
        _cursor: Option<String>,
    ) -> BoxFuture<'static, Result<ChildrenPage, ApiError>> {
        refused()
    }

    fn append(
        &self,
        _parent: &BlockId,
        _after: Option<&BlockId>,
        _blocks: Vec<NewBlock>,
    ) -> BoxFuture<'static, Result<Vec<Block>, ApiError>> {
        refused()
    }

    fn update(
        &self,
        _id: &BlockId,
        _block: NewBlock,
    ) -> BoxFuture<'static, Result<Block, ApiError>> {
        refused()
    }

    fn delete(&self, _id: &BlockId) -> BoxFuture<'static, Result<(), ApiError>> {
        refused()
    }

    fn set_title(&self, _id: &PageId, _title: &str) -> BoxFuture<'static, Result<(), ApiError>> {
        refused()
    }

    fn create_page(
        &self,
        _parent: &PageId,
        _title: &str,
        _blocks: Vec<NewBlock>,
    ) -> BoxFuture<'static, Result<Page, ApiError>> {
        refused()
    }

    fn search_pages(&self, _query: &str) -> BoxFuture<'static, Result<Vec<Page>, ApiError>> {
        refused()
    }
}
