#[cfg(not(target_os = "windows"))]
mod install_cli_binary;
mod register_bongos_scheme;

#[cfg(not(target_os = "windows"))]
pub use install_cli_binary::install_cli_binary;
pub use register_bongos_scheme::{RegisterBongosScheme, register_bongos_scheme};
