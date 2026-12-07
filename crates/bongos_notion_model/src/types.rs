//! Notion pages, blocks and rich text as plain data, and the parsing of Notion's JSON into them.
//!
//! A `Block` keeps the JSON it was parsed from in `raw`, so a field this model does not name (a
//! to-do's `checked`, a code block's `language`, an image's url and caption) stays reachable.
//! Timestamps stay strings: nothing in this crate reads a clock.

use serde_json::{Map, Value, json};
use thiserror::Error;

use crate::id::{BlockId, IdError, PageId};

/// Why a piece of Notion JSON could not be read.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum ParseError {
    #[error("expected a JSON object")]
    NotAnObject,
    #[error("missing field {0:?}")]
    Missing(&'static str),
    #[error("invalid {0}")]
    Invalid(&'static str),
    #[error("invalid id: {0}")]
    Id(#[from] IdError),
}

/// The type of a block. Every type bongos writes or renders as a placeholder has a name; any other
/// type string a newer Notion sends is kept in `Other`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum BlockKind {
    Paragraph,
    Heading1,
    Heading2,
    Heading3,
    BulletedListItem,
    NumberedListItem,
    ToDo,
    Quote,
    Code,
    Divider,
    Image,
    Table,
    TableRow,
    Callout,
    Toggle,
    ChildPage,
    ChildDatabase,
    SyncedBlock,
    ColumnList,
    Column,
    Embed,
    Bookmark,
    Equation,
    File,
    Pdf,
    Video,
    Audio,
    LinkPreview,
    LinkToPage,
    TableOfContents,
    Breadcrumb,
    Unsupported,
    Other(String),
}

impl BlockKind {
    /// The kind for Notion's `type` string; an unknown string becomes `Other`.
    pub fn from_type_str(type_str: &str) -> BlockKind {
        match type_str {
            "paragraph" => BlockKind::Paragraph,
            "heading_1" => BlockKind::Heading1,
            "heading_2" => BlockKind::Heading2,
            "heading_3" => BlockKind::Heading3,
            "bulleted_list_item" => BlockKind::BulletedListItem,
            "numbered_list_item" => BlockKind::NumberedListItem,
            "to_do" => BlockKind::ToDo,
            "quote" => BlockKind::Quote,
            "code" => BlockKind::Code,
            "divider" => BlockKind::Divider,
            "image" => BlockKind::Image,
            "table" => BlockKind::Table,
            "table_row" => BlockKind::TableRow,
            "callout" => BlockKind::Callout,
            "toggle" => BlockKind::Toggle,
            "child_page" => BlockKind::ChildPage,
            "child_database" => BlockKind::ChildDatabase,
            "synced_block" => BlockKind::SyncedBlock,
            "column_list" => BlockKind::ColumnList,
            "column" => BlockKind::Column,
            "embed" => BlockKind::Embed,
            "bookmark" => BlockKind::Bookmark,
            "equation" => BlockKind::Equation,
            "file" => BlockKind::File,
            "pdf" => BlockKind::Pdf,
            "video" => BlockKind::Video,
            "audio" => BlockKind::Audio,
            "link_preview" => BlockKind::LinkPreview,
            "link_to_page" => BlockKind::LinkToPage,
            "table_of_contents" => BlockKind::TableOfContents,
            "breadcrumb" => BlockKind::Breadcrumb,
            "unsupported" => BlockKind::Unsupported,
            other => BlockKind::Other(other.to_string()),
        }
    }

    /// Notion's `type` string, also the key of the block's type object.
    pub fn as_type_str(&self) -> &str {
        match self {
            BlockKind::Paragraph => "paragraph",
            BlockKind::Heading1 => "heading_1",
            BlockKind::Heading2 => "heading_2",
            BlockKind::Heading3 => "heading_3",
            BlockKind::BulletedListItem => "bulleted_list_item",
            BlockKind::NumberedListItem => "numbered_list_item",
            BlockKind::ToDo => "to_do",
            BlockKind::Quote => "quote",
            BlockKind::Code => "code",
            BlockKind::Divider => "divider",
            BlockKind::Image => "image",
            BlockKind::Table => "table",
            BlockKind::TableRow => "table_row",
            BlockKind::Callout => "callout",
            BlockKind::Toggle => "toggle",
            BlockKind::ChildPage => "child_page",
            BlockKind::ChildDatabase => "child_database",
            BlockKind::SyncedBlock => "synced_block",
            BlockKind::ColumnList => "column_list",
            BlockKind::Column => "column",
            BlockKind::Embed => "embed",
            BlockKind::Bookmark => "bookmark",
            BlockKind::Equation => "equation",
            BlockKind::File => "file",
            BlockKind::Pdf => "pdf",
            BlockKind::Video => "video",
            BlockKind::Audio => "audio",
            BlockKind::LinkPreview => "link_preview",
            BlockKind::LinkToPage => "link_to_page",
            BlockKind::TableOfContents => "table_of_contents",
            BlockKind::Breadcrumb => "breadcrumb",
            BlockKind::Unsupported => "unsupported",
            BlockKind::Other(type_str) => type_str,
        }
    }

    /// Whether bongos creates and updates blocks of this kind. Every other kind is kept as it is.
    pub fn is_writable(&self) -> bool {
        matches!(
            self,
            BlockKind::Paragraph
                | BlockKind::Heading1
                | BlockKind::Heading2
                | BlockKind::Heading3
                | BlockKind::BulletedListItem
                | BlockKind::NumberedListItem
                | BlockKind::ToDo
                | BlockKind::Quote
                | BlockKind::Code
                | BlockKind::Divider
                | BlockKind::Image
                | BlockKind::Table
                | BlockKind::TableRow
        )
    }
}

/// Inline formatting of one rich-text item.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Annotations {
    pub bold: bool,
    pub italic: bool,
    pub strikethrough: bool,
    pub underline: bool,
    pub code: bool,
    /// Notion's color name, `default` when there is none.
    pub color: String,
}

impl Default for Annotations {
    fn default() -> Self {
        Annotations {
            bold: false,
            italic: false,
            strikethrough: false,
            underline: false,
            code: false,
            color: "default".to_string(),
        }
    }
}

impl Annotations {
    fn from_json(value: Option<&Value>) -> Annotations {
        let Some(object) = value.and_then(Value::as_object) else {
            return Annotations::default();
        };
        let flag = |key: &str| object.get(key).and_then(Value::as_bool).unwrap_or(false);
        Annotations {
            bold: flag("bold"),
            italic: flag("italic"),
            strikethrough: flag("strikethrough"),
            underline: flag("underline"),
            code: flag("code"),
            color: object
                .get("color")
                .and_then(Value::as_str)
                .unwrap_or("default")
                .to_string(),
        }
    }

    fn to_json(&self) -> Value {
        json!({
            "bold": self.bold,
            "italic": self.italic,
            "strikethrough": self.strikethrough,
            "underline": self.underline,
            "code": self.code,
            "color": self.color,
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RichTextKind {
    Text,
    Mention,
    Equation,
}

/// One rich-text item. `text` is the visible text: `text.content` for text, `plain_text` for a
/// mention and `expression` for an equation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RichText {
    pub text: String,
    pub annotations: Annotations,
    pub href: Option<String>,
    pub kind: RichTextKind,
}

impl RichText {
    /// Plain text with no formatting and no link.
    pub fn plain(text: impl Into<String>) -> RichText {
        RichText {
            text: text.into(),
            annotations: Annotations::default(),
            href: None,
            kind: RichTextKind::Text,
        }
    }

    pub fn from_json(value: &Value) -> Result<RichText, ParseError> {
        let object = value.as_object().ok_or(ParseError::NotAnObject)?;
        let type_str = object
            .get("type")
            .and_then(Value::as_str)
            .ok_or(ParseError::Missing("type"))?;
        let plain_text = || object.get("plain_text").and_then(Value::as_str);
        let (kind, text) = match type_str {
            "text" => {
                let content = object
                    .get("text")
                    .and_then(|text| text.get("content"))
                    .and_then(Value::as_str)
                    .or_else(plain_text)
                    .ok_or(ParseError::Missing("text.content"))?;
                (RichTextKind::Text, content)
            }
            "equation" => {
                let expression = object
                    .get("equation")
                    .and_then(|equation| equation.get("expression"))
                    .and_then(Value::as_str)
                    .or_else(plain_text)
                    .ok_or(ParseError::Missing("equation.expression"))?;
                (RichTextKind::Equation, expression)
            }
            // A mention, or an inline type newer than this model: keep what Notion shows.
            _ => (
                RichTextKind::Mention,
                plain_text().ok_or(ParseError::Missing("plain_text"))?,
            ),
        };
        let href = object
            .get("href")
            .and_then(Value::as_str)
            .or_else(|| {
                object
                    .get("text")
                    .and_then(|text| text.get("link"))
                    .and_then(|link| link.get("url"))
                    .and_then(Value::as_str)
            })
            .map(str::to_string);
        Ok(RichText {
            text: text.to_string(),
            annotations: Annotations::from_json(object.get("annotations")),
            href,
            kind,
        })
    }

    /// The request shape. A mention is sent as the text it shows: Notion cannot be handed one
    /// without the object it points to.
    pub fn to_json(&self) -> Value {
        let mut item = Map::new();
        match self.kind {
            RichTextKind::Equation => {
                item.insert("type".into(), json!("equation"));
                item.insert("equation".into(), json!({ "expression": self.text }));
            }
            RichTextKind::Text | RichTextKind::Mention => {
                item.insert("type".into(), json!("text"));
                let mut text = Map::new();
                text.insert("content".into(), json!(self.text));
                if let Some(href) = &self.href {
                    text.insert("link".into(), json!({ "url": href }));
                }
                item.insert("text".into(), Value::Object(text));
            }
        }
        item.insert("annotations".into(), self.annotations.to_json());
        Value::Object(item)
    }

    fn list_from_json(value: Option<&Value>) -> Result<Vec<RichText>, ParseError> {
        match value.and_then(Value::as_array) {
            Some(items) => items.iter().map(RichText::from_json).collect(),
            None => Ok(Vec::new()),
        }
    }
}

/// One block, with its children when they were fetched.
#[derive(Clone, Debug, PartialEq)]
pub struct Block {
    pub id: BlockId,
    pub kind: BlockKind,
    /// The type object's `rich_text`; empty for kinds that have none (a table row keeps its cells
    /// in `raw`).
    pub rich_text: Vec<RichText>,
    pub children: Vec<Block>,
    pub has_children: bool,
    /// The JSON this block was parsed from.
    pub raw: Value,
    pub last_edited_time: String,
}

impl Block {
    pub fn from_json(value: &Value) -> Result<Block, ParseError> {
        let object = value.as_object().ok_or(ParseError::NotAnObject)?;
        let id: BlockId = object
            .get("id")
            .and_then(Value::as_str)
            .ok_or(ParseError::Missing("id"))?
            .parse()?;
        let type_str = object
            .get("type")
            .and_then(Value::as_str)
            .ok_or(ParseError::Missing("type"))?;
        let rich_text = RichText::list_from_json(
            object
                .get(type_str)
                .and_then(|type_object| type_object.get("rich_text")),
        )?;
        Ok(Block {
            id,
            kind: BlockKind::from_type_str(type_str),
            rich_text,
            children: Vec::new(),
            has_children: object
                .get("has_children")
                .and_then(Value::as_bool)
                .unwrap_or(false),
            raw: value.clone(),
            last_edited_time: object
                .get("last_edited_time")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string(),
        })
    }
}

/// Where a page lives.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ParentRef {
    Page(PageId),
    Block(BlockId),
    Database(String),
    Workspace,
    /// A parent type this model does not name.
    Other(String),
}

impl ParentRef {
    fn from_json(value: &Value) -> Option<ParentRef> {
        let type_str = value.get("type")?.as_str()?;
        let id = || value.get(type_str).and_then(Value::as_str);
        Some(match type_str {
            "page_id" => ParentRef::Page(id()?.parse().ok()?),
            "block_id" => ParentRef::Block(id()?.parse().ok()?),
            "database_id" => ParentRef::Database(id()?.to_string()),
            "workspace" => ParentRef::Workspace,
            other => ParentRef::Other(other.to_string()),
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Page {
    pub id: PageId,
    pub url: String,
    pub title: String,
    pub last_edited_time: String,
    pub parent: Option<ParentRef>,
}

impl Page {
    /// Reads a page object. The title is the `title`-typed entry of `properties`, whatever it is
    /// named; a page without one has an empty title.
    pub fn from_json(value: &Value) -> Result<Page, ParseError> {
        let object = value.as_object().ok_or(ParseError::NotAnObject)?;
        let id: PageId = object
            .get("id")
            .and_then(Value::as_str)
            .ok_or(ParseError::Missing("id"))?
            .parse()?;
        let title = object
            .get("properties")
            .and_then(Value::as_object)
            .and_then(|properties| {
                properties
                    .values()
                    .find(|property| property.get("type").and_then(Value::as_str) == Some("title"))
            })
            .and_then(|property| property.get("title"))
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(|item| item.get("plain_text").and_then(Value::as_str))
                    .collect::<String>()
            })
            .unwrap_or_default();
        let string_field = |key: &str| {
            object
                .get(key)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        Ok(Page {
            id,
            url: string_field("url"),
            title,
            last_edited_time: string_field("last_edited_time"),
            parent: object.get("parent").and_then(ParentRef::from_json),
        })
    }
}
