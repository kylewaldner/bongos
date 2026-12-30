//! The command line of the engine, shared by `bongos` and `bongos-headless`: the lanes' words
//! ([`lanes_cli`]) and the record of `host.json` ([`host_record`]), which the engine host writes
//! and the command line reads. It names no UI crate, and no crate that names
//! `bongos_engine_host`: the host takes the record from here, so the command line and the host
//! agree on one shape.

pub mod git_credential;
pub mod host_record;
pub mod lanes_cli;
