//! Notion page and block identifiers: 32 lowercase hex characters, parsed from the dashed form the
//! API returns, from a bare id, or from a page URL copied out of the browser.

use std::{fmt, str::FromStr};

use thiserror::Error;
use url::Url;

/// Why a string is not a Notion page or block id.
#[derive(Clone, Debug, PartialEq, Eq, Error)]
pub enum IdError {
    #[error("nothing to parse: the id or URL is empty")]
    Empty,
    #[error("not a valid URL")]
    Url,
    #[error("not a Notion URL: the host is {0:?}, expected notion.so or a notion.site address")]
    WrongHost(String),
    #[error("the URL has no page id in its last path segment")]
    NoId,
    #[error("this link is a database view; open a page and copy its link instead")]
    Database,
    #[error("an id has 32 hex characters, this has {0}")]
    WrongLength(usize),
    #[error("an id has only the characters 0-9 and a-f")]
    NotHex,
}

const ID_LEN: usize = 32;

macro_rules! notion_id {
    ($(#[$meta:meta])* $name:ident) => {
        $(#[$meta])*
        #[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, serde::Serialize, serde::Deserialize)]
        #[serde(try_from = "String", into = "String")]
        pub struct $name(String);

        impl $name {
            /// The 32 lowercase hex characters, no dashes.
            pub fn as_str(&self) -> &str {
                &self.0
            }

            /// The dashed form (8-4-4-4-12) the API accepts in request paths.
            pub fn dashed(&self) -> String {
                dashed(&self.0)
            }
        }

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                f.write_str(&self.0)
            }
        }

        impl FromStr for $name {
            type Err = IdError;

            /// Parses a bare id, dashed or not, in any case. Use `parse_page` for URLs.
            fn from_str(s: &str) -> Result<Self, IdError> {
                normalize_bare(s).map(Self)
            }
        }

        impl TryFrom<String> for $name {
            type Error = IdError;

            fn try_from(value: String) -> Result<Self, IdError> {
                value.parse()
            }
        }

        impl From<$name> for String {
            fn from(id: $name) -> String {
                id.0
            }
        }
    };
}

notion_id!(
    /// A Notion page id.
    PageId
);
notion_id!(
    /// A Notion block id. A page is also a block, so every `PageId` converts to one.
    BlockId
);

impl PageId {
    /// The address of the page, which Notion redirects to the page's canonical URL.
    pub fn url(&self) -> String {
        format!("https://www.notion.so/{}", self.0)
    }
}

impl From<PageId> for BlockId {
    fn from(id: PageId) -> Self {
        BlockId(id.0)
    }
}

impl From<&PageId> for BlockId {
    fn from(id: &PageId) -> Self {
        BlockId(id.0.clone())
    }
}

impl From<BlockId> for PageId {
    fn from(id: BlockId) -> Self {
        PageId(id.0)
    }
}

/// Parses a page id or a Notion page URL.
///
/// A link to a database view (it carries `?v=`) is `IdError::Database`, unless it also names a page
/// with `?p=`, which is how a page opened from a database view is addressed.
pub fn parse_page(url_or_id: &str) -> Result<PageId, IdError> {
    parse(url_or_id).map(PageId)
}

/// Parses a block id or a Notion URL that ends in one, with the rules of `parse_page`.
pub fn parse_block(url_or_id: &str) -> Result<BlockId, IdError> {
    parse(url_or_id).map(BlockId)
}

fn parse(input: &str) -> Result<String, IdError> {
    let input = input.trim();
    if input.is_empty() {
        return Err(IdError::Empty);
    }
    if input.contains("://") {
        parse_url(input)
    } else {
        normalize_bare(input)
    }
}

fn parse_url(input: &str) -> Result<String, IdError> {
    let url = Url::parse(input).map_err(|_| IdError::Url)?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err(IdError::Url);
    }
    let host = url.host_str().ok_or(IdError::Url)?.to_ascii_lowercase();
    if !is_notion_host(&host) {
        return Err(IdError::WrongHost(host));
    }
    let mut view = false;
    for (key, value) in url.query_pairs() {
        match key.as_ref() {
            "p" => {
                if let Ok(id) = normalize_bare(&value) {
                    return Ok(id);
                }
            }
            "v" => view = true,
            _ => {}
        }
    }
    if view {
        return Err(IdError::Database);
    }
    let segment = url
        .path_segments()
        .and_then(|mut segments| segments.rfind(|segment| !segment.is_empty()))
        .ok_or(IdError::NoId)?;
    id_from_segment(segment).ok_or(IdError::NoId)
}

fn is_notion_host(host: &str) -> bool {
    host == "notion.so"
        || host == "www.notion.so"
        || host
            .strip_suffix(".notion.site")
            .is_some_and(|prefix| !prefix.is_empty())
}

/// The id at the end of a path segment: the segment is the id, or a title slug, a dash and the id.
fn id_from_segment(segment: &str) -> Option<String> {
    if let Ok(id) = normalize_bare(segment) {
        return Some(id);
    }
    let chars: Vec<char> = segment.chars().collect();
    if chars.len() <= ID_LEN || chars[chars.len() - ID_LEN - 1] != '-' {
        return None;
    }
    let tail: String = chars[chars.len() - ID_LEN..].iter().collect();
    normalize_bare(&tail).ok()
}

/// Lowercases a bare 32-hex id, accepting the canonical dashed form.
fn normalize_bare(input: &str) -> Result<String, IdError> {
    let input = input.trim();
    if input.is_empty() {
        return Err(IdError::Empty);
    }
    let undashed: String = if is_dashed_layout(input) {
        input.chars().filter(|c| *c != '-').collect()
    } else {
        input.to_string()
    };
    let length = undashed.chars().count();
    if length != ID_LEN {
        return Err(IdError::WrongLength(length));
    }
    if !undashed.chars().all(|c| c.is_ascii_hexdigit()) {
        return Err(IdError::NotHex);
    }
    Ok(undashed.to_ascii_lowercase())
}

fn is_dashed_layout(input: &str) -> bool {
    let bytes = input.as_bytes();
    bytes.len() == ID_LEN + 4 && [8, 13, 18, 23].iter().all(|at| bytes[*at] == b'-')
}

fn dashed(id: &str) -> String {
    format!(
        "{}-{}-{}-{}-{}",
        &id[0..8],
        &id[8..12],
        &id[12..16],
        &id[16..20],
        &id[20..32]
    )
}
