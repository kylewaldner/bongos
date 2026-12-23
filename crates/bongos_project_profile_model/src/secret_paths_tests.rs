use crate::format::parse_profile;
use crate::validate::{Rules, validate};

const BASE: &str = "schema = 1\nname = \"x\"\n\
[locations.x]\npath = \"/data/x\"\n\
[secrets.API_TOKEN]\nfrom = [\"env\", \"file:{home}/.config/example/token\"]\n";

fn errors(extra: &str) -> Vec<String> {
    errors_in(&format!("{BASE}\n{extra}\n"))
}

fn errors_in(text: &str) -> Vec<String> {
    let profile = parse_profile("p.toml", text).unwrap_or_else(|problem| panic!("{problem}"));
    validate("p.toml", &profile, &Rules::with_defaults(Vec::new()))
        .into_iter()
        .filter(|problem| !problem.warning)
        .map(|problem| problem.reason)
        .collect()
}

fn cache(paths: &str) -> Vec<String> {
    errors(&format!(
        "[[cache]]\nname = \"a\"\npaths = [{paths}]\nkey_files = [\"Cargo.lock\"]"
    ))
}

fn refused(paths: &str, secret: &str) {
    let found = cache(paths);
    assert_eq!(found.len(), 1, "{paths}: {found:?}");
    let path = paths.trim_matches('"');
    assert_eq!(
        found[0],
        format!(
            "cache `a` path `{path}` reaches the secrets path `{secret}`; a cache is not scrubbed"
        )
    );
}

#[test]
fn credential_folders_and_their_ancestors_are_refused() {
    refused("\"{home}/.ssh\"", "{home}/.ssh");
    refused("\"{home}\"", "{home}/.ssh");
    refused("\"{home}/.cargo\"", "{home}/.cargo/credentials");
    refused("\"{home}/.*\"", "{home}/.ssh");
    refused("\"{home}/.aws/sso/cache\"", "{home}/.aws");
}

#[test]
fn a_secret_file_name_is_refused_anywhere() {
    refused("\"{loc.x}/.env\"", ".env");
    refused("\"{loc.x}/deploy/server.pem\"", "*.pem");
    refused("\"{loc.x}/.env.local/sub\"", ".env.*");
}

#[test]
fn ordinary_caches_are_accepted() {
    assert!(cache("\"{home}/.cargo/registry\", \"{home}/.cache/sccache\"").is_empty());
    assert!(cache("\"{loc.x}/target\", \"!{loc.x}/target/tmp\"").is_empty());
}

#[test]
fn a_secret_paths_entry_is_refused() {
    let found = errors_in(
        "schema = 1\nname = \"x\"\nsecret_paths = [\"{home}/vault\"]\n[[cache]]\nname = \"a\"\npaths = [\"{home}/vault/x\"]\nkey_files = [\"k\"]",
    );
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains("reaches the secrets path `{home}/vault`"));
}

#[test]
fn the_folder_of_a_file_secret_is_refused() {
    refused("\"{home}/.config/example\"", "{home}/.config/example/token");
}

#[test]
fn an_exclude_does_not_rescue_a_refused_path() {
    let found = cache("\"{home}/.ssh\", \"!{home}/.ssh/known_hosts\"");
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains("path `{home}/.ssh`"));
}

#[test]
fn dot_dot_is_resolved_before_judging() {
    refused("\"{home}/.cache/../.ssh\"", "{home}/.ssh");
    assert!(cache("\"{home}/.ssh/../.cache/sccache\"").is_empty());
}

#[test]
fn an_unkeyed_cache_is_told_the_fix() {
    let found = errors("[[cache]]\nname = \"a\"\npaths = [\"{home}/.cargo\"]");
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].ends_with(
        "a cache is not scrubbed; cache `{home}/.cargo/registry` and `{home}/.cargo/git` instead"
    ));
}

fn with_location(location: &str, paths: &str) -> Vec<String> {
    errors_in(&format!(
        "schema = 1\nname = \"x\"\n[locations.h]\npath = \"{location}\"\n\
         [[cache]]\nname = \"a\"\npaths = [{paths}]\nkey_files = [\"k\"]"
    ))
}

#[test]
fn a_credential_folder_is_refused_under_any_home() {
    refused("\"/home/kyle/.ssh\"", "{home}/.ssh");
    refused("\"/root/.aws\"", "{home}/.aws");
    refused("\"/home/kyle/.config/gh/hosts.yml\"", "{home}/.config/gh");
    refused("\"/home/kyle/.SSH\"", "{home}/.ssh");
    refused("\"/home/kyle/.config\"", "{home}/.config/gcloud");
    refused("\"/home/kyle/.config/*\"", "{home}/.config/gcloud");
    refused("\"/home/*/.ssh\"", "{home}/.ssh");
    refused("\"{loc.x}/.ss?\"", "{home}/.ssh");
    let found = with_location("/home/kyle", "\"{loc.h}/.ssh\"");
    assert_eq!(found.len(), 1, "{found:?}");
    assert!(found[0].contains("reaches the secrets path `{home}/.ssh`"));
}

#[test]
fn the_root_and_home_folders_are_refused() {
    refused("\"/\"", "{home}/.ssh");
    refused("\"/home\"", "/home");
    refused("\"/root\"", "/root");
    refused("\"/Users\"", "/Users");
    refused("\"/home/kyle\"", "/home/kyle");
    refused("\"/home/kyle/*\"", "/home/kyle");
    refused("\"/Users/kyle\"", "/Users/kyle");
    assert!(cache("\"/home/x/.cache/sccache\", \"/home/x/.cargo/registry\"").is_empty());
    assert!(with_location("/home/kyle", "\"{loc.h}/.cache/sccache\"").is_empty());
}

#[test]
fn dot_dot_out_of_a_later_token_is_refused() {
    refused("\"{home}/{repo}/../../.ssh\"", "{home}");
    refused("\"{home}/{repo}/..\"", "{home}");
    assert!(cache("\"{home}/.cache/{repo}/target/../sccache\"").is_empty());
}

#[test]
fn a_glob_that_matches_a_secret_file_is_refused() {
    refused("\"{loc.x}/.env*\"", ".env");
    refused("\"{loc.x}/**/.env*\"", ".env");
    refused("\"{loc.x}/.e?v\"", ".env");
    refused("\"{loc.x}/[.]env\"", ".env");
    refused("\"{loc.x}/id_*\"", "id_rsa*");
    refused("\"{loc.x}/*.p[e]m\"", "*.pem");
    refused("\"{loc.x}/*.[!a]12\"", "*.p12");
    assert!(cache("\"{home}/.cache/sccache/*\", \"{loc.x}/target/**\"").is_empty());
    assert!(cache("\"{loc.x}/target/*.rlib\", \"{loc.x}/[a-c]uild\"").is_empty());
}

#[test]
fn secret_names_are_compared_without_case() {
    refused("\"{loc.x}/.ENV\"", ".env");
    refused("\"{loc.x}/deploy/Server.PEM\"", "*.pem");
    refused("\"{loc.x}/ID_RSA\"", "id_rsa*");
}

#[test]
fn a_secret_paths_entry_with_a_bad_token_is_an_error() {
    let found = errors_in(
        "schema = 1\nname = \"x\"\nsecret_paths = [\"{loc.nowhere}/vault\"]\n[[cache]]\nname = \"a\"\npaths = [\"{home}/.cache/x\"]\nkey_files = [\"k\"]",
    );
    assert_eq!(found, vec!["`{loc.nowhere}` names no location".to_string()]);
}
