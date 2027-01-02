//! The hosted host's health release, the endings its waits show and the warm seam of a pass, over
//! this host's seams.

// The health step's release of a task held by a settled fix, over the remote's own records.
mod host_release {
    use std::sync::Arc;

    use bongos_hosted::health::HealthSeams as _;
    use bongos_lanes_model::OwnerState;
    use bongos_project_repo_model::authority::RetryPolicy;
    use gpui::TestAppContext;

    use bongos_lanes::github_host::HostHealth;
    use bongos_lanes::remote_claims::ClaimNotes;
    use bongos_lanes::test_support::FakeRemote;
    use bongos_lanes::test_support::fake_remote::{held_halted, task_claim};

    fn health(remote: &Arc<FakeRemote>, cx: &TestAppContext) -> HostHealth {
        HostHealth {
            state: remote.clone(),
            locks: None,
            targets: Default::default(),
            project: "p".to_string(),
            unattended_approvals: false,
            run_reporting: false,
            sink: None,
            retry: RetryPolicy {
                max: 3,
                base_delay: std::time::Duration::from_millis(10),
                max_delay: std::time::Duration::from_millis(40),
            },
            executor: cx.executor(),
            triggers: Box::new(bongos_hosted_model::healing::NoStopTriggers),
            item_give_back: None,
        }
    }

    #[gpui::test]
    fn release_held_frees_only_a_halted_task_held_by_that_item(cx: &mut TestAppContext) {
        let _notes = ClaimNotes::scoped();
        let remote = Arc::new(FakeRemote::default());
        let before = held_halted(&remote, "t1", Some("fixes#1"));
        let mut health = health(&remote, cx);

        // Another item's release, and a task with no record, leave the record as it is.
        assert_eq!(health.release_held("t1", "fixes#2"), Ok(false));
        assert_eq!(health.release_held("nobody", "fixes#1"), Ok(false));
        let kept = task_claim(&remote, "t1").unwrap();
        assert_eq!(kept.note, before.note);
        assert_eq!(kept.kept().unwrap().state, OwnerState::Halted);

        assert_eq!(health.release_held("t1", "fixes#1"), Ok(true));
        let released = task_claim(&remote, "t1").unwrap();
        assert_eq!(released.state, None, "no kept halted state");
        let note = released.note.clone().unwrap();
        assert_eq!((note.held_by, note.attempts), (None, 0));
        assert_eq!(released.result, before.result, "the result is kept");

        // Released already: nothing is held by the item any more.
        assert_eq!(health.release_held("t1", "fixes#1"), Ok(false));
    }

    // The health step's halt fires through the host's own triggers.
    #[gpui::test]
    fn the_health_seams_fire_the_host_triggers(cx: &mut TestAppContext) {
        let remote = Arc::new(FakeRemote::default());
        let fired = crate::test_support::hosted::RecordingTriggers::default();
        let mut firing = HostHealth {
            triggers: Box::new(fired.clone()),
            ..health(&remote, cx)
        };
        let facts = bongos_hosted::health::health_facts(
            "t1",
            Some("6501"),
            bongos_hosted_model::healing::HealthStop::AttemptsReached,
            "runner lost",
        );
        let pushed = firing.fire_stop_triggers(&facts).unwrap();
        assert_eq!(pushed.len(), 1);
        assert_eq!(*fired.0.lock().unwrap(), vec![facts]);
        // With none set, nothing fires.
        let mut none = health(&remote, cx);
        assert_eq!(
            none.fire_stop_triggers(&bongos_hosted::health::health_facts(
                "t1",
                None,
                bongos_hosted_model::healing::HealthStop::AttemptsReached,
                "runner lost",
            )),
            Ok(Vec::new())
        );
    }
}

mod endings_in_waits {
    use bongos_hosted_model::HostedSettings;
    use bongos_hosted_model::healing::Ending;
    use bongos_lanes::HostedWait;
    use crate::view::hosted_view_of;
    use bongos_project_repo_model::authority::RecordKey;

    fn body(state: &str, note_extra: &str) -> String {
        format!(
            "{state}\n[note]\nattempts = 2\nclass = \"job-time-limit\"\ntree = \"tree-a\"\ncancels = 0\n{note_extra}"
        )
    }

    fn settings(enabled: bool) -> HostedSettings {
        let mut settings = HostedSettings::default();
        settings.self_healing.enabled = enabled;
        settings
    }

    fn waits(body: &str, enabled: bool) -> Vec<HostedWait> {
        let key = RecordKey::Task("t1".to_string());
        hosted_view_of([(&key, body)], &[], &settings(enabled), &[])
            .waits
            .into_iter()
            .filter(|wait| {
                !matches!(
                    wait,
                    HostedWait::CapFull { .. } | HostedWait::SwitchOff { .. }
                )
            })
            .collect()
    }

    fn texts(waits: &[HostedWait]) -> Vec<String> {
        waits.iter().map(HostedWait::text).collect()
    }

    #[test]
    fn a_held_task_shows_its_fix_queued_instead_of_halted() {
        let body = body("state = \"halted\"", "held_by = \"fixes#3\"\n");
        assert_eq!(texts(&waits(&body, true)), ["fix queued: fixes#3"]);
    }

    #[test]
    fn a_halted_task_with_an_ending_shows_the_ending() {
        let body = body("state = \"halted\"", "[note.ending]\nkind = \"healing\"\n");
        assert_eq!(waits(&body, true), [HostedWait::Ended(Ending::Healing)]);
    }

    #[test]
    fn a_lane_held_task_with_an_ending_waits_on_the_claim_then_shows_the_ending() {
        let held = body(
            "engine = \"hosted-build-1\"\nlane = \"build-1\"\nstate = \"active\"",
            "[note.ending]\nkind = \"healing\"\n",
        );
        assert_eq!(
            waits(&held, true),
            [
                HostedWait::RemoteClaim {
                    engine: "hosted-build-1".to_string()
                },
                HostedWait::Ended(Ending::Healing)
            ]
        );
        assert_eq!(
            waits(&held, false),
            [HostedWait::RemoteClaim {
                engine: "hosted-build-1".to_string()
            }]
        );
    }

    fn status_endings(self_healing: bool) -> Vec<(String, Ending)> {
        use bongos_lanes::github_host::{remote_records_with_status, status_task_keys};
        use bongos_lanes::test_support::FakeRemote;
        use bongos_lanes_model::TaskId;

        let remote = FakeRemote::default();
        remote.put(
            RecordKey::Task("t1".to_string()),
            body("state = \"halted\"", "[note.ending]\nkind = \"healing\"\n"),
        );
        let keys = status_task_keys(self_healing, [TaskId("t1".to_string())]);
        let planned = [("build".to_string(), 1)];
        let records = futures::executor::block_on(remote_records_with_status(
            &remote, keys, &planned, 0, false,
        ))
        .unwrap();
        bongos_hosted::github_words::LiveCounts::from_records(&planned, 0, &records).endings
    }

    #[test]
    fn the_status_read_carries_the_endings_with_self_healing_on() {
        assert_eq!(status_endings(true), [("t1".to_string(), Ending::Healing)]);
    }

    #[test]
    fn with_self_healing_off_the_status_reads_no_task_record() {
        use bongos_lanes::github_host::status_task_keys;
        use bongos_lanes_model::TaskId;

        assert!(status_task_keys(false, [TaskId("t1".to_string())]).is_empty());
        assert!(status_endings(false).is_empty());
    }

    #[test]
    fn a_retried_task_shows_its_ending() {
        let body = body("", "[note.ending]\nkind = \"retried\"\nattempt = 2\n");
        assert_eq!(texts(&waits(&body, true)), ["retried"]);
    }

    #[test]
    fn a_halted_task_with_no_note_fields_reads_as_it_always_did() {
        let body = body("state = \"halted\"", "");
        assert_eq!(texts(&waits(&body, true)), ["halted, needs you"]);
    }

    #[test]
    fn with_self_healing_off_a_halted_task_shows_todays_text() {
        let held = body("state = \"halted\"", "held_by = \"fixes#3\"\n");
        assert_eq!(texts(&waits(&held, false)), ["halted, needs you"]);
        let retried = body("", "[note.ending]\nkind = \"retried\"\nattempt = 2\n");
        assert!(waits(&retried, false).is_empty());
    }
}

/// The warm step's view of the code repositories in a pass ([`bongos_lanes::github_host::HostWarm`]):
/// the tip from a local bare remote, the key files from a fake provider.
mod warm_seam {
    use std::collections::BTreeMap;
    use std::path::PathBuf;
    use std::sync::Arc;

    use bongos_forge::{FakeForge, FileContent, ForgeError, RepoRef, RunInfo, TreeBlob};
    use bongos_hosted::checkouts::{self, Repository};
    use bongos_hosted::dispatch::{
        DISPATCHER_ENGINE, PassOptions, PassSeams, Records, Stored, VERIFY_RECORD, VerifyRecord,
        run_pass, verify_paths_for,
    };
    use bongos_hosted::warm_pass::{WARM_WORKFLOW, WarmSeam};
    use bongos_hosted_model::HostedSettings;
    use bongos_hosted_model::cache_key;
    use bongos_hosted_model::generate::{HASH_MARKER, content_hash, header_hash};
    use bongos_hosted_model::plan::{HostedPlan, KeyedCache, PlanCache, PlanRepository, PlanWarm};
    use bongos_hosted_model::warm::run_name;
    use bongos_project_profile_model::format::CacheBudget;
    use bongos_project_repo_model::authority::RecordKey;
    use tempfile::TempDir;

    use crate::test_support::hosted::{Held, lane_run};
    use crate::view::{hosted_view_of, lane_runs_listed};
    use bongos_lanes::github_host::{CodeRefs, HostWarm};
    use bongos_lanes::test_support::git;

    const TOKEN_VARIABLE: &str = "APP_REPOSITORY_TOKEN";
    const TOKEN: &str = "app-token-value";
    const KEY_FILE: &str = "Cargo.lock";
    const HASH: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    /// A bare remote whose default branch is `trunk`, with one commit, in its own temp dir.
    struct Remote {
        _temp: TempDir,
        base: PathBuf,
        url: String,
        tip: String,
    }

    impl Remote {
        fn new() -> Self {
            let temp = TempDir::new().unwrap();
            let base = temp.path().canonicalize().unwrap();
            git(&base, &["init", "-q", "--bare", "-b", "trunk", "app.git"]);
            let source = base.join("source");
            std::fs::create_dir_all(&source).unwrap();
            git(&source, &["init", "-q", "-b", "trunk"]);
            std::fs::write(source.join(KEY_FILE), "lock\n").unwrap();
            git(&source, &["add", KEY_FILE]);
            git(&source, &["commit", "-q", "-m", "one"]);
            let bare = base.join("app.git");
            git(&source, &["push", "-q", bare.to_str().unwrap(), "trunk"]);
            let tip = git(&source, &["rev-parse", "HEAD"]);
            Self {
                url: format!("file://{}", bare.display()),
                _temp: temp,
                base,
                tip,
            }
        }

        fn repository(&self) -> Repository {
            Repository {
                name: "app".into(),
                url: self.url.clone(),
                token_variable: TOKEN_VARIABLE.into(),
                keep: Vec::new(),
            }
        }

        fn code(&self) -> CodeRefs {
            CodeRefs {
                repositories: vec![self.repository()],
                state_dir: self.base.join("state"),
                headless: self.base.join("bongos-headless"),
            }
        }

        /// Whether any git ran against the remote from the state directory.
        fn reached(&self) -> bool {
            self.base
                .join("state")
                .join(checkouts::REMOTE_REFS_DIR)
                .exists()
        }
    }

    fn warm_profile() -> PlanWarm {
        PlanWarm {
            profile: "rust".into(),
            label: None,
            repository: "app".into(),
            run: "cargo build".into(),
            env: BTreeMap::new(),
            every_hours: Some(24),
            minutes: None,
        }
    }

    fn keyed_cache() -> PlanCache {
        PlanCache {
            profile: "rust".into(),
            name: "deps".into(),
            paths: Vec::new(),
            key_files: Vec::new(),
            key_env: Vec::new(),
            kinds: vec!["build".into()],
            saved_by: Vec::new(),
            keyed: Some(KeyedCache {
                namespace: cache_key::namespace("rust", "deps"),
                key_files: vec![KEY_FILE.into()],
                key_files_in: Vec::new(),
                restore: Vec::new(),
                writer: Some("warm".into()),
                keep: None,
                budget: CacheBudget::First,
                key_toolchain: Vec::new(),
                max_bytes: None,
            }),
        }
    }

    fn host_warm(remote: &Remote, forge: &Arc<FakeForge>, token: Option<&'static str>) -> HostWarm {
        HostWarm {
            profiles: vec![warm_profile()],
            caches: vec![keyed_cache()],
            code: remote.code(),
            slugs: BTreeMap::from([("app".to_string(), RepoRef::parse("owner/app").unwrap())]),
            forge: forge.clone(),
            token: Box::new(move |name: &str| {
                (name == TOKEN_VARIABLE)
                    .then(|| token.map(str::to_string))
                    .flatten()
            }),
        }
    }

    /// The pass's seams with the warm step alone, as the host's seams give it.
    struct WarmOnly(Option<HostWarm>);

    impl PassSeams for WarmOnly {
        fn warm(&mut self) -> Option<&mut dyn WarmSeam> {
            self.0.as_mut().map(|warm| warm as &mut dyn WarmSeam)
        }
    }

    fn served() -> String {
        format!("# generated\n{HASH_MARKER}{HASH}\nname: x\n")
    }

    /// A forge whose listings are empty, whose files carry the verified hash (and the blob sha
    /// `s`) and whose dispatches succeed.
    fn forge() -> Arc<FakeForge> {
        let forge = FakeForge::new();
        forge.default_runs_list(Ok(Vec::new()));
        forge.default_workflow_dispatch(Ok(()));
        forge.default_file_view(Ok(FileContent {
            text: served(),
            sha: "s".into(),
        }));
        forge
    }

    /// The records of a passed verify of every file the pass uses, warm file included.
    fn verified() -> Records {
        let kinds = vec!["build".to_string()];
        let paths = verify_paths_for(&kinds, HostedSettings::default().caps.fan_out, true);
        let record = VerifyRecord {
            nonce: "n".into(),
            passed: true,
            checks: Vec::new(),
            hashes: paths
                .iter()
                .map(|path| (path.clone(), header_hash(&served()).unwrap().to_string()))
                .collect(),
            contents: paths
                .iter()
                .map(|path| (path.clone(), content_hash(&served())))
                .collect(),
        };
        let mut records = Records::new();
        records.insert(
            RecordKey::Hosted(VERIFY_RECORD.into()),
            Stored {
                version: "v".into(),
                body: toml::to_string(&record).unwrap(),
            },
        );
        records
    }

    fn options() -> PassOptions {
        let mut settings = HostedSettings::default();
        settings.switches.dispatch = true;
        settings.caps.total = 4;
        settings.caps.kinds.insert("build".into(), 2);
        PassOptions {
            engine: DISPATCHER_ENGINE.into(),
            report_only: false,
            // The first warm of a profile starts whatever the time is.
            now: 1_800_000_000,
            settings,
            kinds: vec!["build".into()],
            task_ids: Vec::new(),
            repo: RepoRef::parse("owner/project").unwrap(),
            git_ref: "main".into(),
            call: bongos_forge::CallOptions::default(),
            queues: Vec::new(),
            budget: false,
        }
    }

    fn warm_dispatches(forge: &FakeForge) -> usize {
        forge
            .calls()
            .iter()
            .filter(|call| call.method == "workflow_dispatch" && call.args[1] == WARM_WORKFLOW)
            .count()
    }

    fn warm_listings(forge: &FakeForge) -> usize {
        forge
            .calls()
            .iter()
            .filter(|call| call.method == "runs_list" && call.args[1] == WARM_WORKFLOW)
            .count()
    }

    #[test]
    fn a_binary_key_file_or_a_key_folder_takes_its_blob_shas_from_the_tree() {
        let remote = Remote::new();
        let forge = forge();
        // The contents read fails on a file that is not UTF-8 text and on a folder.
        forge.push_file_view(Err(ForgeError::Other(
            "file is not valid UTF-8 text".into(),
        )));
        forge.push_file_view(Err(ForgeError::Other("bad file content".into())));
        forge.push_file_view(Err(ForgeError::Other("bad file content".into())));
        forge.set_tree(vec![
            TreeBlob {
                path: "logo.png".into(),
                sha: "b1".into(),
            },
            TreeBlob {
                path: "assets/a.bin".into(),
                sha: "b2".into(),
            },
            TreeBlob {
                path: "assets/deep/c.bin".into(),
                sha: "b3".into(),
            },
            TreeBlob {
                path: "assetsx".into(),
                sha: "b4".into(),
            },
        ]);
        let mut warm = host_warm(&remote, &forge, Some(TOKEN));
        let paths: Vec<String> = ["logo.png", "assets", "gone", KEY_FILE]
            .into_iter()
            .map(String::from)
            .collect();
        let blobs = warm.blob_shas("app", &remote.tip, &paths).unwrap();
        assert_eq!(
            blobs,
            BTreeMap::from(
                [
                    ("logo.png", "b1"),
                    ("assets/a.bin", "b2"),
                    ("assets/deep/c.bin", "b3"),
                    (KEY_FILE, "s"),
                ]
                .map(|(path, sha)| (path.to_string(), sha.to_string()))
            )
        );
        // One tree read for the pass, with the repository's token.
        let trees: Vec<_> = forge
            .calls()
            .into_iter()
            .filter(|call| call.method == "tree")
            .collect();
        assert_eq!(trees.len(), 1, "{trees:?}");
        assert_eq!(trees[0].args, ["owner/app", remote.tip.as_str()]);
        assert!(trees[0].had_token);
    }

    #[test]
    fn a_keyed_plan_with_no_warm_run_yet_dispatches_one_with_the_repository_token() {
        let remote = Remote::new();
        let forge = forge();
        let mut seams = WarmOnly(Some(host_warm(&remote, &forge, Some(TOKEN))));
        let report = run_pass(
            &Held(verified()),
            &*forge,
            &mut seams,
            &|_| Default::default(),
            &options(),
        )
        .unwrap();
        assert_eq!(warm_dispatches(&forge), 1, "{}", report.text());
        assert!(
            report.text().contains("warm `rust`: started"),
            "{}",
            report.text()
        );
        // The key file is read at the remote's tip, from the code repository, with its token.
        let reads: Vec<_> = forge
            .calls()
            .into_iter()
            .filter(|call| call.method == "file_view" && call.args[1] == KEY_FILE)
            .collect();
        assert_eq!(reads.len(), 1, "{reads:?}");
        assert_eq!(reads[0].args, ["owner/app", KEY_FILE, remote.tip.as_str()]);
        assert!(reads[0].had_token);
    }

    #[test]
    fn a_missing_repository_token_reports_and_starts_no_warm_run() {
        let remote = Remote::new();
        let forge = forge();
        let mut seams = WarmOnly(Some(host_warm(&remote, &forge, None)));
        let report = run_pass(
            &Held(verified()),
            &*forge,
            &mut seams,
            &|_| Default::default(),
            &options(),
        )
        .unwrap();
        assert_eq!(warm_dispatches(&forge), 0);
        assert!(
            report.text().contains(&format!(
                "repository token `{TOKEN_VARIABLE}` of `app` is not set"
            )),
            "{}",
            report.text()
        );
        assert!(
            !forge
                .calls()
                .iter()
                .any(|call| call.method == "file_view" && call.args[1] == KEY_FILE)
        );
    }

    #[test]
    fn a_plan_without_warm_profiles_reaches_no_repository_and_lists_no_warm_runs() {
        let remote = Remote::new();
        let forge = forge();
        let plan = HostedPlan {
            repositories: vec![PlanRepository {
                name: "app".into(),
                url: "https://github.com/owner/app".into(),
                default_branch: None,
                merge_method: "squash".into(),
                merge_is_ship: false,
                deployments: false,
                token: TOKEN_VARIABLE.into(),
                read_token: None,
                is_host: false,
                tokens: Vec::new(),
            }],
            caches: vec![keyed_cache()],
            ..HostedPlan::default()
        };
        let warm = HostWarm::of(&plan, remote.code(), forge.clone());
        assert!(warm.is_none());
        let mut seams = WarmOnly(warm);
        run_pass(
            &Held(verified()),
            &*forge,
            &mut seams,
            &|_| Default::default(),
            &options(),
        )
        .unwrap();
        assert_eq!(warm_listings(&forge), 0);
        assert_eq!(warm_dispatches(&forge), 0);
        assert!(!remote.reached());
    }

    #[test]
    fn every_live_warm_run_counts_in_the_views_total_named_or_not() {
        let mut settings = HostedSettings::default();
        settings.caps.total = 4;
        settings.caps.kinds.insert("build".into(), 2);
        let kinds = vec!["build".to_string()];
        let forge = FakeForge::new();
        let warm_run = |id, status: &str| RunInfo {
            workflow: format!(".github/workflows/{WARM_WORKFLOW}"),
            ..lane_run(id, &run_name("rust", "0123456789ab"), status)
        };
        forge.push_runs_list(Ok(vec![lane_run(77, "bongos build-1", "in_progress")]));
        forge.push_runs_list(Ok(vec![
            warm_run(80, "in_progress"),
            warm_run(79, "completed"),
            // A queued run the provider has not named yet still holds a job.
            RunInfo {
                name: String::new(),
                ..warm_run(81, "queued")
            },
        ]));
        let slug = RepoRef::parse("owner/project").unwrap();
        let runs = lane_runs_listed(
            &*forge,
            &bongos_forge::CallOptions::default(),
            &slug,
            &kinds,
            true,
        )
        .unwrap();
        assert_eq!(warm_listings(&forge), 1);
        let view = hosted_view_of(std::iter::empty(), &runs, &settings, &kinds);
        assert_eq!(
            bongos_lanes::caps_line(&view.caps).as_deref(),
            Some("hosted jobs: total 3 of 4, build 1 of 2")
        );
    }
}
