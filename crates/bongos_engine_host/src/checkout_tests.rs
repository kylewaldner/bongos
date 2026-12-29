use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::Result;
use bongos_project_repo::{
    AuthoritySystem, EngineEnvironment, HandoffSide, LandingRoute, LocalAuthority, Location,
    Missing, RefreshReport, RepositoryLocations, SharedLocks, SharedWrites, StateApplyHooks,
};
use bongos_project_repo_model::authority::{AuthorityRecord, EngineId, Provenance};
use futures::FutureExt as _;
use futures::future::BoxFuture;
use gpui::{BackgroundExecutor, Task, TestAppContext};
use parking_lot::Mutex;
use tempfile::TempDir;

use crate::checkout::{
    CHECKOUT_CACHES_DIR, CheckoutReader, CheckoutRequest, NEEDS_LOCATION_RECORD,
    NOT_READY_EXIT_CODE, RUNNER_LABEL_VARIABLE, RemoteProbe, check_readiness, checkout_cache_dir,
    environment_from, parse_project_file, prepare_checkout, ready_then,
};
use crate::open_host_writer;

const GITHUB_PROJECT: &str = r#"
id = "p-1"
title = "Invoicing"

[authority]
system = "github"
handoff = 1
remote = "origin"
"#;

const LOCAL_PROJECT: &str = r#"
id = "p-1"
title = "Invoicing"
"#;

/// A checkout whose `main` holds `text` as its project file.
struct FakeReader(&'static str);

impl CheckoutReader for FakeReader {
    fn main_project_file(&self, _checkout: &Path) -> BoxFuture<'static, Result<String>> {
        futures::future::ready(Ok(self.0.to_string())).boxed()
    }
}

/// A remote that answers `answer`, and remembers each remote it was asked about.
struct FakeProbe {
    answer: Result<(), String>,
    asked: Mutex<Vec<String>>,
}

impl FakeProbe {
    fn reachable() -> Self {
        Self {
            answer: Ok(()),
            asked: Mutex::new(Vec::new()),
        }
    }

    fn unreachable() -> Self {
        Self {
            answer: Err("the remote could not be reached".to_string()),
            asked: Mutex::new(Vec::new()),
        }
    }
}

impl RemoteProbe for FakeProbe {
    fn reach(&self, _checkout: &Path, remote: &str) -> BoxFuture<'static, Result<(), String>> {
        self.asked.lock().push(remote.to_string());
        futures::future::ready(self.answer.clone()).boxed()
    }
}

/// A fresh runner: an empty state directory and a checkout, each in its own temporary folder.
struct Runner {
    _root: TempDir,
    state_dir: PathBuf,
    checkout: PathBuf,
}

impl Runner {
    fn new() -> Self {
        let root = TempDir::new().unwrap();
        let state_dir = root.path().join("state");
        let checkout = root.path().join("checkout");
        std::fs::create_dir_all(&checkout).unwrap();
        Self {
            state_dir,
            checkout: std::fs::canonicalize(&checkout).unwrap(),
            _root: root,
        }
    }

    fn request(&self) -> CheckoutRequest {
        CheckoutRequest {
            checkout: self.checkout.clone(),
            state_dir: self.state_dir.clone(),
        }
    }
}

#[gpui::test]
async fn a_github_checkout_on_an_empty_runner_starts_and_makes_its_cache(_cx: &mut TestAppContext) {
    let runner = Runner::new();
    assert!(!runner.state_dir.exists());
    let probe = FakeProbe::reachable();

    let prepared = prepare_checkout(&runner.request(), &FakeReader(GITHUB_PROJECT), &probe)
        .await
        .unwrap();

    let cache = checkout_cache_dir(&runner.state_dir, &runner.checkout);
    assert!(cache.starts_with(runner.state_dir.join(CHECKOUT_CACHES_DIR)));
    assert_eq!(prepared.cache_dir.as_ref(), Some(&cache));
    assert_eq!(prepared.project_id, "p-1");
    assert_eq!(prepared.authority.system, "github");
    assert_eq!(prepared.location.repository, runner.checkout);
    assert!(prepared.location.state.starts_with(&cache));
    for dir in [
        &cache,
        &prepared.location.state,
        &prepared.location.working_copies,
        &prepared.location.files,
    ] {
        assert!(dir.is_dir(), "{} was not made", dir.display());
    }
    assert_eq!(*probe.asked.lock(), vec!["origin".to_string()]);
    // The engine opens its project from the cache's own record, not a per-machine one.
    assert!(prepared.record.starts_with(&cache));
    let record = RepositoryLocations::load(&prepared.record).unwrap();
    assert_eq!(record.locations(), std::slice::from_ref(&prepared.location));
    assert!(!runner.request().machine_record().exists());

    // A second start finds the same cache and the same one-location record.
    let again = prepare_checkout(&runner.request(), &FakeReader(GITHUB_PROJECT), &probe)
        .await
        .unwrap();
    assert_eq!(again, prepared);
    let record = RepositoryLocations::load(&again.record).unwrap();
    assert_eq!(record.locations().len(), 1);
}

#[gpui::test]
async fn a_local_checkout_without_a_location_record_is_refused(_cx: &mut TestAppContext) {
    let runner = Runner::new();
    let probe = FakeProbe::reachable();

    let exit = prepare_checkout(&runner.request(), &FakeReader(LOCAL_PROJECT), &probe)
        .await
        .unwrap_err();

    assert_eq!(exit.code, NOT_READY_EXIT_CODE);
    assert_eq!(exit.lines.len(), 1);
    assert!(exit.lines[0].contains(NEEDS_LOCATION_RECORD), "{exit:?}");
    assert!(
        exit.lines[0].starts_with("cannot run project p-1 under local authority: "),
        "{exit:?}"
    );
    assert!(probe.asked.lock().is_empty());
    assert!(!runner.state_dir.join(CHECKOUT_CACHES_DIR).exists());
}

#[gpui::test]
async fn a_local_checkout_with_a_location_record_opens_the_recorded_location(
    _cx: &mut TestAppContext,
) {
    let runner = Runner::new();
    let recorded = Location {
        id: "p-1".to_string(),
        folder: runner.checkout.clone(),
        repository: runner.checkout.clone(),
        working_copies: runner.state_dir.join("wc"),
        state: runner.state_dir.join("st"),
        files: runner.state_dir.join("files"),
        remote: None,
        converted_from: None,
    };
    let machine = runner.request().machine_record();
    RepositoryLocations::load(&machine)
        .unwrap()
        .record(recorded.clone())
        .unwrap();

    let prepared = prepare_checkout(
        &runner.request(),
        &FakeReader(LOCAL_PROJECT),
        &FakeProbe::reachable(),
    )
    .await
    .unwrap();

    assert_eq!(prepared.location, recorded);
    assert_eq!(prepared.record, machine);
    assert_eq!(prepared.cache_dir, None);
}

#[gpui::test]
async fn an_unreachable_remote_at_start_is_a_not_ready_exit(_cx: &mut TestAppContext) {
    let runner = Runner::new();

    let exit = prepare_checkout(
        &runner.request(),
        &FakeReader(GITHUB_PROJECT),
        &FakeProbe::unreachable(),
    )
    .await
    .unwrap_err();

    assert_eq!(exit.code, NOT_READY_EXIT_CODE);
    assert_eq!(exit.lines.len(), 1);
    assert!(exit.lines[0].contains("remote unreachable"), "{exit:?}");
    assert!(exit.lines[0].contains("`origin`"), "{exit:?}");
    assert!(!runner.state_dir.join(CHECKOUT_CACHES_DIR).exists());
}

#[gpui::test]
async fn a_checkout_that_cannot_be_read_is_a_plain_failure(_cx: &mut TestAppContext) {
    let runner = Runner::new();

    let exit = prepare_checkout(
        &runner.request(),
        &FakeReader("title = \"no id\""),
        &FakeProbe::reachable(),
    )
    .await
    .unwrap_err();

    assert_ne!(exit.code, NOT_READY_EXIT_CODE);
    assert!(exit.lines[0].contains("names no project id"), "{exit:?}");
}

#[test]
fn the_authority_comes_only_from_the_project_file() {
    let (id, authority) = parse_project_file(GITHUB_PROJECT).unwrap();
    assert_eq!(id, "p-1");
    assert_eq!(authority.system, "github");
    assert_eq!(authority.remote.as_deref(), Some("origin"));
    let (_, local) = parse_project_file(LOCAL_PROJECT).unwrap();
    assert_eq!(local, AuthorityRecord::default());
}

/// A `github` system that lacks `missing`; the rest is the local system's.
/// With `hang`, its readiness never answers.
struct Lacking {
    local: LocalAuthority,
    missing: Vec<Missing>,
    hang: Option<BackgroundExecutor>,
}

impl Lacking {
    fn new(missing: Vec<Missing>) -> Arc<dyn AuthoritySystem> {
        Self::build(missing, None)
    }

    fn hanging(executor: BackgroundExecutor) -> Arc<dyn AuthoritySystem> {
        Self::build(Vec::new(), Some(executor))
    }

    fn build(missing: Vec<Missing>, hang: Option<BackgroundExecutor>) -> Arc<dyn AuthoritySystem> {
        let record = AuthorityRecord {
            system: "github".to_string(),
            remote: Some("origin".to_string()),
            ..AuthorityRecord::default()
        };
        Arc::new(Self {
            local: LocalAuthority::new(EngineId::new("engine-a").unwrap(), record),
            missing,
            hang,
        })
    }
}

impl AuthoritySystem for Lacking {
    fn engine_id(&self) -> &EngineId {
        self.local.engine_id()
    }

    fn record(&self) -> &AuthorityRecord {
        self.local.record()
    }

    fn sentence(&self) -> String {
        "kept on a remote".to_string()
    }

    fn shared(&self) -> SharedWrites {
        self.local.shared()
    }

    fn landing(&self) -> LandingRoute {
        self.local.landing()
    }

    fn locks(&self) -> Option<Arc<dyn SharedLocks>> {
        None
    }

    fn provenance(&self, namespace: &str) -> Provenance {
        self.local.provenance(namespace)
    }

    fn approvals_here(&self) -> bool {
        false
    }

    fn readiness(&self, _env: &EngineEnvironment) -> Task<Vec<Missing>> {
        match &self.hang {
            Some(executor) => executor.spawn(futures::future::pending()),
            None => Task::ready(self.missing.clone()),
        }
    }

    fn refresh(&self) -> Task<Result<RefreshReport>> {
        self.local.refresh()
    }

    fn handoff(&self) -> Arc<dyn HandoffSide> {
        self.local.handoff()
    }
}

#[gpui::test]
async fn a_missing_credential_is_one_not_ready_line_naming_it(_cx: &mut TestAppContext) {
    let system = Lacking::new(vec![
        Missing {
            what: "no credential can write refs/bongos on remote `origin`".to_string(),
            fix: "give this engine a credential that may push to refs/bongos/".to_string(),
        },
        Missing {
            what: "the only credential is GITHUB_TOKEN".to_string(),
            fix: "give the job a personal-access token".to_string(),
        },
    ]);

    let exit = check_readiness("p-1", system, &EngineEnvironment::default())
        .await
        .unwrap_err();

    assert_eq!(exit.code, NOT_READY_EXIT_CODE);
    assert_eq!(exit.lines.len(), 2);
    assert!(
        exit.lines[0].starts_with(
            "cannot run project p-1 under github authority: no credential can write \
             refs/bongos on remote `origin`"
        ),
        "{exit:?}"
    );
    assert!(exit.lines[1].contains("GITHUB_TOKEN"), "{exit:?}");
}

#[gpui::test]
async fn a_system_that_lacks_nothing_lets_the_engine_start(_cx: &mut TestAppContext) {
    let system = Lacking::new(Vec::new());
    check_readiness("p-1", system, &EngineEnvironment::default())
        .await
        .unwrap();
}

#[gpui::test]
async fn an_engine_that_lacks_something_never_serves(_cx: &mut TestAppContext) {
    let system = Lacking::new(vec![Missing {
        what: "no credential".to_string(),
        fix: "give one".to_string(),
    }]);
    let mut served = 0;

    let exit = ready_then(
        "p-1",
        system,
        &EngineEnvironment::default(),
        futures::future::pending(),
        || served += 1,
    )
    .await
    .unwrap_err();

    assert_eq!(served, 0);
    assert_eq!(exit.code, NOT_READY_EXIT_CODE);
    assert_eq!(exit.lines.len(), 1);
}

#[gpui::test]
async fn an_engine_that_lacks_nothing_serves_exactly_once(_cx: &mut TestAppContext) {
    let mut served = 0;

    ready_then(
        "p-1",
        Lacking::new(Vec::new()),
        &EngineEnvironment::default(),
        futures::future::pending(),
        || served += 1,
    )
    .await
    .unwrap();

    assert_eq!(served, 1);
}

#[gpui::test]
async fn readiness_that_never_answers_is_a_not_ready_exit_without_serving(cx: &mut TestAppContext) {
    let mut served = 0;

    let exit = ready_then(
        "p-1",
        Lacking::hanging(cx.executor()),
        &EngineEnvironment::default(),
        futures::future::ready(()),
        || served += 1,
    )
    .await
    .unwrap_err();

    assert_eq!(served, 0);
    assert_eq!(exit.code, NOT_READY_EXIT_CODE);
    assert_eq!(exit.lines.len(), 1);
    assert!(
        exit.lines[0].starts_with("cannot run project p-1 under github authority: "),
        "{exit:?}"
    );
    assert!(exit.lines[0].contains("did not say what"), "{exit:?}");
}

#[gpui::test]
async fn a_local_record_of_another_repository_is_refused(_cx: &mut TestAppContext) {
    let runner = Runner::new();
    let elsewhere = runner.state_dir.join("elsewhere");
    std::fs::create_dir_all(&elsewhere).unwrap();
    let recorded = Location {
        id: "p-1".to_string(),
        folder: elsewhere.clone(),
        repository: elsewhere.clone(),
        working_copies: runner.state_dir.join("wc"),
        state: runner.state_dir.join("st"),
        files: runner.state_dir.join("files"),
        remote: None,
        converted_from: None,
    };
    RepositoryLocations::load(&runner.request().machine_record())
        .unwrap()
        .record(recorded)
        .unwrap();

    let exit = prepare_checkout(
        &runner.request(),
        &FakeReader(LOCAL_PROJECT),
        &FakeProbe::reachable(),
    )
    .await
    .unwrap_err();

    assert_eq!(exit.code, NOT_READY_EXIT_CODE);
    assert_eq!(exit.lines.len(), 1);
    assert!(
        exit.lines[0].starts_with("cannot run project p-1 under local authority: "),
        "{exit:?}"
    );
    assert!(exit.lines[0].contains("not at the checkout"), "{exit:?}");
}

#[gpui::test]
async fn a_second_engine_on_the_same_checkout_is_refused_by_the_host_lock(
    _cx: &mut TestAppContext,
) {
    let runner = Runner::new();
    let probe = FakeProbe::reachable();
    let first = prepare_checkout(&runner.request(), &FakeReader(GITHUB_PROJECT), &probe)
        .await
        .unwrap();
    let second = prepare_checkout(&runner.request(), &FakeReader(GITHUB_PROJECT), &probe)
        .await
        .unwrap();
    assert_eq!(first.location, second.location);

    let hooks = StateApplyHooks::new();
    let held = open_host_writer(&first.location, &hooks).unwrap();
    let refused = open_host_writer(&second.location, &hooks)
        .err()
        .expect("the second engine is refused while the first holds the lock");
    assert!(refused.contains("already running"), "{refused}");

    drop(held);
    open_host_writer(&second.location, &hooks).unwrap();
}

#[test]
fn the_environment_carries_the_runner_label_and_only_the_names_of_variables() {
    let environment = environment_from([
        ("PATH".to_string(), "/usr/bin".to_string()),
        (RUNNER_LABEL_VARIABLE.to_string(), " mac ".to_string()),
    ]);
    assert_eq!(environment.runner_label.as_deref(), Some("mac"));
    assert_eq!(
        environment.variables,
        ["PATH".to_string(), RUNNER_LABEL_VARIABLE.to_string()]
    );
    let unlabeled = environment_from([(RUNNER_LABEL_VARIABLE.to_string(), "  ".to_string())]);
    assert_eq!(unlabeled.runner_label, None);
}

#[test]
fn the_cache_directory_is_the_one_the_command_line_names() {
    let state = Path::new("/state");
    let checkout = Path::new("/code/app");

    assert_eq!(
        checkout_cache_dir(state, checkout),
        bongos_core::paths::checkout_cache_dir(state, checkout)
    );
    assert_eq!(
        crate::project_hex("/code/app"),
        bongos_core::paths::project_hex("/code/app")
    );
}

/// A checkout whose `main` holds these profile folders.
struct ProfilesReader(Vec<(String, String)>);

impl CheckoutReader for ProfilesReader {
    fn main_project_file(&self, _checkout: &Path) -> BoxFuture<'static, Result<String>> {
        futures::future::ready(Ok(LOCAL_PROJECT.to_string())).boxed()
    }

    fn main_profile_files(
        &self,
        _checkout: &Path,
    ) -> BoxFuture<'static, Result<Vec<(String, String)>>> {
        futures::future::ready(Ok(self.0.clone())).boxed()
    }
}

fn profile_text(labels: &str, extra: &str) -> String {
    format!("schema = 1\nname = \"P\"\n[runner]\nlabels = [{labels}]\n{extra}\n")
}

fn runner_profile_of(
    label: &str,
    profiles: &[(&str, String)],
) -> Result<crate::checkout::RunnerProfile, crate::checkout::CheckoutExit> {
    let reader = ProfilesReader(
        profiles
            .iter()
            .map(|(name, text)| (name.to_string(), text.clone()))
            .collect(),
    );
    futures::executor::block_on(crate::checkout::read_runner_profile(
        label,
        Path::new("/checkout"),
        &reader,
    ))
}

#[test]
fn the_one_profile_listing_the_label_is_selected_with_its_settings_table() {
    let selected = runner_profile_of(
        "mac",
        &[
            ("linux", profile_text("\"linux-x64\"", "")),
            (
                "mac",
                profile_text("\"mac\"", "[runner.settings.lanes]\ncount = 2"),
            ),
        ],
    )
    .unwrap();
    assert_eq!(selected.name, "mac");
    assert_eq!(selected.settings_json, r#"{"lanes":{"count":2}}"#);
}

#[test]
fn no_matching_profile_exits_3() {
    let exit =
        runner_profile_of("mac", &[("linux", profile_text("\"linux-x64\"", ""))]).unwrap_err();
    assert_eq!(exit.code, NOT_READY_EXIT_CODE);
    assert!(exit.lines[0].contains("`mac`"), "{exit:?}");
    let none = runner_profile_of("mac", &[]).unwrap_err();
    assert_eq!(none.code, NOT_READY_EXIT_CODE);
}

#[test]
fn two_matching_profiles_exit_3_naming_both() {
    let exit = runner_profile_of(
        "mac",
        &[
            ("a", profile_text("\"mac\"", "")),
            ("b", profile_text("\"mac\", \"x\"", "")),
            ("c", profile_text("\"other\"", "")),
        ],
    )
    .unwrap_err();
    assert_eq!(exit.code, NOT_READY_EXIT_CODE);
    assert!(
        exit.lines[0].contains("`a`") && exit.lines[0].contains("`b`"),
        "{exit:?}"
    );
    assert!(!exit.lines[0].contains("`c`"));
}

#[test]
fn a_selected_profile_with_a_section_a_runner_may_not_set_fails_naming_it() {
    let exit = runner_profile_of(
        "mac",
        &[(
            "a",
            profile_text("\"mac\"", "[runner.settings.theme]\nx = 1"),
        )],
    )
    .unwrap_err();
    assert_eq!(exit.code, crate::checkout::FAILED_EXIT_CODE);
    assert!(exit.lines[0].contains("`theme`"), "{exit:?}");
}
