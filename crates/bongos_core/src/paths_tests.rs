use std::path::{Path, PathBuf};

use crate::paths::{BongosDirs, CHECKOUT_CACHES_DIR, checkout_cache_dir, expand_home, project_hex};

#[test]
fn project_hex_is_the_first_twelve_digits_of_the_sha256() {
    // SHA-256 of the empty string and of "abc".
    assert_eq!(project_hex(""), "e3b0c44298fc");
    assert_eq!(project_hex("abc"), "ba7816bf8f01");
}

#[test]
fn checkout_cache_dir_is_named_by_the_checkout_path() {
    let state = Path::new("/state");
    let checkout = Path::new("/work/checkout");
    let dir = checkout_cache_dir(state, checkout);
    assert_eq!(
        dir,
        state
            .join(CHECKOUT_CACHES_DIR)
            .join(project_hex("/work/checkout"))
    );
    assert_ne!(dir, checkout_cache_dir(state, Path::new("/work/other")));
}

#[test]
fn expand_home_replaces_a_leading_tilde() {
    let home = Path::new("/home/someone");
    assert_eq!(expand_home("~", home), home);
    assert_eq!(expand_home("~/", home), home.join(""));
    assert_eq!(expand_home("~/src/app", home), home.join("src/app"));
}

#[test]
fn expand_home_leaves_other_paths_as_written() {
    let home = Path::new("/home/someone");
    for text in [
        "/abs/path",
        "relative/path",
        "~other/dir",
        "a/~/b",
        " ~",
        "",
    ] {
        assert_eq!(expand_home(text, home), PathBuf::from(text), "{text:?}");
    }
}

#[test]
fn bongos_dirs_match_the_free_functions() {
    for (data, checkout) in [
        ("/data", "/work/app"),
        ("/home/someone/.local/share/bongos", "/work/other app"),
        ("relative", ""),
    ] {
        let dirs = BongosDirs::new(data);
        assert_eq!(dirs.data_dir(), Path::new(data));
        assert_eq!(
            dirs.engine_checkouts_dir(),
            Path::new(data).join(CHECKOUT_CACHES_DIR)
        );
        assert_eq!(
            dirs.checkout_cache_dir(Path::new(checkout)),
            checkout_cache_dir(Path::new(data), Path::new(checkout))
        );
    }
}
