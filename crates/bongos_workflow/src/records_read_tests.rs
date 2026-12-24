use std::collections::{BTreeMap, VecDeque};
use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Mutex;

use bongos_hosted::documents_view::ProjectDocuments;
use bongos_project_repo_model::records::{LogName, Query, RecordLine};
use chrono::{DateTime, Duration, Utc};
use gpui::{App, Task, TestAppContext};
use serde_json::{Map, json};

use crate::documents_source::HostedDocumentsSource;
use crate::project_writes::RecordsSource;
use crate::records_read::read;

const TOKEN: &str = "tok-2c94e1-records-read-secret";
const SECRET: &str = "HOSTED_PROJECT_TOKEN";

fn now() -> DateTime<Utc> {
    DateTime::from_timestamp(1_800_000_000, 0).expect("a time")
}

fn name(text: &str) -> LogName {
    LogName::parse(text).expect("a log name")
}

/// The line `seq`, appended `days` days and `hours` hours before `now`.
fn line(seq: u64, days: i64, hours: i64) -> RecordLine {
    let mut fields = Map::new();
    fields.insert("n".into(), json!(seq));
    RecordLine {
        seq,
        at: now() - Duration::days(days) - Duration::hours(hours),
        id: format!("id-{seq}"),
        fields,
    }
}

/// One segment's text: the lines, one per row.
fn segment(lines: &[RecordLine]) -> String {
    lines.iter().map(|l| format!("{}\n", l.encode())).collect()
}

fn seqs(lines: &[RecordLine]) -> Vec<u64> {
    lines.iter().map(|l| l.seq).collect()
}

#[derive(Clone, Default)]
struct State {
    project: Option<String>,
    logs: BTreeMap<String, Vec<String>>,
}

/// A source whose `main` moves on every call and that records each read.
struct Fake {
    mains: Mutex<VecDeque<String>>,
    commits: BTreeMap<String, State>,
    calls: Mutex<Vec<String>>,
    failure: Option<String>,
}

impl Fake {
    fn at(commits: &[(&str, State)]) -> Self {
        Self {
            mains: Mutex::new(commits.iter().map(|(c, _)| c.to_string()).collect()),
            commits: commits
                .iter()
                .map(|(c, state)| (c.to_string(), state.clone()))
                .collect(),
            calls: Mutex::new(Vec::new()),
            failure: None,
        }
    }

    fn one(state: State) -> Self {
        Self::at(&[("c1", state)])
    }

    fn calls(&self) -> Vec<String> {
        self.calls.lock().unwrap().clone()
    }
}

impl RecordsSource for Fake {
    fn main_commit(&self, _: &mut App) -> Task<Result<String, String>> {
        self.calls.lock().unwrap().push("main".into());
        if let Some(failure) = &self.failure {
            return Task::ready(Err(failure.clone()));
        }
        let mut mains = self.mains.lock().unwrap();
        let next = if mains.len() > 1 {
            mains.pop_front()
        } else {
            mains.front().cloned()
        };
        Task::ready(next.ok_or_else(|| "no main".to_string()))
    }

    fn read_log(
        &self,
        commit: &str,
        name: &LogName,
        _: &mut App,
    ) -> Task<Result<Vec<String>, String>> {
        self.calls.lock().unwrap().push(format!("log@{commit}"));
        Task::ready(Ok(self
            .commits
            .get(commit)
            .and_then(|state| state.logs.get(name.as_str()).cloned())
            .unwrap_or_default()))
    }

    fn project_file(&self, commit: &str, _: &mut App) -> Task<Result<Option<String>, String>> {
        self.calls.lock().unwrap().push(format!("project@{commit}"));
        Task::ready(Ok(self
            .commits
            .get(commit)
            .and_then(|state| state.project.clone())))
    }
}

fn state(project: Option<&str>, logs: &[(&str, Vec<String>)]) -> State {
    State {
        project: project.map(str::to_string),
        logs: logs
            .iter()
            .map(|(n, texts)| (n.to_string(), texts.clone()))
            .collect(),
    }
}

#[gpui::test]
async fn an_empty_or_absent_log_reads_as_no_records(cx: &mut TestAppContext) {
    let source = Fake::one(State::default());
    let lines = read(
        &source,
        &name("deploys"),
        Query::default(),
        now(),
        &cx.to_async(),
    )
    .await
    .unwrap();
    assert!(lines.is_empty());

    let source = Fake::one(state(None, &[("deploys", vec![String::new()])]));
    let lines = read(
        &source,
        &name("deploys"),
        Query::default(),
        now(),
        &cx.to_async(),
    )
    .await
    .unwrap();
    assert!(lines.is_empty());
}

#[gpui::test]
async fn last_and_since_select_across_segments_oldest_first(cx: &mut TestAppContext) {
    let first = segment(&[line(1, 5, 0), line(2, 5, -1)]);
    let second = segment(&[line(3, 3, 0), line(4, 3, -1)]);
    let third = segment(&[line(5, 1, 0)]);
    let source = Fake::one(state(None, &[("deploys", vec![first, second, third])]));
    let cx = cx.to_async();

    let last = read(
        &source,
        &name("deploys"),
        Query::last(3).unwrap(),
        now(),
        &cx,
    )
    .await
    .unwrap();
    assert_eq!(seqs(&last), vec![3, 4, 5]);

    let since = read(
        &source,
        &name("deploys"),
        Query::Since(now() - Duration::days(3)),
        now(),
        &cx,
    )
    .await
    .unwrap();
    assert_eq!(seqs(&since), vec![3, 4, 5]);

    let all = read(
        &source,
        &name("deploys"),
        Query::last(10).unwrap(),
        now(),
        &cx,
    )
    .await
    .unwrap();
    assert_eq!(seqs(&all), vec![1, 2, 3, 4, 5]);
    assert_eq!(all[2], line(3, 3, 0));
}

#[gpui::test]
async fn one_read_asks_for_main_once_and_reads_everything_at_that_commit(cx: &mut TestAppContext) {
    let old = state(None, &[("deploys", vec![segment(&[line(1, 1, 0)])])]);
    let new = state(None, &[("deploys", vec![segment(&[line(2, 1, 0)])])]);
    let source = Fake::at(&[("c1", old), ("c2", new)]);

    let lines = read(
        &source,
        &name("deploys"),
        Query::default(),
        now(),
        &cx.to_async(),
    )
    .await
    .unwrap();

    assert_eq!(seqs(&lines), vec![1]);
    assert_eq!(source.calls(), vec!["main", "project@c1", "log@c1"]);
}

#[gpui::test]
async fn retention_comes_from_the_project_file_per_log_then_for_the_project(
    cx: &mut TestAppContext,
) {
    // Records 10 and 40 days old.
    let texts = vec![segment(&[line(1, 40, 0), line(2, 10, 0)])];
    let logs = [("deploys", texts.clone()), ("builds", texts.clone())];
    let project = "schema = 1\ntitle = \"p\"\n[records]\nretention_days = 30\n[records.retention]\ndeploys = 5\n";
    let source = Fake::one(state(Some(project), &logs));
    let cx = cx.to_async();
    let query = Query::last(10).unwrap();

    let deploys = read(&source, &name("deploys"), query, now(), &cx)
        .await
        .unwrap();
    assert!(deploys.is_empty());
    let builds = read(&source, &name("builds"), query, now(), &cx)
        .await
        .unwrap();
    assert_eq!(seqs(&builds), vec![2]);

    // No project file, and a project file with no settings: the 90 day default.
    for project in [None, Some("schema = 1\ntitle = \"p\"\n")] {
        let source = Fake::one(state(project, &logs));
        let lines = read(&source, &name("builds"), query, now(), &cx)
            .await
            .unwrap();
        assert_eq!(seqs(&lines), vec![1, 2]);
    }
    let long = vec![segment(&[line(1, 100, 0), line(2, 89, 0)])];
    let source = Fake::one(state(None, &[("builds", long)]));
    let lines = read(&source, &name("builds"), query, now(), &cx)
        .await
        .unwrap();
    assert_eq!(seqs(&lines), vec![2]);
}

#[gpui::test]
async fn a_line_that_does_not_decode_is_skipped_and_the_rest_is_read(cx: &mut TestAppContext) {
    let text = format!(
        "{}\nnot json at all\n{{\"seq\":9}}\n\n{}\n",
        line(1, 1, 3).encode(),
        line(2, 1, 2).encode()
    );
    let source = Fake::one(state(None, &[("deploys", vec![text])]));

    let lines = read(
        &source,
        &name("deploys"),
        Query::default(),
        now(),
        &cx.to_async(),
    )
    .await
    .unwrap();

    assert_eq!(seqs(&lines), vec![1, 2]);
}

#[gpui::test]
async fn a_failing_source_is_an_error_naming_the_log_and_never_the_token(cx: &mut TestAppContext) {
    let mut source = Fake::one(State::default());
    source.failure = Some("fetch failed".into());
    let error = read(
        &source,
        &name("deploys"),
        Query::default(),
        now(),
        &cx.to_async(),
    )
    .await
    .unwrap_err();
    assert!(error.contains("record log \"deploys\""), "{error}");
    assert!(error.contains("fetch failed"), "{error}");
}

/// A temporary directory with an empty home, so git never reads the user's configuration.
struct Fixture {
    _temp: tempfile::TempDir,
    base: PathBuf,
    home: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let temp = tempfile::tempdir().unwrap();
        let base = fs::canonicalize(temp.path()).unwrap();
        let home = base.join("home");
        fs::create_dir_all(&home).unwrap();
        Self {
            _temp: temp,
            base,
            home,
        }
    }

    fn git(&self, directory: &Path, args: &[&str]) -> String {
        let mut command = util::command::new_command("git");
        for variable in ["GIT_DIR", "GIT_WORK_TREE", "GIT_INDEX_FILE"] {
            command.env_remove(variable);
        }
        command
            .current_dir(directory)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("HOME", &self.home)
            .args([
                "-c",
                "user.name=test",
                "-c",
                "user.email=test@localhost",
                "-c",
                "init.defaultBranch=main",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args);
        let output = smol::block_on(command.output()).unwrap();
        assert!(
            output.status.success(),
            "git {args:?} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    }

    fn bare(&self) -> PathBuf {
        self.base.join("project.git")
    }

    fn source_dir(&self) -> PathBuf {
        self.base.join("project-source")
    }

    /// Commits `files` on top of the project repository's `main` and pushes it; the commit.
    fn commit(&self, files: &[(&str, &str)]) -> String {
        let source = self.source_dir();
        let bare = self.bare();
        if !bare.exists() {
            fs::create_dir_all(&source).unwrap();
            self.git(
                &self.base,
                &["init", "-q", "--bare", bare.to_str().unwrap()],
            );
            self.git(&bare, &["config", "uploadpack.allowFilter", "true"]);
            self.git(&source, &["init", "-q"]);
        }
        for (path, text) in files {
            let file = source.join(path);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, text).unwrap();
        }
        self.git(&source, &["add", "-A"]);
        self.git(&source, &["commit", "-q", "--allow-empty", "-m", "next"]);
        self.git(&source, &["push", "-q", bare.to_str().unwrap(), "main"]);
        self.git(&source, &["rev-parse", "HEAD"])
    }

    fn url(&self) -> String {
        format!("file://{}", self.bare().display())
    }

    fn source(&self, url: &str) -> HostedDocumentsSource {
        let documents = ProjectDocuments::with_token(
            &self.base.join("state"),
            url,
            SECRET,
            Some(OsString::from(TOKEN)),
            &self.base.join("bin").join("bongos-headless"),
            &[],
        )
        .unwrap()
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("HOME", self.home.clone());
        HostedDocumentsSource::new(documents)
    }
}

#[gpui::test]
async fn a_hosted_read_takes_the_log_at_the_commit_it_fetched(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    let day_one = segment(&[line(1, 3, 0), line(2, 3, -1)]);
    let day_two = segment(&[line(3, 2, 0)]);
    let first = fixture.commit(&[
        ("definitions/project.toml", "schema = 1\ntitle = \"p\"\n"),
        ("definitions/records/deploys/2026-01-01.jsonl", &day_one),
        ("definitions/records/deploys/2026-01-02.jsonl", &day_two),
        ("definitions/records/builds/2026-01-01.jsonl", &day_two),
    ]);
    let source = fixture.source(&fixture.url());
    let query = Query::last(10).unwrap();

    let commit = cx.update(|cx| source.main_commit(cx)).await.unwrap();
    assert_eq!(commit, first);

    // Main moves on after the fetch; what is read at the fetched commit does not.
    fixture.commit(&[(
        "definitions/records/deploys/2026-01-03.jsonl",
        &segment(&[line(4, 1, 0)]),
    )]);
    let segments = cx
        .update(|cx| source.read_log(&commit, &name("deploys"), cx))
        .await
        .unwrap();
    assert_eq!(segments, vec![day_one, day_two.clone()]);
    let project = cx.update(|cx| source.project_file(&commit, cx)).await;
    assert_eq!(
        project.unwrap().as_deref(),
        Some("schema = 1\ntitle = \"p\"\n")
    );

    // The whole read fetches again, so it sees the newest main, all at one commit.
    let lines = read(&source, &name("deploys"), query, now(), &cx.to_async())
        .await
        .unwrap();
    assert_eq!(seqs(&lines), vec![1, 2, 3, 4]);
    let builds = read(&source, &name("builds"), query, now(), &cx.to_async())
        .await
        .unwrap();
    assert_eq!(seqs(&builds), vec![3]);
}

#[gpui::test]
async fn a_hosted_project_without_a_records_folder_reads_as_no_records(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    fixture.commit(&[("definitions/documents/readme.md", "hello\n")]);
    let source = fixture.source(&fixture.url());

    let lines = read(
        &source,
        &name("deploys"),
        Query::default(),
        now(),
        &cx.to_async(),
    )
    .await
    .unwrap();

    assert!(lines.is_empty());
}

#[gpui::test]
async fn a_failed_hosted_read_names_the_log_and_never_holds_the_token(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let fixture = Fixture::new();
    // The URL holds the token's value, so git's error does too until it is redacted.
    let missing = format!(
        "file://{}",
        fixture.base.join(format!("gone-{TOKEN}.git")).display()
    );
    let source = fixture.source(&missing);

    let error = read(
        &source,
        &name("deploys"),
        Query::default(),
        now(),
        &cx.to_async(),
    )
    .await
    .unwrap_err();

    assert!(error.contains("record log \"deploys\""), "{error}");
    assert!(!error.contains(TOKEN), "{error}");
}
