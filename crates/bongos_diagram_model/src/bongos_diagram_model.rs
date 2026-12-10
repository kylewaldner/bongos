//! The diagram model: the diagram file format (JSON Canvas with a namespaced `bongos` extension
//! object) in [`format`], and the drafting, resolving, layout, navigation, notes, merging and
//! listing of diagrams in the modules after it. Pure data and functions; no UI and no processes.

pub mod clip;
pub mod draft;
pub mod format;
pub mod geometry;
pub mod layout;
pub mod listing;
pub mod merge;
pub mod nav;
pub mod notes;
pub mod outline;
pub mod resolve;
pub mod route;

pub use format::{
    BindingState, CodeBinding, Diagram, DiagramKind, DiagramMeta, Direction, Edge, EdgeMeta,
    EdgeStyle, GeneratedFrom, HunkBinding, HunkRef, Kind, Node, NodeMeta, NodeRole, NodeType,
    ParseError, PublishRecord, Published, format_rfc3339, parse, render,
};
