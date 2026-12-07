use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Result;
use bongos_project_profile_model::confirmation::Files;
use bongos_project_profile_model::manifest::{EntryState, Manifest};
use bongos_project_profile_model::plan::{InstallPlan, LineState, PlanMachine, Planned};
use bongos_project_repo::{Location, StateApplyHooks, StateStore, StateWriter};
use chrono::{DateTime, TimeZone as _, Utc};
use zeroize::Zeroizing;

use crate::confirmation::ConfirmedCopy;
use crate::exporter::{ACTIONS_KEY, ACTIVE_KEY, INSTALLED_KEY, KV_NAMESPACE};
use crate::install::{Choices, InstallContext, Outcome, env_dir, plan_here, run};
use crate::lane_values::{MachineTokens, ProfileAt};
use crate::machine_facts::{Job, MachineFacts};
use crate::store::{STORE_DIR, Store};

const PROJECT: &str = "p1";
const SLUG: &str = "desk";

/// Five actions: step 4 makes a directory under `{home}/cache`, which a test blocks with a file.
/// Installing and verifying timers, over the machine of these tests and a fake scheduler.
#[path = "timers_tests.rs"]
pub(crate) mod timers_tests;

/// Uninstalling what these tests install, on the same machine.
#[path = "uninstall_tests.rs"]
mod uninstall_tests;

const PROFILE: &str = r#"schema = 1
name = "Desk"

[drives.fast]
mount = "@/fast"
role = "builds"
hint = "unlock and mount the drive, then retry"

[links.workspace]
path = "{home}/workspace"
target = "{drive.fast}/workspace"

[locations]
ws = { path = "{drive.fast}/ws", drive = "fast" }

[values]
jobs = 4

[secrets.API_TOKEN]
from = ["file:@/secret"]

[[variable]]
scope = "all"
name = "FLAG"
value = "it's on"

[[variable]]
scope = "all"
name = "TOKEN"
secret = "API_TOKEN"

[[install]]
id = "dirs"
make_directory = ["ws"]

[[install]]
id = "link"
make_link = "workspace"

[[install]]
id = "conf"
write_file = { template = "templates/tool.conf", path = "{home}/.config/tool/tool.conf" }

[[install]]
id = "cache"
make_directory = ["{home}/cache/data"]

[[install]]
id = "env"
set_variable = "all"
"#;

const TEMPLATE: &str = "home = {home}\njobs = {value.jobs}\n";
const SECRET_VALUE: &str = "s3cr3t-value-never-written";

/// The machine as a test sets it: the mount table and the device of each path by prefix.
#[derive(Default)]
struct FakeFacts {
    mounts: Mutex<Vec<PathBuf>>,
    devices: Mutex<Vec<(PathBuf, u64)>>,
}

impl MachineFacts for FakeFacts {
    fn run(&self, _about: &Path, job: Job) {
        job();
    }

    fn mount_points(&self) -> std::io::Result<Vec<PathBuf>> {
        Ok(self.mounts.lock().unwrap().clone())
    }

    fn device(&self, path: &Path) -> std::io::Result<u64> {
        if !path.exists() {
            return Err(std::io::Error::from(std::io::ErrorKind::NotFound));
        }
        Ok(self
            .devices
            .lock()
            .unwrap()
            .iter()
            .filter(|(prefix, _)| path.starts_with(prefix))
            .max_by_key(|(prefix, _)| prefix.as_os_str().len())
            .map_or(1, |(_, device)| *device))
    }

    fn free_bytes(&self, _path: &Path) -> std::io::Result<Option<u64>> {
        Ok(None)
    }

    fn label_of(&self, _mount: &Path) -> std::io::Result<Option<String>> {
        Ok(None)
    }

    fn labels(&self) -> Vec<String> {
        Vec::new()
    }

    fn host_name(&self) -> String {
        "desk-1".to_string()
    }

    fn os(&self) -> String {
        "linux".to_string()
    }

    fn which(&self, _tool: &str) -> bool {
        false
    }

    fn env_var(&self, _name: &str) -> Option<Zeroizing<Vec<u8>>> {
        None
    }
}

/// A machine in a temporary folder: a home, the store, the drive `fast` (mounted only when a
/// test says so) and a secret file.
struct Machine {
    root: PathBuf,
    store: Store,
    facts: Arc<FakeFacts>,
    files: Files,
    command_timeout: Duration,
    writer: Option<Arc<StateWriter>>,
    timers: crate::timers::TimerSetup,
    scheduler: Arc<timers_tests::FakeScheduler>,
    _dir: tempfile::TempDir,
}

fn at(minute: u32) -> DateTime<Utc> {
    Utc.with_ymd_and_hms(2030, 1, 2, 3, minute, 0).unwrap()
}

impl Machine {
    fn new(profile: &str) -> Self {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        std::fs::create_dir_all(root.join("home")).unwrap();
        std::fs::create_dir_all(root.join("fast")).unwrap();
        std::fs::write(root.join("secret"), SECRET_VALUE).unwrap();
        let store = Store::new(root.join("state").join(STORE_DIR));
        let (timers, scheduler) = timers_tests::setup(&root);
        let mut machine = Self {
            timers,
            scheduler,
            root,
            store,
            facts: Arc::new(FakeFacts::default()),
            files: Files::new(),
            command_timeout: Duration::from_secs(60),
            writer: None,
            _dir: dir,
        };
        machine.set_files(profile, &[("templates/tool.conf", TEMPLATE)]);
        machine
    }

    fn path(&self, relative: &str) -> PathBuf {
        self.root.join(relative)
    }

    fn text(&self, relative: &str) -> String {
        self.path(relative).to_string_lossy().into_owned()
    }

    /// The profile folder as confirmed: `profile.toml` (`@` is the machine's folder) and
    /// `others`.
    fn set_files(&mut self, profile: &str, others: &[(&str, &str)]) {
        let mut files = Files::new();
        files.insert(
            "profile.toml".to_string(),
            profile
                .replace('@', &self.root.to_string_lossy())
                .into_bytes(),
        );
        for (path, text) in others {
            files.insert(path.to_string(), text.as_bytes().to_vec());
        }
        self.store
            .write_confirmation(
                PROJECT,
                SLUG,
                "c1",
                at(0),
                "tester",
                &files,
                bongos_work_model::PersonAtKeyboard::for_test(),
            )
            .unwrap();
        self.files = files;
    }

    fn mount_fast(&self) {
        self.facts.mounts.lock().unwrap().push(self.path("fast"));
        self.facts
            .devices
            .lock()
            .unwrap()
            .push((self.path("fast"), 2));
    }

    fn copy(&self) -> Arc<ConfirmedCopy> {
        Arc::new(
            ConfirmedCopy::read(&self.store, PROJECT, SLUG)
                .unwrap()
                .unwrap(),
        )
    }

    fn manifest(&self) -> Option<Manifest> {
        self.store.read_manifest(PROJECT, SLUG).unwrap()
    }

    fn manifest_bytes(&self) -> Vec<u8> {
        std::fs::read(self.store.manifest_path(PROJECT, SLUG).unwrap()).unwrap()
    }

    fn plan(&self) -> InstallPlan {
        self.plan_on("linux")
    }

    fn plan_on(&self, os: &str) -> InstallPlan {
        let copy = self.copy();
        let profile = copy.profile().unwrap().clone();
        let scope = ProfileAt {
            profile: &profile,
            slug: SLUG,
            kinds: None,
        }
        .scope(
            PROJECT,
            &MachineTokens {
                home: self.text("home"),
                host: "desk-1".to_string(),
            },
            None,
        );
        let machine = PlanMachine {
            scope,
            os: os.to_string(),
            lane_dirs: BTreeMap::new(),
            env_dir: env_dir(&self.store, PROJECT, SLUG)
                .unwrap()
                .to_string_lossy()
                .into_owned(),
            paths: BTreeMap::new(),
        };
        plan_here(
            &profile,
            &copy.confirmed().files,
            self.manifest().as_ref(),
            machine,
        )
    }

    fn context(&self, now: DateTime<Utc>) -> InstallContext {
        InstallContext {
            store: self.store.clone(),
            project: PROJECT.to_string(),
            project_name: "Project".to_string(),
            slug: SLUG.to_string(),
            commit: "c1".to_string(),
            repository: None,
            copy: self.copy(),
            facts: self.facts.clone(),
            command_timeout: self.command_timeout,
            output_tail_bytes: 64,
            machine_check_overridden: false,
            writer: self.writer.clone(),
            now: Arc::new(move || now),
            timers: self.timers.clone(),
        }
    }

    fn install_at(&self, choices: &Choices, now: DateTime<Utc>) -> Result<Outcome> {
        let plan = self.plan();
        futures::executor::block_on(run(&plan, choices, &self.context(now)))
    }

    fn install(&self, choices: &Choices) -> Outcome {
        self.install_at(choices, at(1)).unwrap()
    }

    fn state_of(&self, id: &str) -> EntryState {
        self.manifest()
            .and_then(|manifest| manifest.entry(id).map(|entry| entry.state))
            .unwrap_or_else(|| panic!("no entry {id}"))
    }

    fn pointer(&self) -> Option<String> {
        self.store
            .read_pointer(PROJECT)
            .unwrap()
            .map(|pointer| pointer.active)
    }
}

fn replace(ids: &[&str]) -> Choices {
    Choices {
        replace: ids.iter().map(|id| id.to_string()).collect(),
        ..Choices::default()
    }
}

/// Every file and link under `root`, relative.
fn files_under(root: &Path) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for entry in std::fs::read_dir(&dir).unwrap() {
            let entry = entry.unwrap();
            let kind = entry.file_type().unwrap();
            if kind.is_dir() {
                stack.push(entry.path());
            } else {
                let relative = entry.path().strip_prefix(root).unwrap().to_path_buf();
                out.insert(relative.to_string_lossy().into_owned());
            }
        }
    }
    out
}

#[test]
fn make_directory_on_an_unmounted_drive_fails_before_creating_anything() {
    let m = Machine::new(PROFILE);
    let outcome = m.install(&Choices::default());
    assert_eq!(
        outcome.report(),
        format!(
            "0 of 5 done; step 1 failed: drive 'fast' (role: builds) is not mounted at {}; \
             unlock and mount the drive, then retry",
            m.text("fast")
        )
    );
    assert!(!m.path("fast/ws").exists());
    assert!(!m.path("home/workspace").exists());
    let manifest = m.manifest().unwrap();
    let entry = manifest.entry("dirs").unwrap();
    assert_eq!(entry.state, EntryState::Failed);
    assert!(entry.created.is_empty() && entry.pending.is_empty());
    assert_eq!(manifest.entries.len(), 1);
}

#[test]
fn a_directory_not_on_its_drive_fails_before_creating_anything() {
    let m = Machine::new(&PROFILE.replace("{drive.fast}/ws", "{drive.fast}/other/ws"));
    m.mount_fast();
    // A folder under the mount path that is another device's.
    std::fs::create_dir_all(m.path("fast/other")).unwrap();
    m.facts
        .devices
        .lock()
        .unwrap()
        .push((m.path("fast/other"), 3));
    let outcome = m.install(&Choices::default());
    assert_eq!(
        outcome.report(),
        format!(
            "0 of 5 done; step 1 failed: {} is not on drive 'fast'",
            m.text("fast/other/ws")
        )
    );
    assert!(
        std::fs::read_dir(m.path("fast/other"))
            .unwrap()
            .next()
            .is_none()
    );
}

#[test]
fn a_different_link_or_file_is_kept_without_the_replace_choice_and_its_original_kept_with_it() {
    let m = Machine::new(PROFILE);
    m.mount_fast();
    std::os::unix::fs::symlink("/somewhere/else", m.path("home/workspace")).unwrap();
    std::fs::create_dir_all(m.path("home/.config/tool")).unwrap();
    std::fs::write(m.path("home/.config/tool/tool.conf"), "mine\n").unwrap();

    let outcome = m.install(&Choices::default());
    assert!(
        outcome.report().starts_with(&format!(
            "1 of 5 done; step 2 failed: {} exists and differs",
            m.text("home/workspace")
        )),
        "{}",
        outcome.report()
    );
    assert_eq!(
        std::fs::read_link(m.path("home/workspace")).unwrap(),
        Path::new("/somewhere/else")
    );

    let outcome = m.install(&replace(&["link"]));
    assert!(
        outcome.report().starts_with("2 of 5 done; step 3 failed: "),
        "{}",
        outcome.report()
    );
    assert_eq!(
        std::fs::read_link(m.path("home/workspace")).unwrap(),
        m.path("fast/workspace")
    );
    let original = m
        .store
        .profile_dir(PROJECT, SLUG)
        .unwrap()
        .join("originals/link/workspace");
    assert_eq!(
        std::fs::read_link(&original).unwrap(),
        Path::new("/somewhere/else")
    );
    assert_eq!(
        std::fs::read_to_string(m.path("home/.config/tool/tool.conf")).unwrap(),
        "mine\n"
    );

    let outcome = m.install(&replace(&["link", "conf"]));
    assert_eq!(outcome.report(), "5 of 5 done");
    assert_eq!(
        std::fs::read_to_string(m.path("home/.config/tool/tool.conf")).unwrap(),
        format!("home = {}\njobs = 4\n", m.text("home"))
    );
    let kept = m
        .store
        .profile_dir(PROJECT, SLUG)
        .unwrap()
        .join("originals/conf/tool.conf");
    assert_eq!(std::fs::read_to_string(&kept).unwrap(), "mine\n");
    let manifest = m.manifest().unwrap();
    let file = manifest.entry("conf").unwrap().file.clone().unwrap();
    assert_eq!(file.original.as_deref(), Some(kept.to_str().unwrap()));
    // The folder that held the file existed: nothing is recorded as created for it.
    assert!(manifest.entry("conf").unwrap().created.is_empty());
}

#[test]
fn a_replaced_original_stays_recorded_when_the_path_goes_missing_or_is_replaced_again() {
    let m = Machine::new(PROFILE);
    m.mount_fast();
    std::os::unix::fs::symlink("/somewhere/else", m.path("home/workspace")).unwrap();
    std::fs::create_dir_all(m.path("home/.config/tool")).unwrap();
    std::fs::write(m.path("home/.config/tool/tool.conf"), "mine\n").unwrap();
    let outcome = m.install(&replace(&["link", "conf"]));
    assert_eq!(outcome.report(), "5 of 5 done");
    let profile_dir = m.store.profile_dir(PROJECT, SLUG).unwrap();
    let link_original = profile_dir.join("originals/link/workspace");
    let file_original = profile_dir.join("originals/conf/tool.conf");
    let originals = |m: &Machine| {
        let manifest = m.manifest().unwrap();
        (
            manifest
                .entry("link")
                .unwrap()
                .link
                .clone()
                .unwrap()
                .original,
            manifest
                .entry("conf")
                .unwrap()
                .file
                .clone()
                .unwrap()
                .original,
        )
    };
    let first = (
        Some(link_original.to_string_lossy().into_owned()),
        Some(file_original.to_string_lossy().into_owned()),
    );
    assert_eq!(originals(&m), first);

    // The person deletes what the install made; installing again makes it with no original
    // to keep, and the recorded one stays.
    std::fs::remove_file(m.path("home/workspace")).unwrap();
    std::fs::remove_file(m.path("home/.config/tool/tool.conf")).unwrap();
    let outcome = m.install(&Choices::default());
    assert_eq!(outcome.report(), "5 of 5 done");
    assert_eq!(originals(&m), first);

    // The person edits both; replacing again keeps the original from before any install.
    std::fs::remove_file(m.path("home/workspace")).unwrap();
    std::os::unix::fs::symlink("/edited", m.path("home/workspace")).unwrap();
    std::fs::write(m.path("home/.config/tool/tool.conf"), "edited\n").unwrap();
    let outcome = m.install(&replace(&["link", "conf"]));
    assert_eq!(outcome.report(), "5 of 5 done");
    assert_eq!(originals(&m), first);
    assert_eq!(
        std::fs::read_link(&link_original).unwrap(),
        Path::new("/somewhere/else")
    );
    assert_eq!(std::fs::read_to_string(&file_original).unwrap(), "mine\n");
}

#[test]
fn a_recorded_original_is_carried_only_for_the_same_path() {
    let mut m = Machine::new(PROFILE);
    m.mount_fast();
    std::os::unix::fs::symlink("/somewhere/else", m.path("home/workspace")).unwrap();
    std::fs::create_dir_all(m.path("home/.config/tool")).unwrap();
    std::fs::write(m.path("home/.config/tool/tool.conf"), "mine\n").unwrap();
    assert_eq!(
        m.install(&replace(&["link", "conf"])).report(),
        "5 of 5 done"
    );
    let profile_dir = m.store.profile_dir(PROJECT, SLUG).unwrap();
    let link_original = profile_dir.join("originals/link/workspace");
    let file_original = profile_dir.join("originals/conf/tool.conf");

    // The actions move to new paths, where nothing is: no original is recorded for them, and
    // the copies of the old paths stay on disk.
    let moved = PROFILE
        .replace("{home}/workspace", "{home}/workspace2")
        .replace("tool/tool.conf", "tool/tool2.conf");
    m.set_files(&moved, &[("templates/tool.conf", TEMPLATE)]);
    assert_eq!(m.install(&Choices::default()).report(), "5 of 5 done");
    let manifest = m.manifest().unwrap();
    let link = manifest.entry("link").unwrap().link.clone().unwrap();
    let file = manifest.entry("conf").unwrap().file.clone().unwrap();
    assert_eq!(link.path, m.text("home/workspace2"));
    assert_eq!(link.original, None);
    assert_eq!(file.path, m.text("home/.config/tool/tool2.conf"));
    assert_eq!(file.original, None);
    assert!(link_original.symlink_metadata().is_ok());
    assert_eq!(std::fs::read_to_string(&file_original).unwrap(), "mine\n");

    // They move again to paths that hold other things: those are the originals now.
    let moved_again = PROFILE
        .replace("{home}/workspace", "{home}/workspace3")
        .replace("tool/tool.conf", "tool/tool3.conf");
    m.set_files(&moved_again, &[("templates/tool.conf", TEMPLATE)]);
    std::os::unix::fs::symlink("/third", m.path("home/workspace3")).unwrap();
    std::fs::write(m.path("home/.config/tool/tool3.conf"), "third\n").unwrap();
    assert_eq!(
        m.install(&replace(&["link", "conf"])).report(),
        "5 of 5 done"
    );
    let manifest = m.manifest().unwrap();
    let link = manifest.entry("link").unwrap().link.clone().unwrap();
    let file = manifest.entry("conf").unwrap().file.clone().unwrap();
    let link_kept = link.original.unwrap();
    let file_kept = file.original.unwrap();
    assert_ne!(Path::new(&link_kept), link_original);
    assert_ne!(Path::new(&file_kept), file_original);
    assert_eq!(std::fs::read_link(&link_kept).unwrap(), Path::new("/third"));
    assert_eq!(std::fs::read_to_string(&file_kept).unwrap(), "third\n");
    assert!(link_original.symlink_metadata().is_ok());
    assert_eq!(std::fs::read_to_string(&file_original).unwrap(), "mine\n");
}

#[test]
fn a_replaced_original_stays_recorded_when_the_replace_is_refused() {
    let m = Machine::new(PROFILE);
    m.mount_fast();
    std::fs::create_dir_all(m.path("home/.config/tool")).unwrap();
    std::fs::write(m.path("home/.config/tool/tool.conf"), "mine\n").unwrap();
    assert_eq!(m.install(&replace(&["conf"])).report(), "5 of 5 done");
    // An edit without the replace choice fails the line; its entry keeps the original.
    std::fs::write(m.path("home/.config/tool/tool.conf"), "edited\n").unwrap();
    let outcome = m.install(&Choices::default());
    assert!(
        outcome.report().starts_with("2 of 5 done; step 3 failed: "),
        "{}",
        outcome.report()
    );
    let entry = m.manifest().unwrap().entry("conf").cloned().unwrap();
    assert_eq!(entry.state, EntryState::Failed);
    let kept = m
        .store
        .profile_dir(PROJECT, SLUG)
        .unwrap()
        .join("originals/conf/tool.conf");
    assert_eq!(
        entry.file.unwrap().original.as_deref(),
        Some(kept.to_str().unwrap())
    );
}

#[test]
fn set_variable_writes_only_into_the_store_env_folder() {
    let profile = PROFILE.split("[[install]]").next().unwrap().to_string()
        + "[[install]]\nid = \"env\"\nset_variable = \"all\"\n";
    let m = Machine::new(&profile);
    let mut plan = m.plan();
    let Planned::SetVariable { path, .. } = &mut plan.lines[0].action else {
        panic!("{plan:#?}");
    };
    let outside = m.text("home/all.env");
    *path = outside.clone();
    let outcome =
        futures::executor::block_on(run(&plan, &Choices::default(), &m.context(at(1)))).unwrap();
    let report = outcome.report();
    assert!(
        report.starts_with(&format!("0 of 1 done; step 1 failed: {outside} is not in ")),
        "{report}"
    );
    assert!(!m.path("home/all.env").exists());
    assert!(m.manifest().unwrap().entry("env").unwrap().env.is_none());
}

#[test]
fn an_install_refuses_an_action_id_that_is_not_a_file_name() {
    let m = Machine::new(PROFILE);
    m.mount_fast();
    let mut plan = m.plan();
    plan.lines[1].action_id = "../link".to_string();
    let refused = futures::executor::block_on(run(&plan, &Choices::default(), &m.context(at(1))))
        .unwrap_err();
    assert_eq!(
        refused.to_string(),
        "install id `../link` is not [a-z0-9-]+"
    );
    assert!(m.manifest().is_none());
    assert!(!m.path("fast/ws").exists());
}

#[test]
fn set_variable_writes_only_its_environment_file_and_never_a_secret_value() {
    let profile = PROFILE.split("[[install]]").next().unwrap().to_string()
        + "[[install]]\nid = \"env\"\nset_variable = \"all\"\n";
    let m = Machine::new(&profile);
    let home_before = files_under(&m.path("home"));
    let outcome = m.install(&Choices::default());
    assert!(outcome.succeeded(), "{}", outcome.report());
    assert_eq!(files_under(&m.path("home")), home_before);
    let project = m.store.project_dir(PROJECT).unwrap();
    let written: BTreeSet<String> = files_under(&project)
        .into_iter()
        .filter(|path| !path.starts_with("desk/confirmed/"))
        .collect();
    assert_eq!(
        written,
        BTreeSet::from([
            "desk/confirmed.toml".to_string(),
            "desk/env/all.env".to_string(),
            "desk/manifest.toml".to_string(),
            "install.lock".to_string(),
            "pointer.toml".to_string(),
        ])
    );
    let env = std::fs::read_to_string(project.join("desk/env/all.env")).unwrap();
    assert!(env.contains("FLAG='it'\\''s on'\n"), "{env}");
    assert!(env.contains("# TOKEN from secret API_TOKEN\n"), "{env}");
    for path in files_under(&m.path("state")) {
        let bytes = std::fs::read(m.path("state").join(&path)).unwrap();
        assert!(
            !String::from_utf8_lossy(&bytes).contains(SECRET_VALUE),
            "{path} holds the secret value"
        );
    }
    let entry = m.manifest().unwrap().entry("env").cloned().unwrap();
    assert_eq!(entry.env.unwrap().names, ["FLAG", "TOKEN"]);
}

const RUN_PROFILE: &str = r#"schema = 1
name = "Desk"

[values]
jobs = 4

[[install]]
id = "prepare"
run_command = { script = "scripts/prepare.sh", args = ["{home}"], skip_if = "scripts/ready.sh", undo = "scripts/drop.sh" }
"#;

const PREPARE: &str = "#!/bin/sh\n\
cp \"$BONGOS_PROFILE_DIR/../manifest.toml\" \"$1/during.toml\"\n\
echo \"$BONGOS_PROJECT_ID $BONGOS_PROFILE $BONGOS_VALUE_JOBS\" > \"$1/marker\"\n\
read line || echo \"no input\" >> \"$1/marker\"\n\
echo done\n";

#[test]
fn run_command_outside_the_profile_folder_is_refused_and_runs_nothing() {
    let profile = r#"schema = 1
name = "Desk"

[[install]]
id = "escape"
run_command = { script = "../outside.sh", args = ["{home}"] }
"#;
    let m = Machine::new(profile);
    std::fs::write(m.path("outside.sh"), "#!/bin/sh\ntouch \"$1/escaped\"\n").unwrap();
    let outcome = m.install(&Choices::default());
    assert_eq!(
        outcome.report(),
        "0 of 1 done; step 1 failed: script ../outside.sh is outside the profile folder; only \
         a script inside it runs"
    );
    assert!(!m.path("home/escaped").exists());
    assert_eq!(m.state_of("escape"), EntryState::Failed);
}

#[test]
fn run_command_whose_skip_if_succeeds_is_recorded_already_satisfied_and_does_not_run() {
    let mut m = Machine::new(RUN_PROFILE);
    m.set_files(
        RUN_PROFILE,
        &[
            ("scripts/prepare.sh", PREPARE),
            ("scripts/ready.sh", "#!/bin/sh\nexit 0\n"),
            ("scripts/drop.sh", "#!/bin/sh\n"),
        ],
    );
    let outcome = m.install(&Choices::default());
    assert_eq!(outcome.report(), "1 of 1 done");
    assert_eq!(m.state_of("prepare"), EntryState::AlreadySatisfied);
    assert!(!m.path("home/marker").exists());
}

#[test]
fn run_command_runs_the_confirmed_script_with_its_environment_after_its_entry_is_written() {
    let mut m = Machine::new(RUN_PROFILE);
    m.set_files(
        RUN_PROFILE,
        &[
            ("scripts/prepare.sh", PREPARE),
            ("scripts/ready.sh", "#!/bin/sh\nexit 1\n"),
            ("scripts/drop.sh", "#!/bin/sh\necho undo\n"),
        ],
    );
    let outcome = m.install(&Choices::default());
    assert_eq!(outcome.report(), "1 of 1 done");
    assert_eq!(
        std::fs::read_to_string(m.path("home/marker")).unwrap(),
        "p1 desk 4\nno input\n"
    );
    let during =
        Manifest::parse(&std::fs::read_to_string(m.path("home/during.toml")).unwrap()).unwrap();
    assert_eq!(during.entry("prepare").unwrap().state, EntryState::Started);
    let entry = m.manifest().unwrap().entry("prepare").cloned().unwrap();
    assert_eq!(entry.state, EntryState::Done);
    let command = entry.command.unwrap();
    assert_eq!(
        command.text,
        format!("scripts/prepare.sh {}", m.text("home"))
    );
    assert_eq!(command.exit, Some(0));
    assert_eq!(
        std::fs::read_to_string(command.log.unwrap()).unwrap(),
        "done\n"
    );
    assert_eq!(
        std::fs::read_to_string(command.undo.unwrap()).unwrap(),
        "#!/bin/sh\necho undo\n"
    );
}

#[test]
fn command_output_kept_in_the_log_is_bounded_by_the_output_tail() {
    let profile = RUN_PROFILE.replace(
        ", skip_if = \"scripts/ready.sh\", undo = \"scripts/drop.sh\"",
        "",
    );
    let mut m = Machine::new(&profile);
    m.set_files(
        &profile,
        &[(
            "scripts/prepare.sh",
            "#!/bin/sh\ni=0\nwhile [ $i -lt 100 ]; do echo \"line $i\"; i=$((i+1)); done\n",
        )],
    );
    assert!(m.install(&Choices::default()).succeeded());
    let entry = m.manifest().unwrap().entry("prepare").cloned().unwrap();
    let log = std::fs::read(entry.command.unwrap().log.unwrap()).unwrap();
    assert_eq!(log.len(), 64);
    assert!(String::from_utf8_lossy(&log).ends_with("line 99\n"));
}

#[test]
fn a_second_install_changes_nothing_and_leaves_the_manifest_byte_identical() {
    let profile = format!(
        "{PROFILE}\n[[install]]\nid = \"count\"\nrun_command = {{ script = \"scripts/count.sh\", \
         args = [\"{{home}}\"] }}\n"
    );
    let mut m = Machine::new(&profile);
    m.set_files(
        &profile,
        &[
            ("templates/tool.conf", TEMPLATE),
            ("scripts/count.sh", "#!/bin/sh\necho run >> \"$1/count\"\n"),
        ],
    );
    m.mount_fast();
    let outcome = m.install(&Choices::default());
    assert_eq!(outcome.report(), "6 of 6 done");
    let first = m.manifest_bytes();
    let home = files_under(&m.path("home"));

    let plan = m.plan();
    assert!(
        plan.lines
            .iter()
            .all(|line| line.state == LineState::AlreadySatisfied),
        "{plan:#?}"
    );
    let outcome = m.install_at(&Choices::default(), at(30)).unwrap();
    assert_eq!(outcome.report(), "6 of 6 done");
    assert_eq!(m.manifest_bytes(), first);
    assert_eq!(files_under(&m.path("home")), home);
    assert_eq!(
        std::fs::read_to_string(m.path("home/count")).unwrap(),
        "run\n"
    );
}

#[test]
fn an_unwritable_path_stops_at_step_4_and_a_second_install_after_the_fix_finishes_the_rest() {
    let m = Machine::new(PROFILE);
    m.mount_fast();
    // A file where step 4's folder must go.
    std::fs::write(m.path("home/cache"), "in the way").unwrap();
    let outcome = m.install(&Choices::default());
    let report = outcome.report();
    assert!(
        report.starts_with(&format!(
            "3 of 5 done; step 4 failed: could not create {}",
            m.text("home/cache/data")
        )),
        "{report}"
    );
    assert_eq!(m.state_of("dirs"), EntryState::Done);
    assert_eq!(m.state_of("link"), EntryState::Done);
    assert_eq!(m.state_of("conf"), EntryState::Done);
    assert_eq!(m.state_of("cache"), EntryState::Failed);
    let manifest = m.manifest().unwrap();
    assert!(manifest.entry("env").is_none());
    assert_eq!(manifest.entry("dirs").unwrap().created, [m.text("fast/ws")]);
    assert_eq!(
        manifest.entry("conf").unwrap().created,
        [m.text("home/.config"), m.text("home/.config/tool")]
    );
    assert!(manifest.entry("cache").unwrap().created.is_empty());
    assert!(!env_dir(&m.store, PROJECT, SLUG).unwrap().exists());

    std::fs::remove_file(m.path("home/cache")).unwrap();
    let outcome = m.install(&Choices::default());
    assert_eq!(outcome.report(), "5 of 5 done");
    let manifest = m.manifest().unwrap();
    assert_eq!(
        manifest.entry("cache").unwrap().created,
        [m.text("home/cache"), m.text("home/cache/data")]
    );
    assert!(
        manifest
            .entries
            .iter()
            .all(|entry| entry.state == EntryState::Done)
    );
    assert!(m.path("home/cache/data").is_dir());
}

#[test]
fn with_no_manifest_existing_paths_are_adopted_with_nothing_created_unless_marked() {
    let m = Machine::new(PROFILE);
    m.mount_fast();
    std::fs::create_dir_all(m.path("fast/ws")).unwrap();
    std::os::unix::fs::symlink(m.path("fast/workspace"), m.path("home/workspace")).unwrap();
    std::fs::create_dir_all(m.path("home/.config/tool")).unwrap();
    std::fs::write(
        m.path("home/.config/tool/tool.conf"),
        format!("home = {}\njobs = 4\n", m.text("home")),
    )
    .unwrap();
    let plan = m.plan();
    assert!(matches!(plan.lines[0].state, LineState::Exists { .. }));
    assert!(matches!(plan.lines[1].state, LineState::Exists { .. }));
    assert!(matches!(plan.lines[2].state, LineState::Exists { .. }));
    let choices = Choices {
        created: BTreeSet::from(["conf".to_string()]),
        ..Choices::default()
    };
    let outcome = m.install(&choices);
    assert_eq!(outcome.report(), "5 of 5 done");
    let manifest = m.manifest().unwrap();
    for id in ["dirs", "link"] {
        let entry = manifest.entry(id).unwrap();
        assert_eq!(entry.state, EntryState::Adopted, "{id}");
        assert!(entry.created.is_empty() && entry.link.is_none(), "{id}");
    }
    let conf = manifest.entry("conf").unwrap();
    assert_eq!(conf.state, EntryState::Done);
    assert_eq!(
        conf.file.as_ref().unwrap().path,
        m.text("home/.config/tool/tool.conf")
    );
}

#[test]
fn a_second_concurrent_install_is_refused_naming_the_pid() {
    let m = Machine::new(PROFILE);
    m.mount_fast();
    let held = m.store.lock_install(PROJECT).unwrap();
    let refused = m.install_at(&Choices::default(), at(1)).unwrap_err();
    let expected = format!(
        "another install of this project is running (pid {})",
        std::process::id()
    );
    assert_eq!(refused.to_string(), expected);
    // An uninstall takes the same lock and is refused the same way.
    assert_eq!(
        m.store.lock_install(PROJECT).unwrap_err().to_string(),
        expected
    );
    assert!(m.manifest().is_none());
    assert!(!m.path("fast/ws").exists());
    drop(held);
    assert!(m.install(&Choices::default()).succeeded());
}

#[cfg(target_os = "linux")]
#[test]
fn the_install_lock_of_a_killed_holder_never_blocks_the_next_install() {
    use std::os::fd::AsRawFd as _;

    let m = Machine::new(PROFILE);
    m.mount_fast();
    let lock_path = m.store.project_dir(PROJECT).unwrap().join("install.lock");
    std::fs::create_dir_all(lock_path.parent().unwrap()).unwrap();
    let file = std::fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(&lock_path)
        .unwrap();
    let mut ready = [0i32; 2];
    // SAFETY: pipe writes two new descriptors into the array.
    assert_eq!(unsafe { libc::pipe(ready.as_mut_ptr()) }, 0);
    // SAFETY: the child only makes system calls (flock, write, pause) before it is killed.
    let child = unsafe { libc::fork() };
    assert!(child >= 0);
    if child == 0 {
        // SAFETY: plain system calls on descriptors this process holds.
        unsafe {
            libc::flock(file.as_raw_fd(), libc::LOCK_EX);
            libc::write(ready[1], b"x".as_ptr().cast(), 1);
            loop {
                libc::pause();
            }
        }
    }
    let mut byte = [0u8; 1];
    // SAFETY: reads one byte into the buffer; the child writes it once it holds the lock.
    assert_eq!(
        unsafe { libc::read(ready[0], byte.as_mut_ptr().cast(), 1) },
        1
    );
    drop(file);
    let refused = m.store.lock_install(PROJECT).unwrap_err().to_string();
    assert!(
        refused.starts_with("another install of this project is running"),
        "{refused}"
    );
    // SAFETY: the child is this test's own; it is killed and reaped.
    unsafe {
        libc::kill(child, libc::SIGKILL);
        libc::waitpid(child, std::ptr::null_mut(), 0);
        libc::close(ready[0]);
        libc::close(ready[1]);
    }
    let outcome = m.install(&Choices::default());
    assert!(outcome.succeeded(), "{}", outcome.report());
}

pub(crate) fn writer(root: &Path) -> Arc<StateWriter> {
    let folder = root.join("project");
    let state = folder.join("state");
    std::fs::create_dir_all(&state).unwrap();
    let location = Location {
        id: PROJECT.to_string(),
        repository: folder.join("repository"),
        working_copies: folder.join("working-copies"),
        files: folder.join("files"),
        state,
        folder,
        remote: None,
        converted_from: None,
    };
    Arc::new(StateStore::open_writer_with_hooks(&location, &StateApplyHooks::new()).unwrap())
}

#[test]
fn a_successful_install_sets_the_pointer_and_a_failed_one_leaves_it() {
    let mut m = Machine::new(PROFILE);
    m.writer = Some(writer(&m.root));
    m.store.write_pointer(PROJECT, "other", at(0)).unwrap();
    let outcome = m.install(&Choices::default());
    assert!(!outcome.succeeded());
    assert_eq!(m.pointer().as_deref(), Some("other"));

    m.mount_fast();
    let outcome = m.install(&Choices::default());
    assert!(outcome.succeeded(), "{}", outcome.report());
    assert_eq!(m.pointer().as_deref(), Some(SLUG));

    let writer = m.writer.unwrap();
    let (active, installed, actions) = writer
        .read(|read| {
            let kv = read.kv(KV_NAMESPACE);
            Ok((
                kv.get(ACTIVE_KEY)?,
                kv.get(INSTALLED_KEY)?,
                kv.get(ACTIONS_KEY)?,
            ))
        })
        .unwrap();
    assert_eq!(active, Some(toml::Value::String(SLUG.to_string())));
    assert_eq!(installed, Some(toml::Value::String(SLUG.to_string())));
    assert_eq!(
        actions,
        Some(toml::Value::Array(
            ["dirs", "link", "conf", "cache", "env"]
                .into_iter()
                .map(|id| toml::Value::String(id.to_string()))
                .collect()
        ))
    );
}

#[cfg(target_os = "linux")]
#[test]
fn a_command_past_its_timeout_fails_and_its_whole_process_group_is_killed() {
    let profile = r#"schema = 1
name = "Desk"

[[install]]
id = "hang"
run_command = { script = "scripts/hang.sh", args = ["{home}"] }
"#;
    let script = "#!/bin/sh\necho started\nsleep 600 &\necho $! > \"$1/child.tmp\"\n\
                  mv \"$1/child.tmp\" \"$1/child\"\nwait\n";
    // On a loaded machine the script may be killed before it wrote its child's pid; the
    // timeout then grows, so only a group that outlives the kill fails the test.
    let mut timeout = 2;
    let (m, pid) = loop {
        let mut m = Machine::new(profile);
        m.set_files(profile, &[("scripts/hang.sh", script)]);
        m.command_timeout = Duration::from_secs(timeout);
        let outcome = m.install(&Choices::default());
        assert_eq!(
            outcome.report(),
            format!(
                "0 of 1 done; step 1 failed: scripts/hang.sh did not finish within {timeout} s \
                 and was stopped"
            )
        );
        if let Ok(text) = std::fs::read_to_string(m.path("home/child")) {
            break (m, text.trim().parse::<i32>().unwrap());
        }
        assert!(timeout < 64, "the script never wrote its child's pid");
        timeout *= 2;
    };
    assert_ended(pid);
    // The end of what it wrote before it was killed is kept in its log.
    let entry = m.manifest().unwrap().entry("hang").cloned().unwrap();
    let log = std::fs::read_to_string(entry.command.unwrap().log.unwrap()).unwrap();
    assert_eq!(log, "started\n");
}

/// Waits until process `pid` has ended (a zombie counts), failing after a generous guard.
#[cfg(target_os = "linux")]
fn assert_ended(pid: i32) {
    const GUARD_MS: i32 = 30_000;
    // SAFETY: pidfd_open and poll only look at the process; the descriptor is closed.
    let fd = unsafe { libc::syscall(libc::SYS_pidfd_open, pid, 0) } as i32;
    if fd >= 0 {
        let mut poll = libc::pollfd {
            fd,
            events: libc::POLLIN,
            revents: 0,
        };
        // SAFETY: as above.
        let ready = unsafe { libc::poll(&mut poll, 1, GUARD_MS) };
        // SAFETY: the descriptor is this test's own.
        unsafe { libc::close(fd) };
        assert_eq!(
            ready, 1,
            "the background child of the command is still running"
        );
        return;
    }
    // No pidfd here (an old kernel, or the process is already gone): read its state instead.
    let guard = std::time::Instant::now() + Duration::from_millis(GUARD_MS as u64);
    loop {
        let ended = match std::fs::read_to_string(format!("/proc/{pid}/stat")) {
            Err(_) => true,
            // The state follows the command name in parentheses: `Z` or `X` has ended.
            Ok(stat) => stat
                .rsplit_once(')')
                .and_then(|(_, rest)| rest.split_whitespace().next())
                .is_some_and(|state| matches!(state, "Z" | "X")),
        };
        if ended {
            return;
        }
        assert!(
            std::time::Instant::now() < guard,
            "the background child of the command is still running"
        );
        std::thread::yield_now();
    }
}
