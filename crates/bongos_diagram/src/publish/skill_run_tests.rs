//! The skill runner against a fake chat port, on the test executor: refusals before anything is
//! written or started, seeding, the stable read of the result file, the timeout and the run guard.

use std::cell::RefCell;
use std::fs;
use std::path::Path;
use std::rc::Rc;
use std::time::Duration;

use bongos_chat::model::{PUBLISH_TYPE, SKILLS_DIR};
use bongos_diagram_share::result::{
    MIN_SKILL_VERSION, PublishRequest, RequestMode, SKILL_MD, request_line,
};
use gpui::{App, BorrowAppContext as _, Task, TestAppContext};
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;

use super::fake::FakeSkillRunner;
use super::*;

#[derive(Default)]
struct FakePort {
    unhealthy: bool,
    roots: Option<SkillRoots>,
    start_error: Option<String>,
    send_error: Option<String>,
    write_on_send: RefCell<Option<(String, Vec<u8>)>>,
    result_existed_on_send: RefCell<Option<bool>>,
    starts: RefCell<Vec<String>>,
    sends: RefCell<Vec<(String, String)>>,
}

impl ChatPort for FakePort {
    fn claude_healthy(&self, _cx: &App) -> bool {
        !self.unhealthy
    }

    fn roots(&self, _cx: &App) -> Option<SkillRoots> {
        self.roots.clone()
    }

    fn start(&self, task_id: &str, _cx: &mut App) -> Task<Result<String, String>> {
        self.starts.borrow_mut().push(task_id.to_string());
        Task::ready(match &self.start_error {
            Some(error) => Err(error.clone()),
            None => Ok(format!("chat-{}", self.starts.borrow().len())),
        })
    }

    fn send(&self, chat_id: &str, text: String, _cx: &mut App) -> Task<Result<(), String>> {
        if let Some((path, bytes)) = &*self.write_on_send.borrow() {
            *self.result_existed_on_send.borrow_mut() = Some(Path::new(path).exists());
            fs::write(path, bytes).unwrap();
        }
        self.sends.borrow_mut().push((chat_id.to_string(), text));
        Task::ready(match &self.send_error {
            Some(error) => Err(error.clone()),
            None => Ok(()),
        })
    }
}

struct Fixture {
    temp: TempDir,
    port: Rc<FakePort>,
}

impl Fixture {
    fn new(change: impl FnOnce(&mut FakePort)) -> Self {
        let temp = TempDir::new().unwrap();
        let mut port = FakePort {
            roots: Some(SkillRoots {
                types_root: temp.path().join("chat-types"),
                claude_home: temp.path().join("home").join(".claude"),
            }),
            ..FakePort::default()
        };
        change(&mut port);
        Self {
            temp,
            port: Rc::new(port),
        }
    }

    fn types_root(&self) -> std::path::PathBuf {
        self.temp.path().join("chat-types")
    }

    fn skill_file(&self) -> std::path::PathBuf {
        self.types_root()
            .join(SKILLS_DIR)
            .join(SKILL_NAME)
            .join("SKILL.md")
    }

    fn job(&self, slug: &str) -> SkillJob {
        let job_dir = self.temp.path().join("jobs").join(slug);
        SkillJob {
            request: PublishRequest {
                schema: 1,
                nonce: format!("nonce-{slug}"),
                mode: RequestMode::Create,
                html: job_dir.join("page.html").display().to_string(),
                result: job_dir.join("result.json").display().to_string(),
                started: None,
                task: None,
                slug: None,
            },
            job_dir,
            task_id: "t1".to_string(),
            task_dir: self.temp.path().join("task"),
            slug: slug.to_string(),
            title: format!("Diagram {slug}"),
        }
    }

    fn runner(&self) -> ChatSkillRunner {
        ChatSkillRunner::new(self.port.clone())
    }

    fn starts(&self) -> usize {
        self.port.starts.borrow().len()
    }
}

type Outcome = Rc<RefCell<Option<Result<Vec<u8>, RunError>>>>;

/// Runs `job` and keeps its outcome once the run ends.
fn start(runner: &ChatSkillRunner, job: SkillJob, cx: &mut TestAppContext) -> Outcome {
    let outcome: Outcome = Rc::default();
    let task = cx.update(|cx| runner.run(job, cx));
    let kept = outcome.clone();
    cx.foreground_executor()
        .spawn(async move { *kept.borrow_mut() = Some(task.await) })
        .detach();
    cx.run_until_parked();
    outcome
}

fn set_timeout(secs: u32, cx: &mut TestAppContext) {
    cx.update(|cx| {
        if !cx.has_global::<SettingsStore>() {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
            DiagramSettings::register(cx);
        }
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                content.diagram.get_or_insert_default().publish_timeout_secs = Some(secs);
            });
        });
    });
}

fn advance(cx: &mut TestAppContext, by: Duration) {
    cx.executor().advance_clock(by);
    cx.run_until_parked();
}

fn write_result(path: &str, bytes: &[u8]) {
    fs::write(path, bytes).unwrap();
}

fn install(path: &Path, text: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, text).unwrap();
}

#[gpui::test]
fn skill_run_too_old_skill_stops_before_any_chat_starts(cx: &mut TestAppContext) {
    let fixture = Fixture::new(|_| {});
    install(
        &fixture.skill_file(),
        "---\nname: publish-diagram\nversion: 0\n---\n",
    );
    let job = fixture.job("too-old");
    let job_dir = job.job_dir.clone();

    let outcome = start(&fixture.runner(), job, cx);

    let error = outcome.borrow().clone().unwrap().unwrap_err();
    assert_eq!(
        error,
        RunError::SkillTooOld {
            path: fixture.skill_file(),
            version: 0,
            min: MIN_SKILL_VERSION,
        }
    );
    assert_eq!(
        error.to_string(),
        format!(
            "The publish-diagram skill at {} is version 0; bongos needs {MIN_SKILL_VERSION}. \
             Remove {} to restore the shipped skill.",
            fixture.skill_file().display(),
            fixture.skill_file().parent().unwrap().display()
        )
    );
    assert_eq!(fixture.starts(), 0);
    assert!(!job_dir.join(REQUEST_FILE).exists());
    // The installed skill was not replaced.
    assert!(
        fs::read_to_string(fixture.skill_file())
            .unwrap()
            .contains("version: 0")
    );
}

#[gpui::test]
fn skill_run_unversioned_skill_is_too_old(cx: &mut TestAppContext) {
    let fixture = Fixture::new(|_| {});
    install(&fixture.skill_file(), "# no front matter\n");
    let outcome = start(&fixture.runner(), fixture.job("unversioned"), cx);
    assert!(matches!(
        outcome.borrow().clone().unwrap(),
        Err(RunError::SkillTooOld { version: 0, .. })
    ));
    assert_eq!(fixture.starts(), 0);
}

#[gpui::test]
fn skill_run_claude_unhealthy_is_claude_only(cx: &mut TestAppContext) {
    let fixture = Fixture::new(|port| port.unhealthy = true);
    let job = fixture.job("unhealthy");
    let job_dir = job.job_dir.clone();

    let outcome = start(&fixture.runner(), job, cx);

    let error = outcome.borrow().clone().unwrap().unwrap_err();
    assert_eq!(error, RunError::ClaudeOnly);
    assert_eq!(
        error.to_string(),
        "Publishing is Claude-only: set up Claude (chats.agents.claude.command). \
         `diagram: export` still writes HTML."
    );
    assert_eq!(fixture.starts(), 0);
    assert!(!job_dir.exists());
    assert!(!fixture.types_root().exists());
    assert!(!RunGuard::is_held(
        &fixture.temp.path().join("task"),
        "unhealthy"
    ));
}

#[gpui::test]
fn skill_run_reads_a_result_written_in_two_parts_once_stable(cx: &mut TestAppContext) {
    set_timeout(60, cx);
    let fixture = Fixture::new(|_| {});
    let job = fixture.job("two-parts");
    let result = job.request.result.clone();

    let outcome = start(&fixture.runner(), job, cx);
    assert!(outcome.borrow().is_none());

    write_result(&result, b"{\"schema\":1,");
    advance(cx, POLL_INTERVAL);
    assert!(outcome.borrow().is_none());

    write_result(&result, b"{\"schema\":1,\"status\":\"ok\"}");
    advance(cx, POLL_INTERVAL);
    // The second part was seen once; it is not stable yet.
    assert!(outcome.borrow().is_none());

    advance(cx, POLL_INTERVAL);
    assert_eq!(
        outcome.borrow().clone().unwrap(),
        Ok(b"{\"schema\":1,\"status\":\"ok\"}".to_vec())
    );
}

#[gpui::test]
fn skill_run_stale_result_from_an_earlier_run_is_not_returned(cx: &mut TestAppContext) {
    set_timeout(60, cx);
    let fixture = Fixture::new(|_| {});
    let job = fixture.job("stale");
    let result = job.request.result.clone();
    *fixture.port.write_on_send.borrow_mut() = Some((result.clone(), b"fresh".to_vec()));
    let task_dir = job.task_dir.clone();
    fs::create_dir_all(&job.job_dir).unwrap();
    write_result(&result, b"stale");

    let outcome = start(&fixture.runner(), job, cx);
    // The stale file was removed before the request was sent; the fresh one is not stable yet.
    assert!(outcome.borrow().is_none());
    assert_eq!(*fixture.port.result_existed_on_send.borrow(), Some(false));
    assert_eq!(fs::read(&result).unwrap(), b"fresh");

    advance(cx, POLL_INTERVAL);
    assert_eq!(outcome.borrow().clone().unwrap(), Ok(b"fresh".to_vec()));
    assert!(!RunGuard::is_held(&task_dir, "stale"));
}

#[gpui::test]
fn skill_run_no_result_by_the_timeout_is_timeout(cx: &mut TestAppContext) {
    set_timeout(3, cx);
    let fixture = Fixture::new(|_| {});
    let job = fixture.job("timeout");
    let (task_dir, job_dir) = (job.task_dir.clone(), job.job_dir.clone());

    let outcome = start(&fixture.runner(), job, cx);
    advance(cx, Duration::from_millis(2500));
    assert!(outcome.borrow().is_none());
    assert!(RunGuard::is_held(&task_dir, "timeout"));

    advance(cx, POLL_INTERVAL);
    assert_eq!(
        outcome.borrow().clone().unwrap(),
        Err(RunError::Timeout { secs: 3 })
    );
    assert!(!RunGuard::is_held(&task_dir, "timeout"));
    // The job directory and the chat are left as they are.
    assert!(job_dir.join(REQUEST_FILE).exists());
    assert_eq!(fixture.starts(), 1);
}

#[gpui::test]
fn skill_run_second_run_on_one_diagram_is_refused_and_another_runs(cx: &mut TestAppContext) {
    set_timeout(60, cx);
    let fixture = Fixture::new(|_| {});
    let runner = fixture.runner();
    let first = fixture.job("same");
    let result = first.request.result.clone();
    let task_dir = first.task_dir.clone();

    let outcome = start(&runner, first, cx);
    assert!(outcome.borrow().is_none());

    let again = start(&runner, fixture.job("same"), cx);
    let error = again.borrow().clone().unwrap().unwrap_err();
    assert_eq!(
        error,
        RunError::AlreadyRunning {
            title: "Diagram same".to_string()
        }
    );
    assert_eq!(error.to_string(), "Already publishing Diagram same");
    assert_eq!(fixture.starts(), 1);

    let other = start(&runner, fixture.job("other"), cx);
    assert!(other.borrow().is_none());
    assert_eq!(fixture.starts(), 2);

    // After the first run succeeds the guard is released and the diagram can run again.
    write_result(&result, b"done");
    advance(cx, POLL_INTERVAL);
    advance(cx, POLL_INTERVAL);
    assert_eq!(outcome.borrow().clone().unwrap(), Ok(b"done".to_vec()));
    assert!(!RunGuard::is_held(&task_dir, "same"));
    assert!(RunGuard::is_held(&task_dir, "other"));

    let third = start(&runner, fixture.job("same"), cx);
    assert!(third.borrow().is_none());
    assert_eq!(fixture.starts(), 3);
}

#[gpui::test]
fn skill_run_first_use_seeds_the_types_and_the_skill_then_runs(cx: &mut TestAppContext) {
    set_timeout(60, cx);
    let fixture = Fixture::new(|_| {});
    let job = fixture.job("seeded");
    let request = job.request.clone();
    let request_path = job.job_dir.join(REQUEST_FILE);

    let outcome = start(&fixture.runner(), job, cx);
    assert!(outcome.borrow().is_none());

    let publish = fixture.types_root().join(PUBLISH_TYPE);
    assert!(publish.join("type.toml").is_file());
    assert!(publish.join("context.md").is_file());
    assert_eq!(fs::read_to_string(fixture.skill_file()).unwrap(), SKILL_MD);

    let written: PublishRequest =
        serde_json::from_slice(&fs::read(&request_path).unwrap()).unwrap();
    assert_eq!(written, request);
    assert_eq!(*fixture.port.starts.borrow(), ["t1"]);
    assert_eq!(
        *fixture.port.sends.borrow(),
        [("chat-1".to_string(), request_line(&request_path))]
    );
}

#[gpui::test]
fn skill_run_transient_send_failure_leaves_the_job_dir(cx: &mut TestAppContext) {
    let fixture = Fixture::new(|port| port.send_error = Some("not running".to_string()));
    let job = fixture.job("send-fails");
    let (task_dir, job_dir) = (job.task_dir.clone(), job.job_dir.clone());

    let outcome = start(&fixture.runner(), job, cx);

    let error = outcome.borrow().clone().unwrap().unwrap_err();
    assert_eq!(error, RunError::Send("not running".to_string()));
    assert!(error.is_transient());
    assert!(job_dir.join(REQUEST_FILE).exists());
    assert!(!RunGuard::is_held(&task_dir, "send-fails"));
}

#[gpui::test]
fn skill_run_transient_start_failure_sends_nothing(cx: &mut TestAppContext) {
    let fixture = Fixture::new(|port| port.start_error = Some("no project".to_string()));
    let job = fixture.job("start-fails");
    let task_dir = job.task_dir.clone();

    let outcome = start(&fixture.runner(), job, cx);

    assert_eq!(
        outcome.borrow().clone().unwrap(),
        Err(RunError::Start("no project".to_string()))
    );
    assert!(fixture.port.sends.borrow().is_empty());
    assert!(!RunGuard::is_held(&task_dir, "start-fails"));
}

#[test]
fn skill_run_install_never_replaces_a_skill() {
    let temp = TempDir::new().unwrap();
    install_skill(temp.path()).unwrap();
    let path = temp
        .path()
        .join(SKILLS_DIR)
        .join(SKILL_NAME)
        .join("SKILL.md");
    assert_eq!(fs::read_to_string(&path).unwrap(), SKILL_MD);
    fs::write(&path, "mine").unwrap();
    install_skill(temp.path()).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), "mine");
}

#[gpui::test]
fn skill_run_fake_runner_answers_in_order(cx: &mut TestAppContext) {
    let fixture = Fixture::new(|_| {});
    let fake = FakeSkillRunner::default();
    fake.answers.borrow_mut().push_back(Ok(b"one".to_vec()));
    let first = cx.update(|cx| fake.run(fixture.job("a"), cx));
    let second = cx.update(|cx| fake.run(fixture.job("b"), cx));
    let outcomes = cx
        .foreground_executor()
        .spawn(async move { (first.await, second.await) });
    cx.run_until_parked();
    let (first, second) = futures::FutureExt::now_or_never(outcomes).unwrap();
    assert_eq!(first, Ok(b"one".to_vec()));
    assert!(matches!(second, Err(RunError::Timeout { .. })));
    assert_eq!(fake.jobs.borrow().len(), 2);
}
