use bongos_core::time::FakeClock;
use bongos_forge::{CallOptions, FakeForge, Forge, ForgeError, RepoInfo, RepoRef};

use crate::retry::{BACKOFF, RetryingForge};

fn info() -> RepoInfo {
    RepoInfo {
        default_branch: "main".into(),
        visibility: "public".into(),
        private: false,
        allow_merge_commit: true,
        allow_squash_merge: true,
        allow_rebase_merge: true,
    }
}

fn slug() -> RepoRef {
    RepoRef::parse("owner/app").unwrap()
}

fn repo_view_calls(forge: &FakeForge) -> usize {
    forge
        .calls()
        .iter()
        .filter(|call| call.method == "repo_view")
        .count()
}

#[test]
fn a_transient_error_is_tried_attempts_times_then_returned() {
    let forge = FakeForge::new();
    forge.default_repo_view(Err(ForgeError::Offline));
    let clock = FakeClock::new();
    let retrying = RetryingForge::new(forge.as_ref(), &clock, 4, 0);
    let result = retrying.repo_view(&CallOptions::default(), &slug());
    assert_eq!(result, Err(ForgeError::Offline));
    assert_eq!(repo_view_calls(&forge), 4);
    assert_eq!(clock.sleeps(), [BACKOFF, BACKOFF * 2, BACKOFF * 3]);
}

#[test]
fn a_transient_error_that_recovers_gives_the_answer() {
    let forge = FakeForge::new();
    forge.push_repo_view(Err(ForgeError::RateLimited { resets_at: None }));
    forge.push_repo_view(Err(ForgeError::Offline));
    forge.push_repo_view(Ok(info()));
    let clock = FakeClock::new();
    let retrying = RetryingForge::new(forge.as_ref(), &clock, 3, 0);
    let result = retrying.repo_view(&CallOptions::default(), &slug());
    assert_eq!(result, Ok(info()));
    assert_eq!(repo_view_calls(&forge), 3);
}

#[test]
fn a_final_error_is_not_retried() {
    for error in [
        ForgeError::Forbidden,
        ForgeError::Denied,
        ForgeError::NotFound,
        ForgeError::Unsupported,
        ForgeError::Other("boom".into()),
    ] {
        let forge = FakeForge::new();
        forge.default_repo_view(Err(error.clone()));
        let clock = FakeClock::new();
        let retrying = RetryingForge::new(forge.as_ref(), &clock, 5, 30);
        let result = retrying.repo_view(&CallOptions::default(), &slug());
        assert_eq!(result, Err(error.clone()), "{error:?}");
        assert_eq!(repo_view_calls(&forge), 1, "{error:?}");
        assert!(clock.sleeps().is_empty());
    }
}

#[test]
fn the_timeout_bounds_the_pauses() {
    let forge = FakeForge::new();
    forge.default_repo_view(Err(ForgeError::Offline));
    let clock = FakeClock::new();
    // Pauses of 1 s and 2 s fit in 3 s; the next one of 3 s does not.
    let retrying = RetryingForge::new(forge.as_ref(), &clock, 10, 3);
    let result = retrying.repo_view(&CallOptions::default(), &slug());
    assert_eq!(result, Err(ForgeError::Offline));
    assert_eq!(repo_view_calls(&forge), 3);
    assert_eq!(clock.sleeps(), [BACKOFF, BACKOFF * 2]);
}

#[test]
fn a_write_is_never_repeated() {
    let forge = FakeForge::new();
    forge.default_workflow_enable(Err(ForgeError::Offline));
    let clock = FakeClock::new();
    let retrying = RetryingForge::new(forge.as_ref(), &clock, 5, 0);
    let result = retrying.workflow_enable(&CallOptions::default(), &slug(), "lane.yml");
    assert_eq!(result, Err(ForgeError::Offline));
    assert_eq!(forge.calls().len(), 1);
}

#[test]
fn a_read_that_failed_with_a_classified_5xx_is_retried() {
    let error = bongos_forge::classify(Some(1), "HTTP 502: Bad Gateway");
    let forge = FakeForge::new();
    forge.push_repo_view(Err(error));
    forge.push_repo_view(Ok(info()));
    let clock = FakeClock::new();
    let retrying = RetryingForge::new(forge.as_ref(), &clock, 3, 0);
    let result = retrying.repo_view(&CallOptions::default(), &slug());
    assert_eq!(result, Ok(info()));
    assert_eq!(repo_view_calls(&forge), 2);
    assert_eq!(clock.sleeps(), [BACKOFF]);
}

#[test]
fn a_write_that_failed_with_a_classified_5xx_is_not_repeated() {
    let error = bongos_forge::classify(Some(1), "HTTP 503: Service Unavailable");
    let forge = FakeForge::new();
    forge.default_workflow_enable(Err(error.clone()));
    let clock = FakeClock::new();
    let retrying = RetryingForge::new(forge.as_ref(), &clock, 5, 0);
    let result = retrying.workflow_enable(&CallOptions::default(), &slug(), "lane.yml");
    assert_eq!(result, Err(error));
    assert_eq!(forge.calls().len(), 1);
    assert!(clock.sleeps().is_empty());
}

#[test]
fn list_dir_is_forwarded_and_a_none_answer_is_not_retried() {
    let forge = FakeForge::new();
    forge.push_list_dir(Ok(None));
    forge.push_list_dir(Ok(Some(vec!["a/x".into()])));
    let clock = FakeClock::new();
    let retrying = RetryingForge::new(forge.as_ref(), &clock, 4, 0);
    let opts = CallOptions::default();
    assert_eq!(retrying.list_dir(&opts, &slug(), "a"), Ok(None));
    assert_eq!(
        retrying.list_dir(&opts, &slug(), "a"),
        Ok(Some(vec!["a/x".into()]))
    );
    assert!(clock.sleeps().is_empty());
    let calls = forge.calls();
    assert_eq!(calls.len(), 2);
    assert_eq!(calls[0].args, ["owner/app", "a"]);
}

#[test]
fn list_dir_retries_only_a_transient_error() {
    let forge = FakeForge::new();
    forge.push_list_dir(Err(ForgeError::Offline));
    forge.push_list_dir(Ok(Some(Vec::new())));
    forge.push_list_dir(Err(ForgeError::Other("x".into())));
    forge.push_list_dir(Ok(None));
    let clock = FakeClock::new();
    let retrying = RetryingForge::new(forge.as_ref(), &clock, 4, 0);
    let opts = CallOptions::default();
    assert_eq!(retrying.list_dir(&opts, &slug(), "a"), Ok(Some(Vec::new())));
    assert_eq!(
        retrying.list_dir(&opts, &slug(), "a"),
        Err(ForgeError::Other("x".into()))
    );
    assert_eq!(forge.calls().len(), 3);
}
