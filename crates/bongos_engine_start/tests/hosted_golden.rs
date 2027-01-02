//! Golden answers of the hosted `github` host command, run as a writer process runs it: the
//! crates' `init`s over the default settings, a project repository in a temporary directory whose
//! authority writes on a shared state held in memory, and a fake `gh` first on `PATH` that answers
//! the provider calls with fixed JSON and fails loudly on any call it does not know.
//!
//! Each golden holds the command's answer with the wall-clock stamps and the temporary paths
//! replaced, the provider calls in order and the shared-state writes. `BONGOS_UPDATE_GOLDEN=1`
//! rewrites the files under `test-fixtures/hosted-golden/`.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::Result;
use bongos_engine_host::EngineAccess;
use bongos_project_repo::test_support::FakeAuthority;
use bongos_project_repo::{
    CommitId, Fresh, Git, Identity, LedgerAppend, LoadedProject, LocalAuthority, Location,
    MAIN_BRANCH, ProjectRepo, RecordWrite, SharedState, StateApplyHooks, StateError, StateHandle,
    StateStore, Swapped, TreeRef, Versioned, load_definition_tree,
};
use bongos_project_repo_model::authority::{EngineId, RecordKey, RecordKind};
use bongos_work::project_repos::OpenProjectRepos;
use gpui::{Task, TestAppContext, UpdateGlobal as _};
use serde_json::{Value, json};
use settings::SettingsStore;
use tempfile::TempDir;

/// Set to `1` to rewrite the golden files from this run.
const UPDATE_VARIABLE: &str = "BONGOS_UPDATE_GOLDEN";

/// The repository the workflows run in, as a workflow run names it.
const WORKFLOW_REPOSITORY: &str = "owner/repo";

/// The engine a dispatcher pass runs as.
const DISPATCHER: &str = "hosted-dispatcher";

const PROJECT: &str = r#"schema = 1
id = "project-1"
title = "Invoicing"
repositories = ["app"]
[authority]
system = "github"
handoff = 1
[release]
version = "0.4.7"
[code_repository.app]
url = "https://example.com/owner/app.git"
token = "APP_TOKEN"
"#;

const HOSTED: &str = r#"schema = 1
release_source = "https://example.com/owner/repo/releases"
trigger_kind = "implement"
[switches]
dispatch = true
[caps]
kind = { implement = 4 }
[tokens]
project = "PROJECT_TOKEN"
project_repository = "PROJECT_REPOSITORY"
actions = "job"
agent = "AGENT_TOKEN"
"#;

const LANES: &str = r#"schema = 1
[[kind]]
name = "implement"
runner = "ubuntu-24.04"
"#;

const PROFILE: &str = r#"schema = 1
name = "ci"
[runner]
labels = ["ubuntu-24.04"]
[secrets.APP_TOKEN]
from = ["env"]
required = true
"#;

const TOP_GROUP: &str = "schema = 1\nid = \"g1\"\ngoal = \"Invoicing\"\nkind = \"other\"\n\
    created = 2026-01-01T10:00:00Z\n";

const LEAF: &str = "schema = 1\nid = \"l1\"\ngoal = \"Backfill the invoices\"\nkind = \"other\"\n\
    created = 2026-01-01T10:00:00Z\n";

/// The hosted settings file, under `definitions/`.
const HOSTED_PATH: &str = "github/github.toml";

/// The definitions of the fixture project, by path under `definitions/`.
const DEFINITIONS: &[(&str, &str)] = &[
    ("task.toml", TOP_GROUP),
    ("tasks/backfill/task.toml", LEAF),
    ("project.toml", PROJECT),
    (HOSTED_PATH, HOSTED),
    ("lanes/lanes.toml", LANES),
    ("profiles/ci/profile.toml", PROFILE),
];

/// One golden run: the command's payload, the shared state the pass reads, and the pools switch.
struct Case {
    /// The golden file's name, without its extension.
    name: &'static str,
    /// The `github` command's payload.
    payload: Value,
    /// The records the shared state holds before the command.
    records: Vec<(RecordKey, String)>,
    /// The `pools.enabled` setting.
    pools: bool,
    /// Lines added to the end of the hosted settings file (`github/github.toml`).
    hosted: &'static str,
    /// Shell lines the fake `gh` runs before its own answers, to answer or fail more calls.
    gh: &'static str,
}

/// The hosted records of a project set up before: a verify that failed, not stamped with the time
/// the test runs at.
fn hosted_records() -> Vec<(RecordKey, String)> {
    vec![(
        RecordKey::Hosted("verify".to_string()),
        "passed = false\n".to_string(),
    )]
}

/// The lane of the fixture's engine that holds the claim.
const LANE: &str = "implement-1";

/// The fixture's hosted records and a claim of the leaf `l1` by the engine's `implement-1` lane:
/// the lane's record names the task and the task's record names the lane as its active owner.
fn claim_records() -> Vec<(RecordKey, String)> {
    let mut records = hosted_records();
    records.push((
        RecordKey::Lane {
            engine: EngineId::new(DISPATCHER).expect("the dispatcher's engine id"),
            lane: LANE.to_string(),
        },
        "task = \"l1\"\nruns_on = \"ubuntu-24.04\"\n".to_string(),
    ));
    records.push((
        RecordKey::Task("l1".to_string()),
        format!(
            "engine = \"{DISPATCHER}\"\nlane = \"{LANE}\"\nruns_on = \"ubuntu-24.04\"\n\
             state = \"active\"\n"
        ),
    ));
    records
}

/// The Unix time `offset` seconds from now, for a fixture stamp the verb compares or copies.
fn unix_from_now(offset: i64) -> u64 {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .expect("a time after the epoch")
        .as_secs();
    now.saturating_add_signed(offset)
}

/// A pause of the hosted lanes for a usage limit, begun ten and a half minutes ago and ending in
/// an hour and half a minute: the half minutes keep the whole minutes a status shows the same
/// however a run's seconds fall.
fn pause_record() -> (RecordKey, String) {
    (
        RecordKey::Hosted("pause".to_string()),
        format!(
            "until = {}\nreason = \"usage limit reached of task l1\"\nsince = {}\n",
            unix_from_now(3630),
            unix_from_now(-630)
        ),
    )
}

/// Fails the first dispatch of the dispatcher workflow as the provider fails a call for a moment
/// (a server error), and answers any later one; the marker beside the script counts the failure.
const DISPATCH_FAILS_ONCE: &str = r#"if [ "$1" = workflow ] && [ "$2" = run ]; then
  if [ ! -e "$0.failed" ]; then
    : > "$0.failed"
    printf '%s\n' 'HTTP 502: Bad Gateway (https://api.github.com/)' >&2
    exit 1
  fi
  exit 0
fi
"#;

#[gpui::test]
async fn the_status_json_of_a_project_with_hosted_records_is_its_golden(cx: &mut TestAppContext) {
    run_golden(
        cx,
        Case {
            name: "status-json",
            payload: json!({ "verb": "status", "json": true }),
            records: {
                let mut records = claim_records();
                records.push(pause_record());
                records
            },
            pools: true,
            hosted: "",
            gh: "",
        },
    )
    .await;
}

#[gpui::test]
async fn the_give_back_of_a_claim_with_one_failed_forge_call_is_its_golden(
    cx: &mut TestAppContext,
) {
    run_golden(
        cx,
        Case {
            name: "give-back-claim",
            payload: json!({
                "verb": "give-back",
                "kind": "implement",
                "caller": "finish",
                "outcome": "runner-lost",
            }),
            records: claim_records(),
            pools: true,
            hosted: "",
            gh: DISPATCH_FAILS_ONCE,
        },
    )
    .await;
}

#[gpui::test]
async fn the_progress_of_a_lane_with_a_claim_is_its_golden(cx: &mut TestAppContext) {
    run_golden(
        cx,
        Case {
            name: "progress-claim",
            payload: json!({ "verb": "progress", "kind": "implement" }),
            records: claim_records(),
            pools: true,
            hosted: "",
            gh: "",
        },
    )
    .await;
}

#[gpui::test]
async fn the_evidence_write_with_self_healing_on_is_its_golden(cx: &mut TestAppContext) {
    run_golden(
        cx,
        Case {
            name: "evidence-write-healing-on",
            payload: json!({ "verb": "evidence-write", "kind": "implement" }),
            records: claim_records(),
            pools: true,
            hosted: "[self_healing]\nenabled = true\nqueue = \"fixes\"\n",
            gh: "",
        },
    )
    .await;
}

#[gpui::test]
async fn the_clear_pause_of_a_recorded_pause_is_its_golden(cx: &mut TestAppContext) {
    let mut records = hosted_records();
    records.push(pause_record());
    run_golden(
        cx,
        Case {
            name: "clear-pause",
            payload: json!({
                "verb": "clear-pause",
                "actor": { "by": "command_line" },
                "reason": "the limit was raised",
            }),
            records,
            pools: true,
            hosted: "",
            gh: "",
        },
    )
    .await;
}

#[gpui::test]
async fn the_report_only_dispatch_with_pools_on_is_its_golden(cx: &mut TestAppContext) {
    run_golden(
        cx,
        Case {
            name: "dispatch-report-pools-on",
            payload: json!({ "verb": "dispatch", "report": true }),
            records: hosted_records(),
            pools: true,
            hosted: "",
            gh: "",
        },
    )
    .await;
}

#[gpui::test]
async fn the_report_only_dispatch_with_pools_off_is_its_golden(cx: &mut TestAppContext) {
    run_golden(
        cx,
        Case {
            name: "dispatch-report-pools-off",
            payload: json!({ "verb": "dispatch", "report": true }),
            records: hosted_records(),
            pools: false,
            hosted: "",
            gh: "",
        },
    )
    .await;
}

#[gpui::test]
async fn the_report_only_dispatch_of_an_empty_project_is_its_golden(cx: &mut TestAppContext) {
    run_golden(
        cx,
        Case {
            name: "dispatch-report-empty",
            payload: json!({ "verb": "dispatch", "report": true }),
            records: Vec::new(),
            pools: true,
            hosted: "",
            gh: "",
        },
    )
    .await;
}

#[test]
fn the_golden_stamp_normalizer_replaces_wall_clock_stamps_only() {
    assert_eq!(
        normalize_stamps("at 2026-11-07T10:20:30Z and 2026-11-07T10:20:30.123456+02:00."),
        "at <time> and <time>."
    );
    assert_eq!(
        normalize_stamps("since 1767225600 (ms 1767225600123), run 42, id 12345678901234"),
        "since <time> (ms <time>), run 42, id 12345678901234"
    );
    assert_eq!(
        normalize_stamps("version 0.4.7, cap 4, date 2026-11-07"),
        "version 0.4.7, cap 4, date 2026-11-07"
    );
    assert_eq!(normalize_stamps(""), "");
}

/// Replaces the wall-clock stamps of `text` with `<time>`: RFC 3339 times, and unix seconds and
/// milliseconds of this century's first half (ten digits from `1` to `2`, thirteen digits from
/// `1` to `2`), each standing alone. A plain date, a version or a short count stays.
fn normalize_stamps(text: &str) -> String {
    let bytes = text.as_bytes();
    let mut out = String::with_capacity(text.len());
    // The start of the text not copied yet; every cut is at an ASCII digit, a char boundary.
    let mut copied = 0;
    let mut at = 0;
    while at < bytes.len() {
        let starts_word = at == 0 || !bytes[at - 1].is_ascii_alphanumeric();
        if !(starts_word && bytes[at].is_ascii_digit()) {
            at += 1;
            continue;
        }
        let ends_word = |end: usize| end == bytes.len() || !bytes[end].is_ascii_alphanumeric();
        let digits = bytes[at..]
            .iter()
            .take_while(|b| b.is_ascii_digit())
            .count();
        let stamp = match rfc3339_len(&bytes[at..]) {
            Some(len) if ends_word(at + len) => Some(len),
            _ => (matches!(digits, 10 | 13)
                && matches!(bytes[at], b'1' | b'2')
                && ends_word(at + digits))
            .then_some(digits),
        };
        match stamp {
            Some(len) => {
                out.push_str(&text[copied..at]);
                out.push_str("<time>");
                at += len;
                copied = at;
            }
            None => at += digits,
        }
    }
    out.push_str(&text[copied..]);
    out
}

/// The length of the RFC 3339 time `bytes` starts with (`2026-11-07T10:20:30Z`, with a fraction
/// of a second or an offset), `None` when it starts with none.
fn rfc3339_len(bytes: &[u8]) -> Option<usize> {
    // `d` a digit, a byte itself otherwise; `T` the date and time separator.
    const SHAPE: &[u8] = b"dddd-dd-ddTdd:dd:dd";
    if bytes.len() < SHAPE.len() {
        return None;
    }
    for (byte, shape) in bytes.iter().zip(SHAPE) {
        let fits = match shape {
            b'd' => byte.is_ascii_digit(),
            b'T' => matches!(byte, b'T' | b't' | b' '),
            shape => byte == shape,
        };
        if !fits {
            return None;
        }
    }
    let mut len = SHAPE.len();
    if bytes.get(len) == Some(&b'.') {
        let fraction = bytes[len + 1..]
            .iter()
            .take_while(|b| b.is_ascii_digit())
            .count();
        if fraction == 0 {
            return None;
        }
        len += 1 + fraction;
    }
    match bytes.get(len) {
        Some(b'Z' | b'z') => Some(len + 1),
        Some(b'+' | b'-') => {
            let offset = bytes.get(len + 1..len + 6)?;
            let fits = offset[0].is_ascii_digit()
                && offset[1].is_ascii_digit()
                && offset[2] == b':'
                && offset[3].is_ascii_digit()
                && offset[4].is_ascii_digit();
            fits.then_some(len + 6)
        }
        _ => None,
    }
}

/// Runs `case` and compares what it answered with its golden file, or rewrites the file when
/// [`UPDATE_VARIABLE`] is `1`. Shared by every golden: a later verb adds a [`Case`].
// The guard only keeps another test thread of this process out; nothing else on this test's
// thread takes it.
#[allow(clippy::await_holding_lock)]
async fn run_golden(cx: &mut TestAppContext, case: Case) {
    cx.executor().allow_parking();
    let _serial = serial();
    let root = TempDir::new().expect("a temporary directory");
    let machine = Machine::pin(root.path(), case.gh);
    let state = Arc::new(MapState::new(case.records));
    let hosted = format!("{HOSTED}{}", case.hosted);
    let definitions: Vec<(&str, &str)> = DEFINITIONS
        .iter()
        .map(|&(path, text)| match path {
            HOSTED_PATH => (path, hosted.as_str()),
            _ => (path, text),
        })
        .collect();
    let (repo, commit) = project(root.path(), &definitions);
    let record = repo.authority_record().expect("the project's authority");
    assert_eq!(
        record.system, "github",
        "the fixture is a GitHub-authority project"
    );
    repo.use_authority(Arc::new(
        FakeAuthority::new(LocalAuthority::new(
            EngineId::new(DISPATCHER).expect("the dispatcher's engine id"),
            record,
        ))
        .shared(state.clone()),
    ));
    init(cx, case.pools);
    cx.update(|cx| OpenProjectRepos::list_for_test(LoadedProject::new(repo.clone()), cx));
    let access = EngineAccess::Local(repo.clone());
    let answer = cx
        .update(|cx| access.extension("github", case.payload.clone(), cx))
        .await;
    cx.run_until_parked();
    let actual = normalize(
        &render(&case.payload, &answer, &machine.calls(), &state.writes()),
        root.path(),
        &commit,
    );
    compare(case.name, &actual);
}

/// Inits the crates a writer process runs the hosted command with, in order, over the default
/// settings; `pools` is the `pools.enabled` setting.
fn init(cx: &mut TestAppContext, pools: bool) {
    cx.update(|cx| {
        let store = SettingsStore::new(cx, &settings::default_settings());
        cx.set_global(store);
        bongos_project_repo::init(cx);
        bongos_workflow::init(cx);
        bongos_checks::init(cx);
        bongos_lanes::init(cx);
        bongos_pools::init(cx);
        bongos_project_profile::init(cx);
        bongos_unattended::init(cx);
        bongos_supervision::init(cx);
        bongos_supervision::init_writer(false, Arc::new(bongos_core::time::FakeClock::new()), cx);
        bongos_hosted_engine::init(cx);
        if !pools {
            SettingsStore::update_global(cx, |store, cx| {
                store.update_user_settings(cx, |content| {
                    content.pools.get_or_insert_default().enabled = Some(false);
                });
            });
        }
    });
}

/// The golden text of one run: the payload, the answer (or the error), the provider calls in
/// order and the shared-state writes.
fn render(
    payload: &Value,
    answer: &Result<Value>,
    calls: &[String],
    writes: &[Vec<RecordWrite>],
) -> String {
    let mut text = format!("payload: {payload}\n");
    match answer {
        Ok(value) => {
            let mut fields = value.clone();
            if let Some(message) = fields
                .as_object_mut()
                .and_then(|object| object.remove("message"))
            {
                text.push_str("message:\n");
                for line in message.as_str().unwrap_or_default().lines() {
                    text.push_str("  ");
                    text.push_str(line);
                    text.push('\n');
                }
            }
            if fields.as_object().is_some_and(|object| !object.is_empty()) {
                text.push_str(&format!("fields: {fields}\n"));
            }
        }
        Err(error) => text.push_str(&format!("error: {error:#}\n")),
    }
    text.push_str("gh calls:\n");
    for call in calls {
        text.push_str("  ");
        text.push_str(call);
        text.push('\n');
    }
    text.push_str("writes:\n");
    for swap in writes {
        for write in swap {
            text.push_str(&format!(
                "  {:?} expected {:?}: {}\n",
                write.key,
                write.expected,
                write
                    .body
                    .as_deref()
                    .unwrap_or("<deleted>")
                    .replace('\n', "\\n")
            ));
        }
    }
    text
}

/// `text` with the temporary root named `<root>`, the fixture's commit (its id holds the time it
/// was made) `<commit>` and the wall-clock stamps `<time>`.
fn normalize(text: &str, root: &Path, commit: &str) -> String {
    let text = text
        .replace(&root.display().to_string(), "<root>")
        .replace(commit, "<commit>")
        .replace(&commit[..12.min(commit.len())], "<commit>")
        .replace(&commit[..7.min(commit.len())], "<commit>");
    normalize_stamps(&text)
}

/// Compares `actual` with the golden file `name`, or rewrites it.
#[track_caller]
fn compare(name: &str, actual: &str) {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("test-fixtures/hosted-golden")
        .join(format!("{name}.golden"));
    if std::env::var(UPDATE_VARIABLE).as_deref() == Ok("1") {
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("the golden folder");
        std::fs::write(&path, actual).expect("writing the golden file");
        return;
    }
    let expected = std::fs::read_to_string(&path).unwrap_or_else(|error| {
        panic!(
            "{}: {error}; run with {UPDATE_VARIABLE}=1 to write it",
            path.display()
        )
    });
    assert!(
        expected == actual,
        "{name} differs from {} (run with {UPDATE_VARIABLE}=1 to rewrite it):\n--- expected\n{expected}\n--- actual\n{actual}",
        path.display()
    );
}

/// One golden at a time in this process: each points the process environment at its own root.
fn serial() -> MutexGuard<'static, ()> {
    static SERIAL: Mutex<()> = Mutex::new(());
    SERIAL
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The machine a golden runs on: a home and state directory under its root, and the fake `gh`
/// first on `PATH`, which logs each call.
struct Machine {
    log: PathBuf,
}

impl Machine {
    /// Points the environment at `root` and puts the fake `gh` first on `PATH`. The directories
    /// `paths` keeps are read once per process; each test runs in its own process under the
    /// gate's runner, so they are this root's. `gh` is the case's own lines of the fake `gh`.
    fn pin(root: &Path, gh: &str) -> Self {
        let home = root.join("home");
        let bin = root.join("bin");
        for dir in [&home, &bin] {
            std::fs::create_dir_all(dir).expect("a machine directory");
        }
        let log = root.join("gh-calls.log");
        std::fs::write(&log, "").expect("the call log");
        let script = bin.join("gh");
        std::fs::write(&script, fake_gh(&log, gh)).expect("the fake gh");
        {
            use std::os::unix::fs::PermissionsExt as _;
            std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755))
                .expect("the fake gh is executable");
        }
        let path = std::env::join_paths(
            std::iter::once(bin.clone()).chain(
                std::env::var_os("PATH")
                    .map(|path| std::env::split_paths(&path).collect::<Vec<_>>())
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|dir| dir != &bin),
            ),
        )
        .expect("a PATH");
        // SAFETY: the goldens of this process run one at a time (`serial`), and no thread the
        // test did not start reads the environment while it is set.
        unsafe {
            std::env::set_var("PATH", path);
            std::env::set_var("HOME", &home);
            std::env::set_var("XDG_STATE_HOME", home.join(".local/state"));
            std::env::set_var("XDG_DATA_HOME", home.join(".local/share"));
            std::env::set_var("XDG_CONFIG_HOME", home.join(".config"));
            std::env::set_var("XDG_CACHE_HOME", home.join(".cache"));
            std::env::set_var("GIT_CONFIG_GLOBAL", "/dev/null");
            std::env::set_var("GIT_CONFIG_NOSYSTEM", "1");
            std::env::set_var("GITHUB_REPOSITORY", WORKFLOW_REPOSITORY);
            for name in [
                "ACTIONS_API_TOKEN",
                "GITHUB_TOKEN",
                "GH_TOKEN",
                "DEFAULT_BRANCH",
                "FLATPAK_XDG_STATE_HOME",
                "FLATPAK_XDG_DATA_HOME",
                "FLATPAK_XDG_CONFIG_HOME",
                "FLATPAK_XDG_CACHE_HOME",
                "APP_TOKEN",
                "PROJECT_TOKEN",
                "PROJECT_REPOSITORY",
                "AGENT_TOKEN",
                "BONGOS_HOSTED_RUN_ID",
                "BONGOS_HOSTED_RUN_ATTEMPT",
                "BONGOS_HOSTED_RUN_URL",
                "BONGOS_RUNNER_LABEL",
            ] {
                std::env::remove_var(name);
            }
        }
        Self { log }
    }

    /// The provider calls the fake `gh` answered or refused, in order.
    fn calls(&self) -> Vec<String> {
        std::fs::read_to_string(&self.log)
            .expect("the call log")
            .lines()
            .map(str::to_string)
            .collect()
    }
}

/// The fake `gh`: it logs each call to `log`, runs the case's own lines `extra`, answers the calls
/// of a report-only pass over an account with no runs, and fails with a message on any other
/// call, so a new call shows.
fn fake_gh(log: &Path, extra: &str) -> String {
    format!(
        r#"#!/bin/sh
printf '%s\n' "$*" >> '{log}'
{extra}if [ "$1" = api ] && [ "$2" = repos/{WORKFLOW_REPOSITORY} ] && [ $# -eq 2 ]; then
  printf '%s\n' '{{"default_branch":"main","visibility":"private","private":true}}'
  exit 0
fi
if [ "$1" = run ] && [ "$2" = list ] && [ "$3" = --repo ] && [ "$4" = {WORKFLOW_REPOSITORY} ]; then
  printf '%s\n' '[]'
  exit 0
fi
printf 'fake gh: unexpected call: %s\n' "$*" >&2
exit 97
"#,
        log = log.display()
    )
}

/// A shared state held in memory: it answers the records it was given and keeps every write a
/// pass asks for (and wins it), for the golden.
struct MapState {
    records: Mutex<HashMap<RecordKey, Versioned>>,
    swaps: Mutex<Vec<Vec<RecordWrite>>>,
}

impl MapState {
    fn new(records: Vec<(RecordKey, String)>) -> Self {
        Self {
            records: Mutex::new(
                records
                    .into_iter()
                    .map(|(key, body)| {
                        (
                            key,
                            Versioned {
                                version: "v1".to_string(),
                                body,
                            },
                        )
                    })
                    .collect(),
            ),
            swaps: Mutex::new(Vec::new()),
        }
    }

    fn writes(&self) -> Vec<Vec<RecordWrite>> {
        self.swaps.lock().expect("the writes").clone()
    }
}

impl SharedState for MapState {
    fn read_fresh(&self, keys: &[RecordKey]) -> Task<Result<Fresh>> {
        let records = self.records.lock().expect("the records");
        Task::ready(Ok(Fresh {
            records: keys
                .iter()
                .filter_map(|key| Some((key.clone(), records.get(key)?.clone())))
                .collect(),
        }))
    }

    fn swap(&self, writes: Vec<RecordWrite>) -> Task<Result<Swapped, StateError>> {
        self.swaps.lock().expect("the writes").push(writes.clone());
        Task::ready(Ok(Swapped {
            versions: writes
                .into_iter()
                .map(|write| (write.key, write.body.map(|_| "v2".to_string())))
                .collect(),
        }))
    }

    fn append(&self, _append: LedgerAppend) -> Task<Result<(), StateError>> {
        Task::ready(Ok(()))
    }

    fn list(&self, kind: RecordKind) -> Task<Result<Vec<RecordKey>>> {
        let mut keys: Vec<RecordKey> = self
            .records
            .lock()
            .expect("the records")
            .keys()
            .filter(|key| kind.includes(key))
            .cloned()
            .collect();
        keys.sort_by_key(|key| format!("{key:?}"));
        Task::ready(Ok(keys))
    }
}

/// A project repository under `root` whose `definitions/` holds `files`, committed on `main` once,
/// with its state store open for writing and the definitions of that commit its verified ones.
/// Returns the repository and the commit.
fn project(root: &Path, files: &[(&str, &str)]) -> (ProjectRepo, String) {
    let folder = root.join("project");
    let state = folder.join("state");
    std::fs::create_dir_all(&state).expect("the state folder");
    let location = Location {
        id: "project-1".to_string(),
        repository: folder.join("repository"),
        working_copies: folder.join("working-copies"),
        files: folder.join("files"),
        state,
        folder,
        remote: None,
        converted_from: None,
    };
    let definitions = location.repository.join("definitions");
    for (path, text) in files {
        let path = definitions.join(path);
        std::fs::create_dir_all(path.parent().expect("a parent")).expect("a definitions folder");
        std::fs::write(path, text).expect("a definition");
    }
    std::fs::create_dir_all(&location.files).expect("the files folder");
    let git = Git::locate().expect("git is installed").isolated();
    let (commit, tree) = futures::executor::block_on(async {
        git.init_repo(&location.repository, MAIN_BRANCH)
            .await
            .expect("git init");
        git.commit_all(&location.repository, "create", &Identity::default())
            .await
            .expect("the first commit");
        let commit = git
            .run(&location.repository, &["rev-parse", MAIN_BRANCH])
            .await
            .expect("the main commit")
            .trim()
            .to_string();
        let tree = load_definition_tree(
            &git,
            &location.repository,
            &TreeRef::Commit(CommitId(commit.clone())),
        )
        .await
        .expect("the definitions parse");
        (commit, tree)
    });
    let writer = Arc::new(
        StateStore::open_writer_with_hooks(&location, &StateApplyHooks::new())
            .expect("the state writer"),
    );
    // The definitions the writer holds as verified, as an engine that opened the project has.
    writer.set_definitions_at(&commit, Arc::new(tree));
    let repo = ProjectRepo::new(location, git).with_state(StateHandle::Writer(writer));
    (repo, commit)
}
