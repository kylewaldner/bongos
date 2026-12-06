//! Notion data model for bongos: page and block identifiers, blocks and rich text parsed from
//! Notion's JSON, the `NotionApi` trait with its error type, and the placeholder link that stands
//! for a block bongos keeps as it is.
//!
//! This crate is plain Rust and does no I/O. It has no notion of a token: credentials belong to
//! whatever sends the requests, never to the model.

pub mod api;
#[cfg(any(test, feature = "test-support"))]
pub mod fake;
pub mod id;
pub mod parse;
pub mod placeholder;
pub mod render;
pub mod types;

pub use api::{ApiError, ChildrenPage, NewBlock, NotionApi, PageTree, fetch_tree};
pub use id::{BlockId, IdError, PageId, parse_block, parse_page};
pub use parse::{LocalBlock, ParsedDoc};
pub use placeholder::{PLACEHOLDER_SCHEME, parse_placeholder, placeholder_link};
pub use render::{Rendered, RenderedBlock};
pub use types::{
    Annotations, Block, BlockKind, Page, ParentRef, ParseError, RichText, RichTextKind,
};

#[cfg(test)]
mod api_tests;
#[cfg(test)]
mod id_tests;
#[cfg(test)]
mod parse_tests;
#[cfg(test)]
mod placeholder_tests;
#[cfg(test)]
mod render_tests;
#[cfg(test)]
mod types_tests;
