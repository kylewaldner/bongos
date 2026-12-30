//! The Notion API as the rest of bongos sees it: one trait, the request data it takes and one
//! error type. Nothing here carries a credential; whatever sends the requests owns the token.

use bongos_integration_core::TransportError;
use futures::FutureExt;
use futures::future::BoxFuture;
use serde_json::{Map, Value, json};
use thiserror::Error;

use crate::id::{BlockId, PageId};
use crate::types::{Block, BlockKind, Page, ParseError, RichText};

/// Why a request failed.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum ApiError {
    #[error("Notion rejected the token")]
    Unauthorized,
    /// The page or block is not shared with the integration, or does not exist: Notion answers
    /// both with `object_not_found` (and `restricted_resource` for a resource it will not name), so
    /// the caller, which knows which page it asked for, words the message.
    #[error("the page is not shared with the integration, or does not exist")]
    NotShared,
    /// A target that is known to be missing, as opposed to `NotShared`. Notion's error codes never
    /// produce this one; a fake or a caller that knows better does.
    #[error("not found")]
    NotFound,
    #[error("Notion is rate limiting requests{}", retry_hint(*.retry_after))]
    RateLimited {
        /// Seconds from the `Retry-After` header, when Notion sent one.
        retry_after: Option<u64>,
    },
    #[error("Notion rejected the request: {0}")]
    Validation(String),
    #[error("Notion reported a conflict; try again")]
    Conflict,
    #[error("Notion had a server error: {0}")]
    Server(String),
    #[error("could not reach Notion: {0}")]
    Network(String),
    #[error("the request is too large for Notion")]
    TooLarge,
}

fn retry_hint(retry_after: Option<u64>) -> String {
    match retry_after {
        Some(seconds) => format!("; retry in {seconds} s"),
        None => String::new(),
    }
}

impl ApiError {
    /// Reads Notion's `{ "object": "error", "status", "code", "message" }` body. The `code` decides;
    /// a body that does not parse, or a code this model does not know, falls back on the HTTP
    /// `status`.
    pub fn from_error_json(status: u16, body: &[u8], retry_after: Option<u64>) -> ApiError {
        let parsed: Option<Value> = serde_json::from_slice(body).ok();
        let field = |key: &str| {
            parsed
                .as_ref()
                .and_then(|value| value.get(key))
                .and_then(Value::as_str)
        };
        let message = match field("message") {
            Some(message) if !message.is_empty() => message.to_string(),
            _ => format!("HTTP {status}"),
        };
        match field("code") {
            Some("unauthorized") => ApiError::Unauthorized,
            Some("object_not_found" | "restricted_resource") => ApiError::NotShared,
            Some(
                "validation_error" | "invalid_json" | "invalid_request_url" | "invalid_request",
            ) => ApiError::Validation(message),
            Some("conflict_error") => ApiError::Conflict,
            Some("rate_limited") => ApiError::RateLimited { retry_after },
            Some("internal_server_error" | "service_unavailable" | "gateway_timeout") => {
                ApiError::Server(message)
            }
            _ => match status {
                401 => ApiError::Unauthorized,
                403 | 404 => ApiError::NotShared,
                400 => ApiError::Validation(message),
                409 => ApiError::Conflict,
                429 => ApiError::RateLimited { retry_after },
                _ => ApiError::Server(message),
            },
        }
    }

    /// Whether Notion answered and refused the request, so nothing it asked for was done. A
    /// network failure, a server error or a rate limit may have happened or not; a retry is the
    /// caller's call.
    pub fn is_definite_rejection(&self) -> bool {
        matches!(
            self,
            ApiError::Validation(_)
                | ApiError::NotShared
                | ApiError::NotFound
                | ApiError::Unauthorized
                | ApiError::Conflict
        )
    }
}

/// The fixed text of each transport failure; none of it comes from the transport.
impl From<TransportError> for ApiError {
    fn from(error: TransportError) -> Self {
        match error {
            TransportError::Encode => Self::Server("could not encode the request".to_string()),
            TransportError::Build => Self::Network("could not build the request".to_string()),
            TransportError::Send => Self::Network("the request failed".to_string()),
            TransportError::Read => Self::Network("could not read the response".to_string()),
            TransportError::TooLarge => Self::Server("Notion's response was too large".to_string()),
            TransportError::TimedOut => Self::Network("timed out after 30 seconds".to_string()),
            TransportError::Redirect { .. } => {
                Self::Server("Notion answered with a redirect, which is not followed".to_string())
            }
        }
    }
}

/// One page of a block's children.
#[derive(Clone, Debug, PartialEq)]
pub struct ChildrenPage {
    pub blocks: Vec<Block>,
    /// Pass it back to `NotionApi::children` for the next page; `None` on the last one.
    pub next_cursor: Option<String>,
}

impl ChildrenPage {
    pub fn has_more(&self) -> bool {
        self.next_cursor.is_some()
    }

    /// Reads `{ "results": [...], "has_more", "next_cursor" }`.
    pub fn from_json(value: &Value) -> Result<ChildrenPage, ParseError> {
        let results = value
            .get("results")
            .and_then(Value::as_array)
            .ok_or(ParseError::Missing("results"))?;
        let has_more = value
            .get("has_more")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let next_cursor = value
            .get("next_cursor")
            .and_then(Value::as_str)
            .filter(|_| has_more)
            .map(str::to_string);
        Ok(ChildrenPage {
            blocks: results
                .iter()
                .map(Block::from_json)
                .collect::<Result<_, _>>()?,
            next_cursor,
        })
    }
}

/// A block to create or to write over an existing one. Only the fields of its kind are read.
#[derive(Clone, Debug, PartialEq)]
pub struct NewBlock {
    pub kind: BlockKind,
    pub rich_text: Vec<RichText>,
    pub children: Vec<NewBlock>,
    /// To-do state.
    pub checked: Option<bool>,
    /// Code language, in Notion's names.
    pub language: Option<String>,
    /// An image's external url.
    pub url: Option<String>,
    /// An image's caption.
    pub caption: Vec<RichText>,
    /// A table's column count.
    pub table_width: Option<usize>,
    pub has_column_header: bool,
    /// A table row's cells.
    pub cells: Vec<Vec<RichText>>,
}

impl NewBlock {
    pub fn new(kind: BlockKind) -> NewBlock {
        NewBlock {
            kind,
            rich_text: Vec::new(),
            children: Vec::new(),
            checked: None,
            language: None,
            url: None,
            caption: Vec::new(),
            table_width: None,
            has_column_header: false,
            cells: Vec::new(),
        }
    }

    /// The request shape of a block in a `children` array. A kind bongos does not write
    /// (`BlockKind::is_writable`) gets an empty type object; callers never send one.
    pub fn to_json(&self) -> Value {
        let type_str = self.kind.as_type_str();
        let rich_text = |items: &[RichText]| -> Value {
            Value::Array(items.iter().map(RichText::to_json).collect())
        };
        let mut body = Map::new();
        match &self.kind {
            BlockKind::Paragraph
            | BlockKind::Heading1
            | BlockKind::Heading2
            | BlockKind::Heading3
            | BlockKind::BulletedListItem
            | BlockKind::NumberedListItem
            | BlockKind::Quote => {
                body.insert("rich_text".into(), rich_text(&self.rich_text));
            }
            BlockKind::ToDo => {
                body.insert("rich_text".into(), rich_text(&self.rich_text));
                body.insert("checked".into(), json!(self.checked.unwrap_or(false)));
            }
            BlockKind::Code => {
                body.insert("rich_text".into(), rich_text(&self.rich_text));
                body.insert(
                    "language".into(),
                    json!(self.language.as_deref().unwrap_or("plain text")),
                );
            }
            BlockKind::Image => {
                body.insert("type".into(), json!("external"));
                body.insert(
                    "external".into(),
                    json!({ "url": self.url.as_deref().unwrap_or_default() }),
                );
                body.insert("caption".into(), rich_text(&self.caption));
            }
            BlockKind::Table => {
                body.insert(
                    "table_width".into(),
                    json!(self.table_width.unwrap_or_default()),
                );
                body.insert("has_column_header".into(), json!(self.has_column_header));
                body.insert("has_row_header".into(), json!(false));
            }
            BlockKind::TableRow => {
                let cells = self.cells.iter().map(|cell| rich_text(cell)).collect();
                body.insert("cells".into(), Value::Array(cells));
            }
            _ => {}
        }
        if !self.children.is_empty() {
            let children = self.children.iter().map(NewBlock::to_json).collect();
            body.insert("children".into(), Value::Array(children));
        }
        let mut block = Map::new();
        block.insert("object".into(), json!("block"));
        block.insert("type".into(), json!(type_str));
        block.insert(type_str.to_string(), Value::Object(body));
        Value::Object(block)
    }
}

/// The Notion API. Every method returns a future that owns what it needs, so a caller can spawn it
/// without holding a borrow on the client.
pub trait NotionApi: Send + Sync {
    /// The workspace name of the integration's bot user (`GET /v1/users/me`); also the token check.
    fn me(&self) -> BoxFuture<'static, Result<String, ApiError>>;
    fn page(&self, id: &PageId) -> BoxFuture<'static, Result<Page, ApiError>>;
    /// One page of a block's children, 100 at most; pass the previous `next_cursor` for the next.
    fn children(
        &self,
        id: &BlockId,
        cursor: Option<String>,
    ) -> BoxFuture<'static, Result<ChildrenPage, ApiError>>;
    /// Appends blocks under `parent`, after the sibling `after` or at the end, and returns the
    /// created blocks with their ids.
    fn append(
        &self,
        parent: &BlockId,
        after: Option<&BlockId>,
        blocks: Vec<NewBlock>,
    ) -> BoxFuture<'static, Result<Vec<Block>, ApiError>>;
    /// Writes over a block's content; its type cannot change.
    fn update(&self, id: &BlockId, block: NewBlock) -> BoxFuture<'static, Result<Block, ApiError>>;
    /// Archives a block.
    fn delete(&self, id: &BlockId) -> BoxFuture<'static, Result<(), ApiError>>;
    fn set_title(&self, id: &PageId, title: &str) -> BoxFuture<'static, Result<(), ApiError>>;
    fn create_page(
        &self,
        parent: &PageId,
        title: &str,
        blocks: Vec<NewBlock>,
    ) -> BoxFuture<'static, Result<Page, ApiError>>;
    fn search_pages(&self, query: &str) -> BoxFuture<'static, Result<Vec<Page>, ApiError>>;
}

/// A page with its whole block tree: every block's `children` filled in, except under child pages
/// and child databases, which are pages of their own.
#[derive(Clone, Debug, PartialEq)]
pub struct PageTree {
    pub page: Page,
    pub blocks: Vec<Block>,
}

/// The most blocks a pull reads from one page, counting every block of the tree. A page over it
/// is refused with [`ApiError::TooLarge`] rather than half read.
pub const MAX_TREE_BLOCKS: usize = 10_000;

/// Fetches a page and all its blocks, following `next_cursor` through every page of children and
/// recursing into each block that has children. A page with more than [`MAX_TREE_BLOCKS`] blocks
/// fails with [`ApiError::TooLarge`], as soon as the count passes the cap.
pub async fn fetch_tree(api: &dyn NotionApi, page: &PageId) -> Result<PageTree, ApiError> {
    fetch_tree_capped(api, page, MAX_TREE_BLOCKS).await
}

/// [`fetch_tree`] with the cap given by the caller.
pub async fn fetch_tree_capped(
    api: &dyn NotionApi,
    page: &PageId,
    max_blocks: usize,
) -> Result<PageTree, ApiError> {
    let page_record = api.page(page).await?;
    let mut count = 0;
    let blocks = fetch_children(api, BlockId::from(page), &mut count, max_blocks).await?;
    Ok(PageTree {
        page: page_record,
        blocks,
    })
}

fn fetch_children<'a>(
    api: &'a dyn NotionApi,
    id: BlockId,
    count: &'a mut usize,
    max_blocks: usize,
) -> BoxFuture<'a, Result<Vec<Block>, ApiError>> {
    async move {
        let mut blocks = Vec::new();
        let mut cursor = None;
        loop {
            let page = api.children(&id, cursor).await?;
            *count += page.blocks.len();
            if *count > max_blocks {
                return Err(ApiError::TooLarge);
            }
            blocks.extend(page.blocks);
            cursor = page.next_cursor;
            if cursor.is_none() {
                break;
            }
        }
        for block in &mut blocks {
            let own_page = matches!(block.kind, BlockKind::ChildPage | BlockKind::ChildDatabase);
            if block.has_children && !own_page {
                block.children =
                    fetch_children(api, block.id.clone(), &mut *count, max_blocks).await?;
            }
        }
        Ok(blocks)
    }
    .boxed()
}
