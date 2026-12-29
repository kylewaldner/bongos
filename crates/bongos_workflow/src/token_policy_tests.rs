//! Tests of the token grant source: it reads what the project's verified `project.toml` declares,
//! afresh at every call, and answers off while `workflows.scoped_tokens` is off.

use std::sync::atomic::Ordering;

use tempfile::TempDir;

use crate::gate_policy_tests::{RUN, set_verified, verified_project};
use crate::token_policy::{GrantSource, TokenGrantSource, TokenGrants, VerifiedTokenGrants};

const PROJECT: &str = r#"schema = 1
title = "P"
repositories = ["app"]

[code_repository.app]
url = "https://h/x.git"

[code_repository.app.tokens.work]
secret = "WORK"
purpose = "push work branches"
default = true

[code_repository.app.tokens.ship]
secret = "SHIP"
purpose = "merge"
merges = true
"#;

const GRANT: &str = r#"
[[token_grants]]
repository = "app"
token = "ship"
workflow = "ship"
layer = "shipped"
hash = "h1"
"#;

#[test]
fn the_verified_source_reads_a_landed_grant_and_sees_it_withdrawn_at_the_next_read() {
    let temp = TempDir::new().unwrap();
    let (projects, writer) = verified_project(temp.path(), &format!("{PROJECT}{GRANT}"));
    let source = VerifiedTokenGrants::new(projects);
    source.enabled().store(true, Ordering::SeqCst);

    let TokenGrants::Read {
        repositories,
        grants,
        source: read_from,
    } = source.grants(RUN)
    else {
        panic!("the landed project.toml is read");
    };
    assert_eq!(read_from, GrantSource::VerifiedProjectFile);
    assert_eq!(repositories.len(), 1);
    assert_eq!(repositories[0].name, "app");
    assert_eq!(repositories[0].tokens().len(), 2);
    assert_eq!(grants.len(), 1);
    assert_eq!(grants[0].token, "ship");
    assert_eq!(grants[0].hash, "h1");

    set_verified(&writer, PROJECT);
    let TokenGrants::Read {
        repositories,
        grants,
        ..
    } = source.grants(RUN)
    else {
        panic!("the project.toml without grants is read");
    };
    assert!(grants.is_empty());
    assert_eq!(repositories.len(), 1);
}

#[test]
fn an_unknown_project_reads_unread() {
    let temp = TempDir::new().unwrap();
    let (projects, _writer) = verified_project(temp.path(), &format!("{PROJECT}{GRANT}"));
    let source = VerifiedTokenGrants::new(projects);
    source.enabled().store(true, Ordering::SeqCst);
    match source.grants("another-run") {
        TokenGrants::Unread(why) => assert!(why.contains("another-run"), "{why}"),
        other => panic!("an unknown project is not read: {other:?}"),
    }
}

#[test]
fn the_setting_off_reads_off_and_on_reads_the_grants() {
    let temp = TempDir::new().unwrap();
    let (projects, _writer) = verified_project(temp.path(), &format!("{PROJECT}{GRANT}"));
    let source = VerifiedTokenGrants::new(projects);
    let enabled = source.enabled();
    assert_eq!(source.grants(RUN), TokenGrants::Off);
    enabled.store(true, Ordering::SeqCst);
    assert!(matches!(source.grants(RUN), TokenGrants::Read { .. }));
    enabled.store(false, Ordering::SeqCst);
    assert_eq!(source.grants(RUN), TokenGrants::Off);
}
