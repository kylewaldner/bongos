//! Test doubles and fixtures for the checks engine. The part in this file and in [`fakes`] needs
//! only the crate's normal dependencies, so other crates can use it through the `test-support`
//! feature; what needs a dev-dependency is in `local` and is only for this crate's own tests.

pub mod fakes;
#[cfg(test)]
mod local;

#[cfg(test)]
pub(crate) use local::*;

use bongos_checks_model::EvidenceRecord;
use bongos_checks_model::evidence::{Output, StartedBy, TreeKind, Variant};
use bongos_checks_model::verdict::Verdict;
use bongos_project_repo::{LandingResult, ProjectRepo, WorkingCopy};
use futures::executor::block_on;

/// The text of the project definition every fixture project has.
pub const PROJECT_TOML: &str = "schema = 1\nid = \"project-1\"\ntitle = \"Invoicing\"\n";

/// The text of a task definition of `kind` other, followed by `extra`.
pub fn definition_toml(id: &str, goal: &str, extra: &str) -> String {
    format!(
        "schema = 1\nid = \"{id}\"\ngoal = \"{goal}\"\nkind = \"other\"\n\
         created = 2026-01-01T10:00:00Z\n{extra}"
    )
}

/// The fixed instant the fixtures act at.
pub fn start() -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::parse_from_rfc3339("2026-03-01T10:00:00Z")
        .unwrap()
        .with_timezone(&chrono::Utc)
}

/// Writes `text` at `relative` under the working copy's `definitions/`.
pub fn write_definition(copy: &WorkingCopy, relative: &str, text: &str) {
    let path = copy.path.join("definitions").join(relative);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// The commit `main` names in the project repository.
pub fn main_commit(repo: &ProjectRepo) -> String {
    block_on(
        repo.git()
            .run(&repo.location().repository, &["rev-parse", "main"]),
    )
    .unwrap()
}

/// The reasons of a refused landing, or a panic naming the result.
pub fn refusals(result: LandingResult) -> Vec<String> {
    match result {
        LandingResult::Refused { reasons } => reasons.iter().map(ToString::to_string).collect(),
        other => panic!("expected a refusal, got {other:?}"),
    }
}

/// A finished record of task `task_id`'s check `check` on tree `tree_key`.
pub fn record(task_id: &str, tree_key: &str, check: &str, id: &str) -> EvidenceRecord {
    EvidenceRecord {
        id: id.to_string(),
        task_id: task_id.to_string(),
        check: check.to_string(),
        digest: "d1".to_string(),
        tree_key: tree_key.to_string(),
        tree: TreeKind::Tip,
        base: None,
        key_inputs: "k1".to_string(),
        variant: Variant {
            scope: bongos_checks_model::evidence::Scope::Items {
                digest: "s1".to_string(),
                count: 6,
            },
            parts: 1,
            params: None,
        },
        pin_commit: "c1".to_string(),
        master_path: "/pin/master".to_string(),
        command: vec!["make".to_string(), "test".to_string()],
        started: "2026-03-01T10:00:00Z".to_string(),
        ended: Some("2026-03-01T10:00:02Z".to_string()),
        duration_ms: Some(2000),
        verdict: Verdict::Pass,
        reason: None,
        exit: Some(bongos_checks_model::Exit::Code(0)),
        summary: Some("6 passed".to_string()),
        failing: Vec::new(),
        scope_reason: None,
        started_by: StartedBy::Person,
        parts: Vec::new(),
        flaky: None,
        origin: None,
        project_run: None,
        platform: bongos_checks_model::flaky::Platform::default(),
        output: Output::Path("checks/out.txt".to_string()),
        cut: 0,
    }
}

/// Writes `contents` to `name` inside `directory`, creating parent folders.
pub fn write_file(directory: &std::path::Path, name: &str, contents: &str) {
    let path = directory.join(name);
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, contents).unwrap();
}

/// What [`FakeTrees::second_tree`] answers for one repository.
#[derive(Clone, Debug)]
pub enum FakeSecond {
    /// Lends the tree at `path` with `env`; `Busy` while that lease lives.
    Lease {
        path: std::path::PathBuf,
        env: Vec<(String, String)>,
    },
    Busy,
    Unavailable,
}

/// The state of a [`FakeTrees`], set and read by the test.
#[derive(Default)]
pub struct FakeTreesState {
    pub tips: std::collections::BTreeMap<String, std::path::PathBuf>,
    pub envs: std::collections::BTreeMap<String, Vec<(String, String)>>,
    /// A repository with no entry is `Unavailable`.
    pub second: std::collections::BTreeMap<String, FakeSecond>,
    /// Every repository `second_tree` was asked for, in order.
    pub asked: Vec<String>,
    /// Every repository a lease was handed out for, in order.
    pub leased: Vec<String>,
    /// Every repository whose lease was dropped, in order, once per lease.
    pub released: Vec<String>,
    /// The repositories leased now.
    pub held: std::collections::BTreeSet<String>,
}

/// A [`crate::trees::TaskTrees`] over the repositories the test names; a lease records its
/// release when it is dropped.
#[derive(Clone, Default)]
pub struct FakeTrees(pub std::rc::Rc<std::cell::RefCell<FakeTreesState>>);

impl FakeTrees {
    pub fn state(&self) -> std::cell::RefMut<'_, FakeTreesState> {
        self.0.borrow_mut()
    }
}

impl crate::trees::TaskTrees for FakeTrees {
    fn tip(&self, _: &str, repo: &str) -> Option<std::path::PathBuf> {
        self.0.borrow().tips.get(repo).cloned()
    }

    fn second_tree(&self, _: &str, repo: &str) -> crate::trees::SecondTree {
        let mut state = self.0.borrow_mut();
        state.asked.push(repo.to_string());
        if state.held.contains(repo) {
            return crate::trees::SecondTree::Busy;
        }
        match state.second.get(repo).cloned() {
            Some(FakeSecond::Lease { path, env }) => {
                state.held.insert(repo.to_string());
                state.leased.push(repo.to_string());
                crate::trees::SecondTree::Lease(Box::new(FakeLease {
                    repo: repo.to_string(),
                    path,
                    env,
                    state: self.0.clone(),
                }))
            }
            Some(FakeSecond::Busy) => crate::trees::SecondTree::Busy,
            Some(FakeSecond::Unavailable) | None => crate::trees::SecondTree::Unavailable,
        }
    }

    fn env(&self, _: &str, repo: &str) -> Vec<(String, String)> {
        self.0.borrow().envs.get(repo).cloned().unwrap_or_default()
    }
}

struct FakeLease {
    repo: String,
    path: std::path::PathBuf,
    env: Vec<(String, String)>,
    state: std::rc::Rc<std::cell::RefCell<FakeTreesState>>,
}

impl crate::trees::SecondTreeLease for FakeLease {
    fn path(&self) -> &std::path::Path {
        &self.path
    }

    fn env(&self) -> Vec<(String, String)> {
        self.env.clone()
    }
}

impl Drop for FakeLease {
    fn drop(&mut self) {
        let mut state = self.state.borrow_mut();
        state.held.remove(&self.repo);
        state.released.push(self.repo.clone());
    }
}
