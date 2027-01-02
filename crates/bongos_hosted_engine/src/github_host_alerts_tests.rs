//! The alert sync after a pass, over the fake forge's issue host and an in-memory store.

/// The alert sync after a pass, over `FakeForge`'s issue host and an in-memory store. Every time
/// is the injected `NOW`; the environment is a map each test passes in.
mod alerts_after_pass {
    use std::cell::RefCell;
    use std::collections::BTreeMap;
    use std::sync::Mutex;

    use bongos_forge::{
        CallOptions, FakeForge, ForgeError, IssueInfo, IssueState, RepoInfo, RepoRef, TokenScope,
    };
    use bongos_hosted::dispatch::{
        HOSTING_RATE_LIMIT, PASS_RECORD, PassRecord, PassReport, PassStore, PassWrite, Records,
        Stored, WatchAlert,
    };
    use bongos_hosted_model::alerts::{ALERTS_RECORD, AlertsRecord, SyncOutcome as Outcome};
    use bongos_hosted_model::dispatch::{Hold, Plan};
    use bongos_hosted_model::plan::fixtures::private_with_host;
    use bongos_hosted_model::{Alerts, HostedSettings};
    use bongos_project_repo_model::authority::RecordKey;

    use crate::pass::{AfterPass, alerts_after_pass};
    use crate::pass_seams::fix_items_of;

    const NOW: u64 = 2_000_000_000;
    const ALERT_REPO: &str = "owner/alerts";
    const PROJECT_REPO: &str = "owner/project";
    const PROJECT: &str = "proj-7";
    const ALERT_TOKEN: &str = "github_pat_alerts_value";
    const PLANTED: &str = "ghp_planted_secret_42";

    /// A store of records in memory: each write gives a new version, and the next `lose` swaps
    /// are lost as to another writer.
    #[derive(Default)]
    struct Store {
        records: Mutex<Records>,
        next: Mutex<u64>,
        lose: Mutex<u32>,
        reads: Mutex<u32>,
        swaps: Mutex<u32>,
    }

    impl Store {
        fn put(&self, key: RecordKey, body: &str) {
            let mut next = self.next.lock().unwrap();
            *next += 1;
            self.records.lock().unwrap().insert(
                key,
                Stored {
                    version: format!("v{next}"),
                    body: body.to_string(),
                },
            );
        }

        fn get(&self, key: &RecordKey) -> Option<Stored> {
            self.records.lock().unwrap().get(key).cloned()
        }

        fn alerts(&self) -> Option<AlertsRecord> {
            self.get(&alerts_key())
                .map(|stored| AlertsRecord::parse(&stored.body).expect("a record"))
        }
    }

    impl PassStore for Store {
        fn read_fresh(&self, keys: &[RecordKey]) -> Result<Records, String> {
            *self.reads.lock().unwrap() += 1;
            let records = self.records.lock().unwrap();
            Ok(keys
                .iter()
                .filter_map(|key| Some((key.clone(), records.get(key)?.clone())))
                .collect())
        }

        fn list_hosted(&self) -> Result<Vec<String>, String> {
            Ok(Vec::new())
        }

        fn swap(&self, writes: Vec<PassWrite>) -> Result<(), String> {
            *self.swaps.lock().unwrap() += 1;
            {
                let mut lose = self.lose.lock().unwrap();
                if *lose > 0 {
                    *lose -= 1;
                    return Err("state contention: another bongos changed the record".into());
                }
            }
            for write in &writes {
                let found = self.get(&write.key).map(|stored| stored.version);
                if found != write.expected {
                    return Err("state contention: the version moved".into());
                }
            }
            for write in writes {
                self.put(write.key, &write.body);
            }
            Ok(())
        }
    }

    fn alerts_key() -> RecordKey {
        RecordKey::Hosted(ALERTS_RECORD.to_string())
    }

    fn slug(text: &str) -> RepoRef {
        RepoRef::parse(text).expect("a slug")
    }

    fn settings() -> HostedSettings {
        let mut settings = HostedSettings::default();
        settings.alerts = Alerts::on_for_tests(ALERT_REPO);
        settings
    }

    /// An issue host where the alert token manages issues only, everywhere, and every
    /// repository reads as `private`.
    fn host(private: bool) -> std::sync::Arc<FakeForge> {
        let forge = FakeForge::new();
        for name in [ALERT_REPO, PROJECT_REPO, "owner/app", "owner/actions-host"] {
            forge.set_token_scope(
                &slug(name),
                TokenScope {
                    issues: true,
                    ..TokenScope::default()
                },
            );
        }
        forge.default_repo_view(Ok(RepoInfo {
            default_branch: "main".to_string(),
            visibility: if private { "private" } else { "public" }.to_string(),
            private,
            allow_merge_commit: false,
            allow_squash_merge: true,
            allow_rebase_merge: false,
        }));
        forge
    }

    fn env_of(pairs: &[(&str, &str)]) -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string()))
            .collect()
    }

    fn token_env() -> BTreeMap<String, String> {
        env_of(&[("ALERTS_TOKEN", ALERT_TOKEN)])
    }

    /// A report over the store's records as they are now: a pass whose read saw them.
    fn report_of(store: &Store) -> PassReport {
        PassReport {
            records: store.records.lock().unwrap().clone(),
            record: Some(PassRecord::default()),
            ..PassReport::default()
        }
    }

    fn halt(store: &Store, task: &str) {
        store.put(
            RecordKey::Task(task.to_string()),
            "state = \"halted\"\n\n[note]\nattempts = 3\nclass = \"runner-lost\"\ntree = \"abc\"\ncancels = 0\n",
        );
    }

    fn run(
        forge: &FakeForge,
        store: &Store,
        settings: &HostedSettings,
        report: &PassReport,
        values: &BTreeMap<String, String>,
        pass_call: &CallOptions,
    ) -> Vec<String> {
        let plan = private_with_host().build().expect("a plan");
        let origin = slug(PROJECT_REPO);
        let env = |name: &str| values.get(name).cloned();
        alerts_after_pass(AfterPass {
            forge,
            pass_call,
            store,
            now: NOW,
            env: &env,
            settings,
            plan: &plan,
            project: PROJECT,
            project_repository: Some(&origin),
            report,
            read: &fix_items_of,
            time_limits: false,
        })
    }

    fn open_issues(forge: &FakeForge) -> Vec<IssueInfo> {
        forge
            .issues(&slug(ALERT_REPO))
            .into_iter()
            .filter(|issue| issue.state == IssueState::Open)
            .collect()
    }

    #[test]
    fn alerts_off_make_no_forge_call_and_read_no_token() {
        let forge = host(true);
        let store = Store::default();
        halt(&store, "t1");
        let asked = RefCell::new(Vec::<String>::new());
        let env = |name: &str| {
            asked.borrow_mut().push(name.to_string());
            Some(ALERT_TOKEN.to_string())
        };
        let plan = private_with_host().build().expect("a plan");
        let report = report_of(&store);
        let reads = *store.reads.lock().unwrap();
        let lines = alerts_after_pass(AfterPass {
            forge: &*forge,
            pass_call: &CallOptions::default(),
            store: &store,
            now: NOW,
            env: &env,
            settings: &HostedSettings::default(),
            plan: &plan,
            project: PROJECT,
            project_repository: None,
            report: &report,
            read: &fix_items_of,
            time_limits: false,
        });
        assert!(lines.is_empty(), "{lines:?}");
        assert!(forge.calls().is_empty(), "{:?}", forge.calls());
        assert!(asked.borrow().is_empty());
        assert_eq!(*store.reads.lock().unwrap(), reads);
        assert_eq!(*store.swaps.lock().unwrap(), 0);
        assert_eq!(store.get(&alerts_key()), None);
    }

    #[test]
    fn an_unreachable_alert_repository_returns_lines_and_leaves_the_pass_record() {
        let forge = host(true);
        forge.inject_method_failure("issue_list", ForgeError::Offline);
        let store = Store::default();
        let pass_key = RecordKey::Hosted(PASS_RECORD.to_string());
        store.put(pass_key.clone(), "at = 5\n");
        halt(&store, "t1");
        let pass_before = store.get(&pass_key);
        let lines = run(
            &forge,
            &store,
            &settings(),
            &report_of(&store),
            &token_env(),
            &CallOptions::default(),
        );
        assert!(
            lines
                .iter()
                .any(|line| line == "alerts: the alert repository is unreachable: offline"),
            "{lines:?}"
        );
        assert_eq!(store.get(&pass_key), pass_before);
        let record = store.alerts().expect("the alert record");
        assert_eq!(record.sync.outcome, Outcome::Unreachable);
        assert_eq!(record.sync.reason, "offline");
        assert!(open_issues(&forge).is_empty());
    }

    #[test]
    fn a_rate_limited_pass_closes_no_held_dispatch_or_watcher_issue() {
        let forge = host(true);
        let store = Store::default();
        let mut settings = settings();
        settings.switches.dispatch = true;
        settings.switches.cancel = false;
        let call = CallOptions::default();
        let mut first = report_of(&store);
        first.plan.held = Some(Hold::VerifyNotPassed);
        first.seams.watch_alerts = vec![WatchAlert {
            watcher: "stall".to_string(),
            run: "6501".to_string(),
            task: Some("t2".to_string()),
            key: "stall:6501".to_string(),
            text: "run 6501 has been silent".to_string(),
            hard: true,
        }];
        run(&forge, &store, &settings, &first, &token_env(), &call);
        assert_eq!(
            open_issues(&forge).len(),
            2,
            "{:?}",
            forge.issues(&slug(ALERT_REPO))
        );

        // A rate limit: the default plan and no watcher line, over a partial listing.
        let mut limited = report_of(&store);
        limited.plan = Plan::default();
        limited.failure = Some(HOSTING_RATE_LIMIT.to_string());
        run(&forge, &store, &settings, &limited, &token_env(), &call);
        assert_eq!(open_issues(&forge).len(), 2);

        // Every run listed but the watchers incomplete: only the held dispatch is gone.
        let mut unwatched = report_of(&store);
        unwatched.seams.watch_incomplete = true;
        run(&forge, &store, &settings, &unwatched, &token_env(), &call);
        let open = open_issues(&forge);
        assert_eq!(open.len(), 1, "{open:?}");
        assert!(open[0].title.contains("6501"), "{:?}", open[0].title);
    }

    #[test]
    fn a_pass_that_ended_early_still_syncs() {
        let forge = host(true);
        let store = Store::default();
        halt(&store, "t1");
        let mut report = report_of(&store);
        report.failure = Some(HOSTING_RATE_LIMIT.to_string());
        let lines = run(
            &forge,
            &store,
            &settings(),
            &report,
            &token_env(),
            &CallOptions::default(),
        );
        assert_eq!(open_issues(&forge).len(), 1, "{lines:?}");
        assert_eq!(store.alerts().expect("a record").open.len(), 1);
    }

    fn verify_record(passed: bool) -> bongos_hosted::dispatch::VerifyRecord {
        bongos_hosted::dispatch::VerifyRecord {
            nonce: "n1".to_string(),
            passed,
            checks: vec![bongos_hosted::dispatch::VerifyCheck {
                name: "sandbox".to_string(),
                passed,
                reason: "probe".to_string(),
            }],
            ..Default::default()
        }
    }

    fn verify_alerts(
        forge: &FakeForge,
        store: &Store,
        settings: &HostedSettings,
        values: &BTreeMap<String, String>,
        record: &bongos_hosted::dispatch::VerifyRecord,
    ) -> Vec<String> {
        let plan = private_with_host().build().expect("a plan");
        let origin = slug(PROJECT_REPO);
        let env = |name: &str| values.get(name).cloned();
        crate::job_setup::verify_alerts(
            forge,
            store,
            settings,
            &plan,
            Some(&origin),
            PROJECT,
            record,
            &env,
        )
    }

    #[test]
    fn a_failed_verify_with_the_token_opens_one_failed_verify_issue() {
        let forge = host(true);
        let store = Store::default();
        let lines = verify_alerts(
            &forge,
            &store,
            &settings(),
            &token_env(),
            &verify_record(false),
        );
        let open = open_issues(&forge);
        assert_eq!(open.len(), 1, "{lines:?} {open:?}");
        assert_eq!(store.alerts().expect("a record").open.len(), 1);
    }

    #[test]
    fn a_second_failed_verify_opens_no_duplicate() {
        let forge = host(true);
        let store = Store::default();
        let failed = verify_record(false);
        verify_alerts(&forge, &store, &settings(), &token_env(), &failed);
        verify_alerts(&forge, &store, &settings(), &token_env(), &failed);
        assert_eq!(open_issues(&forge).len(), 1);
        assert_eq!(forge.issues(&slug(ALERT_REPO)).len(), 1);
    }

    #[test]
    fn a_passing_verify_closes_only_the_failed_verify_issue() {
        let forge = host(true);
        let store = Store::default();
        halt(&store, "t1");
        run(
            &forge,
            &store,
            &settings(),
            &report_of(&store),
            &token_env(),
            &CallOptions::default(),
        );
        assert_eq!(open_issues(&forge).len(), 1);
        verify_alerts(
            &forge,
            &store,
            &settings(),
            &token_env(),
            &verify_record(false),
        );
        assert_eq!(open_issues(&forge).len(), 2);
        verify_alerts(
            &forge,
            &store,
            &settings(),
            &token_env(),
            &verify_record(true),
        );
        let open = open_issues(&forge);
        assert_eq!(open.len(), 1, "{open:?}");
        assert!(
            !open[0].title.to_lowercase().contains("verify"),
            "{:?}",
            open[0].title
        );
    }

    #[test]
    fn a_failed_verify_with_alerts_off_or_no_token_calls_nothing() {
        let forge = host(true);
        let store = Store::default();
        let failed = verify_record(false);
        let lines = verify_alerts(
            &forge,
            &store,
            &HostedSettings::default(),
            &token_env(),
            &failed,
        );
        assert!(lines.is_empty());
        let lines = verify_alerts(&forge, &store, &settings(), &BTreeMap::new(), &failed);
        assert!(lines.is_empty());
        assert!(forge.calls().is_empty(), "{:?}", forge.calls());
        assert_eq!(*store.reads.lock().unwrap(), 0);
        assert_eq!(*store.swaps.lock().unwrap(), 0);
    }

    #[test]
    fn the_project_visibility_is_read_with_the_pass_call_never_the_alert_token() {
        let forge = host(true);
        let store = Store::default();
        halt(&store, "t1");
        // The pass's own call carries no token here; the alert token is set.
        run(
            &forge,
            &store,
            &settings(),
            &report_of(&store),
            &token_env(),
            &CallOptions::default(),
        );
        let calls = forge.calls();
        let project_views: Vec<_> = calls
            .iter()
            .filter(|call| call.method == "repo_view" && call.args == [PROJECT_REPO])
            .collect();
        assert_eq!(project_views.len(), 1, "{calls:?}");
        assert!(!project_views[0].had_token);
        // Every other call is the alert token's.
        assert!(
            calls
                .iter()
                .filter(|call| !(call.method == "repo_view" && call.args == [PROJECT_REPO]))
                .all(|call| call.had_token),
            "{calls:?}"
        );
        let record = store.alerts().expect("a record");
        assert!(record.visibility.project_private);
        assert_eq!(record.visibility.checked_at, NOW);
    }

    #[test]
    fn a_planted_secret_and_private_slugs_never_reach_an_issue() {
        let forge = host(true);
        let store = Store::default();
        halt(&store, "t1");
        store.put(
            RecordKey::Hosted("evidence-77".to_string()),
            &format!(
                "run = \"77\"\ntask = \"t1\"\nreason = \"push to owner/project failed with {PLANTED}\"\nevents = [\"cloned owner/app\", \"token {PLANTED}\", \"alert token {ALERT_TOKEN}\", \"see owner/alerts\"]\n"
            ),
        );
        let values = env_of(&[("ALERTS_TOKEN", ALERT_TOKEN), ("APP_TOKEN", PLANTED)]);
        run(
            &forge,
            &store,
            &settings(),
            &report_of(&store),
            &values,
            &CallOptions::default(),
        );
        let issues = forge.issues(&slug(ALERT_REPO));
        assert_eq!(issues.len(), 1);
        let mut texts = vec![issues[0].title.clone(), issues[0].body.clone()];
        texts.extend(forge.issue_comments(&slug(ALERT_REPO), issues[0].number));
        for text in &texts {
            for hidden in [PLANTED, ALERT_TOKEN, PROJECT_REPO, "owner/app"] {
                assert!(!text.contains(hidden), "{hidden} in {text}");
            }
        }
        assert!(
            issues[0].body.contains("see owner/alerts"),
            "{}",
            issues[0].body
        );
        assert!(issues[0].body.contains("<secret>"), "{}", issues[0].body);
        let record = store.get(&alerts_key()).expect("a record").body;
        assert!(
            !record.contains(PLANTED) && !record.contains(PROJECT_REPO),
            "{record}"
        );
    }

    #[test]
    fn the_record_is_written_and_the_next_pass_reads_it() {
        let forge = host(true);
        let store = Store::default();
        halt(&store, "t1");
        let call = CallOptions::default();
        run(
            &forge,
            &store,
            &settings(),
            &report_of(&store),
            &token_env(),
            &call,
        );
        let first = store.alerts().expect("a record");
        assert_eq!(first.repository, ALERT_REPO);
        assert_eq!(first.open.len(), 1);
        assert_eq!(first.open[0].seen, 1);
        let mark = forge.calls().len();
        let lines = run(
            &forge,
            &store,
            &settings(),
            &report_of(&store),
            &token_env(),
            &call,
        );
        let next = store.alerts().expect("a record");
        assert_eq!(next.open.len(), 1, "{lines:?}");
        assert_eq!(next.open[0].seen, 2);
        assert_eq!(forge.issues(&slug(ALERT_REPO)).len(), 1);
        // Within the day the record's checks hold: no probe and no visibility read again.
        assert!(
            forge.calls()[mark..]
                .iter()
                .all(|call| call.method != "token_probe" && call.method != "repo_view"),
            "{:?}",
            &forge.calls()[mark..]
        );
    }

    #[test]
    fn a_lost_record_swap_reads_again_once() {
        let forge = host(true);
        let store = Store::default();
        halt(&store, "t1");
        *store.lose.lock().unwrap() = 1;
        let reads = *store.reads.lock().unwrap();
        let call = CallOptions::default();
        let lines = run(
            &forge,
            &store,
            &settings(),
            &report_of(&store),
            &token_env(),
            &call,
        );
        assert_eq!(*store.reads.lock().unwrap(), reads + 1);
        assert_eq!(*store.swaps.lock().unwrap(), 2);
        assert!(
            lines.iter().all(|line| !line.contains("not written")),
            "{lines:?}"
        );
        assert_eq!(store.alerts().expect("a record").open.len(), 1);
        assert_eq!(forge.issues(&slug(ALERT_REPO)).len(), 1);

        // Lost twice: a note, and no third try.
        let store = Store::default();
        halt(&store, "t1");
        *store.lose.lock().unwrap() = 2;
        let lines = run(
            &forge,
            &store,
            &settings(),
            &report_of(&store),
            &token_env(),
            &call,
        );
        assert_eq!(*store.swaps.lock().unwrap(), 2);
        assert!(
            lines
                .iter()
                .any(|line| line.starts_with("alerts: the alert record was not written")),
            "{lines:?}"
        );
        assert_eq!(store.get(&alerts_key()), None);
    }

    /// The fields of the item a stop is filed as, as `PoolsStopSink::fields` writes them (that
    /// writer is private to `bongos_pools`, which this crate does not depend on).
    fn stop_fields(stop: &bongos_hosted_model::healing::StopFacts) -> BTreeMap<String, String> {
        let mut fields = BTreeMap::new();
        for (name, value) in [
            ("run", stop.run.as_deref()),
            ("workflow", stop.workflow.as_deref()),
            ("task", stop.task.as_deref()),
            ("reason", Some(stop.reason.as_str())),
            ("class", Some(stop.class.as_str())),
            ("evidence", stop.evidence.as_deref()),
            ("run_name", stop.extra.run_name.as_deref()),
        ] {
            if let Some(value) = value {
                fields.insert(name.to_string(), value.to_string());
            }
        }
        fields.insert("signature".to_string(), stop.signature());
        fields
    }

    /// The record body of a fix queue holding one item filed for `stop`, with the failure reasons
    /// of its repair attempts (none for an item just filed).
    fn queue_body(
        stop: &bongos_hosted_model::healing::StopFacts,
        failures: &[&str],
        state: bongos_pools_model::ItemState,
    ) -> String {
        use bongos_pools_model::{Failure, Healing, Item, Stamp, StopEntry};
        #[derive(serde::Serialize)]
        struct Entry {
            item: Item,
        }
        #[derive(serde::Serialize)]
        struct Body {
            sequence: u64,
            items: Vec<Entry>,
        }
        let stamp = Stamp {
            by: "pass".to_string(),
            at: "2026-12-25T00:00:00Z".to_string(),
        };
        let item = Item {
            id: "0190aaaa-bbbb-7ccc-8ddd-eeeeeeeeeeee".to_string(),
            queue: "fixes".to_string(),
            seq: 7,
            fields: stop_fields(stop),
            state,
            attempts: failures.len() as u32,
            claim: None,
            failures: failures
                .iter()
                .enumerate()
                .map(|(index, reason)| Failure {
                    attempt: index as u32 + 1,
                    run: format!("90{index}"),
                    reason: reason.to_string(),
                    at: "2026-12-25T01:00:00Z".to_string(),
                })
                .collect(),
            pushed: stamp,
            ended: None,
            unattended: None,
            refused: None,
            before: Vec::new(),
            after: Vec::new(),
            link_notes: Vec::new(),
            areas: Vec::new(),
            paths: Vec::new(),
            scope: None,
            healing: Some(Healing {
                stops: vec![StopEntry {
                    run: stop.run.clone().unwrap_or_default(),
                    task: "t1".to_string(),
                    at: "2026-12-25T00:00:00Z".to_string(),
                    evidence: None,
                }],
                count: 1,
                depth: 1,
                ..Healing::default()
            }),
        };
        toml::to_string(&Body {
            sequence: 1,
            items: vec![Entry { item }],
        })
        .expect("a body")
    }

    /// The needs the alert sync collects from the fix queue `body` with run reporting on.
    fn time_limit_needs(body: &str) -> Vec<bongos_hosted_model::alerts::Need> {
        use bongos_hosted::alert_needs::{NeedInputs, collect};
        let mut settings = HostedSettings::default();
        settings.self_healing = bongos_hosted_model::SelfHealing::on_for_tests("fixes");
        let records = Records::new();
        collect(&NeedInputs {
            records: &records,
            settings: &settings,
            hold: None,
            verify_failed: None,
            pause_seen: None,
            now: NOW,
            watch: &[],
            fix_items: Some(fix_items_of(body)),
            runs_complete: true,
            watch_complete: true,
            time_limits: true,
            kind_holds: &[],
        })
        .needs
    }

    fn time_limit_stop() -> bongos_hosted_model::healing::StopFacts {
        use bongos_hosted_model::healing::{StopFacts, StopSource};
        StopFacts::time_limit(
            "4242",
            true,
            Some("nightly"),
            Some("t1"),
            StopSource::Watcher("run 4242 hit the job time limit".to_string()),
        )
    }

    #[test]
    fn a_freshly_filed_time_limit_item_gives_one_time_limit_need() {
        use bongos_hosted_model::alerts::NeedKind;
        let body = queue_body(&time_limit_stop(), &[], bongos_pools_model::ItemState::Open);
        let items = fix_items_of(&body).expect("items");
        assert_eq!(items.len(), 1);
        assert_eq!(items[0].reason, "");
        assert_eq!(items[0].stop_reason, "job time limit reached");
        let needs = time_limit_needs(&body);
        assert_eq!(needs.len(), 1, "{needs:?}");
        assert_eq!(needs[0].kind, NeedKind::TimeLimit);
    }

    #[test]
    fn a_time_limit_item_with_a_later_unrelated_failure_still_gives_its_need() {
        use bongos_hosted_model::alerts::NeedKind;
        let body = queue_body(
            &time_limit_stop(),
            &["the repair run was cancelled"],
            bongos_pools_model::ItemState::Claimed,
        );
        let needs = time_limit_needs(&body);
        assert_eq!(needs.len(), 1, "{needs:?}");
        assert_eq!(needs[0].kind, NeedKind::TimeLimit);
    }

    #[test]
    fn an_item_of_another_stop_whose_repair_failed_at_the_time_limit_gives_no_need() {
        use bongos_hosted_model::healing::{StopFacts, StopSource};
        let mut stop = StopFacts::time_limit(
            "4242",
            true,
            None,
            Some("t1"),
            StopSource::Watcher(String::new()),
        );
        stop.reason = "stalled".to_string();
        stop.class = "stall".to_string();
        let body = queue_body(
            &stop,
            &["job time limit reached"],
            bongos_pools_model::ItemState::Open,
        );
        let items = fix_items_of(&body).expect("items");
        assert_eq!(items[0].reason, "job time limit reached");
        assert_eq!(items[0].stop_reason, "stalled");
        assert!(time_limit_needs(&body).is_empty());
    }
}
