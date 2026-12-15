//! The diagram file format: a JSON Canvas file whose nodes, edges and top level may carry a
//! namespaced `bongos` object. Any other tool that reads JSON Canvas sees plain boxes and arrows;
//! bongos sees the code each box is bound to.
//!
//! Every object keeps the keys this model does not know (`extra`), so a file edited by another tool
//! loses nothing. [`render`] writes one canonical text (two-space indent, nodes and edges sorted by
//! id, a fixed key order, unknown keys sorted, a trailing newline), and `render(parse(text))` is
//! `text` byte for byte for any text that [`render`] wrote.
//!
//! A file opens whatever it holds. Coordinates are kept as the numbers they were written as, so a
//! fraction survives; a value this version has no name for (a binding state, a side) is kept as
//! written; a key that was absent stays absent and a known key written as `null` stays `null`.
//! The `null` is held in `extra` under the key with [`NULL_MARK`] in front of it (the mark is
//! dropped on [`render`], and the entry is dropped when the field has a value by then).

use std::fmt;

use bongos_review_model::{PrKey, Side};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Number, Value};

/// The keys of an object this model does not know, kept in the order they were read.
pub type Extra = Map<String, Value>;

/// In front of the key of an `extra` entry that holds a known key's `null`.
pub const NULL_MARK: &str = "\u{0}null:";

/// In front of the key of an `extra` entry that holds a known key's value of a type the model
/// cannot hold (a `published` that is not an object), written back as read.
pub(crate) const RAW_MARK: &str = "\u{0}raw:";

/// Declares an enum of known strings plus `Other(String)` for any other string, so a value written
/// by a newer bongos or another tool survives a read and a write. It serializes as a plain string.
macro_rules! open_string_enum {
    ($(#[$meta:meta])* $name:ident { $($(#[$vmeta:meta])* $variant:ident => $text:literal),+ $(,)? }) => {
        $(#[$meta])*
        #[derive(Clone, Debug, PartialEq, Eq, Hash)]
        pub enum $name {
            $($(#[$vmeta])* $variant,)+
            /// A string this version does not know, kept as written.
            Other(String),
        }

        impl $name {
            /// The string this value is written as.
            pub fn as_str(&self) -> &str {
                match self {
                    $(Self::$variant => $text,)+
                    Self::Other(text) => text,
                }
            }

            /// The value for a string: a known name gives its variant, anything else `Other`.
            pub fn from_name(name: &str) -> Self {
                match name {
                    $($text => Self::$variant,)+
                    other => Self::Other(other.to_string()),
                }
            }
        }

        impl Serialize for $name {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                serializer.serialize_str(self.as_str())
            }
        }

        impl<'de> Deserialize<'de> for $name {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                let name = String::deserialize(deserializer)?;
                Ok(Self::from_name(&name))
            }
        }
    };
}

open_string_enum! {
    /// The type of a JSON Canvas node.
    NodeType {
        /// A box of text.
        Text => "text",
        /// A box showing a file.
        File => "file",
        /// A box showing a web page.
        Link => "link",
        /// A frame around other boxes.
        Group => "group",
    }
}

open_string_enum! {
    /// What a box stands for in the code.
    Kind {
        /// A class, struct, trait or similar type.
        Class => "class",
        /// A function or method.
        Function => "function",
        /// A step of a flow.
        Step => "step",
        /// A queue or channel.
        Queue => "queue",
        /// Something outside the code under review.
        External => "external",
        /// A running service.
        Service => "service",
        /// A database.
        Db => "db",
    }
}

open_string_enum! {
    /// How a box of a freeform diagram is drawn. `box` is the default and is left out of the file.
    NodeRole {
        /// A titled box.
        Box => "box",
        /// Bare text with no frame.
        Label => "label",
        /// A sticky note.
        Sticky => "sticky",
    }
}

open_string_enum! {
    /// How an edge's two ends relate.
    EdgeStyle {
        /// A call.
        Call => "call",
        /// An asynchronous call or message.
        Async => "async",
        /// A flow of data.
        Data => "data",
    }
}

open_string_enum! {
    /// What a whole diagram is for.
    DiagramKind {
        /// Generated to explain a change under review.
        Review => "review",
        /// Drawn by hand.
        Freeform => "freeform",
    }
}

open_string_enum! {
    /// The main direction the layout flows in.
    Direction {
        /// Left to right.
        Right => "right",
        /// Top to bottom.
        Down => "down",
    }
}

open_string_enum! {
    /// Whether a box's code binding still points at the code it was made for.
    #[derive(Default)]
    BindingState {
        /// The code is where the binding says, unchanged.
        #[default]
        Ok => "ok",
        /// The code was found again at other lines.
        Moved => "moved",
        /// The code could not be found.
        Stale => "stale",
    }
}

/// A diagram: JSON Canvas nodes and edges, the bongos diagram settings and any other top-level keys.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Diagram {
    /// The boxes.
    #[serde(default)]
    pub nodes: Vec<Node>,
    /// The arrows between boxes.
    #[serde(default)]
    pub edges: Vec<Edge>,
    /// The bongos diagram settings; `None` for a file from another tool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bongos: Option<DiagramMeta>,
    /// Top-level keys this model does not know.
    #[serde(flatten)]
    pub extra: Extra,
}

impl Diagram {
    /// An empty freeform diagram: no boxes, `kind: freeform` in the bongos object.
    pub fn new_freeform(title: impl Into<String>, direction: Direction) -> Self {
        Self {
            bongos: Some(DiagramMeta {
                title: Some(title.into()),
                kind: Some(DiagramKind::Freeform),
                direction: Some(direction),
                ..DiagramMeta::default()
            }),
            ..Self::default()
        }
    }

    /// Whether the bongos object says `kind: freeform`.
    pub fn is_freeform(&self) -> bool {
        self.bongos
            .as_ref()
            .and_then(|meta| meta.kind.as_ref())
            .is_some_and(|kind| *kind == DiagramKind::Freeform)
    }
}

/// A box of a diagram.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Node {
    /// The id, unique within the diagram.
    pub id: String,
    /// The type of box.
    #[serde(rename = "type")]
    pub node_type: NodeType,
    /// The left edge, as written: an integer or a fraction.
    pub x: Number,
    /// The top edge.
    pub y: Number,
    /// The width.
    pub width: Number,
    /// The height.
    pub height: Number,
    /// A preset number or a hex color, as JSON Canvas writes it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    /// The Markdown text of a text node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    /// The path of a file node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// The URL of a link node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// The label of a group node.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// The bongos box settings; `None` for an unbound box.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bongos: Option<NodeMeta>,
    /// Keys this model does not know.
    #[serde(flatten)]
    pub extra: Extra,
}

impl Node {
    /// A box with no text, file, URL or label, no color, no bongos settings and no unknown keys.
    pub fn new(
        id: impl Into<String>,
        node_type: NodeType,
        x: i64,
        y: i64,
        width: i64,
        height: i64,
    ) -> Self {
        Self {
            id: id.into(),
            node_type,
            x: x.into(),
            y: y.into(),
            width: width.into(),
            height: height.into(),
            color: None,
            text: None,
            file: None,
            url: None,
            label: None,
            bongos: None,
            extra: Extra::new(),
        }
    }

    /// The left edge as a float.
    pub fn x(&self) -> f64 {
        self.x.as_f64().unwrap_or(0.0)
    }

    /// The top edge as a float.
    pub fn y(&self) -> f64 {
        self.y.as_f64().unwrap_or(0.0)
    }

    /// The width as a float.
    pub fn width(&self) -> f64 {
        self.width.as_f64().unwrap_or(0.0)
    }

    /// The height as a float.
    pub fn height(&self) -> f64 {
        self.height.as_f64().unwrap_or(0.0)
    }

    /// The title shown for the box. A text node: the first line of its text without leading `#`s
    /// and spaces. A file node: its path. A link node: its URL. A group node: its label. Any other
    /// type: the first of label, text, file and URL that is set. Empty when there is nothing.
    pub fn title(&self) -> String {
        let text_title = || {
            let first = self.text.as_deref().and_then(|text| text.lines().next());
            first
                .map(|line| line.trim_start_matches(['#', ' ']).trim_end().to_string())
                .unwrap_or_default()
        };
        match &self.node_type {
            NodeType::Text => text_title(),
            NodeType::File => self.file.clone().unwrap_or_default(),
            NodeType::Link => self.url.clone().unwrap_or_default(),
            NodeType::Group => self.label.clone().unwrap_or_default(),
            NodeType::Other(_) => {
                if let Some(label) = &self.label {
                    label.clone()
                } else if self.text.is_some() {
                    text_title()
                } else {
                    self.file
                        .clone()
                        .or_else(|| self.url.clone())
                        .unwrap_or_default()
                }
            }
        }
    }
}

/// An arrow between two boxes.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Edge {
    /// The id, unique within the diagram.
    pub id: String,
    /// The id of the box the arrow starts at.
    pub from_node: String,
    /// The side of the start box: `top`, `right`, `bottom` or `left`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_side: Option<String>,
    /// The shape at the start: `none` or `arrow`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_end: Option<String>,
    /// The id of the box the arrow ends at.
    pub to_node: String,
    /// The side of the end box.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_side: Option<String>,
    /// The shape at the end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub to_end: Option<String>,
    /// A preset number or a hex color.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<String>,
    /// The text on the arrow.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// The bongos arrow settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bongos: Option<EdgeMeta>,
    /// Keys this model does not know.
    #[serde(flatten)]
    pub extra: Extra,
}

impl Edge {
    /// An arrow with no sides, ends, color, label or bongos settings.
    pub fn new(
        id: impl Into<String>,
        from_node: impl Into<String>,
        to_node: impl Into<String>,
    ) -> Self {
        Self {
            id: id.into(),
            from_node: from_node.into(),
            from_side: None,
            from_end: None,
            to_node: to_node.into(),
            to_side: None,
            to_end: None,
            color: None,
            label: None,
            bongos: None,
            extra: Extra::new(),
        }
    }

    /// The text on the arrow; empty when it has none.
    pub fn label_text(&self) -> &str {
        self.label.as_deref().unwrap_or("")
    }
}

/// The bongos settings of a whole diagram.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiagramMeta {
    /// The version of the bongos extension; 1. `None` when the file does not say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<u32>,
    /// The diagram's title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    /// What the diagram is for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<DiagramKind>,
    /// The main direction of the layout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub direction: Option<Direction>,
    /// Where a generated diagram came from.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generated_from: Option<GeneratedFrom>,
    /// A note about the diagram.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Where the diagram was last published.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub published: Option<Published>,
    /// Keys this model does not know.
    #[serde(flatten)]
    pub extra: Extra,
}

/// The version of the bongos extension this model writes.
const VERSION: u32 = 1;

impl DiagramMeta {
    /// The version of the extension: what the file says, or 1 when it does not.
    pub fn version(&self) -> u32 {
        self.version.unwrap_or(VERSION)
    }
}

impl Default for DiagramMeta {
    fn default() -> Self {
        Self {
            version: Some(VERSION),
            title: None,
            kind: None,
            direction: None,
            generated_from: None,
            note: None,
            published: None,
            extra: Extra::new(),
        }
    }
}

/// Where a diagram was last published. Every field is optional and a field of the wrong type is
/// kept in `extra`, so a hand-edited or partial record still opens and is written back as read.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Published {
    /// The address of the published page.
    pub url: Option<String>,
    /// When it was published, as an RFC 3339 string.
    pub at: Option<String>,
    /// The task the diagram was published for.
    pub task: Option<String>,
    /// The diagram's slug on the published site.
    pub slug: Option<String>,
    /// Keys this model does not know, and known keys with a value of the wrong type. A wrong-typed
    /// value is not written while its typed field holds a value.
    pub extra: Extra,
}

impl Serialize for Published {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let typed = [
            ("url", &self.url),
            ("at", &self.at),
            ("task", &self.task),
            ("slug", &self.slug),
        ];
        let mut map = serializer.serialize_map(None)?;
        for (key, value) in typed {
            if let Some(value) = value {
                map.serialize_entry(key, value)?;
            }
        }
        for (key, value) in &self.extra {
            let shadows = typed
                .iter()
                .any(|(name, value)| name == key && value.is_some());
            if !shadows {
                map.serialize_entry(key, value)?;
            }
        }
        map.end()
    }
}

impl<'de> Deserialize<'de> for Published {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let mut map = Extra::deserialize(deserializer)?;
        let mut take = |key: &str| match map.get(key) {
            Some(Value::String(_)) => match map.remove(key) {
                Some(Value::String(text)) => Some(text),
                _ => None,
            },
            _ => None,
        };
        Ok(Self {
            url: take("url"),
            at: take("at"),
            task: take("task"),
            slug: take("slug"),
            extra: map,
        })
    }
}

/// A complete publish record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublishRecord {
    pub url: String,
    pub at: String,
    pub task: String,
    pub slug: String,
}

impl Published {
    /// The record with every field present; `None` when it is incomplete.
    pub fn record(&self) -> Option<PublishRecord> {
        Some(PublishRecord {
            url: self.url.clone()?,
            at: self.at.clone()?,
            task: self.task.clone()?,
            slug: self.slug.clone()?,
        })
    }

    /// Whether this is a complete record of a publish for `task` under `slug`.
    pub fn applies_to(&self, task: &str, slug: &str) -> bool {
        self.record()
            .is_some_and(|record| record.task == task && record.slug == slug)
    }
}

/// Formats a time as RFC 3339 in UTC to the second, such as `2026-12-10T12:00:00Z`.
pub fn format_rfc3339(t: std::time::SystemTime) -> String {
    chrono::DateTime::<chrono::Utc>::from(t).to_rfc3339_opts(chrono::SecondsFormat::Secs, true)
}

/// What generated a diagram.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GeneratedFrom {
    /// The workflow that made it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow: Option<String>,
    /// The run of that workflow.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run: Option<String>,
    /// The prompt it was given.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub prompt: Option<String>,
    /// Keys this model does not know.
    #[serde(flatten)]
    pub extra: Extra,
}

/// The bongos settings of a box.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NodeMeta {
    /// What the box stands for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<Kind>,
    /// How the box is drawn; `None` is a plain box.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<NodeRole>,
    /// The code the box is bound to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub code: Option<CodeBinding>,
    /// The pull request hunks the box shows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hunks: Option<HunkBinding>,
    /// A note about the box.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// The id of the group box this box belongs to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// Whether the box hides what it contains; `None` when the file does not say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub collapsed: Option<bool>,
    /// Whether the layout leaves the box where it is; `None` when the file does not say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pinned: Option<bool>,
    /// Whether the box proposes a change rather than showing existing code; `None` when the file
    /// does not say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposed: Option<bool>,
    /// Who added the box.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    /// Who placed the box and keeps it in place (`agent`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bound_by: Option<String>,
    /// Keys this model does not know.
    #[serde(flatten)]
    pub extra: Extra,
}

impl NodeMeta {
    /// Whether the box hides what it contains; false when the file does not say.
    pub fn is_collapsed(&self) -> bool {
        self.collapsed.unwrap_or(false)
    }

    /// Whether the layout leaves the box where it is; false when the file does not say.
    pub fn is_pinned(&self) -> bool {
        self.pinned.unwrap_or(false)
    }

    /// Whether the box proposes a change; false when the file does not say.
    pub fn is_proposed(&self) -> bool {
        self.proposed.unwrap_or(false)
    }
}

/// The bongos settings of an arrow.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct EdgeMeta {
    /// How the two ends relate.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub style: Option<EdgeStyle>,
    /// Keys this model does not know.
    #[serde(flatten)]
    pub extra: Extra,
}

/// The code a box is bound to.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodeBinding {
    /// The file, relative to the project root.
    pub path: String,
    /// The first line, 1-based.
    pub start_line: u32,
    /// The last line, 1-based and inclusive.
    pub end_line: u32,
    /// The name of the symbol the lines hold.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub symbol: Option<String>,
    /// The lines when the binding was made, to find the code again after it moves; `None` when the
    /// file has no `snippet` key (`Some` of an empty list when it has an empty one).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snippet: Option<Vec<String>>,
    /// Whether the code is still where the binding says; `None` when the file does not say.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub state: Option<BindingState>,
    /// The first and last line the box proposes to replace them with.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub proposal: Option<(u32, u32)>,
    /// Keys this model does not know.
    #[serde(flatten)]
    pub extra: Extra,
}

impl CodeBinding {
    /// The lines when the binding was made; empty when there are none.
    pub fn snippet(&self) -> &[String] {
        self.snippet.as_deref().unwrap_or(&[])
    }

    /// Whether the code is still where the binding says: what the file says, or `Ok` when it does
    /// not.
    pub fn state(&self) -> BindingState {
        self.state.clone().unwrap_or_default()
    }
}

/// The pull request hunks a box shows.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HunkBinding {
    /// The pull request as written: an object with `owner`, `repo` and `number`, plus any other
    /// key. Kept whole so nothing in it is lost, and so a reference [`PrKey`] refuses still opens;
    /// [`HunkBinding::pr_key`] gives the typed key.
    pub pr: Value,
    /// The head commit the hunks were read at.
    pub head: String,
    /// The hunks; `None` when the file has no `hunks` key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hunks: Option<Vec<HunkRef>>,
    /// Keys this model does not know.
    #[serde(flatten)]
    pub extra: Extra,
}

impl HunkBinding {
    /// The hunks; empty when there are none.
    pub fn hunks(&self) -> &[HunkRef] {
        self.hunks.as_deref().unwrap_or(&[])
    }

    /// The pull request as a typed key; `None` when `pr` is not a valid reference.
    pub fn pr_key(&self) -> Option<PrKey> {
        serde_json::from_value(self.pr.clone()).ok()
    }
}

/// One hunk of a pull request's diff.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct HunkRef {
    /// The file.
    pub path: String,
    /// Which side of the diff the lines are on, as written (`LEFT` or `RIGHT` from bongos).
    pub side: String,
    /// The first line of the hunk, 1-based.
    pub new_start: u32,
    /// The number of lines of the hunk.
    pub new_len: u32,
    /// Keys this model does not know.
    #[serde(flatten)]
    pub extra: Extra,
}

impl HunkRef {
    /// The side as a typed value; `None` when the file wrote something else.
    pub fn side(&self) -> Option<Side> {
        serde_json::from_value(Value::String(self.side.clone())).ok()
    }
}

/// A file that could not be read as a diagram.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParseError {
    path: String,
    message: String,
}

impl ParseError {
    /// The file the error is about, as given to [`parse`].
    pub fn path(&self) -> &str {
        &self.path
    }

    /// What is wrong, with the line and column.
    pub fn message(&self) -> &str {
        &self.message
    }
}

impl fmt::Display for ParseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.path, self.message)
    }
}

impl std::error::Error for ParseError {}

/// Reads a diagram. Empty or whitespace-only text, and `{}`, are an empty diagram. Text that is not
/// JSON, or JSON that is not a JSON Canvas file, is an error naming `path_for_errors`. A file from
/// another tool opens with unbound boxes.
pub fn parse(path_for_errors: &str, text: &str) -> Result<Diagram, ParseError> {
    if text.trim().is_empty() {
        return Ok(Diagram::default());
    }
    let error = |error: serde_json::Error| ParseError {
        path: path_for_errors.to_string(),
        message: error.to_string(),
    };
    let mut value: Value = serde_json::from_str(text).map_err(error)?;
    mark_nulls(&mut value, Context::Top);
    serde_json::from_value(value).map_err(error)
}

/// Renames every known key whose value is `null` to [`NULL_MARK`] plus the key, so it is not read
/// as an absent optional field (which would drop it) but kept in `extra`.
fn mark_nulls(value: &mut Value, context: Context) {
    if matches!(context, Context::Plain) {
        return;
    }
    match value {
        Value::Object(map) => {
            let known = context.key_order();
            for (key, mut child) in std::mem::take(map) {
                if child.is_null() && known.contains(&key.as_str()) {
                    map.insert(format!("{NULL_MARK}{key}"), child);
                } else if matches!(context, Context::DiagramMeta)
                    && key == "published"
                    && !child.is_object()
                {
                    map.insert(format!("{RAW_MARK}{key}"), child);
                } else {
                    mark_nulls(&mut child, context.child(&key));
                    map.insert(key, child);
                }
            }
        }
        Value::Array(items) => {
            for item in items {
                mark_nulls(item, context.element());
            }
        }
        _ => {}
    }
}

/// Writes the canonical text of a diagram; see the module documentation.
pub fn render(diagram: &Diagram) -> String {
    let mut nodes: Vec<&Node> = diagram.nodes.iter().collect();
    nodes.sort_by(|a, b| a.id.cmp(&b.id));
    let mut edges: Vec<&Edge> = diagram.edges.iter().collect();
    edges.sort_by(|a, b| a.id.cmp(&b.id));

    let mut top = Map::new();
    top.insert("nodes".to_string(), to_value(&nodes));
    top.insert("edges".to_string(), to_value(&edges));
    if let Some(meta) = &diagram.bongos {
        top.insert("bongos".to_string(), to_value(meta));
    }
    for (key, value) in &diagram.extra {
        top.insert(key.clone(), value.clone());
    }

    let mut out = String::new();
    write_value(&mut out, &Value::Object(top), Context::Top, 0);
    out.push('\n');
    out
}

fn to_value<T: Serialize + ?Sized>(value: &T) -> Value {
    // Every type here has string keys and no failing serializer, so this cannot fail.
    serde_json::to_value(value).unwrap_or(Value::Null)
}

/// Which kind of object a value is, to give its keys their fixed order.
#[derive(Clone, Copy)]
enum Context {
    Top,
    Nodes,
    Node,
    Edges,
    Edge,
    DiagramMeta,
    GeneratedFrom,
    Published,
    NodeMeta,
    EdgeMeta,
    Code,
    Hunks,
    HunkRefs,
    HunkRef,
    /// Unknown content: object keys sorted alphabetically.
    Plain,
}

impl Context {
    /// The keys written first, in this order; the other keys follow, sorted.
    fn key_order(self) -> &'static [&'static str] {
        match self {
            Context::Top => &["nodes", "edges", "bongos"],
            Context::Node => &[
                "id", "type", "x", "y", "width", "height", "color", "text", "file", "url", "label",
                "bongos",
            ],
            Context::Edge => &[
                "id", "fromNode", "fromSide", "fromEnd", "toNode", "toSide", "toEnd", "color",
                "label", "bongos",
            ],
            Context::DiagramMeta => &[
                "version",
                "title",
                "kind",
                "direction",
                "generatedFrom",
                "note",
                "published",
            ],
            Context::Published => &["url", "at", "task", "slug"],
            Context::GeneratedFrom => &["workflow", "run", "prompt"],
            Context::NodeMeta => &[
                "kind",
                "role",
                "code",
                "hunks",
                "note",
                "parent",
                "collapsed",
                "pinned",
                "proposed",
                "author",
                "boundBy",
            ],
            Context::EdgeMeta => &["style"],
            Context::Code => &[
                "path",
                "startLine",
                "endLine",
                "symbol",
                "snippet",
                "state",
                "proposal",
            ],
            Context::Hunks => &["pr", "head", "hunks"],
            Context::HunkRef => &["path", "side", "newStart", "newLen"],
            Context::Nodes | Context::Edges | Context::HunkRefs | Context::Plain => &[],
        }
    }

    /// The context of the value under `key` of an object of this context.
    fn child(self, key: &str) -> Context {
        match (self, key) {
            (Context::Top, "nodes") => Context::Nodes,
            (Context::Top, "edges") => Context::Edges,
            (Context::Top, "bongos") => Context::DiagramMeta,
            (Context::Node, "bongos") => Context::NodeMeta,
            (Context::Edge, "bongos") => Context::EdgeMeta,
            (Context::DiagramMeta, "generatedFrom") => Context::GeneratedFrom,
            (Context::DiagramMeta, "published") => Context::Published,
            (Context::NodeMeta, "code") => Context::Code,
            (Context::NodeMeta, "hunks") => Context::Hunks,
            (Context::Hunks, "hunks") => Context::HunkRefs,
            _ => Context::Plain,
        }
    }

    /// The context of an element of an array of this context.
    fn element(self) -> Context {
        match self {
            Context::Nodes => Context::Node,
            Context::Edges => Context::Edge,
            Context::HunkRefs => Context::HunkRef,
            _ => Context::Plain,
        }
    }
}

fn write_indent(out: &mut String, depth: usize) {
    for _ in 0..depth {
        out.push_str("  ");
    }
}

fn write_value(out: &mut String, value: &Value, context: Context, depth: usize) {
    match value {
        Value::Object(map) if map.is_empty() => out.push_str("{}"),
        Value::Array(items) if items.is_empty() => out.push_str("[]"),
        Value::Object(map) => {
            // The entries as they are written: a null held under `NULL_MARK` is written under its
            // own key, unless the object has a value for that key by now.
            let entries: Vec<(&str, &Value)> = map
                .iter()
                .filter_map(|(key, child)| {
                    let own = match key.strip_prefix(NULL_MARK) {
                        Some(own) if child.is_null() => Some(own),
                        _ => key.strip_prefix(RAW_MARK),
                    };
                    match own {
                        Some(own) => (!map.contains_key(own)).then_some((own, child)),
                        None => Some((key.as_str(), child)),
                    }
                })
                .collect();
            let first = context.key_order();
            let mut ordered: Vec<(&str, &Value)> = Vec::with_capacity(entries.len());
            for name in first {
                if let Some(entry) = entries.iter().find(|(key, _)| key == name) {
                    ordered.push(*entry);
                }
            }
            let mut rest: Vec<(&str, &Value)> = entries
                .iter()
                .filter(|(key, _)| !first.contains(key))
                .copied()
                .collect();
            rest.sort_by(|a, b| a.0.cmp(b.0));
            ordered.extend(rest);

            out.push_str("{\n");
            for (index, (key, child)) in ordered.iter().enumerate() {
                if index > 0 {
                    out.push_str(",\n");
                }
                write_indent(out, depth + 1);
                out.push_str(&Value::String((*key).to_string()).to_string());
                out.push_str(": ");
                write_value(out, child, context.child(key), depth + 1);
            }
            out.push('\n');
            write_indent(out, depth);
            out.push('}');
        }
        Value::Array(items) => {
            out.push_str("[\n");
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push_str(",\n");
                }
                write_indent(out, depth + 1);
                write_value(out, item, context.element(), depth + 1);
            }
            out.push('\n');
            write_indent(out, depth);
            out.push(']');
        }
        scalar => out.push_str(&scalar.to_string()),
    }
}

#[cfg(test)]
#[path = "format_tests.rs"]
mod tests;
