//! Tests of the sccache detection and the base directory it sets.

use std::collections::BTreeMap;
use std::path::Path;

use crate::sccache::{set_base_dirs, uses_sccache};

fn env(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
    pairs
        .iter()
        .map(|(name, value)| (name.to_string(), value.to_string()))
        .collect()
}

fn with_config(file: &str, text: &str) -> (tempfile::TempDir, String) {
    let dir = tempfile::tempdir().expect("temp dir");
    std::fs::write(dir.path().join(file), text).expect("write config");
    let home = dir.path().to_string_lossy().into_owned();
    (dir, home)
}

#[test]
fn a_wrapper_naming_sccache_sets_the_base_dirs_to_the_tree() {
    let mut env = env(&[("RUSTC_WRAPPER", "/usr/bin/sccache")]);
    set_base_dirs(&mut env, Path::new("/work/tree"));
    assert_eq!(env["SCCACHE_BASEDIRS"], "/work/tree");
}

#[test]
fn any_sccache_variable_or_the_cargo_wrapper_variable_counts() {
    assert!(uses_sccache(&env(&[("SCCACHE_DIR", "/cache")])));
    assert!(uses_sccache(&env(&[(
        "CARGO_BUILD_RUSTC_WRAPPER",
        "sccache"
    )])));
}

#[test]
fn a_preset_base_dirs_wins() {
    let mut env = env(&[("RUSTC_WRAPPER", "sccache"), ("SCCACHE_BASEDIRS", "/mine")]);
    set_base_dirs(&mut env, Path::new("/work/tree"));
    assert_eq!(env["SCCACHE_BASEDIRS"], "/mine");
}

#[test]
fn without_sccache_nothing_is_set() {
    let (_dir, home) = with_config("config.toml", "[build]\nrustc-wrapper = \"ccache\"\n");
    let mut env = env(&[("RUSTC_WRAPPER", "ccache"), ("CARGO_HOME", &home)]);
    set_base_dirs(&mut env, Path::new("/work/tree"));
    assert!(!env.contains_key("SCCACHE_BASEDIRS"));
}

#[test]
fn the_cargo_home_config_naming_sccache_counts() {
    let (_dir, home) = with_config("config.toml", "[build]\nrustc-wrapper = \"sccache\"\n");
    let mut env = env(&[("CARGO_HOME", &home)]);
    set_base_dirs(&mut env, Path::new("/work/tree"));
    assert_eq!(env["SCCACHE_BASEDIRS"], "/work/tree");
}

#[test]
fn the_legacy_config_file_name_counts() {
    let (_dir, home) = with_config("config", "[build]\nrustc-wrapper = \"/bin/sccache\"\n");
    assert!(uses_sccache(&env(&[("CARGO_HOME", &home)])));
}

#[test]
fn without_cargo_home_the_config_is_read_from_dot_cargo_under_home() {
    let dir = tempfile::tempdir().expect("temp dir");
    let cargo = dir.path().join(".cargo");
    std::fs::create_dir(&cargo).expect("dot cargo");
    std::fs::write(
        cargo.join("config.toml"),
        "[build]\nrustc-wrapper = \"sccache\"\n",
    )
    .expect("write config");
    let home = dir.path().to_string_lossy().into_owned();
    assert!(uses_sccache(&env(&[("HOME", &home)])));
}

#[test]
fn a_missing_or_unparseable_config_is_not_sccache() {
    let (_dir, home) = with_config("config.toml", "this is [not toml");
    assert!(!uses_sccache(&env(&[("CARGO_HOME", &home)])));
    assert!(!uses_sccache(&env(&[(
        "CARGO_HOME",
        "/nonexistent-cargo-home"
    )])));
}
