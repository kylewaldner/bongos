//! The definitions check over a checkout on disk. This crate reads the `definitions/` folder of a
//! checkout once, read-only, and hands the bytes to the pure checks of
//! `bongos_definitions_check_model`. It executes nothing and uses no network.

mod load;

pub use load::{LOAD_RULE, LoadError, load_checkout};

#[cfg(test)]
mod tests;
