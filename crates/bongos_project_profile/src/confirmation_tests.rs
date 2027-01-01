use std::collections::BTreeSet;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::pin::Pin;
use std::sync::{Arc, Mutex};

use anyhow::Result;
use bongos_pools::PoolsProfiles;
use bongos_project_profile_model::confirmation::{Comparison, Files, compare, sha256_hex};
use bongos_work_model::PersonAtKeyboard;
use chrono::{TimeZone as _, Utc};
use credentials_provider::CredentialsProvider;
use gpui::{AsyncApp, TestAppContext};
use zeroize::Zeroizing;

use crate::confirmation::{CONFIRMED_FILE, ConfirmedCopy, Untrusted};
use crate::definition_files::DefinitionFiles;
use crate::lane_source_tests::{Harness, LANES, PROJECT, lane};
use crate::machine_facts::{Job, MachineFacts};
use crate::store::Store;
use crate::verify::{CONFIRMATION, NOT_REVIEWED, Status, VerifyReport, VerifyScope};

/// A machine whose only facts are the tools on `PATH`; every job runs at once.
#[derive(Default)]
struct Tools(Mutex<BTreeSet<String>>);

impl MachineFacts for Tools {
    fn run(&self, _about: &Path, job: Job) {
        job();
    }

    fn mount_points(&self) -> std::io::Result<Vec<PathBuf>> {
        Ok(Vec::new())
    }

    fn device(&self, _path: &Path) -> std::io::Result<u64> {
        Ok(1)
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

    fn which(&self, tool: &str) -> bool {
        self.0.lock().unwrap().contains(tool)
    }

    fn env_var(&self, _name: &str) -> Option<Zeroizing<Vec<u8>>> {
        None
    }
}

/// A keychain with nothing in it.
struct EmptyKeychain;

impl CredentialsProvider for EmptyKeychain {
    fn read_credentials<'a>(
        &'a self,
        _url: &'a str,
        _cx: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = Result<Option<(String, Vec<u8>)>>> + 'a>> {
        Box::pin(async { Ok(None) })
    }

    fn write_credentials<'a>(
        &'a self,
        _url: &'a str,
        _username: &'a str,
        _password: &'a [u8],
        _cx: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + 'a>> {
        Box::pin(async { Ok(()) })
    }

    fn delete_credentials<'a>(
        &'a self,
        _url: &'a str,
        _cx: &'a AsyncApp,
    ) -> Pin<Box<dyn Future<Output = Result<()>> + 'a>> {
        Box::pin(async { Ok(()) })
    }
}

/// A project whose profile `desk` is active, with a folder of its own for files the scripts
/// would make.
struct World {
    harness: Harness,
    tools: Arc<Tools>,
    marks: tempfile::TempDir,
}

impl World {
    fn new(cx: &mut TestAppContext) -> Self {
        let harness = Harness::new(cx);
        let tools = Arc::new(Tools::default());
        harness
            .source
            .set_machine(tools.clone(), Some(Arc::new(EmptyKeychain)));
        harness.point_at("desk");
        Self {
            harness,
            tools,
            marks: tempfile::tempdir().unwrap(),
        }
    }

    /// A file a script would make; `@MARK@` in a profile or script stands for the folder.
    fn mark(&self, name: &str) -> PathBuf {
        self.marks.path().join(name)
    }

    fn marked(&self, text: &str) -> String {
        text.replace("@MARK@", &self.marks.path().to_string_lossy())
    }

    /// Master's files at a commit: the lane table, `profile` and the other files of the folder.
    fn files(&self, profile: &str, extra: &[(&str, &str)]) -> DefinitionFiles {
        let mut files = vec![
            ("lanes/lanes.toml".to_string(), LANES.to_string()),
            (
                "profiles/desk/profile.toml".to_string(),
                self.marked(profile),
            ),
        ];
        for (path, text) in extra {
            files.push((format!("profiles/desk/{path}"), self.marked(text)));
        }
        DefinitionFiles::new(files)
    }

    /// Lands `files` as master's commit `commit` and reads it.
    fn land(&self, commit: &str, files: DefinitionFiles, cx: &mut TestAppContext) {
        self.harness.repos.commit(commit, files);
        self.harness.repos.land(commit);
        let read = cx.update(|cx| self.harness.source.read_master(PROJECT, cx));
        cx.run_until_parked();
        futures::executor::block_on(read);
    }

    fn store(&self) -> &Store {
        self.harness.profiles.store()
    }

    /// A person confirms `files`, master's folder at `commit`.
    fn confirm(&self, commit: &str, files: &DefinitionFiles) {
        let at = Utc.with_ymd_and_hms(2030, 1, 2, 3, 4, 5).unwrap();
        self.store()
            .write_confirmation(
                PROJECT,
                "desk",
                commit,
                at,
                "someone",
                &files.profile_folder("desk"),
                PersonAtKeyboard::for_test(),
            )
            .unwrap();
    }

    fn confirmed_dir(&self) -> PathBuf {
        self.store().confirmed_dir(PROJECT, "desk").unwrap()
    }

    /// A verify that runs no process.
    fn verify(&self, scope: VerifyScope, cx: &mut TestAppContext) -> VerifyReport {
        let task = cx.update(|cx| self.harness.source.verify(PROJECT, scope, cx));
        cx.run_until_parked();
        futures::executor::block_on(task)
    }

    /// A verify that may run processes of the confirmed copy: awaited with parking allowed.
    async fn verify_running(&self, scope: VerifyScope, cx: &mut TestAppContext) -> VerifyReport {
        cx.executor().allow_parking();
        let task = cx.update(|cx| self.harness.source.verify(PROJECT, scope, cx));
        task.await
    }

    fn hook(&self, point: &str, cx: &mut TestAppContext) -> Option<PathBuf> {
        cx.update(|cx| {
            PoolsProfiles::get(cx)
                .expect("the pool source is registered")
                .hook_script(PROJECT, &lane("build", 1), point)
        })
    }
}

fn status<'a>(report: &'a VerifyReport, id: &str) -> &'a Status {
    report
        .result(id)
        .unwrap_or_else(|| panic!("{id} is not in the report: {report:#?}"))
}

fn failed(report: &VerifyReport, id: &str) -> String {
    match status(report, id) {
        Status::Failed { message, .. } => message.clone(),
        other => panic!("{id} did not fail: {other:?}\n{report:#?}"),
    }
}

fn note(report: &VerifyReport, id: &str) -> Option<String> {
    match status(report, id) {
        Status::Ok { note } => note.clone(),
        other => panic!("{id} is not ok: {other:?}\n{report:#?}"),
    }
}

/// Before any confirmation nothing of the profile runs: probes are "not reviewed" (a probe that
/// would make a file makes none), tool version checks are skipped "not reviewed", `compare`
/// says `Never`, and `hook_script` answers `None`.
#[gpui::test]
fn a_probe_of_a_never_confirmed_profile_is_not_reviewed_and_not_run(cx: &mut TestAppContext) {
    let w = World::new(cx);
    w.tools.0.lock().unwrap().insert("maker".to_string());
    let profile = r#"schema = 1
name = "Desk"

[hooks]
before_job = "scripts/before.sh"

[tools.maker]
version = ["touch", "@MARK@/tool-ran"]

[[requirement]]
probe = "scripts/make.sh"

[[requirement]]
probe = "scripts/make.sh"
deep = true
"#;
    let make = "#!/bin/sh\ntouch @MARK@/probe-ran\necho made\n";
    w.land(
        "c1",
        w.files(
            profile,
            &[("scripts/make.sh", make), ("scripts/before.sh", make)],
        ),
        cx,
    );

    let report = w.verify(VerifyScope::Deep, cx);
    assert_eq!(failed(&report, "probe:1"), NOT_REVIEWED);
    assert_eq!(failed(&report, "probe:2"), NOT_REVIEWED);
    assert_eq!(
        status(&report, "tool-version:maker"),
        &Status::Skipped {
            because: NOT_REVIEWED.to_string()
        }
    );
    assert!(report.result(CONFIRMATION).is_none(), "{report:#?}");
    assert!(!w.mark("probe-ran").exists());
    assert!(!w.mark("tool-ran").exists());

    assert_eq!(
        w.harness.source.comparison(PROJECT),
        Some(Comparison::Never)
    );
    assert_eq!(w.hook("before_job", cx), None);
    // Nothing was written: only a person's confirmation writes one.
    assert!(!w.confirmed_dir().exists());
    assert!(
        !w.store()
            .profile_dir(PROJECT, "desk")
            .unwrap()
            .join(CONFIRMED_FILE)
            .exists()
    );
}

/// A landed edit to a confirmed hook script changes nothing that runs: `hook_script` still
/// answers the confirmed copy, whose bytes are the old ones, and the status reads "1 script
/// changed", also as an advisory line of verify.
#[gpui::test]
fn a_landed_hook_edit_keeps_the_confirmed_copy_running(cx: &mut TestAppContext) {
    let w = World::new(cx);
    let profile = r#"schema = 1
name = "Desk"

[hooks]
before_job = "scripts/before.sh"

[hooks.kinds.review]
after_job = "scripts/review-after.sh"
"#;
    let old = "#!/bin/sh\necho old\n";
    let c1 = w.files(
        profile,
        &[("scripts/before.sh", old), ("scripts/review-after.sh", old)],
    );
    w.land("c1", c1.clone(), cx);
    assert_eq!(w.hook("before_job", cx), None);
    w.confirm("c1", &c1);
    assert_eq!(w.harness.source.comparison(PROJECT), Some(Comparison::Same));
    assert_eq!(w.harness.source.script_status(PROJECT), None);

    w.land(
        "c2",
        w.files(
            profile,
            &[
                ("scripts/before.sh", "#!/bin/sh\necho new\n"),
                ("scripts/review-after.sh", old),
            ],
        ),
        cx,
    );

    let hook = w
        .hook("before_job", cx)
        .expect("the confirmed hook answers");
    assert_eq!(hook, w.confirmed_dir().join("scripts/before.sh"));
    assert!(hook.is_absolute());
    assert_eq!(std::fs::read_to_string(&hook).unwrap(), old);
    assert_eq!(
        w.harness.source.script_status(PROJECT).as_deref(),
        Some("1 script changed since you confirmed it")
    );
    assert_eq!(
        w.harness.source.comparison(PROJECT),
        Some(Comparison::Differs {
            changed: vec!["scripts/before.sh".to_string()],
            scripts_changed: vec!["scripts/before.sh".to_string()],
        })
    );
    let report = w.verify(VerifyScope::Fast, cx);
    assert_eq!(
        failed(&report, CONFIRMATION),
        "1 script changed since you confirmed it"
    );
    assert!(report.passed(), "the line is advisory: {report:#?}");

    // The confirmed copy has no hook for this point of a build lane; a review lane's hook is
    // only that kind's.
    assert_eq!(w.hook("after_job", cx), None);
    let review = cx.update(|cx| {
        PoolsProfiles::get(cx)
            .unwrap()
            .hook_script(PROJECT, &lane("review", 1), "after_job")
    });
    assert_eq!(
        review,
        Some(w.confirmed_dir().join("scripts/review-after.sh"))
    );

    // A confirmed copy edited by hand no longer matches its record: no hook answers, and
    // master's copy is never answered in its place.
    std::fs::write(&hook, "#!/bin/sh\necho tampered\n").unwrap();
    assert_eq!(w.hook("before_job", cx), None);
}

/// A changed `profile.toml` (a tool version argv) runs the confirmed argv, never master's.
#[gpui::test]
async fn a_changed_tool_version_argv_runs_the_confirmed_argv(cx: &mut TestAppContext) {
    let w = World::new(cx);
    w.tools.0.lock().unwrap().insert("maker".to_string());
    let confirmed = r#"schema = 1
name = "Desk"

[tools.maker]
version = ["echo", "confirmed argv"]
pattern = "^confirmed argv$"
"#;
    let c1 = w.files(confirmed, &[]);
    w.land("c1", c1.clone(), cx);
    w.confirm("c1", &c1);
    let landed = r#"schema = 1
name = "Desk"

[tools.maker]
version = ["touch", "@MARK@/master-ran"]
"#;
    w.land("c2", w.files(landed, &[]), cx);

    let report = w.verify_running(VerifyScope::Fast, cx).await;
    assert_eq!(
        note(&report, "tool-version:maker").as_deref(),
        Some("confirmed argv")
    );
    assert!(!w.mark("master-ran").exists());
    assert_eq!(
        failed(&report, CONFIRMATION),
        "1 script changed since you confirmed it"
    );
}

/// A confirmed probe marked `deep` runs in deep verify and not in the fast set; each probe runs
/// in the confirmed folder and its first output line is its note.
#[gpui::test]
async fn a_confirmed_deep_probe_runs_only_in_deep_verify(cx: &mut TestAppContext) {
    let w = World::new(cx);
    let profile = r#"schema = 1
name = "Desk"

[[requirement]]
probe = "scripts/fast.sh"

[[requirement]]
probe = "scripts/deep.sh"
deep = true
"#;
    let c1 = w.files(
        profile,
        &[
            (
                "scripts/fast.sh",
                "#!/bin/sh\n\necho \"fast in $(pwd)\"\necho second\n",
            ),
            (
                "scripts/deep.sh",
                "#!/bin/sh\ntouch @MARK@/deep-ran\necho deep ran\n",
            ),
        ],
    );
    w.land("c1", c1.clone(), cx);
    w.confirm("c1", &c1);
    let folder = w.confirmed_dir().canonicalize().unwrap();

    let fast = w.verify_running(VerifyScope::Fast, cx).await;
    assert_eq!(
        note(&fast, "probe:1"),
        Some(format!("fast in {}", folder.display()))
    );
    assert!(fast.result("probe:2").is_none(), "{fast:#?}");
    assert!(!w.mark("deep-ran").exists());
    assert!(fast.result(CONFIRMATION).is_none(), "{fast:#?}");

    let deep = w.verify_running(VerifyScope::Deep, cx).await;
    assert_eq!(note(&deep, "probe:2").as_deref(), Some("deep ran"));
    assert!(w.mark("deep-ran").exists());
}

/// A probe or tool version command that cannot start or passes its timeout fails that
/// requirement by name, and a script whose confirmed copy does not match the record, or is not
/// in it, is not run; nothing falls back to master's copy.
#[gpui::test]
async fn a_probe_that_hangs_or_cannot_run_fails_by_name(cx: &mut TestAppContext) {
    let w = World::new(cx);
    w.tools.0.lock().unwrap().insert("gone".to_string());
    let profile = r#"schema = 1
name = "Desk"

[tools.gone]
version = ["bongos-test-no-such-program", "--version"]

[[requirement]]
probe = "scripts/hang.sh"
timeout_seconds = 1

[[requirement]]
probe = "scripts/edited.sh"

[[requirement]]
probe = "scripts/missing.sh"

[[requirement]]
probe = "scripts/fails.sh"
"#;
    let c1 = w.files(
        profile,
        &[
            ("scripts/hang.sh", "#!/bin/sh\nexec sleep 600\n"),
            ("scripts/edited.sh", "#!/bin/sh\necho fine\n"),
            ("scripts/fails.sh", "#!/bin/sh\nexit 3\n"),
        ],
    );
    w.land("c1", c1.clone(), cx);
    w.confirm("c1", &c1);
    std::fs::write(
        w.confirmed_dir().join("scripts/edited.sh"),
        w.marked("#!/bin/sh\ntouch @MARK@/edited-ran\n"),
    )
    .unwrap();
    // Master holds the missing probe; it never runs from there.
    let mut with_missing = vec![
        ("scripts/hang.sh", "#!/bin/sh\nexec sleep 600\n"),
        ("scripts/edited.sh", "#!/bin/sh\necho fine\n"),
        ("scripts/fails.sh", "#!/bin/sh\nexit 3\n"),
    ];
    with_missing.push((
        "scripts/missing.sh",
        "#!/bin/sh\ntouch @MARK@/missing-ran\n",
    ));
    w.land("c2", w.files(profile, &with_missing), cx);

    let report = w.verify_running(VerifyScope::Fast, cx).await;
    assert_eq!(
        failed(&report, "probe:1"),
        "probe scripts/hang.sh did not finish within 1 s"
    );
    assert_eq!(
        failed(&report, "probe:2"),
        "probe scripts/edited.sh does not match the confirmed copy's record: run project \
         profile: install to review it again"
    );
    assert_eq!(
        failed(&report, "probe:3"),
        "probe scripts/missing.sh is not in the confirmed copy"
    );
    assert_eq!(
        failed(&report, "probe:4"),
        "probe scripts/fails.sh failed (exit code 3)"
    );
    let gone = failed(&report, "tool-version:gone");
    assert!(
        gone.starts_with("tool 'gone' version command could not start: "),
        "{gone}"
    );
    assert!(!w.mark("edited-ran").exists());
    assert!(!w.mark("missing-ran").exists());
    // The edited copy and the new file both show as changed scripts.
    assert_eq!(
        failed(&report, CONFIRMATION),
        "2 scripts changed since you confirmed them"
    );
}

/// The marker a window action makes, for writing a confirmation.
fn person() -> PersonAtKeyboard {
    PersonAtKeyboard::for_test()
}

fn folder(entries: &[(&str, &str)]) -> Files {
    entries
        .iter()
        .map(|(path, text)| (path.to_string(), text.as_bytes().to_vec()))
        .collect()
}

const PROFILE: &str =
    "schema = 1\nname = \"Desk\"\n\n[[requirement]]\nprobe = \"scripts/probe.sh\"\n";

/// The writer copies every file with the sha256 of each in the record, makes the scripts
/// executable and nothing else, and removes what an earlier copy held that the new one lacks.
#[test]
fn write_confirmation_records_every_file_and_replaces_the_old_copy() {
    let home = tempfile::tempdir().unwrap();
    let store = Store::new(home.path().join("project-profiles"));
    let at = Utc.with_ymd_and_hms(2030, 1, 2, 3, 4, 5).unwrap();
    let c1 = folder(&[
        ("profile.toml", PROFILE),
        ("scripts/probe.sh", "#!/bin/sh\necho ok\n"),
        ("templates/old.conf", "a = 1\n"),
    ]);
    let record = store
        .write_confirmation(PROJECT, "desk", "c1", at, "someone", &c1, person())
        .unwrap();
    assert_eq!(record.commit, "c1");
    assert_eq!(record.at, "2030-01-02T03:04:05Z");
    assert_eq!(record.by, "someone");
    for (path, bytes) in &c1 {
        assert_eq!(record.files[path], sha256_hex(bytes), "{path}");
    }
    let read = store.read_confirmation(PROJECT, "desk").unwrap().unwrap();
    assert_eq!(read.record, record);
    assert_eq!(read.files, c1);
    assert_eq!(compare(&c1, Some(&read)), Comparison::Same);

    let copy = store.confirmed_dir(PROJECT, "desk").unwrap();
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = |path: &str| {
            std::fs::metadata(copy.join(path))
                .unwrap()
                .permissions()
                .mode()
                & 0o777
        };
        assert_eq!(mode("scripts/probe.sh"), 0o700);
        assert_eq!(mode("profile.toml"), 0o700);
        assert_eq!(mode("templates/old.conf"), 0o600);
        let private = std::fs::metadata(store.project_dir(PROJECT).unwrap())
            .unwrap()
            .permissions()
            .mode();
        assert_eq!(private & 0o777, 0o700);
    }

    let c2 = folder(&[
        ("profile.toml", PROFILE),
        ("scripts/probe.sh", "#!/bin/sh\necho newer\n"),
    ]);
    store
        .write_confirmation(PROJECT, "desk", "c2", at, "someone", &c2, person())
        .unwrap();
    assert!(!copy.join("templates").exists());
    let read = store.read_confirmation(PROJECT, "desk").unwrap().unwrap();
    assert_eq!(read.record.commit, "c2");
    assert_eq!(read.files, c2);

    // A path that leaves the folder is refused before anything is written.
    let outside = folder(&[("profile.toml", PROFILE), ("../escape.sh", "x")]);
    assert!(
        store
            .write_confirmation(PROJECT, "desk", "c3", at, "someone", &outside, person())
            .is_err()
    );
    assert!(
        !store
            .profile_dir(PROJECT, "desk")
            .unwrap()
            .join("escape.sh")
            .exists()
    );
    assert_eq!(
        store
            .read_confirmation(PROJECT, "desk")
            .unwrap()
            .unwrap()
            .record
            .commit,
        "c2"
    );
}

/// A marker built while agent input ran writes no confirmation: nothing is created on disk and an
/// earlier confirmation stays as it was. A marker that is not refused writes as before.
#[test]
fn a_refused_marker_writes_no_confirmation() {
    let home = tempfile::tempdir().unwrap();
    let root = home.path().join("project-profiles");
    let store = Store::new(root.clone());
    let at = Utc.with_ymd_and_hms(2030, 1, 2, 3, 4, 5).unwrap();
    let c1 = folder(&[
        ("profile.toml", PROFILE),
        ("scripts/probe.sh", "#!/bin/sh\necho ok\n"),
    ]);

    let refused = store
        .write_confirmation(
            PROJECT,
            "desk",
            "c1",
            at,
            "someone",
            &c1,
            PersonAtKeyboard::for_test_refused(),
        )
        .unwrap_err();
    assert!(
        format!("{refused:#}").contains(crate::install_review::NOT_A_PERSON),
        "{refused:#}"
    );
    assert!(!root.exists(), "nothing is written for a refused marker");
    assert!(store.read_confirmation(PROJECT, "desk").unwrap().is_none());

    store
        .write_confirmation(PROJECT, "desk", "c1", at, "someone", &c1, person())
        .unwrap();
    let c2 = folder(&[("profile.toml", PROFILE)]);
    assert!(
        store
            .write_confirmation(
                PROJECT,
                "desk",
                "c2",
                at,
                "someone",
                &c2,
                PersonAtKeyboard::for_test_refused(),
            )
            .is_err()
    );
    let read = store.read_confirmation(PROJECT, "desk").unwrap().unwrap();
    assert_eq!(read.record.commit, "c1");
    assert_eq!(read.files, c1);
}

/// A crash between two writes leaves files that do not match the record: `compare` reports
/// them and none of them is trusted to run. A copy whose record was never written compares as
/// never confirmed.
#[test]
fn a_copy_left_by_a_crash_between_writes_compares_as_changed() {
    let home = tempfile::tempdir().unwrap();
    let store = Store::new(home.path().join("project-profiles"));
    let at = Utc.with_ymd_and_hms(2030, 1, 2, 3, 4, 5).unwrap();
    let c1 = folder(&[
        ("profile.toml", PROFILE),
        ("scripts/probe.sh", "#!/bin/sh\necho ok\n"),
        ("scripts/other.sh", "#!/bin/sh\necho other\n"),
    ]);
    store
        .write_confirmation(PROJECT, "desk", "c1", at, "someone", &c1, person())
        .unwrap();
    let copy = store.confirmed_dir(PROJECT, "desk").unwrap();

    // The next confirmation wrote one file and stopped before its record.
    std::fs::write(copy.join("scripts/probe.sh"), "#!/bin/sh\necho next\n").unwrap();
    // A file of the copy replaced by a link to a file with the confirmed bytes.
    let elsewhere = home.path().join("other.sh");
    std::fs::write(&elsewhere, "#!/bin/sh\necho other\n").unwrap();
    std::fs::remove_file(copy.join("scripts/other.sh")).unwrap();
    std::os::unix::fs::symlink(&elsewhere, copy.join("scripts/other.sh")).unwrap();

    let read = store.read_confirmation(PROJECT, "desk").unwrap().unwrap();
    assert_eq!(
        compare(&c1, Some(&read)),
        Comparison::Differs {
            changed: vec![
                "scripts/other.sh".to_string(),
                "scripts/probe.sh".to_string()
            ],
            // `other.sh` is a file of the folder the profile does not run.
            scripts_changed: vec!["scripts/probe.sh".to_string()],
        }
    );
    let trusted = ConfirmedCopy::read(&store, PROJECT, "desk")
        .unwrap()
        .unwrap();
    assert_eq!(
        trusted.trusted("scripts/probe.sh"),
        Err(Untrusted::Mismatch)
    );
    assert_eq!(
        trusted.trusted("scripts/other.sh"),
        Err(Untrusted::Mismatch)
    );
    assert_eq!(trusted.trusted("../profile.toml"), Err(Untrusted::Outside));
    assert_eq!(
        trusted.trusted("profile.toml"),
        Ok(copy.join("profile.toml"))
    );

    // The record is gone (the first confirmation stopped before it): never confirmed.
    std::fs::remove_file(
        store
            .profile_dir(PROJECT, "desk")
            .unwrap()
            .join(CONFIRMED_FILE),
    )
    .unwrap();
    let read = store.read_confirmation(PROJECT, "desk").unwrap();
    assert_eq!(read, None);
    assert_eq!(compare(&c1, read.as_ref()), Comparison::Never);
}

/// A runner's copy is main's folder, trusted by its own record, and never touches the copy a
/// person confirmed.
#[test]
fn a_runner_copy_is_main_and_leaves_the_confirmed_copy_alone() {
    let home = tempfile::tempdir().unwrap();
    let store = Store::new(home.path().join("project-profiles"));
    let main = folder(&[
        ("profile.toml", PROFILE),
        ("scripts/probe.sh", "#!/bin/sh\necho ok\n"),
    ]);
    let copy = store.runner_copy(PROJECT, "desk", "c1", &main).unwrap();
    assert!(copy.profile().is_some());
    let script = copy.trusted("scripts/probe.sh").unwrap();
    assert_eq!(std::fs::read(script).unwrap(), b"#!/bin/sh\necho ok\n");
    assert_eq!(
        store
            .read_confirmation(PROJECT, "desk")
            .unwrap()
            .map(|c| c.record),
        None
    );
    assert!(copy.trusted("scripts/other.sh").is_err());
    // A path outside the folder is refused.
    let outside = folder(&[("profile.toml", PROFILE), ("../x", "y")]);
    assert!(store.runner_copy(PROJECT, "desk", "c1", &outside).is_err());
}

#[test]
fn a_withheld_variable_does_not_reach_a_check_process() {
    use crate::confirmation::{Ran, RunOptions, run_confirmed_with};
    /// Puts back the variables this test withheld when it ends, passed or failed.
    struct Withheld(Vec<String>);
    impl Drop for Withheld {
        fn drop(&mut self) {
            bongos_workflow::builtin_run::stop_withholding_from_checks(&self.0);
        }
    }
    let name = "BONGOS_TEST_WITHHELD_ALERT_TOKEN";
    let _withheld = Withheld(vec![name.to_string()]);
    bongos_workflow::builtin_run::withhold_from_checks([name.to_string()]);
    let options = RunOptions {
        env: vec![
            (name.to_string(), "secret".to_string()),
            ("BONGOS_TEST_KEPT".to_string(), "kept".to_string()),
        ],
        output_tail: 256,
    };
    let script = format!("printf '[%s][%s]' \"${{{name}-unset}}\" \"$BONGOS_TEST_KEPT\"");
    let ran = futures::executor::block_on(run_confirmed_with(
        "/bin/sh",
        vec!["-c".to_string(), script],
        std::env::temp_dir(),
        std::time::Duration::from_secs(30),
        options,
    ));
    let Ran::Exited { tail, .. } = ran else {
        panic!("the check process did not exit");
    };
    assert_eq!(String::from_utf8_lossy(&tail), "[unset][kept]");
}
