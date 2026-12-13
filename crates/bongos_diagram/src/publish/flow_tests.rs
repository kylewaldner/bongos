//! The publish flow on the test executor: a real diagram store over a temporary directory, a fake
//! skill runner, fake ports for the question, the message line and the clipboard, and a fake clock.
//! No chat, process or window is involved.

use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

use bongos_diagram_model::{
    Diagram, DiagramMeta, Node, NodeType, Published, format_rfc3339, parse, render,
};
use bongos_diagram_share::result::{PublishRequest, RequestMode, UrlPolicy};
use bongos_diagram_share::snapshot::SharedSnapshot;
use bongos_diagram_share::summary::SummaryMode;
use bongos_review_model::clock::{Clock as _, FakeClock};
use fs::FakeFs;
use futures::channel::oneshot;
use gpui::{App, AppContext as _, Entity, Task, TestAppContext};
use tempfile::TempDir;

use super::{
    HTML_FILE, PublishEnv, PublishOutcome, PublishPorts, PublishTarget, RESULT_FILE, StoreRecord,
    UnpublishOutcome, applicable_url, delete_in_claude_message, human_only_message,
    not_published_message, open_published, publish, recovered_message, unpublish,
};
use crate::publish::html_export::BuiltHtml;
use crate::publish::skill_run::fake::FakeSkillRunner;
use crate::publish::skill_run::{REQUEST_FILE, RunError};
use crate::store::DiagramStore;
use crate::store::disk::canvas_path;
use crate::store::edit::DiagramEdit;

const URL: &str = "https://claude.ai/public/artifacts/one";
const OTHER_URL: &str = "https://claude.ai/public/artifacts/two";
const TIMEOUT: Duration = Duration::from_secs(600);
const START: u64 = 1_000_000;

#[derive(Default)]
struct FakePorts {
    human_only: Cell<bool>,
    /// Whether the question is answered with Publish.
    go_on: Cell<bool>,
    builds: Cell<usize>,
    confirms: RefCell<Vec<(String, SummaryMode)>>,
    messages: RefCell<Vec<String>>,
    clipboard: RefCell<Option<String>>,
    /// Whether the unpublish question is answered with Delete.
    delete: Cell<bool>,
    /// When set, the next unpublish question is answered only once this is sent.
    pick_gate: RefCell<Option<oneshot::Receiver<bool>>>,
    /// The unpublish questions asked: the title and the url.
    picks: RefCell<Vec<(String, String)>>,
    /// The urls opened in the browser.
    opened: RefCell<Vec<String>>,
}

impl PublishPorts for FakePorts {
    fn human_only(&self, _cx: &App) -> bool {
        self.human_only.get()
    }

    fn build(&self, _cx: &mut App) -> Task<Result<BuiltHtml, String>> {
        self.builds.set(self.builds.get() + 1);
        Task::ready(Ok(BuiltHtml {
            html: "<!DOCTYPE html><title>Flow</title>".to_string(),
            snapshot: SharedSnapshot {
                title: "Flow".to_string(),
                ..SharedSnapshot::default()
            },
            permalinks_asked: false,
        }))
    }

    fn confirm(&self, summary: String, mode: SummaryMode, _cx: &mut App) -> Task<bool> {
        self.confirms.borrow_mut().push((summary, mode));
        Task::ready(self.go_on.get())
    }

    fn message(&self, text: String, _cx: &mut App) {
        self.messages.borrow_mut().push(text);
    }

    fn copy(&self, text: String, _cx: &mut App) {
        *self.clipboard.borrow_mut() = Some(text);
    }

    fn choose_delete(&self, title: String, url: String, cx: &mut App) -> Task<bool> {
        self.picks.borrow_mut().push((title, url));
        if let Some(gate) = self.pick_gate.borrow_mut().take() {
            return cx
                .foreground_executor()
                .spawn(async move { gate.await.unwrap_or(false) });
        }
        Task::ready(self.delete.get())
    }

    fn open_url(&self, url: &str, _cx: &mut App) {
        self.opened.borrow_mut().push(url.to_string());
    }
}

struct Fixture {
    _temp: TempDir,
    target: PublishTarget,
    store: Entity<DiagramStore>,
    ports: Rc<FakePorts>,
    runner: Rc<FakeSkillRunner>,
    clock: Arc<FakeClock>,
}

fn node(id: &str, x: i64) -> Node {
    let mut node = Node::new(id, NodeType::Text, x, 0, 100, 40);
    node.text = Some(format!("# Box {id}"));
    node
}

fn record(url: &str, task: &str) -> Published {
    Published {
        url: Some(url.to_string()),
        at: Some("2026-01-02T03:04:05Z".to_string()),
        task: Some(task.to_string()),
        slug: Some("flow".to_string()),
        ..Published::default()
    }
}

impl Fixture {
    /// The diagram `flow` of the task `t1`, holding `published` as its record.
    fn new(published: Option<Published>, cx: &mut TestAppContext) -> Self {
        let temp = TempDir::new().unwrap();
        let task_dir = std::fs::canonicalize(temp.path()).unwrap().join("task");
        let path = canvas_path(&task_dir, "flow");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        let diagram = Diagram {
            nodes: vec![node("a", 0), node("b", 100)],
            bongos: Some(DiagramMeta {
                title: Some("Flow".to_string()),
                published,
                ..DiagramMeta::default()
            }),
            ..Diagram::default()
        };
        std::fs::write(&path, render(&diagram)).unwrap();
        let fs = FakeFs::new(cx.executor());
        let store = cx.new(|_| DiagramStore::new(fs));
        let load = store.update(cx, |store, cx| store.load(&task_dir, "flow", cx));
        cx.run_until_parked();
        cx.foreground_executor().block_on(load).unwrap();
        let ports = FakePorts::default();
        ports.go_on.set(true);
        Self {
            _temp: temp,
            target: PublishTarget {
                task_dir,
                task_id: "t1".to_string(),
                slug: "flow".to_string(),
                title: "Flow".to_string(),
            },
            store,
            ports: Rc::new(ports),
            runner: Rc::new(FakeSkillRunner::default()),
            clock: Arc::new(FakeClock::at_unix_seconds(START)),
        }
    }

    fn env(&self) -> PublishEnv {
        PublishEnv {
            ports: self.ports.clone(),
            record: Rc::new(StoreRecord {
                store: self.store.clone(),
                task_dir: self.target.task_dir.clone(),
                slug: self.target.slug.clone(),
            }),
            runner: self.runner.clone(),
            clock: self.clock.clone(),
            timeout: TIMEOUT,
            policy: UrlPolicy::default(),
        }
    }

    fn canvas(&self) -> PathBuf {
        canvas_path(&self.target.task_dir, "flow")
    }

    fn on_disk(&self) -> Diagram {
        parse("test", &std::fs::read_to_string(self.canvas()).unwrap()).unwrap()
    }

    fn published(&self) -> Option<Published> {
        self.on_disk().bongos.and_then(|meta| meta.published)
    }

    fn x_of(&self, id: &str) -> i64 {
        let diagram = self.on_disk();
        let node = diagram.nodes.iter().find(|node| node.id == id).unwrap();
        node.x.as_i64().unwrap()
    }

    fn jobs_dir(&self) -> PathBuf {
        self.target.jobs_dir()
    }

    fn job_dirs(&self) -> Vec<PathBuf> {
        let Ok(entries) = std::fs::read_dir(self.jobs_dir()) else {
            return Vec::new();
        };
        let mut dirs: Vec<PathBuf> = entries.map(|entry| entry.unwrap().path()).collect();
        dirs.sort();
        dirs
    }

    fn requests(&self) -> Vec<PublishRequest> {
        self.runner
            .jobs
            .borrow()
            .iter()
            .map(|job| job.request.clone())
            .collect()
    }

    fn messages(&self) -> Vec<String> {
        self.ports.messages.borrow().clone()
    }

    fn clipboard(&self) -> Option<String> {
        self.ports.clipboard.borrow().clone()
    }

    /// Starts a publish; the run it starts, if any, waits for [`Running::answer`].
    fn start(&self, cx: &mut TestAppContext) -> Running {
        let (sender, receiver) = oneshot::channel();
        *self.runner.gate.borrow_mut() = Some(receiver);
        let runs = self.runner.jobs.borrow().len();
        let outcome: Rc<RefCell<Option<PublishOutcome>>> = Rc::default();
        let task = cx.update(|cx| publish(self.target.clone(), self.env(), cx));
        let kept = outcome.clone();
        cx.foreground_executor()
            .spawn(async move { *kept.borrow_mut() = Some(task.await) })
            .detach();
        cx.run_until_parked();
        let request = self
            .runner
            .jobs
            .borrow()
            .get(runs)
            .map(|job| job.request.clone());
        if request.is_none() {
            // No run started: the gate is for the next publish's run, which sets its own.
            self.runner.gate.borrow_mut().take();
        }
        Running {
            sender,
            request,
            outcome,
        }
    }

    /// A whole publish whose run answers `answer(request)`.
    fn publish(
        &self,
        answer: impl FnOnce(&PublishRequest) -> Result<Vec<u8>, RunError>,
        cx: &mut TestAppContext,
    ) -> PublishOutcome {
        self.start(cx).answer(answer, cx)
    }

    /// A whole unpublish whose question is answered with Delete when `delete`, and whose run, if
    /// it starts one, answers `answer(request)`.
    fn unpublish(
        &self,
        delete: bool,
        answer: impl FnOnce(&PublishRequest) -> Result<Vec<u8>, RunError>,
        cx: &mut TestAppContext,
    ) -> UnpublishOutcome {
        self.ports.delete.set(delete);
        let (sender, receiver) = oneshot::channel();
        *self.runner.gate.borrow_mut() = Some(receiver);
        let runs = self.runner.jobs.borrow().len();
        let outcome: Rc<RefCell<Option<UnpublishOutcome>>> = Rc::default();
        let task = cx.update(|cx| unpublish(self.target.clone(), self.env(), cx));
        let kept = outcome.clone();
        cx.foreground_executor()
            .spawn(async move { *kept.borrow_mut() = Some(task.await) })
            .detach();
        cx.run_until_parked();
        let request = self
            .runner
            .jobs
            .borrow()
            .get(runs)
            .map(|job| job.request.clone());
        match request {
            Some(request) => {
                sender.send(answer(&request)).ok();
            }
            None => {
                self.runner.gate.borrow_mut().take();
            }
        }
        cx.run_until_parked();
        let outcome = outcome.borrow_mut().take();
        outcome.expect("the unpublish has ended")
    }

    fn open(&self, cx: &mut TestAppContext) -> Option<String> {
        let record = StoreRecord {
            store: self.store.clone(),
            task_dir: self.target.task_dir.clone(),
            slug: self.target.slug.clone(),
        };
        cx.update(|cx| open_published(&self.target, self.ports.as_ref(), &record, cx))
    }

    /// Writes a job directory as an earlier run left it.
    fn seed_job(
        &self,
        nonce: &str,
        mode: RequestMode,
        started: u64,
        result: Option<&dyn Fn(&PublishRequest) -> Vec<u8>>,
    ) -> PathBuf {
        let dir = self.jobs_dir().join(nonce);
        std::fs::create_dir_all(&dir).unwrap();
        let request = PublishRequest {
            schema: 1,
            nonce: nonce.to_string(),
            mode,
            html: dir.join(HTML_FILE).display().to_string(),
            result: dir.join(RESULT_FILE).display().to_string(),
            started: Some(started),
            task: Some("t1".to_string()),
            slug: Some("flow".to_string()),
        };
        std::fs::write(
            dir.join(REQUEST_FILE),
            serde_json::to_vec(&request).unwrap(),
        )
        .unwrap();
        if let Some(result) = result {
            std::fs::write(dir.join(RESULT_FILE), result(&request)).unwrap();
        }
        dir
    }
}

struct Running {
    sender: oneshot::Sender<Result<Vec<u8>, RunError>>,
    /// The request of the run this publish started, if it started one.
    request: Option<PublishRequest>,
    outcome: Rc<RefCell<Option<PublishOutcome>>>,
}

impl Running {
    fn answer(
        self,
        answer: impl FnOnce(&PublishRequest) -> Result<Vec<u8>, RunError>,
        cx: &mut TestAppContext,
    ) -> PublishOutcome {
        if let Some(request) = &self.request {
            self.sender.send(answer(request)).ok();
        }
        cx.run_until_parked();
        self.outcome
            .borrow_mut()
            .take()
            .expect("the publish has ended")
    }
}

fn result_json(request: &PublishRequest, action: &str, url: &str) -> Vec<u8> {
    serde_json::json!({
        "schema": 1,
        "skill_version": 1,
        "nonce": request.nonce,
        "status": "ok",
        "action": action,
        "url": url,
    })
    .to_string()
    .into_bytes()
}

fn created(url: &'static str) -> impl Fn(&PublishRequest) -> Vec<u8> {
    move |request| result_json(request, "created", url)
}

fn update_mode() -> RequestMode {
    RequestMode::Update {
        url: URL.to_string(),
    }
}

#[gpui::test]
fn flow_cancel_starts_no_run_and_writes_no_file(cx: &mut TestAppContext) {
    let fixture = Fixture::new(None, cx);
    fixture.ports.go_on.set(false);
    let before = std::fs::read(fixture.canvas()).unwrap();
    let outcome = fixture.publish(|_| unreachable!("no run starts"), cx);
    assert_eq!(outcome, PublishOutcome::Cancelled);
    assert_eq!(
        fixture.ports.confirms.borrow().len(),
        1,
        "the summary was shown"
    );
    assert!(fixture.runner.jobs.borrow().is_empty());
    assert!(!fixture.jobs_dir().exists(), "no job directory is written");
    assert_eq!(std::fs::read(fixture.canvas()).unwrap(), before);
    assert_eq!(fixture.clipboard(), None);
}

#[gpui::test]
fn flow_first_use_creates_and_records_the_url_and_time_and_copies(cx: &mut TestAppContext) {
    let fixture = Fixture::new(None, cx);
    let outcome = fixture.publish(|request| Ok(created(URL)(request)), cx);
    assert_eq!(
        outcome,
        PublishOutcome::Published {
            url: URL.to_string()
        }
    );
    let requests = fixture.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].mode, RequestMode::Create);
    assert_eq!(requests[0].task.as_deref(), Some("t1"));
    assert_eq!(requests[0].slug.as_deref(), Some("flow"));
    assert_eq!(requests[0].started, Some(START));
    let (summary, mode) = fixture.ports.confirms.borrow()[0].clone();
    assert_eq!(mode, SummaryMode::Publish { update: None });
    assert!(summary.contains("Flow"), "{summary}");

    let published = fixture.published().expect("the record is written");
    assert_eq!(published.url.as_deref(), Some(URL));
    assert_eq!(
        published.at,
        Some(format_rfc3339(fixture.clock.now())),
        "the time is the clock's"
    );
    assert!(published.applies_to("t1", "flow"));
    assert_eq!(fixture.clipboard().as_deref(), Some(URL));
    assert_eq!(fixture.messages(), [format!("Published {URL} (copied)")]);
    assert!(
        fixture.job_dirs().is_empty(),
        "the job directory is removed"
    );
}

#[gpui::test]
fn flow_the_job_directory_holds_the_page_and_the_request_while_the_run_goes(
    cx: &mut TestAppContext,
) {
    let fixture = Fixture::new(None, cx);
    let running = fixture.start(cx);
    let request = running.request.clone().expect("a run started");
    let dir = Path::new(&request.result).parent().unwrap().to_path_buf();
    assert_eq!(fixture.job_dirs(), std::slice::from_ref(&dir));
    assert!(
        std::fs::read_to_string(dir.join(HTML_FILE))
            .unwrap()
            .contains("Flow")
    );
    let written: PublishRequest =
        serde_json::from_slice(&std::fs::read(dir.join(REQUEST_FILE)).unwrap()).unwrap();
    assert_eq!(written, request);
    running.answer(|request| Ok(created(URL)(request)), cx);
}

#[gpui::test]
fn flow_republish_sends_update_and_keeps_the_url(cx: &mut TestAppContext) {
    let fixture = Fixture::new(Some(record(URL, "t1")), cx);
    fixture.clock.advance(Duration::from_secs(60));
    let outcome = fixture.publish(|request| Ok(result_json(request, "updated", URL)), cx);
    assert_eq!(
        outcome,
        PublishOutcome::Published {
            url: URL.to_string()
        }
    );
    assert_eq!(fixture.requests()[0].mode, update_mode());
    assert_eq!(
        fixture.ports.confirms.borrow()[0].1,
        SummaryMode::Publish {
            update: Some(URL.to_string())
        }
    );
    let published = fixture.published().unwrap();
    assert_eq!(published.url.as_deref(), Some(URL));
    assert_eq!(published.at, Some(format_rfc3339(fixture.clock.now())));
    assert_eq!(fixture.clipboard().as_deref(), Some(URL));
}

#[gpui::test]
fn flow_an_update_result_with_another_url_fails_and_keeps_the_record(cx: &mut TestAppContext) {
    let fixture = Fixture::new(Some(record(URL, "t1")), cx);
    let outcome = fixture.publish(|request| Ok(result_json(request, "updated", OTHER_URL)), cx);
    assert!(matches!(outcome, PublishOutcome::Failed(_)), "{outcome:?}");
    assert_eq!(fixture.published(), Some(record(URL, "t1")));
    assert_eq!(fixture.clipboard(), None);
}

#[gpui::test]
fn flow_malformed_and_missing_results_change_nothing(cx: &mut TestAppContext) {
    let fixture = Fixture::new(None, cx);
    let before = std::fs::read(fixture.canvas()).unwrap();
    let malformed = fixture.publish(|_| Ok(b"{\"schema\":1,\"non".to_vec()), cx);
    assert!(
        matches!(malformed, PublishOutcome::Failed(_)),
        "{malformed:?}"
    );
    let missing = fixture.publish(|_| Err(RunError::Timeout { secs: 600 }), cx);
    assert_eq!(
        missing,
        PublishOutcome::Failed(RunError::Timeout { secs: 600 }.to_string())
    );
    assert_eq!(std::fs::read(fixture.canvas()).unwrap(), before);
    assert_eq!(fixture.clipboard(), None);
    assert_eq!(fixture.requests()[1].mode, RequestMode::Create);
}

#[gpui::test]
fn flow_a_copied_file_whose_record_names_another_task_publishes_as_new(cx: &mut TestAppContext) {
    let fixture = Fixture::new(Some(record(OTHER_URL, "t0")), cx);
    let outcome = fixture.publish(|request| Ok(created(URL)(request)), cx);
    assert_eq!(
        outcome,
        PublishOutcome::Published {
            url: URL.to_string()
        }
    );
    assert_eq!(fixture.requests()[0].mode, RequestMode::Create);
    let published = fixture.published().unwrap();
    assert_eq!(published.url.as_deref(), Some(URL));
    assert_eq!(published.task.as_deref(), Some("t1"));
}

#[gpui::test]
fn flow_a_left_over_valid_result_is_adopted_first(cx: &mut TestAppContext) {
    let fixture = Fixture::new(None, cx);
    let left = fixture.seed_job("old", RequestMode::Create, START - 30, Some(&created(URL)));
    let outcome = fixture.publish(|request| Ok(result_json(request, "updated", URL)), cx);
    assert_eq!(
        outcome,
        PublishOutcome::Published {
            url: URL.to_string()
        }
    );
    assert_eq!(
        fixture.messages()[0],
        format!("Recovered an earlier publish: {URL}")
    );
    assert!(!left.exists(), "the adopted job is removed");
    assert_eq!(
        fixture.requests()[0].mode,
        update_mode(),
        "no second page is made"
    );
    assert_eq!(fixture.published().unwrap().url.as_deref(), Some(URL));
}

#[gpui::test]
fn flow_a_transient_failure_leaves_the_clipboard_and_its_late_result_is_adopted_next_run(
    cx: &mut TestAppContext,
) {
    let fixture = Fixture::new(None, cx);
    let start = RunError::Start("the chat did not start".to_string());
    let outcome = fixture.publish(|_| Err(start.clone()), cx);
    assert_eq!(outcome, PublishOutcome::Failed(start.to_string()));
    assert_eq!(fixture.messages(), [start.to_string()]);
    assert_eq!(fixture.clipboard(), None);
    assert_eq!(fixture.published(), None);

    // The chat writes its result after all.
    let request = fixture.requests()[0].clone();
    std::fs::write(&request.result, created(URL)(&request)).unwrap();
    fixture.clock.advance(Duration::from_secs(5));
    fixture.ports.go_on.set(false);
    let outcome = fixture.publish(|_| unreachable!("cancelled"), cx);
    assert_eq!(outcome, PublishOutcome::Cancelled);
    assert_eq!(fixture.published().unwrap().url.as_deref(), Some(URL));
    assert_eq!(
        fixture.messages().last().unwrap(),
        &format!("Recovered an earlier publish: {URL}")
    );
    assert_eq!(
        fixture.ports.confirms.borrow()[1].1,
        SummaryMode::Publish {
            update: Some(URL.to_string())
        }
    );
    assert_eq!(fixture.clipboard(), None);
    assert!(fixture.job_dirs().is_empty());
}

#[gpui::test]
fn flow_a_crash_between_the_result_and_the_record_is_adopted(cx: &mut TestAppContext) {
    let fixture = Fixture::new(None, cx);
    fixture.store.update(cx, |store, _| {
        store.set_before_compare(Some(Arc::new(|_: &Path| {
            Err(std::io::Error::other("the disk went away"))
        })));
    });
    let outcome = fixture.publish(
        |request| {
            // The real runner reads the result from the job directory, where it stays.
            let bytes = created(URL)(request);
            std::fs::write(&request.result, &bytes).unwrap();
            Ok(bytes)
        },
        cx,
    );
    assert!(matches!(outcome, PublishOutcome::Failed(_)), "{outcome:?}");
    assert_eq!(fixture.published(), None);
    assert_eq!(
        fixture.clipboard(),
        None,
        "nothing is copied before it is recorded"
    );
    assert_eq!(fixture.job_dirs().len(), 1, "the job is kept");

    fixture
        .store
        .update(cx, |store, _| store.set_before_compare(None));
    fixture.ports.go_on.set(false);
    fixture.publish(|_| unreachable!("cancelled"), cx);
    assert_eq!(fixture.published().unwrap().url.as_deref(), Some(URL));
    assert!(fixture.job_dirs().is_empty());
}

#[gpui::test]
fn flow_jobs_without_a_result_are_removed_only_after_twice_the_timeout(cx: &mut TestAppContext) {
    let fixture = Fixture::new(None, cx);
    let old = fixture.seed_job("old", RequestMode::Create, START - 1201, None);
    // Past the timeout but within the margin: its run stamped its start before writing the job.
    let young = fixture.seed_job("young", RequestMode::Create, START - 1199, None);
    let in_margin = fixture.seed_job("margin", RequestMode::Create, START - 601, None);
    let bad = |request: &PublishRequest| result_json(request, "deleted", URL);
    let old_bad = fixture.seed_job("old-bad", RequestMode::Create, START - 1300, Some(&bad));
    let other_task = fixture.seed_job("other", RequestMode::Create, START - 1500, None);
    let mut request: PublishRequest =
        serde_json::from_slice(&std::fs::read(other_task.join(REQUEST_FILE)).unwrap()).unwrap();
    request.task = Some("t0".to_string());
    std::fs::write(
        other_task.join(REQUEST_FILE),
        serde_json::to_vec(&request).unwrap(),
    )
    .unwrap();

    fixture.ports.go_on.set(false);
    fixture.publish(|_| unreachable!("cancelled"), cx);
    assert!(!old.exists(), "an old job without a result is removed");
    assert!(
        !old_bad.exists(),
        "an old job without a valid result is removed"
    );
    assert!(young.exists(), "a younger job may be another process's");
    assert!(in_margin.exists(), "a job just past the timeout is kept");
    assert!(other_task.exists(), "another task's job is left alone");
    assert_eq!(fixture.published(), None);

    fixture.clock.advance(Duration::from_secs(2));
    fixture.publish(|_| unreachable!("cancelled"), cx);
    assert!(
        !young.exists(),
        "it is removed once older than twice the timeout"
    );
    assert!(in_margin.exists());
}

#[gpui::test]
fn flow_several_left_over_results_adopt_the_newest_and_name_the_others(cx: &mut TestAppContext) {
    let fixture = Fixture::new(None, cx);
    let third: &'static str = "https://claude.ai/public/artifacts/three";
    let oldest = fixture.seed_job("a", RequestMode::Create, START - 90, Some(&created(third)));
    let older = fixture.seed_job(
        "b",
        RequestMode::Create,
        START - 60,
        Some(&created(OTHER_URL)),
    );
    let newest = fixture.seed_job("c", RequestMode::Create, START - 30, Some(&created(URL)));
    fixture.ports.go_on.set(false);
    fixture.publish(|_| unreachable!("cancelled"), cx);
    assert_eq!(fixture.published().unwrap().url.as_deref(), Some(URL));
    let expected = format!("Recovered an earlier publish: {URL} (also left: {third}, {OTHER_URL})");
    assert_eq!(fixture.messages(), std::slice::from_ref(&expected));
    assert_eq!(
        recovered_message(URL, &[third.to_string(), OTHER_URL.to_string()]),
        expected
    );
    assert!(!oldest.exists() && !older.exists() && !newest.exists());
}

#[gpui::test]
fn flow_applicable_records_are_complete_https_records_of_this_diagram(_cx: &mut TestAppContext) {
    assert_eq!(applicable_url(&record(URL, "t1"), "t1", "flow"), Some(URL));
    assert_eq!(applicable_url(&record(URL, "t0"), "t1", "flow"), None);
    assert_eq!(applicable_url(&record(URL, "t1"), "t1", "other"), None);
    let http = record("http://claude.ai/public/artifacts/one", "t1");
    assert_eq!(applicable_url(&http, "t1", "flow"), None);
    let mut no_time = record(URL, "t1");
    no_time.at = None;
    assert_eq!(applicable_url(&no_time, "t1", "flow"), None);
}

#[gpui::test]
fn open_published_opens_the_recorded_url(cx: &mut TestAppContext) {
    let fixture = Fixture::new(Some(record(URL, "t1")), cx);
    assert_eq!(fixture.open(cx).as_deref(), Some(URL));
    assert_eq!(*fixture.ports.opened.borrow(), [URL.to_string()]);
    assert!(fixture.messages().is_empty());
}

#[gpui::test]
fn open_published_says_not_published_without_an_applicable_record(cx: &mut TestAppContext) {
    for published in [None, Some(record(URL, "t0"))] {
        let fixture = Fixture::new(published, cx);
        assert_eq!(fixture.open(cx), None);
        assert!(fixture.ports.opened.borrow().is_empty());
        assert_eq!(fixture.messages(), [not_published_message("Flow")]);
        assert_eq!(not_published_message("Flow"), "Flow is not published");
    }
}

#[gpui::test]
fn unpublish_first_use_without_a_record_says_not_published_and_runs_nothing(
    cx: &mut TestAppContext,
) {
    for published in [None, Some(record(URL, "t0"))] {
        let fixture = Fixture::new(published, cx);
        let before = std::fs::read(fixture.canvas()).unwrap();
        let outcome = fixture.unpublish(true, |_| unreachable!("no run starts"), cx);
        assert_eq!(outcome, UnpublishOutcome::NotPublished);
        assert_eq!(fixture.messages(), ["Flow is not published"]);
        assert!(fixture.ports.picks.borrow().is_empty(), "nothing is asked");
        assert!(fixture.runner.jobs.borrow().is_empty());
        assert!(!fixture.jobs_dir().exists());
        assert_eq!(std::fs::read(fixture.canvas()).unwrap(), before);
    }
}

#[gpui::test]
fn unpublish_clears_the_record_before_the_question_and_keep_runs_nothing(cx: &mut TestAppContext) {
    let fixture = Fixture::new(Some(record(URL, "t1")), cx);
    let (answer, gate) = oneshot::channel();
    *fixture.ports.pick_gate.borrow_mut() = Some(gate);
    let task = cx.update(|cx| unpublish(fixture.target.clone(), fixture.env(), cx));
    cx.run_until_parked();
    assert_eq!(
        *fixture.ports.picks.borrow(),
        [("Flow".to_string(), URL.to_string())]
    );
    assert_eq!(
        fixture.published(),
        None,
        "the record is cleared while the question is up"
    );

    answer.send(false).unwrap();
    cx.run_until_parked();
    let outcome = cx.foreground_executor().block_on(task);
    assert_eq!(
        outcome,
        UnpublishOutcome::KeptLive {
            url: URL.to_string()
        }
    );
    assert_eq!(fixture.published(), None);
    assert!(fixture.runner.jobs.borrow().is_empty(), "nothing runs");
    assert!(fixture.job_dirs().is_empty());
    assert_eq!(fixture.ports.opened.borrow().len(), 0);
}

#[gpui::test]
fn unpublish_delete_sends_delete_with_the_recorded_url_and_removes_the_job(
    cx: &mut TestAppContext,
) {
    let fixture = Fixture::new(Some(record(URL, "t1")), cx);
    let outcome = fixture.unpublish(true, |request| Ok(result_json(request, "deleted", URL)), cx);
    assert_eq!(
        outcome,
        UnpublishOutcome::Deleted {
            url: URL.to_string()
        }
    );
    let requests = fixture.requests();
    assert_eq!(requests.len(), 1);
    assert_eq!(
        requests[0].mode,
        RequestMode::Delete {
            url: URL.to_string()
        }
    );
    assert_eq!(requests[0].task.as_deref(), Some("t1"));
    assert_eq!(requests[0].slug.as_deref(), Some("flow"));
    assert_eq!(fixture.published(), None);
    assert!(
        fixture.job_dirs().is_empty(),
        "the job directory is removed"
    );
    assert_eq!(fixture.messages(), [format!("Deleted {URL}")]);
}

#[gpui::test]
fn unpublish_a_failed_delete_names_the_url_and_the_record_stays_cleared(cx: &mut TestAppContext) {
    let failures: [Box<dyn Fn(&PublishRequest) -> Result<Vec<u8>, RunError>>; 4] = [
        Box::new(|_| Err(RunError::Timeout { secs: 600 })),
        Box::new(|_| Err(RunError::Start("the chat did not start".to_string()))),
        Box::new(|request| {
            Ok(serde_json::json!({
                "schema": 1,
                "skill_version": 1,
                "nonce": request.nonce,
                "status": "error",
                "reason": "not allowed",
            })
            .to_string()
            .into_bytes())
        }),
        // Another url than the recorded one is never accepted.
        Box::new(|request| Ok(result_json(request, "deleted", OTHER_URL))),
    ];
    for failure in failures {
        let fixture = Fixture::new(Some(record(URL, "t1")), cx);
        let outcome = fixture.unpublish(true, |request| failure(request), cx);
        let UnpublishOutcome::DeleteFailed { url, message } = outcome else {
            panic!("{outcome:?}");
        };
        assert_eq!(url, URL);
        assert!(
            message.ends_with(&delete_in_claude_message(URL)),
            "{message}"
        );
        assert_eq!(
            delete_in_claude_message(URL),
            format!("Delete it in Claude: {URL}")
        );
        assert_eq!(fixture.messages(), [message]);
        assert_eq!(fixture.published(), None, "the record stays cleared");
        assert_eq!(fixture.job_dirs().len(), 1, "the job is kept");
    }
}

#[gpui::test]
fn unpublish_adopts_a_left_over_result_and_removes_old_jobs_without_one(cx: &mut TestAppContext) {
    let fixture = Fixture::new(None, cx);
    let left = fixture.seed_job("left", RequestMode::Create, START - 30, Some(&created(URL)));
    let old = fixture.seed_job("old", RequestMode::Create, START - 1201, None);
    let young = fixture.seed_job("young", RequestMode::Create, START - 1199, None);
    let outcome = fixture.unpublish(false, |_| unreachable!("kept live"), cx);
    assert_eq!(
        outcome,
        UnpublishOutcome::KeptLive {
            url: URL.to_string()
        }
    );
    assert_eq!(
        fixture.messages()[0],
        format!("Recovered an earlier publish: {URL}")
    );
    assert_eq!(
        *fixture.ports.picks.borrow(),
        [("Flow".to_string(), URL.to_string())],
        "the adopted page is the one asked about"
    );
    assert_eq!(fixture.published(), None);
    assert!(!left.exists(), "the adopted job is removed");
    assert!(
        !old.exists(),
        "a job without a result older than twice the timeout is removed"
    );
    assert!(
        !young.exists(),
        "the unpublish removes every job of the diagram"
    );
}

#[gpui::test]
fn unpublish_removes_pending_jobs_so_a_late_result_is_not_adopted(cx: &mut TestAppContext) {
    let fixture = Fixture::new(Some(record(URL, "t1")), cx);
    let pending = fixture.seed_job("pending", update_mode(), START - 30, None);
    let outcome = fixture.unpublish(false, |_| unreachable!("kept live"), cx);
    assert_eq!(
        outcome,
        UnpublishOutcome::KeptLive {
            url: URL.to_string()
        }
    );
    assert!(!pending.exists(), "the pending job is removed");

    // A late result of the removed job has no request beside it, so the next publish ignores it.
    std::fs::create_dir_all(&pending).unwrap();
    std::fs::write(
        pending.join(RESULT_FILE),
        b"{\"schema\":1,\"action\":\"updated\"}",
    )
    .unwrap();
    fixture.clock.advance(Duration::from_secs(5));
    fixture.ports.go_on.set(false);
    let outcome = fixture.publish(|_| unreachable!("cancelled"), cx);
    assert_eq!(outcome, PublishOutcome::Cancelled);
    assert_eq!(fixture.published(), None, "nothing is adopted");
    assert!(
        fixture
            .messages()
            .iter()
            .all(|text| !text.starts_with("Recovered")),
        "{:?}",
        fixture.messages()
    );
}

#[gpui::test]
fn unpublish_during_a_publish_of_the_same_diagram_is_refused(cx: &mut TestAppContext) {
    let fixture = Fixture::new(Some(record(URL, "t1")), cx);
    let publishing = fixture.start(cx);
    assert!(publishing.request.is_some());
    let refused = fixture.unpublish(true, |_| unreachable!("no run starts"), cx);
    let expected = RunError::AlreadyRunning {
        title: "Flow".to_string(),
    }
    .to_string();
    assert_eq!(refused, UnpublishOutcome::Refused(expected.clone()));
    assert!(fixture.ports.picks.borrow().is_empty());
    assert_eq!(
        fixture.published(),
        Some(record(URL, "t1")),
        "the record is kept"
    );
    publishing.answer(|request| Ok(result_json(request, "updated", URL)), cx);

    // And a publish while an unpublish asks is refused too.
    let (answer, gate) = oneshot::channel();
    *fixture.ports.pick_gate.borrow_mut() = Some(gate);
    let task = cx.update(|cx| unpublish(fixture.target.clone(), fixture.env(), cx));
    cx.run_until_parked();
    let second = fixture.start(cx);
    assert!(second.request.is_none());
    assert_eq!(
        second.answer(|_| unreachable!("no run starts"), cx),
        PublishOutcome::Refused(expected)
    );
    answer.send(false).unwrap();
    cx.run_until_parked();
    assert!(matches!(
        cx.foreground_executor().block_on(task),
        UnpublishOutcome::KeptLive { .. }
    ));
}

#[gpui::test]
fn flow_a_second_publish_of_the_diagram_is_refused_while_one_goes(cx: &mut TestAppContext) {
    let fixture = Fixture::new(None, cx);
    let first = fixture.start(cx);
    assert!(first.request.is_some());
    let second = fixture.start(cx);
    assert!(second.request.is_none());
    let refused = second.answer(|_| unreachable!("no run starts"), cx);
    let expected = RunError::AlreadyRunning {
        title: "Flow".to_string(),
    }
    .to_string();
    assert_eq!(refused, PublishOutcome::Refused(expected));
    assert_eq!(fixture.runner.jobs.borrow().len(), 1);
    assert_eq!(fixture.ports.builds.get(), 1, "the second built nothing");

    let outcome = first.answer(|request| Ok(created(URL)(request)), cx);
    assert!(matches!(outcome, PublishOutcome::Published { .. }));
    // Once the first is done, the diagram can be published again.
    fixture.ports.go_on.set(false);
    assert_eq!(
        fixture.publish(|_| unreachable!("cancelled"), cx),
        PublishOutcome::Cancelled
    );
}

#[gpui::test]
fn flow_a_canvas_edit_during_the_run_is_kept(cx: &mut TestAppContext) {
    let fixture = Fixture::new(None, cx);
    let running = fixture.start(cx);
    let edit = fixture.store.update(cx, |store, cx| {
        store.edit(
            &fixture.target.task_dir,
            "flow",
            vec![DiagramEdit::Nudge {
                id: "a".to_string(),
                dx: 25,
                dy: 0,
            }],
            cx,
        )
    });
    cx.run_until_parked();
    cx.foreground_executor().block_on(edit).unwrap();
    let outcome = running.answer(|request| Ok(created(URL)(request)), cx);
    assert!(matches!(outcome, PublishOutcome::Published { .. }));
    assert_eq!(
        fixture.x_of("a"),
        25,
        "the edit made during the run is kept"
    );
    assert_eq!(fixture.published().unwrap().url.as_deref(), Some(URL));
}

#[gpui::test]
fn flow_refusals_write_and_start_nothing(cx: &mut TestAppContext) {
    let fixture = Fixture::new(None, cx);
    fixture.ports.human_only.set(true);
    assert_eq!(
        fixture.publish(|_| unreachable!(), cx),
        PublishOutcome::Refused(human_only_message("Flow"))
    );
    assert_eq!(
        human_only_message("Flow"),
        "Flow is human-only; share it with `C-c d h` to publish"
    );
    fixture.ports.human_only.set(false);

    fixture.runner.claude_missing.set(true);
    assert_eq!(
        fixture.publish(|_| unreachable!(), cx),
        PublishOutcome::Refused(RunError::ClaudeOnly.to_string())
    );
    fixture.runner.claude_missing.set(false);

    fixture.runner.skill_too_old.set(true);
    assert!(matches!(
        fixture.publish(|_| unreachable!(), cx),
        PublishOutcome::Refused(_)
    ));

    assert_eq!(fixture.ports.builds.get(), 0);
    assert!(fixture.ports.confirms.borrow().is_empty());
    assert!(fixture.runner.jobs.borrow().is_empty());
    assert!(!fixture.jobs_dir().exists());
    assert_eq!(fixture.published(), None);
}
