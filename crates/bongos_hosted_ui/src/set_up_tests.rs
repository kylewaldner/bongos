use std::cell::{Cell, RefCell};
use std::time::Duration;

use bongos_forge::{CallOptions, FakeForge, FileContent, ForgeError, RepoInfo, RepoRef};
use bongos_hosted::dispatch::VerifyRecord;
use bongos_hosted::job::JobClock;
use bongos_hosted::scrub::{Scrub, for_plan};
use bongos_hosted::set_up::{Outcome, Refusal, Report, Step};
use bongos_hosted::verify_job::VERIFY_WORKFLOW;
use bongos_hosted_model::generate::{FileTarget, GeneratedFile};
use bongos_hosted_model::plan::fixtures::private_with_host;

use crate::set_up::{
    VERIFY_TIMES, files_not_landed_line, refusal_text, report_text, verify_after_set_up_with,
};

/// A clock that only moves when the code under test sleeps.
struct StepClock {
    now: Cell<Duration>,
    sleeps: Cell<u32>,
}

impl JobClock for StepClock {
    fn now(&self) -> Duration {
        self.now.get()
    }
    fn sleep(&self, duration: Duration) {
        self.sleeps.set(self.sleeps.get() + 1);
        self.now.set(self.now.get() + duration);
    }
}

fn clock() -> StepClock {
    StepClock {
        now: Cell::new(Duration::ZERO),
        sleeps: Cell::new(0),
    }
}

fn host_files() -> Vec<GeneratedFile> {
    ["a", "b"]
        .iter()
        .map(|name| GeneratedFile {
            path: format!(".github/workflows/bongos-{name}.yml"),
            content: format!("name: {name}\n"),
            target: FileTarget::WorkflowHost,
        })
        .collect()
}

fn forge_on_main() -> std::sync::Arc<FakeForge> {
    let forge = FakeForge::new();
    forge.push_repo_view(Ok(RepoInfo {
        default_branch: "main".into(),
        visibility: "private".into(),
        private: true,
        allow_merge_commit: false,
        allow_squash_merge: true,
        allow_rebase_merge: false,
    }));
    forge.default_workflow_dispatch(Ok(()));
    forge
}

fn verify_dispatches(forge: &FakeForge) -> Vec<Vec<String>> {
    forge
        .calls()
        .into_iter()
        .filter(|call| call.method == "workflow_dispatch")
        .map(|call| call.args)
        .collect()
}

#[test]
fn verify_is_dispatched_once_the_files_land_on_the_third_poll() {
    let files = host_files();
    let forge = forge_on_main();
    // Two polls while the pull request is open, then both files as generated.
    forge.push_file_view(Err(ForgeError::NotFound));
    forge.push_file_view(Err(ForgeError::NotFound));
    for file in &files {
        forge.push_file_view(Ok(FileContent {
            text: file.content.clone(),
            sha: "s".into(),
        }));
    }
    let host = RepoRef::parse("owner/actions-host").unwrap();
    let clock = clock();
    let reads = RefCell::new(0);
    let mut read = || {
        *reads.borrow_mut() += 1;
        Ok(Some(
            toml::to_string(&VerifyRecord {
                nonce: "n1".into(),
                passed: true,
                ..VerifyRecord::default()
            })
            .unwrap(),
        ))
    };
    let text = verify_after_set_up_with(
        &*forge,
        &CallOptions::default(),
        &host,
        &files,
        &mut read,
        &clock,
        "n1",
        &VERIFY_TIMES,
    );
    assert_eq!(
        verify_dispatches(&forge),
        [vec![
            "owner/actions-host".to_string(),
            VERIFY_WORKFLOW.to_string(),
            "main".to_string(),
            "nonce=n1".to_string(),
        ]]
    );
    // Two waits between the three polls; none once the record was there.
    assert_eq!(clock.sleeps.get(), 2);
    assert_eq!(clock.now(), VERIFY_TIMES.files_poll * 2);
    assert_eq!(*reads.borrow(), 1);
    assert!(
        text.contains("dispatched on owner/actions-host (main) with nonce n1"),
        "{text}"
    );
    assert!(text.contains("verify: passed"), "{text}");
}

#[test]
fn verify_is_not_dispatched_when_the_files_never_land_and_says_to_set_up_again() {
    let files = host_files();
    let forge = forge_on_main();
    forge.default_file_view(Err(ForgeError::NotFound));
    let host = RepoRef::parse("owner/actions-host").unwrap();
    let clock = clock();
    let mut read = || -> Result<Option<String>, String> { panic!("no record is read") };
    let text = verify_after_set_up_with(
        &*forge,
        &CallOptions::default(),
        &host,
        &files,
        &mut read,
        &clock,
        "n1",
        &VERIFY_TIMES,
    );
    assert!(verify_dispatches(&forge).is_empty());
    assert_eq!(text, format!("{}\n", files_not_landed_line(&host)));
    assert!(
        text.contains("set up again once the pull request is merged"),
        "{text}"
    );
    // Bounded: it stopped at the limit.
    assert!(clock.now() >= VERIFY_TIMES.files_limit);
    assert!(clock.now() < VERIFY_TIMES.files_limit + VERIFY_TIMES.files_poll * 2);
}

#[test]
fn the_report_buffer_has_one_line_per_step_and_the_secret_names() {
    let report = Report {
        steps: vec![Step {
            name: "timer environment".into(),
            outcome: Outcome::Failed("access denied".into()),
        }],
        pull_request: None,
        missing_secrets: vec!["WAKE_TOKEN".into()],
    };
    assert_eq!(
        report_text(&report, &Scrub::default()),
        "timer environment: FAILED, access denied\nsecrets to add (names only): WAKE_TOKEN\n"
    );
}

#[test]
fn the_report_buffer_is_scrubbed_but_keeps_the_secret_names() {
    let plan = private_with_host().build().unwrap();
    let project = RepoRef::parse("owner/project").unwrap();
    let scrub = for_plan(&plan, Some(&project), |name| {
        (name == "APP_TOKEN").then(|| "ghp_app123".to_string())
    });
    let report = Report {
        steps: vec![Step {
            name: "push owner/app".into(),
            outcome: Outcome::Failed("denied ghp_app123 on owner/project".into()),
        }],
        pull_request: None,
        missing_secrets: vec!["APP_TOKEN".into()],
    };
    assert_eq!(
        report_text(&report, &scrub),
        "push <repository 2>: FAILED, denied <secret> on <repository 1>\n\
         secrets to add (names only): APP_TOKEN\n"
    );
}

#[test]
fn a_refusal_shows_its_reason() {
    assert!(refusal_text(&Refusal::MissingReleaseSource).contains("release_source"));
}
