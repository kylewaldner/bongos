//! Link records: `<name>.link.toml`, a superset of the file an `artifact: link` command writes.

use serde::{Deserialize, Serialize};
use url::Url;

/// What a link points at.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum LinkKind {
    Page,
    Database,
    Link,
}

/// A link record. `kind` and `added` are absent in a file written by `artifact: link`; `kind`
/// then reads as inferred from the url. Unknown keys are kept, so a round trip preserves them.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct NoteLink {
    #[serde(default = "schema_one")]
    pub schema: u32,
    pub url: String,
    pub title: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<LinkKind>,
    /// When the link was added, an RFC 3339 UTC string.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub added: Option<String>,
    #[serde(flatten)]
    pub extra: toml::Table,
}

fn schema_one() -> u32 {
    1
}

/// The key of a link record that marks a title which is only the url, to be replaced when the
/// real title arrives.
pub const TITLE_PENDING_KEY: &str = "title_pending";

impl NoteLink {
    pub fn parse(text: &str) -> Result<Self, toml::de::Error> {
        toml::from_str(text)
    }

    pub fn to_toml_string(&self) -> Result<String, toml::ser::Error> {
        toml::to_string(self)
    }

    /// Whether the title is only the url, waiting for the real one.
    pub fn title_pending(&self) -> bool {
        self.extra
            .get(TITLE_PENDING_KEY)
            .and_then(toml::Value::as_bool)
            .unwrap_or(false)
    }

    /// Marks the title as waiting for the real one, or clears the mark.
    pub fn set_title_pending(&mut self, pending: bool) {
        if pending {
            self.extra
                .insert(TITLE_PENDING_KEY.to_string(), toml::Value::Boolean(true));
        } else {
            self.extra.remove(TITLE_PENDING_KEY);
        }
    }

    /// The stored kind, else the kind inferred from the url, else a generic link.
    pub fn resolved_kind(&self) -> LinkKind {
        self.kind
            .or_else(|| infer_kind(&self.url))
            .unwrap_or(LinkKind::Link)
    }
}

/// The kind of the document at `url`: a Notion host (`notion.so`, `www.notion.so` or
/// `*.notion.site`) is a page, or a database when the query has a `v` parameter; any other
/// http(s) url is a generic link. `None` when `url` is not an http(s) url.
pub fn infer_kind(url: &str) -> Option<LinkKind> {
    let url = Url::parse(url.trim()).ok()?;
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    let host = url.host_str()?.to_ascii_lowercase();
    let is_notion =
        host == "notion.so" || host == "www.notion.so" || host.ends_with(".notion.site");
    if !is_notion {
        return Some(LinkKind::Link);
    }
    if url.query_pairs().any(|(key, _)| key == "v") {
        Some(LinkKind::Database)
    } else {
        Some(LinkKind::Page)
    }
}
