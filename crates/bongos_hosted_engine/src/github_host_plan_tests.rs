//! The `github` host verbs over a real project repository in a temporary directory: the preflight
//! and prepare refusals, the hosted views, the planned pick and the plan read at a commit.

use std::rc::Rc;
use std::sync::Arc;

use bongos_definitions_check_model::DefinitionFiles;
use bongos_forge::{CallOptions, FakeForge, RepoRef};
use bongos_hosted::dispatch::{
    DISPATCHER_ENGINE, PASS_RECORD, PassRecord, PassStore, PassWrite, Records, Stored,
};
use bongos_hosted::github_words::AUTHORITY_REFUSAL;
use bongos_hosted_model::HostedSettings;
use bongos_project_repo_model::authority::RecordKey;
use futures::executor::block_on;
use gpui::{Task, TestAppContext};
use tempfile::TempDir;

use crate::job_setup::{preflight, prepare};
use crate::job_verbs::pick_under_budget;
use crate::plan::{load_at, plan_from_files};
use crate::test_support::hosted::{GITHUB_AUTHORITY, Held, LOCAL_AUTHORITY, main_commit, project};
use crate::view::hosted_view;
use bongos_lanes::github_host::{
    PlanSettings, RunnerPreflight, publish_hosted_view, set_runner_preflight,
};

#[gpui::test]
async fn preflight_and_prepare_refuse_under_local_authority(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let root = TempDir::new().unwrap();
    let repo = project(&root, &[("project.toml", LOCAL_AUTHORITY)]);

    let refused = cx.update(|cx| preflight(repo.clone(), cx)).await;
    assert_eq!(refused.unwrap_err().to_string(), AUTHORITY_REFUSAL);
    let refused = cx.update(|cx| prepare(repo.clone(), cx)).await;
    assert_eq!(refused.unwrap_err().to_string(), AUTHORITY_REFUSAL);
}

#[gpui::test]
async fn preflight_runs_the_runner_preflight_that_was_set(cx: &mut TestAppContext) {
    cx.executor().allow_parking();
    let root = TempDir::new().unwrap();
    let repo = project(&root, &[("project.toml", GITHUB_AUTHORITY)]);

    // None set: nothing to run.
    let answer = cx.update(|cx| preflight(repo.clone(), cx)).await.unwrap();
    assert_eq!(answer["message"], "no runner preflight");

    // One that passes, for this project.
    let seen = Rc::new(std::cell::RefCell::new(Vec::new()));
    let passes: RunnerPreflight = {
        let seen = seen.clone();
        Rc::new(move |project, _| {
            seen.borrow_mut().push(project.to_string());
            Task::ready(Ok(()))
        })
    };
    cx.update(|cx| set_runner_preflight(passes, cx));
    let answer = cx.update(|cx| preflight(repo.clone(), cx)).await.unwrap();
    assert_eq!(answer["message"], "the runner preflight passed");
    assert_eq!(*seen.borrow(), ["project-1"]);

    // One that fails: its problems are the error.
    let fails: RunnerPreflight =
        Rc::new(|_, _| Task::ready(Err("gh is not installed".to_string())));
    cx.update(|cx| set_runner_preflight(fails, cx));
    let refused = cx.update(|cx| preflight(repo.clone(), cx)).await;
    assert_eq!(refused.unwrap_err().to_string(), "gh is not installed");
}

#[gpui::test]
fn a_hosted_pass_sets_the_views_of_the_hosted_lanes(cx: &mut TestAppContext) {
    let stored = |body: &str| Stored {
        version: "v".into(),
        body: body.into(),
    };
    let mut records = Records::new();
    records.insert(
        RecordKey::Task("t1".into()),
        stored(
            "engine = \"hosted-build-1\"\nlane = \"build-1\"\nstate = \"active\"\n\
             [run]\nrun_id = \"77\"\nattempt = 1\nurl = \"https://example.invalid/runs/77\"\n",
        ),
    );
    records.insert(RecordKey::Task("t2".into()), stored("state = \"halted\"\n"));
    let mut settings = HostedSettings::default();
    settings.caps.total = 4;
    settings.caps.kinds.insert("build".into(), 1);
    let kinds = vec!["build".to_string()];
    let forge = FakeForge::new();
    forge.default_runs_list(Ok(vec![bongos_forge::RunInfo {
        id: 77,
        status: "in_progress".into(),
        conclusion: None,
        attempt: 1,
        workflow: "bongos-lane-build.yml".into(),
        url: "https://example.invalid/runs/77".into(),
        created_at: "2027-01-15T08:00:00Z".into(),
        name: "bongos build-1".into(),
    }]));
    let options = bongos_hosted::dispatch::PassOptions {
        engine: DISPATCHER_ENGINE.into(),
        report_only: true,
        now: 1_800_000_000,
        settings: settings.clone(),
        kinds: kinds.clone(),
        task_ids: vec!["t1".into(), "t2".into()],
        repo: RepoRef::parse("owner/project").unwrap(),
        git_ref: "main".into(),
        call: CallOptions::default(),
        queues: Vec::new(),
        budget: false,
    };
    let report = bongos_hosted::dispatch::run_pass(
        &Held(records),
        &*forge,
        &mut bongos_hosted::dispatch::EmptySeams,
        &|_| Default::default(),
        &options,
    )
    .unwrap();

    cx.update(|cx| {
        publish_hosted_view("p", hosted_view(&report, &[], &settings, &kinds, false), cx)
    });

    cx.update(|cx| {
        use bongos_lanes::{CapUsage, HostedCapUsage};
        use bongos_lanes::{HostedWait, HostedWaits};
        let usage = |name: &str, live, cap| CapUsage {
            name: name.into(),
            live,
            cap,
        };
        assert_eq!(
            HostedCapUsage::get("p", cx),
            vec![usage("total", 1, 4), usage("build", 1, 1)]
        );
        let waits = HostedWaits::get("p", cx);
        assert!(waits.contains(&HostedWait::CapFull {
            name: "build".into()
        }));
        assert!(waits.contains(&HostedWait::Halted));
        assert!(waits.contains(&HostedWait::RemoteClaim {
            engine: "hosted-build-1".into()
        }));
        let held = bongos_lanes::remote_claims::HeldTasks::get("p", cx);
        assert_eq!(held.len(), 1);
        assert_eq!(held[0].0, "t1");
        let infos = cx.global::<bongos_workflow::runs_panel::HostedRunInfos>();
        assert_eq!(
            infos.0.get("77"),
            Some(&(
                "github".to_string(),
                Some("https://example.invalid/runs/77".to_string())
            ))
        );
    });
}

/// A store that holds a pass record (when it has one) and counts its reads.
struct PassHeld {
    record: Option<String>,
    fails: bool,
    reads: std::cell::Cell<u32>,
}

impl PassStore for PassHeld {
    fn read_fresh(&self, keys: &[RecordKey]) -> Result<Records, String> {
        self.reads.set(self.reads.get() + 1);
        if self.fails {
            return Err("the remote cannot be reached".into());
        }
        Ok(keys
            .iter()
            .filter_map(|key| match (key, &self.record) {
                (RecordKey::Hosted(name), Some(body)) if name == PASS_RECORD => Some((
                    key.clone(),
                    Stored {
                        version: "v1".into(),
                        body: body.clone(),
                    },
                )),
                _ => None,
            })
            .collect())
    }

    fn list_hosted(&self) -> Result<Vec<String>, String> {
        Ok(Vec::new())
    }

    fn swap(&self, _writes: Vec<PassWrite>) -> Result<(), String> {
        Err("no writes here".into())
    }
}

fn pass_with_pick(kind: &str, slot: u32, pick: &str) -> String {
    PassRecord {
        pending: vec![bongos_hosted::dispatch::StartEntry {
            kind: kind.into(),
            slot,
            at: 1_800_000_000,
            firing: None,
            pick: Some(pick.into()),
        }],
        ..PassRecord::default()
    }
    .to_toml_string()
}

#[test]
fn with_the_job_budget_on_the_job_takes_the_planned_pick_of_its_slot() {
    let store = PassHeld {
        record: Some(pass_with_pick("build", 2, "fixes-12")),
        fails: false,
        reads: std::cell::Cell::new(0),
    };
    assert_eq!(
        pick_under_budget(true, &store, "hosted-build-2").as_deref(),
        Some("fixes-12")
    );
    // A slot the pass planned nothing for takes none.
    assert_eq!(pick_under_budget(true, &store, "hosted-build-1"), None);
}

#[test]
fn with_the_job_budget_off_the_planned_pick_is_ignored_and_the_record_is_not_read() {
    let store = PassHeld {
        record: Some(pass_with_pick("build", 2, "fixes-12")),
        fails: false,
        reads: std::cell::Cell::new(0),
    };
    assert_eq!(pick_under_budget(false, &store, "hosted-build-2"), None);
    assert_eq!(store.reads.get(), 0);
}

#[test]
fn an_unreadable_pass_record_leaves_the_job_no_planned_pick() {
    let failing = PassHeld {
        record: Some(pass_with_pick("build", 1, "fixes-12")),
        fails: true,
        reads: std::cell::Cell::new(0),
    };
    assert_eq!(pick_under_budget(true, &failing, "hosted-build-1"), None);
    let garbled = PassHeld {
        record: Some("pending = [[[".into()),
        fails: false,
        reads: std::cell::Cell::new(0),
    };
    assert_eq!(pick_under_budget(true, &garbled, "hosted-build-1"), None);
    let missing = PassHeld {
        record: None,
        fails: false,
        reads: std::cell::Cell::new(0),
    };
    assert_eq!(pick_under_budget(true, &missing, "hosted-build-1"), None);
}

/// An extension that keeps the pick it was last told.
#[derive(Default)]
struct KeepsPick(std::sync::Mutex<Option<String>>);

impl bongos_lanes::PickExtension for KeepsPick {
    fn set_planned_pick(&self, pick: Option<&str>) {
        *self.0.lock().unwrap() = pick.map(str::to_string);
    }
}

#[gpui::test]
fn setting_the_planned_pick_tells_every_extension_and_the_picks(cx: &mut TestAppContext) {
    let extension = Arc::new(KeepsPick::default());
    cx.update(|cx| {
        bongos_lanes::PickExtensions::register(extension.clone(), cx);
        assert_eq!(bongos_lanes::PlannedPick::current(cx), None);
        bongos_lanes::PlannedPick::set(Some("fixes-12".into()), cx);
        assert_eq!(
            bongos_lanes::PlannedPick::current(cx).as_deref(),
            Some("fixes-12")
        );
    });
    assert_eq!(extension.0.lock().unwrap().as_deref(), Some("fixes-12"));
    cx.update(|cx| bongos_lanes::PlannedPick::set(None, cx));
    assert_eq!(*extension.0.lock().unwrap(), None);
}

const SOLO_PROJECT: &str = r#"schema = 1
id = "project-1"
title = "Solo"
repositories = ["app"]
[release]
version = "0.4.7"
[code_repository.app]
url = "https://example.com/owner/app.git"
token = "APP_TOKEN"
"#;

const SOLO_HOSTED: &str = r#"schema = 1
release_source = "https://example.com/owner/repo/releases"
trigger_kind = "implement"
[caps]
kind = { implement = 4 }
[tokens]
project = "PROJECT_TOKEN"
project_repository = "PROJECT_REPOSITORY"
actions = "job"
agent = "AGENT_TOKEN"
"#;

const SOLO_LANES: &str = r#"schema = 1
[[kind]]
name = "implement"
runner = "ubuntu-24.04"
"#;

const SOLO_PROFILE: &str = r#"schema = 1
name = "ci"
[runner]
labels = ["ubuntu-24.04"]
[secrets.APP_TOKEN]
from = ["env"]
required = true
"#;

#[test]
fn the_plan_from_the_files_is_the_plan_load_at_reads() {
    let lanes = format!(
        "{}/{}",
        bongos_lanes::LANES_FOLDER,
        bongos_lanes::LANES_FILE
    );
    let texts = [
        ("project.toml", SOLO_PROJECT),
        ("github/github.toml", SOLO_HOSTED),
        (lanes.as_str(), SOLO_LANES),
        ("profiles/ci/profile.toml", SOLO_PROFILE),
        (
            "profiles/broken/profile.toml",
            "schema = 1\nname = \"B\"\nspeed = 3\n",
        ),
    ];
    let root = TempDir::new().unwrap();
    let repo = project(&root, &texts);
    let mut files = DefinitionFiles::new();
    for (path, text) in texts {
        files.insert(format!("definitions/{path}"), text);
    }
    for (budget, warm) in [(false, false), (true, true)] {
        let loaded = block_on(load_at(
            &repo,
            true,
            PlanSettings {
                budget,
                warm_setup: warm,
                cache_limits: false,
                scoped_tokens: false,
            },
            0,
            None,
        ))
        .unwrap();
        assert!(!loaded.plan.is_empty());
        assert_eq!(
            plan_from_files(
                &files,
                PlanSettings {
                    budget,
                    warm_setup: warm,
                    cache_limits: false,
                    scoped_tokens: false,
                },
            )
            .unwrap(),
            loaded.plan
        );
    }
}

/// The production plan from `load` against the `github_lanes.warm_setup` setting.
mod warm_setup_reaches_the_plan {
    use bongos_hosted_model::generate::{GenerateOptions, WARM_INSTALL_STEP, generate_checked};
    use bongos_project_repo::GithubLanesSettings;
    use futures::executor::block_on;
    use gpui::{TestAppContext, UpdateGlobal as _};
    use settings::{Settings as _, SettingsStore};
    use tempfile::TempDir;

    use super::project;
    use crate::plan::load;
    use bongos_lanes::github_host::{PlanSettings, plan_settings};

    const PROJECT: &str = "schema = 1\nid = \"project-1\"\ntitle = \"Invoicing\"\nrepositories = [\"app\"]\n[authority]\nsystem = \"github\"\nhandoff = 1\n[release]\nversion = \"0.4.7\"\n[code_repository.app]\nurl = \"https://github.com/owner/app.git\"\ntoken = \"APP_TOKEN\"\n";
    const HOSTED: &str = "schema = 1\nrelease_source = \"https://example.com/owner/repo/releases\"\ntrigger_kind = \"implement\"\n[switches]\ndispatch = true\n[caps]\nkind = { implement = 4 }\n[tokens]\nproject = \"PROJECT_TOKEN\"\nproject_repository = \"PROJECT_REPOSITORY\"\nactions = \"job\"\nagent = \"AGENT_TOKEN\"\n[cache]\nkeyed = true\n";
    const LANES: &str = "schema = 1\n[[kind]]\nname = \"implement\"\nrunner = \"ubuntu-24.04\"\n[[kind]]\nname = \"review\"\ncount = 1\n";
    const PROFILE: &str = "schema = 1\nname = \"ci\"\n[runner]\nlabels = [\"ubuntu-24.04\"]\n[secrets.APP_TOKEN]\nfrom = [\"env\"]\nrequired = true\n[[variable]]\nscope = \"kind:implement\"\nname = \"GH_TOKEN\"\nsecret = \"APP_TOKEN\"\n[[cache]]\nname = \"cargo\"\npaths = [\"/home/runner/.cargo/registry\"]\nkey_files_in = [\"crates\"]\nwriter = \"warm\"\n[warm]\nrun = \"cargo build\"\nrepository = \"app\"\nevery_hours = 6\n";

    /// The plan settings as a caller reads them from the settings store.
    fn warm_setup_setting(cx: &mut TestAppContext, off: bool) -> PlanSettings {
        cx.update(|cx| {
            let store = SettingsStore::test(cx);
            cx.set_global(store);
            GithubLanesSettings::register(cx);
            if off {
                SettingsStore::update_global(cx, |store, cx| {
                    store.update_user_settings(cx, |content| {
                        content.github_lanes.get_or_insert_default().warm_setup = Some(false);
                    });
                });
            }
            plan_settings(cx)
        })
    }

    /// The loaded plan's `warm_setup` and the text of its generated warm workflow.
    fn loaded_plan(settings: PlanSettings) -> (bool, String) {
        let root = TempDir::new().unwrap();
        let repo = project(
            &root,
            &[
                ("project.toml", PROJECT),
                ("github/github.toml", HOSTED),
                ("lanes/lanes.toml", LANES),
                ("profiles/ci/profile.toml", PROFILE),
            ],
        );
        let loaded = block_on(load(&repo, true, settings)).unwrap();
        let options = GenerateOptions {
            definitions_commit: super::main_commit(&repo),
        };
        let files = generate_checked(&loaded.plan, &options)
            .unwrap_or_else(|error| panic!("the plan is refused: {error}"));
        let warm = files
            .iter()
            .find(|file| file.content.contains("Warm build"))
            .expect("a warm workflow is generated");
        (loaded.plan.warm_setup, warm.content.clone())
    }

    #[gpui::test]
    fn the_default_setting_puts_the_warm_install_step_before_the_build(cx: &mut TestAppContext) {
        let settings = warm_setup_setting(cx, false);
        assert!(settings.warm_setup);
        let (plan_warm_setup, warm) = loaded_plan(settings);
        assert!(plan_warm_setup, "the loaded plan ignores warm_setup");
        let install = warm.find(WARM_INSTALL_STEP).expect("Warm install step");
        let build = warm.find("Warm build").unwrap();
        assert!(install < build, "{warm}");
    }

    #[gpui::test]
    fn the_setting_off_leaves_the_warm_install_step_out(cx: &mut TestAppContext) {
        let settings = warm_setup_setting(cx, true);
        assert!(!settings.warm_setup);
        let (plan_warm_setup, warm) = loaded_plan(settings);
        assert!(!plan_warm_setup);
        assert!(!warm.contains(WARM_INSTALL_STEP), "{warm}");
        assert!(!warm.contains("Warm install"), "{warm}");
    }
}
