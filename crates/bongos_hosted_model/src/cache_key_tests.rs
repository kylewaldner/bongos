use std::collections::BTreeMap;

use bongos_project_profile_model::format::Cache;

use crate::cache_key::*;

const BLOB_A: &str = "0123456789abcdef0123456789abcdef01234567";
const BLOB_B: &str = "89abcdef0123456789abcdef0123456789abcdef";

fn cache(name: &str) -> Cache {
    Cache {
        name: name.to_string(),
        ..Cache::default()
    }
}

#[test]
fn cache_key_has_the_namespace_and_32_hex_digits() {
    let key = key("ci", "cargo", [("Cargo.lock", BLOB_A)]);
    let hash = key.strip_prefix("bongos.ci.cargo.").unwrap();
    assert_eq!(hash.len(), 32);
    assert!(hash.bytes().all(|b| b.is_ascii_hexdigit()));
    // The hash is over the key lines alone.
    let expected = format!(
        "{:x}",
        <sha2::Sha256 as sha2::Digest>::digest(format!("file Cargo.lock {BLOB_A}").as_bytes())
    );
    assert_eq!(hash, &expected[..32]);
}

#[test]
fn cache_key_one_changed_byte_of_a_blob_changes_the_key() {
    let base = key(
        "ci",
        "cargo",
        [("Cargo.lock", BLOB_A), ("a/b.toml", BLOB_B)],
    );
    let mut changed = BLOB_A.to_string();
    changed.replace_range(39..40, "8");
    let other = key(
        "ci",
        "cargo",
        [("Cargo.lock", changed.as_str()), ("a/b.toml", BLOB_B)],
    );
    assert_ne!(base, other);
    // A file outside the key leaves it as it was.
    let blobs = BTreeMap::from([
        ("Cargo.lock".to_string(), BLOB_A.to_string()),
        ("README.md".to_string(), BLOB_B.to_string()),
    ]);
    let mut declared = cache("cargo");
    declared.key_files = vec!["Cargo.lock".into()];
    let first = cache_key("ci", &declared, &blobs).unwrap();
    let mut more = blobs;
    more.insert("README.md".into(), BLOB_A.into());
    more.insert("other.txt".into(), BLOB_A.into());
    assert_eq!(cache_key("ci", &declared, &more).unwrap(), first);
    assert_eq!(first, key("ci", "cargo", [("Cargo.lock", BLOB_A)]));
}

#[test]
fn cache_key_input_order_does_not_matter() {
    let one = key(
        "ci",
        "cargo",
        [("b", BLOB_A), ("a", BLOB_B), ("c/d", BLOB_A)],
    );
    let two = key(
        "ci",
        "cargo",
        [("c/d", BLOB_A), ("a", BLOB_B), ("b", BLOB_A)],
    );
    assert_eq!(one, two);
    assert_ne!(
        one,
        key("ci", "npm", [("b", BLOB_A), ("a", BLOB_B), ("c/d", BLOB_A)])
    );
}

#[test]
fn cache_key_folders_enter_the_key_and_missing_files_are_errors() {
    let blobs = BTreeMap::from([
        ("crates/a/Cargo.toml".to_string(), BLOB_A.to_string()),
        ("crates/b/Cargo.toml".to_string(), BLOB_B.to_string()),
        ("cratesx/c".to_string(), BLOB_B.to_string()),
    ]);
    let mut declared = cache("cargo");
    declared.key_files_in = vec!["crates".into()];
    assert_eq!(
        cache_key("ci", &declared, &blobs).unwrap(),
        key(
            "ci",
            "cargo",
            [
                ("crates/a/Cargo.toml", BLOB_A),
                ("crates/b/Cargo.toml", BLOB_B)
            ]
        )
    );
    declared.key_files = vec!["Cargo.lock".into()];
    let error = cache_key("ci", &declared, &blobs).unwrap_err();
    assert_eq!(
        error,
        KeyError::MissingFile {
            cache: "cargo".into(),
            file: "Cargo.lock".into()
        }
    );
    assert_eq!(
        error.to_string(),
        "cache `cargo`: key file `Cargo.lock` is missing from the warm repository"
    );
    declared.key_files.clear();
    declared.key_files_in = vec!["tools".into()];
    assert_eq!(
        cache_key("ci", &declared, &blobs).unwrap_err().to_string(),
        "cache `cargo`: key file `tools` is missing from the warm repository"
    );
}

#[test]
fn cache_key_a_root_lock_file_entry_is_hashed_as_that_file() {
    let blobs = BTreeMap::from([
        ("Cargo.lock".to_string(), BLOB_A.to_string()),
        ("Cargo.lockfile".to_string(), BLOB_B.to_string()),
        ("rust-toolchain.toml".to_string(), BLOB_B.to_string()),
        ("src/main.rs".to_string(), BLOB_A.to_string()),
    ]);
    let mut declared = cache("cargo");
    declared.key_files_in = vec!["Cargo.lock".into(), "rust-toolchain.toml".into()];
    assert_eq!(
        cache_key("ci", &declared, &blobs).unwrap(),
        key(
            "ci",
            "cargo",
            [("Cargo.lock", BLOB_A), ("rust-toolchain.toml", BLOB_B)]
        )
    );
}

#[test]
fn cache_key_a_folder_entry_hashes_every_file_under_it() {
    let blobs = BTreeMap::from([
        ("Cargo.lock".to_string(), BLOB_A.to_string()),
        ("locks/a.lock".to_string(), BLOB_A.to_string()),
        ("locks/deep/b.lock".to_string(), BLOB_B.to_string()),
        ("locksmith".to_string(), BLOB_B.to_string()),
    ]);
    let mut declared = cache("cargo");
    declared.key_files_in = vec!["Cargo.lock".into(), "locks/".into()];
    assert_eq!(
        cache_key("ci", &declared, &blobs).unwrap(),
        key(
            "ci",
            "cargo",
            [
                ("Cargo.lock", BLOB_A),
                ("locks/a.lock", BLOB_A),
                ("locks/deep/b.lock", BLOB_B)
            ]
        )
    );
}

#[test]
fn cache_key_a_missing_entry_is_an_error_naming_it() {
    let blobs = BTreeMap::from([("Cargo.lock".to_string(), BLOB_A.to_string())]);
    let mut declared = cache("cargo");
    declared.key_files_in = vec!["Cargo.lock".into(), "Cargo.loc".into()];
    assert_eq!(
        cache_key("ci", &declared, &blobs).unwrap_err(),
        KeyError::MissingFile {
            cache: "cargo".into(),
            file: "Cargo.loc".into()
        }
    );
}

#[test]
fn cache_key_restore_list_defaults_to_the_namespace_and_expands_the_token() {
    let mut declared = cache("cargo");
    assert_eq!(restore_list("ci", &declared), ["bongos.ci.cargo."]);
    declared.restore_prefixes = vec![
        "{cache}".into(),
        "{cache}old-".into(),
        "bongos.ci.x.".into(),
    ];
    assert_eq!(
        restore_list("ci", &declared),
        ["bongos.ci.cargo.", "bongos.ci.cargo.old-", "bongos.ci.x."]
    );
}

#[test]
fn cache_key_parse_round_trips() {
    let made = key("ci-2", "cargo", [("Cargo.lock", BLOB_A)]);
    let (profile, cache, hash) = parse(&made).unwrap();
    assert_eq!((profile, cache), ("ci-2", "cargo"));
    assert_eq!(made, format!("bongos.{profile}.{cache}.{hash}"));
    let long = "a".repeat(64);
    assert!(parse(&format!("bongos.{long}.{long}.{}", "0".repeat(32))).is_some());
}

#[test]
fn cache_key_parse_refuses_old_and_undeclared_shapes() {
    let hash = "0123456789abcdef0123456789abcdef";
    for key in [
        format!("bongos-p-a-x-{hash}"),
        format!("bongos-ci-cargo-{hash}"),
        format!("bongos.ci.{hash}"),
        format!("bongos.ci.cargo.extra.{hash}"),
        format!("bongos.ci.cargo.{}", &hash[..31]),
        format!("bongos.ci.cargo.{hash}0"),
        format!("bongos.ci.cargo.{}", hash.to_uppercase()),
        format!("bongos.CI.cargo.{hash}"),
        format!("bongos.c_i.cargo.{hash}"),
        format!("bongos..cargo.{hash}"),
        format!("bongos.{}.cargo.{hash}", "a".repeat(65)),
        format!("other.ci.cargo.{hash}"),
        format!("bongos.ci.cargo.{}", "g".repeat(32)),
        String::new(),
    ] {
        assert_eq!(parse(&key), None, "{key}");
    }
}

#[test]
fn cache_key_key_set_changes_when_either_key_changes() {
    let cargo = key("ci", "cargo", [("Cargo.lock", BLOB_A)]);
    let npm = key("ci", "npm", [("package-lock.json", BLOB_A)]);
    let set = key_set(&[cargo.clone(), npm.clone()]);
    assert_eq!(set.len(), 12);
    assert!(set.bytes().all(|b| b.is_ascii_hexdigit()));
    assert_eq!(key_set(&[npm.clone(), cargo.clone()]), set);
    let cargo_changed = key("ci", "cargo", [("Cargo.lock", BLOB_B)]);
    let npm_changed = key("ci", "npm", [("package-lock.json", BLOB_B)]);
    assert_ne!(key_set(&[cargo_changed, npm]), set);
    assert_ne!(key_set(&[cargo, npm_changed]), set);
}

#[test]
fn cache_key_github_repo_accepts_the_three_github_forms() {
    for url in [
        "https://github.com/owner/name",
        "https://github.com/owner/name.git",
        "ssh://git@github.com/owner/name",
        "ssh://git@github.com/owner/name.git",
        "git@github.com:owner/name",
        "git@github.com:owner/name.git",
    ] {
        assert_eq!(
            github_repo(url).map(|repo| repo.to_string()).as_deref(),
            Some("owner/name"),
            "{url}"
        );
    }
}

#[test]
fn cache_key_github_repo_rejects_other_hosts_paths_and_segments() {
    for url in [
        "https://gitlab.com/o/n",
        "https://git.example.com/o/n.git",
        "/srv/git/o/n",
        "o/n",
        "https://github.com/o/n/tree/main",
        "https://github.com/o/n/",
        "https://github.com/o",
        "https://github.com/o/.git",
        "https://github.com.evil.com/o/n",
        "git@github.com:o/n/extra",
        "ssh://git@github.com:22/o/n",
        "http://github.com/o/n",
        "",
    ] {
        assert_eq!(github_repo(url), None, "{url}");
    }
}

#[test]
fn cache_key_is_keyed_reads_the_keyed_fields_only() {
    let mut declared = cache("cargo");
    declared.key_files = vec!["Cargo.lock".into()];
    assert!(!is_keyed(&declared));
    declared.keep = Some(2);
    assert!(is_keyed(&declared));
}

#[test]
fn a_key_with_tools_matches_the_key_of_the_same_files_without_them() {
    let files = [("Cargo.lock", BLOB_A)];
    let plain = key("ci", "cargo", files);
    let other_files = key("ci", "cargo", [("Cargo.lock", BLOB_B)]);
    let rustc = [("rustc -V".to_string(), output_sha(b"1.80"))];
    let newer = [("rustc -V".to_string(), output_sha(b"1.81"))];
    let namespace = "bongos.ci.cargo.";
    let tooled = key_with_tools("ci", "cargo", files, &rustc);
    let tooled_newer = key_with_tools("ci", "cargo", files, &newer);
    assert_ne!(tooled, tooled_newer);
    for entry in [&tooled, &tooled_newer, &plain] {
        assert!(
            same_files_any_toolchain(namespace, &plain, entry),
            "{entry}"
        );
    }
    assert!(!same_files_any_toolchain(namespace, &plain, &other_files));
    assert!(!same_files_any_toolchain(
        namespace,
        &plain,
        &key_with_tools("ci", "cargo", [("Cargo.lock", BLOB_B)], &rustc)
    ));
    assert!(!same_files_any_toolchain(
        namespace,
        &plain,
        "bongos.ci.other.t0123456789ab.x"
    ));
}
