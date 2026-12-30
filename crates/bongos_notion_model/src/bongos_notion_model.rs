//! Notion data model for bongos: page and block identifiers, blocks and rich text parsed from
//! Notion's JSON, the `NotionApi` trait with its error type, and the placeholder link that stands
//! for a block bongos keeps as it is, and the snapshot sidecar a pulled note keeps beside it. The
//! `align` and `diff` modules turn a pulled note's local edits into the requests a push sends.
//!
//! This crate does no network I/O; the only files it touches are a pulled note's sidecar and its
//! pending and marker files (the `snapshot` module). It has no notion of a token: credentials
//! belong to whatever sends the requests, never to the model, and a snapshot has no field for one.

pub mod align;
pub mod api;
pub mod diff;
#[cfg(any(test, feature = "test-support"))]
pub mod fake;
pub mod id;
pub mod merge;
pub mod parse;
pub mod placeholder;
pub mod render;
pub mod snapshot;
pub mod types;

pub use align::{Alignment, BaseBlock, Entry, match_blocks};
pub use api::{
    ApiError, ChildrenPage, MAX_TREE_BLOCKS, NewBlock, NotionApi, PageTree, fetch_tree,
    fetch_tree_capped,
};
pub use diff::{BlockRef, Labeled, Op, Plan, lossy_ids, plan};
pub use id::{BlockId, IdError, PageId, parse_block, parse_page};
pub use merge::{MergeOutcome, has_conflict_markers, three_way};
pub use parse::{LocalBlock, ParsedDoc};
pub use placeholder::{PLACEHOLDER_SCHEME, parse_placeholder, placeholder_link};
pub use render::{Rendered, RenderedBlock};
pub use snapshot::{
    Recovery, Snapshot, SnapshotBlock, SnapshotError, SnapshotPaths, block_hash, has_local_edits,
    local_hash, promote, recover, stable_hash, write_pending,
};
pub use types::{
    Annotations, Block, BlockKind, Page, ParentRef, ParseError, RichText, RichTextKind,
};

#[cfg(test)]
mod align_tests;
#[cfg(test)]
mod api_tests;
#[cfg(test)]
mod diff_tests;
#[cfg(test)]
mod id_tests;
#[cfg(test)]
mod legacy;
#[cfg(test)]
mod merge_tests;
#[cfg(test)]
mod parse_differential_tests;
#[cfg(test)]
mod parse_tests;
#[cfg(test)]
mod placeholder_tests;
#[cfg(test)]
mod render_tests;
#[cfg(test)]
mod snapshot_tests;
#[cfg(test)]
mod types_tests;
