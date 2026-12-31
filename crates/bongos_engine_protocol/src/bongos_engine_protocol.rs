//! The wire types of the engine host's protocol, free of the host's own dependencies so a
//! client can speak the protocol without linking the host.

pub mod exit;
pub mod host_file;
pub mod records_list;
pub mod wire;
