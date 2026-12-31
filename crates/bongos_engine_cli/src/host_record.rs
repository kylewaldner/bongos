//! The record of `state/host.json`: which process holds a project's writer. The record's types
//! live in `bongos_engine_protocol`; this module keeps their old path.

pub use bongos_engine_protocol::host_file::{
    Alive, HostInfo, HostMode, Moving, move_in_progress, move_in_progress_by,
};
