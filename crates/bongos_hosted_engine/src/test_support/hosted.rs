//! Fixtures of the hosted-mode tests: project repositories, pass records and stores of fixed
//! records, shared by the tests of the github host and the hosted dispatcher.

use std::sync::Arc;

use bongos_hosted::dispatch::{
    LaneSeen, PASS_RECORD, PassRecord, PassStore, PassWrite, Records, Stored,
};
use bongos_lanes_model::{NodeProgress, Progress, ProgressLifecycle};
use bongos_project_repo::{
    Git, Identity, Location, MAIN_BRANCH, ProjectRepo, StateApplyHooks, StateHandle, StateStore,
};
use bongos_project_repo_model::authority::{EngineId, RecordKey};
use futures::executor::block_on;
use tempfile::TempDir;

pub const GITHUB_AUTHORITY: &str = "schema = 1\nid = \"project-1\"\ntitle = \"Invoicing\"\n[authority]\nsystem = \"github\"\nhandoff = 1\n";
pub const LOCAL_AUTHORITY: &str = "schema = 1\nid = \"project-1\"\ntitle = \"Invoicing\"\n";

/// A project repository inside `root` whose `definitions/` holds `files`, committed on `main`
/// once, with its state store open for writing.
pub fn project(root: &TempDir, files: &[(&str, &str)]) -> ProjectRepo {
    let folder = root.path().join("project");
    let state = folder.join("state");
    std::fs::create_dir_all(&state).unwrap();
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
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, text).unwrap();
    }
    std::fs::create_dir_all(&location.files).unwrap();
    let git = Git::locate().expect("git is installed").isolated();
    block_on(async {
        git.init_repo(&location.repository, MAIN_BRANCH)
            .await
            .unwrap();
        git.commit_all(&location.repository, "create", &Identity::default())
            .await
            .unwrap();
    });
    let writer =
        Arc::new(StateStore::open_writer_with_hooks(&location, &StateApplyHooks::new()).unwrap());
    ProjectRepo::new(location, git).with_state(StateHandle::Writer(writer))
}

/// Makes the hosted services of this app the production ones with `preflight` as the runner
/// preflight of `github preflight`.
pub fn set_runner_preflight(
    preflight: impl Fn(&str, &mut gpui::App) -> gpui::Task<Result<(), String>> + 'static,
    cx: &mut gpui::App,
) {
    use bongos_hosted_model::parts::Gated;
    let mut parts = crate::parts::HostedParts::production();
    parts.job.preflight = std::rc::Rc::new(move |project, cx| Gated::On(preflight(project, cx)));
    cx.set_global(crate::parts::HostedServices::new(parts));
}

pub fn main_commit(repo: &ProjectRepo) -> String {
    block_on(
        repo.git()
            .run(&repo.location().repository, &["rev-parse", MAIN_BRANCH]),
    )
    .unwrap()
    .trim()
    .to_string()
}

/// The records of hosted lane `hosted-build-1/build-1` working task `t1` in provider run 6501,
/// silent since its record was first seen an hour before `now`.
pub fn silent_lane(now: u64) -> Records {
    let runner = 7_000_000_000_000_i64;
    let minute = 60_000;
    let progress = Progress {
        lifecycle: ProgressLifecycle::Running,
        started_at: Some(runner),
        progress_at: Some(runner + minute),
        last_event_at: Some(runner + minute),
        checked: true,
        nodes: vec![NodeProgress {
            key: "build".into(),
            attempt: Some(1),
            try_started_at: Some(runner),
            last_output_at: Some(runner + minute),
            ..NodeProgress::default()
        }],
        ..Progress::default()
    };
    let engine = EngineId::new("hosted-build-1").unwrap();
    let stored = |version: &str, body: String| Stored {
        version: version.into(),
        body,
    };
    let mut records = Records::new();
    let mut lane = toml::Table::new();
    lane.insert("task".into(), "t1".into());
    lane.insert("progress".into(), toml::Value::try_from(&progress).unwrap());
    records.insert(
        RecordKey::Lane {
            engine,
            lane: "build-1".into(),
        },
        stored("lane-v", toml::to_string(&lane).unwrap()),
    );
    let claim = "engine = \"hosted-build-1\"\nlane = \"build-1\"\nstate = \"active\"\n\
         [run]\nrun_id = \"6501\"\nattempt = 1\nurl = \"https://example.invalid/runs/6501\"\n";
    records.insert(
        RecordKey::Task("t1".into()),
        stored("task-v", claim.to_string()),
    );
    let pass = PassRecord {
        at: now - 3600,
        lanes_seen: vec![LaneSeen {
            lane: "hosted-build-1/build-1".into(),
            version: "lane-v".into(),
            at: now - 3600,
            ..LaneSeen::default()
        }],
        ..PassRecord::default()
    };
    records.insert(
        RecordKey::Hosted(PASS_RECORD.into()),
        stored("pass-v", pass.to_toml_string()),
    );
    records
}

/// A store with no records that refuses every write.
pub struct NoStore;

impl PassStore for NoStore {
    fn read_fresh(&self, _keys: &[RecordKey]) -> Result<Records, String> {
        Ok(Records::new())
    }

    fn list_hosted(&self) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }

    fn swap(&self, _writes: Vec<PassWrite>) -> Result<(), String> {
        Err("no writes here".into())
    }
}

/// The stops a step fired through its triggers, kept for the test to read.
#[derive(Clone, Default)]
pub struct RecordingTriggers(
    pub Arc<std::sync::Mutex<Vec<bongos_hosted_model::healing::StopFacts>>>,
);

impl bongos_hosted_model::healing::StopTriggers for RecordingTriggers {
    fn fire(
        &mut self,
        stop: &bongos_hosted_model::healing::StopFacts,
    ) -> Result<Vec<bongos_hosted_model::healing::StopFired>, String> {
        self.0.lock().unwrap().push(stop.clone());
        Ok(vec![bongos_hosted_model::healing::StopFired {
            trigger: "page".into(),
            item: "alerts#1".into(),
            folded: false,
        }])
    }
}

/// A store of fixed records for a pass that writes nothing it reads back.
pub struct Held(pub Records);

impl bongos_hosted::dispatch::PassStore for Held {
    fn read_fresh(&self, keys: &[RecordKey]) -> Result<Records, String> {
        Ok(keys
            .iter()
            .filter_map(|key| Some((key.clone(), self.0.get(key)?.clone())))
            .collect())
    }

    fn list_hosted(&self) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }

    fn swap(&self, _writes: Vec<bongos_hosted::dispatch::PassWrite>) -> Result<(), String> {
        Ok(())
    }
}

pub fn lane_run(id: u64, name: &str, status: &str) -> bongos_forge::RunInfo {
    bongos_forge::RunInfo {
        id,
        status: status.into(),
        conclusion: None,
        attempt: 1,
        workflow: "bongos-lane-build.yml".into(),
        url: format!("https://example.invalid/runs/{id}"),
        created_at: "2027-01-15T08:00:00Z".into(),
        name: name.into(),
    }
}
