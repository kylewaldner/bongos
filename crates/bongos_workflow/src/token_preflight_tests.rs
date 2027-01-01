//! Tests of the token start preflight: while `workflows.scoped_tokens` is on, a run naming a token
//! its repository does not declare is refused at its start with one problem per name per node; a
//! declared token (held or not), a repository without a `tokens` table, or the setting off start
//! normally. A child of the lifecycle tests, so it shares their world and scripted runner.

use bongos_workflow_model::FailureReason;
use bongos_workflow_model::record::EndState;
use gpui::{BorrowAppContext as _, TestAppContext};

use super::task_link_tests::{auto_runner, linked};
use super::*;
use crate::token_policy::{FixedTokenGrants, GrantSource, TokenGrants};
use crate::token_policy_tests::app_repository;

/// A workflow whose top-level statement and nodes name tokens `top`, `build` and `check`.
fn named(top: &str, build: &str, check: &str) -> String {
    format!(
        r#"
schema = 1
name = "release"
start = "build"
token = "{top}"

[nodes.build]
kind = "agent"
prompt = "work.md"
token = "{build}"
output = {{ summary = {{ type = "text" }} }}
routes = [{{ to = "check" }}]

[nodes.check]
kind = "agent"
prompt = "work.md"
token = "{check}"
output = {{ summary = {{ type = "text" }} }}
routes = [{{ to = "done" }}]

[ends.done]
kind = "success"
"#
    )
}

/// `app` with its tokens `ship` (merging) and `work` (default), or with none of the table.
fn app(with_tokens: bool) -> crate::token_policy::DeclaredRepository {
    let mut app = app_repository();
    if !with_tokens {
        app.named_tokens.clear();
    }
    app
}

/// Starts `workflow` on a task of repository `app` with the preflight registered, the project
/// declaring `repository`, and `workflows.scoped_tokens` set to `on`. The run, its engine and the world that keeps its directories.
fn start(
    workflow: &str,
    repository: crate::token_policy::DeclaredRepository,
    on: bool,
    cx: &mut TestAppContext,
) -> (String, crate::test_world::Linked, World) {
    let mut world = World::new();
    world.leaf_file().repository = Some("app".to_string());
    write_definition(world.profile(), "release", workflow);
    let linked = linked(&world, auto_runner(), cx);
    cx.update(|cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.workflows.get_or_insert_default().scoped_tokens = Some(on);
            });
        });
        crate::token_preflight::register(&linked.engine, cx);
    });
    linked
        .engine
        .lifecycle()
        .runtime_mut()
        .set_token_grants(Box::new(FixedTokenGrants::new(TokenGrants::Read {
            repositories: vec![repository],
            grants: Vec::new(),
            source: GrantSource::VerifiedProjectFile,
        })));
    let run = linked.start(with_workflow("release"), cx);
    (run, linked, world)
}

#[gpui::test]
fn a_run_naming_undeclared_tokens_is_refused_with_one_problem_per_name_and_node(
    cx: &mut TestAppContext,
) {
    let (run, linked, _world) = start(&named("nope", "deploy", "ship"), app(true), true, cx);

    assert_eq!(linked.status(&run), RunStatus::Cancelled);
    let state = linked.engine.lifecycle().state(&run).unwrap();
    let (end, failure) = state.ended.unwrap();
    let failure = failure.unwrap();
    assert_eq!(end, EndState::Failed);
    assert_eq!(failure.reason, FailureReason::ProfileVerifyFailed);
    assert_eq!(
        failure.detail,
        "token nope of app is not declared (workflow release)\n\
         token deploy of app is not declared (node build, workflow release)"
    );
    assert!(linked.runner.lock().unwrap().started.is_empty());
}

#[gpui::test]
fn declared_tokens_and_a_repository_without_a_tokens_table_start_normally(cx: &mut TestAppContext) {
    // Held or not is for node start: `ship` is declared and no grant holds it.
    let (run, linked, _world) = start(&named("work", "ship", "work"), app(true), true, cx);
    assert_eq!(linked.status(&run), RunStatus::Running);

    let (run, linked, _world) = start(&named("nope", "deploy", "ship"), app(false), true, cx);
    assert_eq!(linked.status(&run), RunStatus::Running);
}

#[gpui::test]
fn nothing_is_refused_while_the_setting_is_off(cx: &mut TestAppContext) {
    let (run, linked, _world) = start(&named("nope", "deploy", "ship"), app(true), false, cx);
    assert_eq!(linked.status(&run), RunStatus::Running);
}
