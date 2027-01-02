//! The give-back of a halted job: the stop facts it reads from the last run, and what it does for a
//! task held by a fix, and the changed-file record it writes for a pushed task.

mod stop_facts {
    use bongos_hosted_model::healing::StopSource;
    use bongos_workflow_model::failure::{Failure, FailureReason};
    use bongos_workflow_model::record::{EndState, NodeKey, RunState, StopItem};

    use bongos_lanes::github_host::{LastRunRead, stop_facts_of};

    const RUN: &str = "0193f2a4-7c1e-7b10-9f00-0123456789ab";

    fn failed(reason: FailureReason) -> LastRunRead {
        let failure = Failure::new(reason, Some(NodeKey::new("plan", 1)), "");
        LastRunRead {
            run: RUN.to_string(),
            workflow: "ship".to_string(),
            state: RunState {
                ended: Some((EndState::Failed, Some(failure))),
                ..RunState::default()
            },
        }
    }

    fn blocked(item: &str, reason: Option<FailureReason>) -> LastRunRead {
        let mut last = reason.map_or_else(
            || LastRunRead {
                run: RUN.to_string(),
                workflow: "ship".to_string(),
                state: RunState::default(),
            },
            failed,
        );
        last.state.blocked.insert(
            NodeKey::new("build", 3),
            StopItem {
                id: item.to_string(),
                ..StopItem::default()
            },
        );
        last
    }

    #[test]
    fn a_definition_failure_gives_its_facts() {
        let facts =
            stop_facts_of("task-1", &failed(FailureReason::NodeOutputInvalid), None).unwrap();
        assert_eq!(facts.run.as_deref(), Some(RUN));
        assert_eq!(facts.workflow.as_deref(), Some("ship"));
        assert_eq!(facts.task.as_deref(), Some("task-1"));
        assert_eq!(facts.reason, "node output invalid");
        assert_eq!(
            facts.class,
            FailureReason::NodeOutputInvalid.class().label()
        );
        assert_eq!(facts.source, StopSource::Halt);
        assert_eq!(
            facts.evidence.as_deref(),
            Some(format!("hosted/evidence-{RUN}").as_str())
        );
        assert_eq!(facts.person_must_act(false), None);
    }

    #[test]
    fn a_third_fix_round_gives_its_facts() {
        let facts = stop_facts_of("task-1", &blocked("fix-rounds", None), None).unwrap();
        assert_eq!(
            facts.source,
            StopSource::Deferred {
                stop_item: Some("fix-rounds".to_string())
            }
        );
        assert_eq!(facts.reason, "blocked");
        assert_eq!(facts.person_must_act(false), None);
        assert!(facts.evidence.is_some());
    }

    #[test]
    fn a_missing_secret_is_for_a_person() {
        let facts = stop_facts_of("task-1", &blocked("secret", None), None).unwrap();
        assert_eq!(facts.person_must_act(false), Some("a secret or a purchase"));
        let named = stop_facts_of("task-1", &failed(FailureReason::MissingSecret), None).unwrap();
        assert_eq!(named.person_must_act(false), Some("a secret or a purchase"));
    }

    #[test]
    fn a_question_with_no_default_is_for_a_person() {
        let facts =
            stop_facts_of("task-1", &blocked("question-with-no-default", None), None).unwrap();
        assert_eq!(
            facts.person_must_act(false),
            Some("an approval, a gate or a question with no default")
        );
    }

    #[test]
    fn a_runner_loss_gives_no_facts() {
        for reason in [
            FailureReason::RunnerLost,
            FailureReason::JobTimeLimit,
            FailureReason::UsageLimit,
            FailureReason::Stalled,
            FailureReason::Overrun,
        ] {
            assert_eq!(
                stop_facts_of("task-1", &failed(reason), None),
                None,
                "{reason}"
            );
        }
    }

    #[test]
    fn a_run_that_did_not_stop_gives_no_facts() {
        let last = LastRunRead {
            run: RUN.to_string(),
            workflow: "ship".to_string(),
            state: RunState::default(),
        };
        assert_eq!(stop_facts_of("task-1", &last, None), None);
    }
}

// The give-back of a halted job over this host's seams, with self-healing on or off: what the
// released record on the remote holds.
mod held_by_fix {
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};

    use bongos_hosted::finish::{Caller, GiveBackRequest, Held, JobOutcome, Release};
    use bongos_hosted_model::healing::{Ending, Filed, StopFacts, StopSink};
    use bongos_hosted_model::note::{EndClass, HostedNote};
    use bongos_lanes_model::{LaneId, OwnerState, TaskId};
    use bongos_project_repo_model::authority::{EngineId, RetryPolicy};
    use bongos_workflow_model::failure::{Failure, FailureReason};
    use bongos_workflow_model::record::{EndState, NodeKey, RunState};
    use gpui::TestAppContext;

    use bongos_hosted::evidence::Scrub;
    use bongos_workflow_model::record::FinishedNode;

    use crate::give_back::{give_back_over, kept_halted};
    use crate::writers::{EvidenceSource, evidence_input};
    use bongos_lanes::github_host::{LastRunRead, scrub_of, tests_scrub_of};
    use bongos_lanes::remote_claims::{
        ClaimNotes, ExecutorWaiter, KeptState, LaneClaim, RemoteAuthority, TaskClaim, lane_key,
        task_key,
    };
    use bongos_lanes::test_support::FakeRemote;
    use bongos_lanes::test_support::fake_remote::task_claim;

    const TASK: &str = "heal-t1";

    fn engine() -> EngineId {
        EngineId::new("hosted-heal-1").unwrap()
    }

    fn lane() -> LaneId {
        LaneId::new("build", 1)
    }

    /// A fix queue that files every stop as `fixes#4`, or refuses.
    struct Sink {
        filed: Arc<Mutex<Vec<StopFacts>>>,
        fails: bool,
    }

    impl StopSink for Sink {
        fn file(&mut self, stop: &StopFacts) -> Result<Filed, String> {
            if self.fails {
                return Err("the fix queue cannot be reached".to_string());
            }
            let mut filed = self.filed.lock().unwrap();
            filed.push(stop.clone());
            Ok(Filed {
                id: format!("fixes#4.{}", filed.len()),
                item: "fixes#4".to_string(),
                new: filed.len() == 1,
                person: stop.person_must_act(false).is_some(),
                stops: filed.len() as u32,
            })
        }
    }

    fn last_run(reason: FailureReason) -> BTreeMap<String, LastRunRead> {
        let failure = Failure::new(reason, Some(NodeKey::new("build", 1)), "");
        BTreeMap::from([(
            TASK.to_string(),
            LastRunRead {
                run: "0193f2a4-7c1e-7b10-9f00-0123456789ab".to_string(),
                workflow: "ship".to_string(),
                state: RunState {
                    ended: Some((EndState::Failed, Some(failure))),
                    ..RunState::default()
                },
            },
        )])
    }

    /// A remote where this engine's lane holds `TASK`, its record carrying `note`.
    fn holding(note: Option<HostedNote>) -> Arc<FakeRemote> {
        let remote = Arc::new(FakeRemote::default());
        let task = TaskId::new(TASK.to_string());
        let claim = TaskClaim {
            note,
            ..TaskClaim::owned(&engine(), &lane())
        };
        remote.put(task_key(&task).unwrap(), toml::to_string(&claim).unwrap());
        let lane_claim = LaneClaim {
            task,
            work_ahead: false,
            runs_on: None,
            progress: None,
        };
        remote.put(
            lane_key(&engine(), &lane()),
            toml::to_string(&lane_claim).unwrap(),
        );
        remote
    }

    fn kept() -> BTreeMap<String, KeptState> {
        BTreeMap::from([(
            TASK.to_string(),
            KeptState {
                state: OwnerState::Active,
                prepared_commit: Some("c7".to_string()),
                finished: Default::default(),
                finished_todos: Default::default(),
            },
        )])
    }

    fn give_back(
        remote: &Arc<FakeRemote>,
        reason: FailureReason,
        sink: Option<Sink>,
        cx: &TestAppContext,
    ) -> bongos_hosted::finish::GaveBack {
        give_back_firing(
            remote,
            reason,
            sink,
            Box::new(bongos_hosted_model::healing::NoStopTriggers),
            cx,
        )
    }

    /// Triggers that record every stop they are asked to fire for.
    struct Recording(Arc<Mutex<Vec<StopFacts>>>);

    impl bongos_hosted_model::healing::StopTriggers for Recording {
        fn fire(
            &mut self,
            stop: &StopFacts,
        ) -> Result<Vec<bongos_hosted_model::healing::StopFired>, String> {
            self.0.lock().unwrap().push(stop.clone());
            Ok(vec![bongos_hosted_model::healing::StopFired {
                trigger: "on-stop".to_string(),
                item: "alerts#1".to_string(),
                folded: false,
            }])
        }
    }

    fn give_back_firing(
        remote: &Arc<FakeRemote>,
        reason: FailureReason,
        sink: Option<Sink>,
        triggers: Box<dyn bongos_hosted_model::healing::StopTriggers + Send>,
        cx: &TestAppContext,
    ) -> bongos_hosted::finish::GaveBack {
        give_back_of(remote, last_run(reason), None, sink, triggers, cx)
    }

    /// The give-back of `TASK` whose last runs are `last_runs`, its stop facts' failing tests
    /// scrubbed by `tests_scrub`.
    fn give_back_of(
        remote: &Arc<FakeRemote>,
        last_runs: BTreeMap<String, LastRunRead>,
        tests_scrub: Option<Scrub>,
        sink: Option<Sink>,
        triggers: Box<dyn bongos_hosted_model::healing::StopTriggers + Send>,
        cx: &TestAppContext,
    ) -> bongos_hosted::finish::GaveBack {
        let authority = RemoteAuthority {
            engine: engine(),
            state: remote.clone(),
            retry: RetryPolicy {
                max: 3,
                base_delay: std::time::Duration::from_millis(10),
                max_delay: std::time::Duration::from_millis(40),
            },
        };
        let held = Held {
            task: TASK.to_string(),
            run: None,
            this_run: true,
            succeeded: false,
            usage_ends: 0,
        };
        give_back_over(
            authority,
            lane(),
            Ok(Some(held)),
            kept(),
            last_runs,
            tests_scrub,
            sink.map(|sink| Box::new(sink) as Box<dyn StopSink + Send>),
            triggers,
            None,
            ExecutorWaiter::new(cx.executor()),
            &GiveBackRequest {
                caller: Caller::End,
                outcome: JobOutcome::Halted,
                pause_until: None,
                now: 0,
                no_reset_pause_minutes: 30,
                max_pause_minutes: 360,
            },
        )
        .unwrap()
    }

    fn prev_note() -> HostedNote {
        HostedNote {
            attempts: 2,
            class: EndClass::JobTimeLimit,
            tree: "tree-a".to_string(),
            cancels: 1,
            held_by: None,
            ending: None,
            limit_ends: 0,
            usage_ends: 0,
            give_backs: 0,
        }
    }

    #[gpui::test]
    fn a_halted_jobs_claim_is_kept_held_by_the_filed_item(cx: &mut TestAppContext) {
        let _notes = ClaimNotes::scoped();
        let remote = holding(Some(prev_note()));
        let filed = Arc::new(Mutex::new(Vec::new()));
        let sink = Sink {
            filed: filed.clone(),
            fails: false,
        };
        let done = give_back(&remote, FailureReason::NodeOutputInvalid, Some(sink), cx);
        let item = "fixes#4".to_string();
        assert_eq!(
            done.released,
            Some((TASK.to_string(), Release::HeldByFix { item: item.clone() }))
        );
        assert_eq!(filed.lock().unwrap().len(), 1);
        let record = task_claim(&remote, TASK).unwrap();
        assert_eq!(record.owner(), None);
        assert_eq!(record.kept(), Some(kept_halted(kept().get(TASK))));
        assert_eq!(record.kept().unwrap().state, OwnerState::Halted);
        let note = record.note.unwrap();
        assert_eq!(note.held_by, Some(item.clone()));
        assert_eq!(note.ending, Some(Ending::FixQueued { item }));
        assert_eq!(
            (note.attempts, note.class, note.tree.as_str(), note.cancels),
            (2, EndClass::JobTimeLimit, "tree-a", 1),
            "the record's own note, as it held"
        );
        let task = TaskId::new(TASK.to_string());
        assert_eq!(ClaimNotes::held_by(&engine(), &task), None, "forgotten");
        assert!(done.text().contains("fix queued: fixes#4"));
    }

    #[gpui::test]
    fn a_person_only_stop_holds_the_claim_by_its_marked_item(cx: &mut TestAppContext) {
        let _notes = ClaimNotes::scoped();
        let remote = holding(None);
        let filed = Arc::new(Mutex::new(Vec::new()));
        let sink = Sink {
            filed: filed.clone(),
            fails: false,
        };
        let done = give_back(&remote, FailureReason::MissingSecret, Some(sink), cx);
        assert!(filed.lock().unwrap()[0].person_must_act(false).is_some());
        assert!(matches!(
            done.released,
            Some((_, Release::HeldByFix { .. }))
        ));
        let record = task_claim(&remote, TASK).unwrap();
        assert_eq!(record.owner(), None);
        let note = record.note.unwrap();
        assert_eq!(note.held_by.as_deref(), Some("fixes#4"));
        assert_eq!(note.attempts, 0, "no note before: no tries counted");
    }

    #[gpui::test]
    fn a_sink_error_or_self_healing_off_keeps_todays_halted_claim(cx: &mut TestAppContext) {
        let _notes = ClaimNotes::scoped();
        for sink in [
            Some(Sink {
                filed: Arc::default(),
                fails: true,
            }),
            None,
        ] {
            let off = sink.is_none();
            let remote = holding(Some(prev_note()));
            let done = give_back(&remote, FailureReason::NodeOutputInvalid, sink, cx);
            assert_eq!(done.released, Some((TASK.to_string(), Release::KeepHalted)));
            let record = task_claim(&remote, TASK).unwrap();
            assert_eq!(record.owner(), None);
            assert_eq!(record.kept().unwrap().state, OwnerState::Halted);
            assert_eq!(record.note, None, "as today, the note is cleared");
            assert_eq!(
                done.notes.iter().any(|note| note.contains("not filed")),
                !off,
                "{:?}",
                done.notes
            );
        }
    }

    #[gpui::test]
    fn a_halt_fires_the_stop_triggers_with_self_healing_on_or_off(cx: &mut TestAppContext) {
        let _notes = ClaimNotes::scoped();
        for sink in [
            Some(Sink {
                filed: Arc::default(),
                fails: false,
            }),
            None,
        ] {
            let remote = holding(None);
            let fired = Arc::new(Mutex::new(Vec::new()));
            let done = give_back_firing(
                &remote,
                FailureReason::NodeOutputInvalid,
                sink,
                Box::new(Recording(fired.clone())),
                cx,
            );
            let fired = fired.lock().unwrap();
            assert_eq!(fired.len(), 1, "fired once");
            assert_eq!(fired[0].task.as_deref(), Some(TASK));
            assert!(done.notes.iter().any(|note| note.contains("alerts#1")));
        }
    }

    /// The last run of `TASK`, failed after its checks node `check#1` reported `tests` failing.
    fn last_run_failing(tests: &[&str]) -> BTreeMap<String, LastRunRead> {
        let mut runs = last_run(FailureReason::NodeOutputInvalid);
        runs.get_mut(TASK)
            .unwrap()
            .state
            .finished
            .push(FinishedNode {
                key: NodeKey::new("check", 1),
                try_number: 1,
                result: Some(serde_json::json!({ "verdict": "fail", "failing_tests": tests })),
                failure: None,
                cost_usd: 0.0,
                turns: None,
                elapsed_ms: 0,
                session_id: None,
                tokens: None,
                stop: Default::default(),
                had_start: true,
            });
        runs
    }

    /// The stops the give-back of `last_runs` files, its failing tests scrubbed by `tests_scrub`.
    fn filed_stops(
        last_runs: BTreeMap<String, LastRunRead>,
        tests_scrub: Option<Scrub>,
        cx: &TestAppContext,
    ) -> Vec<StopFacts> {
        let remote = holding(None);
        let filed = Arc::new(Mutex::new(Vec::new()));
        let sink = Sink {
            filed: filed.clone(),
            fails: false,
        };
        give_back_of(
            &remote,
            last_runs,
            tests_scrub,
            Some(sink),
            Box::new(bongos_hosted_model::healing::NoStopTriggers),
            cx,
        );
        filed.lock().unwrap().clone()
    }

    /// The evidence source of `TASK`'s last run in `last_runs`, with no files to read.
    fn evidence_source(
        last_runs: &BTreeMap<String, LastRunRead>,
        run_reporting: bool,
    ) -> EvidenceSource {
        EvidenceSource {
            task: TASK.to_string(),
            last: last_runs[TASK].clone(),
            run_toml: None,
            events: None,
            run_reporting,
        }
    }

    #[gpui::test]
    fn the_give_backs_item_lists_the_failing_test_names(cx: &mut TestAppContext) {
        let _notes = ClaimNotes::scoped();
        let tests_scrub = tests_scrub_of(true, || Ok(Scrub::default()));
        assert!(tests_scrub.is_some());
        let filed = filed_stops(
            last_run_failing(&["check: alpha (slice)", "check: beta (slice)"]),
            tests_scrub,
            cx,
        );
        assert_eq!(filed.len(), 1);
        assert_eq!(
            filed[0].extra.tests,
            ["check: alpha (slice)", "check: beta (slice)"]
        );
        assert_eq!(filed[0].extra.tests_more, 0);
    }

    #[gpui::test]
    fn with_no_scrub_source_no_test_name_is_written(cx: &mut TestAppContext) {
        let _notes = ClaimNotes::scoped();
        // Run reporting on, but `github prepare` has not set the scrub source.
        let tests_scrub = tests_scrub_of(true, || scrub_of(None, |_| None));
        assert!(tests_scrub.is_none());
        let filed = filed_stops(last_run_failing(&["check: alpha (slice)"]), tests_scrub, cx);
        assert_eq!(filed.len(), 1);
        assert!(filed[0].extra.tests.is_empty(), "{:?}", filed[0].extra);
        assert_eq!(filed[0].extra.tests_more, 0);
        // Nor is any evidence record built: the scrub is refused.
        assert!(scrub_of(None, |_| None).is_err());
    }

    #[gpui::test]
    fn with_run_reporting_off_the_item_and_evidence_are_unchanged(cx: &mut TestAppContext) {
        let _notes = ClaimNotes::scoped();
        let tests_scrub = tests_scrub_of(false, || panic!("the scrub is not asked for while off"));
        assert!(tests_scrub.is_none());
        let failing = last_run_failing(&["check: alpha (slice)"]);
        let filed = filed_stops(failing.clone(), tests_scrub, cx);
        let plain = filed_stops(last_run(FailureReason::NodeOutputInvalid), None, cx);
        assert_eq!(filed, plain);
        assert!(filed[0].extra.is_empty(), "{:?}", filed[0].extra);
        let input = evidence_input(&evidence_source(&failing, false));
        assert!(input.failing_tests.is_empty());
        let record = bongos_hosted::evidence::build(&input, &Scrub::default(), 256);
        assert!(!record.contains("failing_tests"), "{record}");
        let plain_input = evidence_input(&evidence_source(
            &last_run(FailureReason::NodeOutputInvalid),
            false,
        ));
        assert_eq!(
            record,
            bongos_hosted::evidence::build(&plain_input, &Scrub::default(), 256)
        );
    }

    #[gpui::test]
    fn a_secret_in_a_test_name_is_scrubbed_in_the_item_and_the_evidence(cx: &mut TestAppContext) {
        let _notes = ClaimNotes::scoped();
        let scrub = || Scrub::new(["hunter2"], Vec::<String>::new(), None);
        let failing = last_run_failing(&["check: logs in with hunter2 (slice)"]);
        let filed = filed_stops(failing.clone(), tests_scrub_of(true, || Ok(scrub())), cx);
        assert_eq!(
            filed[0].extra.tests,
            ["check: logs in with <secret> (slice)"]
        );
        let record = bongos_hosted::evidence::build(
            &evidence_input(&evidence_source(&failing, true)),
            &scrub(),
            256,
        );
        assert!(!record.contains("hunter2"), "{record}");
        let table: toml::Table = record.parse().unwrap();
        assert_eq!(
            table["failing_tests"].as_array().unwrap()[0].as_str(),
            Some("check: logs in with <secret> (slice)")
        );
    }

    #[gpui::test]
    fn an_automatic_end_fires_no_stop_trigger(cx: &mut TestAppContext) {
        let _notes = ClaimNotes::scoped();
        let remote = holding(None);
        let fired = Arc::new(Mutex::new(Vec::new()));
        give_back_firing(
            &remote,
            FailureReason::RunnerLost,
            None,
            Box::new(Recording(fired.clone())),
            cx,
        );
        assert!(fired.lock().unwrap().is_empty());
    }

    #[gpui::test]
    fn an_automatic_end_files_nothing(cx: &mut TestAppContext) {
        let _notes = ClaimNotes::scoped();
        let remote = holding(None);
        let filed = Arc::new(Mutex::new(Vec::new()));
        let sink = Sink {
            filed: filed.clone(),
            fails: false,
        };
        let done = give_back(&remote, FailureReason::RunnerLost, Some(sink), cx);
        assert!(filed.lock().unwrap().is_empty());
        assert_eq!(done.released, Some((TASK.to_string(), Release::KeepHalted)));
    }
}

// The changed-file record a give-back writes for a pushed task: the names its branch changed
// since its merge base with `main`, under `hosted/changed-<task>`, only with the records on.
mod changed_records {
    use std::path::PathBuf;
    use std::sync::Arc;

    use bongos_hosted_model::changed::{ChangedRecord, MAX_CHANGED_FILES, changed_key};
    use bongos_project_repo_model::authority::{EngineId, RetryPolicy};
    use bongos_work_engine::branch_sync::SyncTarget;
    use gpui::TestAppContext;
    use tempfile::TempDir;

    use crate::give_back::{record_changed_over, write_changed_record};
    use bongos_lanes::github_host::{changed_records_on, set_changed_records};
    use bongos_lanes::remote_claims::{ExecutorWaiter, RemoteAuthority};
    use bongos_lanes::test_support::FakeRemote;
    use bongos_lanes::test_support::InstantWaiter;
    use bongos_lanes::test_support::git;

    const TASK: &str = "t1";
    const BRANCH: &str = "work/t1";

    /// A checkout whose `main` has one commit and whose task branch adds `files` on top, each
    /// in its own temp dir.
    struct Checkout {
        _temp: TempDir,
        path: PathBuf,
        head: String,
    }

    impl Checkout {
        fn new(files: &[String]) -> Self {
            let temp = TempDir::new().unwrap();
            let path = temp.path().canonicalize().unwrap();
            git(&path, &["init", "-q", "-b", "main"]);
            std::fs::write(path.join("README"), "one\n").unwrap();
            git(&path, &["add", "README"]);
            git(&path, &["commit", "-q", "-m", "one"]);
            git(&path, &["checkout", "-q", "-b", BRANCH]);
            for file in files {
                let at = path.join(file);
                std::fs::create_dir_all(at.parent().unwrap()).unwrap();
                std::fs::write(at, format!("{file}\n")).unwrap();
            }
            std::fs::write(path.join("README"), "two\n").unwrap();
            git(&path, &["add", "-A"]);
            git(&path, &["commit", "-q", "-m", "two"]);
            let head = git(&path, &["rev-parse", "HEAD"]);
            Self {
                _temp: temp,
                path,
                head,
            }
        }

        fn target(&self) -> SyncTarget {
            SyncTarget::new("app", &self.path)
        }
    }

    fn names(count: usize) -> Vec<String> {
        (0..count)
            .map(|index| format!("src/f{index:05}.rs"))
            .collect()
    }

    fn retry() -> RetryPolicy {
        RetryPolicy {
            max: 5,
            base_delay: std::time::Duration::from_millis(10),
            max_delay: std::time::Duration::from_millis(40),
        }
    }

    fn write(remote: &FakeRemote, target: &SyncTarget) -> Result<bool, String> {
        write_changed_record(
            remote,
            retry(),
            &InstantWaiter::default(),
            TASK,
            target,
            BRANCH,
            None,
        )
    }

    fn record(remote: &FakeRemote) -> Option<ChangedRecord> {
        remote
            .body(&changed_key(TASK))
            .map(|body| ChangedRecord::parse(&body).unwrap())
    }

    fn over(
        remote: &Arc<FakeRemote>,
        target: SyncTarget,
        on: bool,
        cx: &TestAppContext,
    ) -> Result<bool, String> {
        let authority = RemoteAuthority {
            engine: EngineId::new("hosted-changed-1").unwrap(),
            state: remote.clone(),
            retry: retry(),
        };
        record_changed_over(
            authority,
            TASK,
            target,
            BRANCH,
            on,
            ExecutorWaiter::new(cx.executor()),
        )
    }

    fn not_a_repository() -> (TempDir, PathBuf) {
        let temp = TempDir::new().unwrap();
        let path = temp.path().join("missing");
        (temp, path)
    }

    fn assert_nothing_written(remote: &FakeRemote) {
        assert_eq!(remote.body(&changed_key(TASK)), None);
        assert!(remote.swaps.lock().is_empty());
    }

    #[gpui::test]
    fn changed_a_give_back_after_a_push_writes_the_record(cx: &mut TestAppContext) {
        let checkout = Checkout::new(&["src/a.rs".to_string(), "docs/b.md".to_string()]);
        let remote = Arc::new(FakeRemote::default());
        assert_eq!(over(&remote, checkout.target(), true, cx), Ok(true));
        let record = record(&remote).unwrap();
        assert_eq!(record.task, TASK);
        assert_eq!(record.head, checkout.head);
        assert_eq!(record.files, ["README", "docs/b.md", "src/a.rs"]);
        assert!(!record.truncated);
        // The first record is made where none was.
        assert_eq!(remote.swaps.lock()[0][0].expected, None);
        // A second give-back at the same head finds the same record and writes nothing.
        assert_eq!(over(&remote, checkout.target(), true, cx), Ok(false));
        assert_eq!(remote.swaps.lock().len(), 1);
    }

    #[gpui::test]
    fn changed_a_newer_push_replaces_the_record_at_the_version_read(cx: &mut TestAppContext) {
        let checkout = Checkout::new(&["src/a.rs".to_string()]);
        let remote = Arc::new(FakeRemote::default());
        remote.put(
            changed_key(TASK),
            ChangedRecord::new(TASK, "old", ["x".to_string()])
                .to_body()
                .unwrap(),
        );
        let swaps_before = remote.swaps.lock().len();
        assert_eq!(over(&remote, checkout.target(), true, cx), Ok(true));
        assert_eq!(record(&remote).unwrap().head, checkout.head);
        let swaps = remote.swaps.lock();
        assert_eq!(swaps.len(), swaps_before + 1);
        assert!(swaps.last().unwrap()[0].expected.is_some());
    }

    #[gpui::test]
    fn changed_records_off_write_nothing(cx: &mut TestAppContext) {
        let checkout = Checkout::new(&["src/a.rs".to_string()]);
        let remote = Arc::new(FakeRemote::default());
        assert_eq!(over(&remote, checkout.target(), false, cx), Ok(false));
        assert_nothing_written(&remote);
        assert_eq!(*remote.reads.lock(), 0);
    }

    #[gpui::test]
    fn changed_the_hook_unset_reads_as_off_and_set_says_what_it_answers(cx: &mut TestAppContext) {
        assert!(!cx.update(|cx| changed_records_on(cx)));
        for on in [true, false] {
            cx.update(|cx| set_changed_records(std::rc::Rc::new(move |_| on), cx));
            assert_eq!(cx.update(|cx| changed_records_on(cx)), on);
        }
    }

    #[test]
    fn changed_past_the_cap_the_record_is_truncated() {
        let checkout = Checkout::new(&names(MAX_CHANGED_FILES + 1));
        let remote = FakeRemote::default();
        assert_eq!(write(&remote, &checkout.target()), Ok(true));
        let record = record(&remote).unwrap();
        // 2,001 new names and the changed README: the first 2,000 in order are kept.
        assert_eq!(record.files.len(), MAX_CHANGED_FILES);
        assert!(record.truncated);
        assert_eq!(record.files[0], "README");
        assert_eq!(record.files.last().unwrap(), "src/f01998.rs");
    }

    #[test]
    fn changed_a_failed_diff_is_an_error_and_writes_nothing() {
        let remote = FakeRemote::default();
        let (_temp, missing) = not_a_repository();
        let error = write(&remote, &SyncTarget::new("app", &missing)).unwrap_err();
        assert!(
            error.starts_with("the changed names could not be listed"),
            "{error}"
        );
        assert_nothing_written(&remote);

        let checkout = Checkout::new(&[]);
        let error = write_changed_record(
            &remote,
            retry(),
            &InstantWaiter::default(),
            TASK,
            &checkout.target(),
            "no-such-branch",
            None,
        )
        .unwrap_err();
        assert!(error.contains("no-such-branch"), "{error}");
        assert_nothing_written(&remote);
    }

    #[test]
    fn changed_a_failed_write_is_an_error() {
        let checkout = Checkout::new(&["src/a.rs".to_string()]);
        let remote = FakeRemote::default();
        *remote.unreachable.lock() = true;
        let error = write(&remote, &checkout.target()).unwrap_err();
        assert!(error.contains("cannot be reached"), "{error}");
        assert_eq!(remote.swaps.lock().len(), 1, "not tried again");
    }

    #[test]
    fn changed_a_lost_swap_rereads_once_and_tries_once_more() {
        let checkout = Checkout::new(&["src/a.rs".to_string()]);
        let remote = FakeRemote::default();
        *remote.contend.lock() = 1;
        assert_eq!(write(&remote, &checkout.target()), Ok(true));
        assert_eq!(remote.swaps.lock().len(), 2);
        assert_eq!(*remote.reads.lock(), 2);
        assert!(record(&remote).is_some());
    }

    #[test]
    fn changed_a_second_lost_swap_is_the_error_with_no_third_try() {
        let checkout = Checkout::new(&["src/a.rs".to_string()]);
        let remote = FakeRemote::default();
        *remote.contend.lock() = 2;
        let error = write(&remote, &checkout.target()).unwrap_err();
        assert!(error.contains("state contention"), "{error}");
        assert_eq!(remote.swaps.lock().len(), 2);
        assert_eq!(*remote.reads.lock(), 2);
        assert_eq!(record(&remote), None);
    }
}
