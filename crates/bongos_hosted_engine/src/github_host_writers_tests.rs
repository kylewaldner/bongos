//! The evidence a hosted run writes and reads back: the tick writes, the give-back write and the reads.

// The evidence of a hosted run: written at the tick's interval by the caller's clock, only with
// self-healing on and a run to write of, by one swap of its own key, and once more at the
// give-back before the claim's release.
mod evidence_writes {
    use std::collections::BTreeMap;
    use std::sync::Arc;

    use bongos_hosted::evidence::{Scrub, evidence_name};
    use bongos_hosted::finish::{Caller, GiveBackRequest, Held, JobOutcome, Release};
    use bongos_hosted::progress::WriteResult;
    use bongos_hosted_model::plan::{HostedPlan, PlanRepository};
    use bongos_hosted_model::{HostedSettings, JOB_TOKEN, SelfHealing, Tokens};
    use bongos_lanes_model::{LaneId, OwnerState, TaskId};
    use bongos_project_repo::RetryWaiter;
    use bongos_project_repo_model::authority::{EngineId, RecordKey, RetryPolicy};
    use bongos_workflow_model::failure::{Failure, FailureReason};
    use bongos_workflow_model::record::{EndState, NodeKey, RunState};
    use gpui::{Task, TestAppContext};
    use tempfile::TempDir;

    use crate::give_back::give_back_over;
    use crate::writers::{
        EVIDENCE_OFF, EvidenceFlight, EvidenceSource, FORCED_EVIDENCE_WAITS, GiveBackEvidence,
        SharedEvidence, begin_evidence, evidence_now,
    };
    use bongos_lanes::github_host::{
        EVIDENCE_UNSCRUBBED, EvidenceScrubSource, LastRunRead, scrub_of,
    };
    use bongos_lanes::remote_claims::{
        ClaimNotes, ExecutorWaiter, KeptState, LaneClaim, RemoteAuthority, TaskClaim, lane_key,
        task_key,
    };
    use bongos_lanes::test_support::FakeRemote;
    use bongos_lanes::test_support::InstantWaiter;
    use bongos_lanes::test_support::fake_remote::task_claim;

    const TASK: &str = "evidence-t1";
    const RUN: &str = "0193f2a4-7c1e-7b10-9f00-0000000000e1";
    /// A Unix time to start the injected clock at; never the wall clock.
    const T0: u64 = 1_000_000;

    fn engine() -> EngineId {
        EngineId::new("hosted-evidence-1").unwrap()
    }

    fn lane() -> LaneId {
        LaneId::new("build", 1)
    }

    fn key() -> RecordKey {
        RecordKey::Hosted(evidence_name(RUN))
    }

    fn retry() -> RetryPolicy {
        RetryPolicy {
            max: 3,
            base_delay: std::time::Duration::from_millis(10),
            max_delay: std::time::Duration::from_millis(40),
        }
    }

    /// Self-healing on, writing at most every ten minutes.
    fn on() -> SelfHealing {
        SelfHealing::on_for_tests("fixes")
    }

    /// A run that failed at `build#1`, its `run.toml` and events in `dir`, a fresh temp dir.
    fn source(dir: &TempDir, events: &[&str]) -> EvidenceSource {
        let run_toml = dir.path().join("run.toml");
        std::fs::write(&run_toml, "workflow = \"ship\"\n").unwrap();
        let events_file = dir.path().join("events.jsonl");
        std::fs::write(&events_file, events.join("\n")).unwrap();
        let failure = Failure::new(
            FailureReason::NodeOutputInvalid,
            Some(NodeKey::new("build", 1)),
            "",
        );
        EvidenceSource {
            task: TASK.to_string(),
            last: LastRunRead {
                run: RUN.to_string(),
                workflow: "ship".to_string(),
                state: RunState {
                    ended: Some((EndState::Failed, Some(failure))),
                    ..RunState::default()
                },
            },
            run_toml: Some(run_toml),
            events: Some(events_file),
            run_reporting: false,
        }
    }

    fn add_event(source: &EvidenceSource, line: &str) {
        let path = source.events.as_ref().unwrap();
        let mut text = std::fs::read_to_string(path).unwrap();
        text.push('\n');
        text.push_str(line);
        std::fs::write(path, text).unwrap();
    }

    fn tick(
        writer: &Arc<SharedEvidence>,
        remote: &FakeRemote,
        now: u64,
        source: Option<&EvidenceSource>,
        scrub: &Scrub,
    ) -> Result<bool, String> {
        evidence_now(
            writer,
            &on(),
            now,
            source,
            scrub,
            false,
            remote,
            retry(),
            &InstantWaiter::default(),
        )
    }

    fn swaps(remote: &FakeRemote) -> usize {
        remote.swaps.lock().len()
    }

    #[test]
    fn evidence_ticks_write_at_the_interval_by_the_injected_clock() {
        let dir = TempDir::new().unwrap();
        let source = source(&dir, &[r#"{"event":"started"}"#]);
        let remote = FakeRemote::default();
        let writer = Arc::<SharedEvidence>::default();
        let scrub = Scrub::default();
        assert_eq!(tick(&writer, &remote, T0, Some(&source), &scrub), Ok(true));
        let first = remote.body(&key()).unwrap();
        assert!(
            first.contains("reason = \"node output invalid\""),
            "{first}"
        );
        assert!(first.contains("failed_node = \"build#1\""), "{first}");
        assert!(first.contains(&format!("task = \"{TASK}\"")), "{first}");
        assert!(first.contains("workflow = \\\"ship\\\""), "{first}");
        add_event(&source, r#"{"event":"node failed"}"#);
        // Changed, but not due before ten minutes by the clock.
        assert_eq!(
            tick(&writer, &remote, T0 + 60, Some(&source), &scrub),
            Ok(false)
        );
        assert_eq!(
            tick(&writer, &remote, T0 + 599, Some(&source), &scrub),
            Ok(false)
        );
        assert_eq!(swaps(&remote), 1);
        assert_eq!(remote.body(&key()).unwrap(), first);
        assert_eq!(
            tick(&writer, &remote, T0 + 600, Some(&source), &scrub),
            Ok(true)
        );
        let second = remote.body(&key()).unwrap();
        assert!(second.contains("node failed"), "{second}");
        // Unchanged: due, but nothing is written.
        assert_eq!(
            tick(&writer, &remote, T0 + 1200, Some(&source), &scrub),
            Ok(false)
        );
        assert_eq!(swaps(&remote), 2);
    }

    #[test]
    fn evidence_first_use_with_no_live_run_writes_nothing() {
        let remote = FakeRemote::default();
        let writer = Arc::<SharedEvidence>::default();
        assert_eq!(
            tick(&writer, &remote, T0, None, &Scrub::default()),
            Ok(false)
        );
        assert_eq!(swaps(&remote), 0);
        assert_eq!(*remote.reads.lock(), 0);
        let skipped = begin_evidence(&writer, &on(), T0, None, &Scrub::default(), true).err();
        assert_eq!(
            skipped.as_deref(),
            Some("no live run: no evidence to write")
        );
    }

    #[test]
    fn evidence_off_reads_and_writes_nothing() {
        let dir = TempDir::new().unwrap();
        let source = source(&dir, &["{}"]);
        let remote = FakeRemote::default();
        let writer = Arc::<SharedEvidence>::default();
        let off = SelfHealing::default();
        for force in [false, true] {
            let skipped =
                begin_evidence(&writer, &off, T0, Some(&source), &Scrub::default(), force);
            assert_eq!(skipped.err().as_deref(), Some(EVIDENCE_OFF));
            let written = evidence_now(
                &writer,
                &off,
                T0,
                Some(&source),
                &Scrub::default(),
                force,
                &remote,
                retry(),
                &InstantWaiter::default(),
            );
            assert_eq!(written, Ok(false));
        }
        assert_eq!(swaps(&remote), 0);
        assert_eq!(*remote.reads.lock(), 0);
        assert!(writer.lock().unwrap().is_none(), "no writer is even made");
    }

    #[test]
    fn evidence_a_failed_write_is_dropped_and_retried_at_the_next_due_tick() {
        let dir = TempDir::new().unwrap();
        let source = source(&dir, &["{}"]);
        let remote = FakeRemote::default();
        let writer = Arc::<SharedEvidence>::default();
        let scrub = Scrub::default();
        *remote.unreachable.lock() = true;
        assert!(tick(&writer, &remote, T0, Some(&source), &scrub).is_err());
        assert_eq!(remote.body(&key()), None);
        *remote.unreachable.lock() = false;
        // The failed attempt counts for the interval: the next due tick offers it again.
        assert_eq!(
            tick(&writer, &remote, T0 + 60, Some(&source), &scrub),
            Ok(false)
        );
        assert_eq!(
            tick(&writer, &remote, T0 + 600, Some(&source), &scrub),
            Ok(true)
        );
        assert!(remote.body(&key()).is_some());
    }

    #[test]
    fn evidence_a_lost_swap_reads_again_and_writes() {
        let dir = TempDir::new().unwrap();
        let source = source(&dir, &["{}"]);
        let remote = FakeRemote::default();
        let writer = Arc::<SharedEvidence>::default();
        *remote.contend.lock() = 1;
        assert_eq!(
            tick(&writer, &remote, T0, Some(&source), &Scrub::default()),
            Ok(true)
        );
        assert_eq!(swaps(&remote), 2, "the lost swap and the one that won");
        assert_eq!(*remote.reads.lock(), 2, "read again after the lost swap");
        assert!(remote.body(&key()).is_some());
    }

    #[test]
    fn evidence_a_crash_between_writes_leaves_the_previous_record_whole() {
        let dir = TempDir::new().unwrap();
        let source = source(&dir, &[r#"{"event":"one"}"#]);
        let remote = FakeRemote::default();
        let writer = Arc::<SharedEvidence>::default();
        let scrub = Scrub::default();
        assert_eq!(tick(&writer, &remote, T0, Some(&source), &scrub), Ok(true));
        let first = remote.body(&key()).unwrap();
        add_event(&source, r#"{"event":"two"}"#);
        // The next write begins and the process dies before its swap: nothing of it lands.
        let flight =
            begin_evidence(&writer, &on(), T0 + 600, Some(&source), &scrub, false).unwrap();
        assert!(flight.record().contains("two"));
        drop(flight);
        assert_eq!(remote.body(&key()).unwrap(), first);
        assert!(!writer.lock().unwrap().as_ref().unwrap().in_flight());
        assert_eq!(
            tick(&writer, &remote, T0 + 1200, Some(&source), &scrub),
            Ok(true)
        );
        assert!(remote.body(&key()).unwrap().contains("two"));
        // Every swap wrote the evidence key alone, whole.
        for swap in remote.swaps.lock().iter() {
            assert_eq!(swap.len(), 1);
            assert_eq!(swap[0].key, key());
            assert!(
                swap[0]
                    .body
                    .as_deref()
                    .is_some_and(|body| body.ends_with('\n'))
            );
        }
    }

    #[test]
    fn evidence_the_record_is_scrubbed_of_the_jobs_secrets_and_repository_names() {
        let dir = TempDir::new().unwrap();
        let source = source(
            &dir,
            &[r#"{"event":"push","token":"tok-123-secret","repository":"app-code"}"#],
        );
        let scrub_source = EvidenceScrubSource {
            secret_names: ["PROJECT_TOKEN".to_string(), "UNSET".to_string()].into(),
            repositories: vec![
                (
                    "app-code".to_string(),
                    "https://example.invalid/o/app-code".to_string(),
                ),
                (
                    "workflows".to_string(),
                    "https://example.invalid/o/workflows".to_string(),
                ),
            ],
            workflow_host: Some("workflows".to_string()),
            ..EvidenceScrubSource::default()
        };
        let scrub = scrub_source
            .scrub(|name| (name == "PROJECT_TOKEN").then(|| "tok-123-secret".to_string()));
        let remote = FakeRemote::default();
        let writer = Arc::<SharedEvidence>::default();
        assert_eq!(tick(&writer, &remote, T0, Some(&source), &scrub), Ok(true));
        let body = remote.body(&key()).unwrap();
        assert!(!body.contains("tok-123-secret"), "{body}");
        assert!(!body.contains("app-code"), "{body}");
        assert!(body.contains("<secret>"), "{body}");
        assert!(body.contains("<repository 1>"), "{body}");
    }

    /// A remote where this engine's lane holds `TASK`.
    fn holding() -> Arc<FakeRemote> {
        let remote = Arc::new(FakeRemote::default());
        let task = TaskId::new(TASK.to_string());
        remote.put(
            task_key(&task).unwrap(),
            toml::to_string(&TaskClaim::owned(&engine(), &lane())).unwrap(),
        );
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

    fn give_back(
        remote: &Arc<FakeRemote>,
        evidence: Option<GiveBackEvidence>,
        cx: &TestAppContext,
    ) -> bongos_hosted::finish::GaveBack {
        let authority = RemoteAuthority {
            engine: engine(),
            state: remote.clone(),
            retry: retry(),
        };
        let held = Held {
            task: TASK.to_string(),
            run: None,
            this_run: true,
            succeeded: false,
            usage_ends: 0,
        };
        let kept = BTreeMap::from([(
            TASK.to_string(),
            KeptState {
                state: OwnerState::Active,
                prepared_commit: None,
                finished: Default::default(),
                finished_todos: Default::default(),
            },
        )]);
        give_back_over(
            authority,
            lane(),
            Ok(Some(held)),
            kept,
            BTreeMap::new(),
            None,
            None,
            Box::new(bongos_hosted_model::healing::NoStopTriggers),
            evidence,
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

    fn at_give_back(
        writer: &Arc<SharedEvidence>,
        source: EvidenceSource,
        now: u64,
    ) -> GiveBackEvidence {
        GiveBackEvidence {
            writer: writer.clone(),
            healing: on(),
            sources: BTreeMap::from([(TASK.to_string(), source)]),
            scrub: Ok(Scrub::default()),
            now,
            waiter: Arc::new(InstantWaiter::default()),
        }
    }

    #[gpui::test]
    fn evidence_a_give_back_writes_the_final_record_before_the_release(cx: &mut TestAppContext) {
        let _notes = ClaimNotes::scoped();
        let dir = TempDir::new().unwrap();
        let source = source(&dir, &[r#"{"event":"one"}"#]);
        let remote = holding();
        let writer = Arc::<SharedEvidence>::default();
        assert_eq!(
            tick(&writer, &remote, T0, Some(&source), &Scrub::default()),
            Ok(true)
        );
        add_event(&source, r#"{"event":"final"}"#);
        // A second later: the give-back's write is forced past the interval.
        let done = give_back(&remote, Some(at_give_back(&writer, source, T0 + 1)), cx);
        assert!(done.evidence_written, "{}", done.text());
        assert!(remote.body(&key()).unwrap().contains("final"));
        assert_eq!(done.released, Some((TASK.to_string(), Release::KeepHalted)));
        let swaps = remote.swaps.lock();
        let evidence = swaps
            .iter()
            .rposition(|swap| swap.iter().any(|write| write.key == key()))
            .unwrap();
        let release = swaps
            .iter()
            .position(|swap| {
                swap.iter()
                    .any(|write| matches!(write.key, RecordKey::Task(_)))
            })
            .unwrap();
        assert!(evidence < release, "{swaps:?}");
    }

    #[gpui::test]
    fn evidence_a_failed_give_back_write_is_reported_and_the_release_goes_on(
        cx: &mut TestAppContext,
    ) {
        let _notes = ClaimNotes::scoped();
        let dir = TempDir::new().unwrap();
        let source = source(&dir, &["{}"]);
        let remote = holding();
        // Every try of the evidence swap is lost (one more than the retries allow).
        *remote.contend.lock() = retry().max + 1;
        let writer = Arc::<SharedEvidence>::default();
        let done = give_back(&remote, Some(at_give_back(&writer, source, T0)), cx);
        assert!(!done.evidence_written);
        assert!(
            done.notes
                .iter()
                .any(|note| note.starts_with("the evidence was not written")),
            "{:?}",
            done.notes
        );
        assert_eq!(remote.body(&key()), None);
        assert_eq!(done.released, Some((TASK.to_string(), Release::KeepHalted)));
        assert_eq!(task_claim(&remote, TASK).unwrap().owner(), None);
    }

    #[gpui::test]
    fn evidence_off_a_give_back_writes_none(cx: &mut TestAppContext) {
        let _notes = ClaimNotes::scoped();
        let remote = holding();
        let done = give_back(&remote, None, cx);
        assert!(!done.evidence_written);
        assert_eq!(remote.body(&key()), None);
        assert!(remote.swaps.lock().iter().all(|swap| {
            swap.iter()
                .all(|write| !matches!(write.key, RecordKey::Hosted(_)))
        }),);
        assert_eq!(done.released, Some((TASK.to_string(), Release::KeepHalted)));
    }

    #[gpui::test]
    fn evidence_a_give_back_before_the_scrub_is_set_writes_no_record(cx: &mut TestAppContext) {
        let _notes = ClaimNotes::scoped();
        let dir = TempDir::new().unwrap();
        let source = source(&dir, &[r#"{"token":"tok-123-secret"}"#]);
        let remote = holding();
        let writer = Arc::<SharedEvidence>::default();
        let mut evidence = at_give_back(&writer, source, T0);
        evidence.scrub = scrub_of(None, |_| Some("tok-123-secret".to_string()));
        let done = give_back(&remote, Some(evidence), cx);
        assert!(!done.evidence_written);
        assert_eq!(remote.body(&key()), None);
        assert!(
            done.notes
                .iter()
                .any(|note| note.contains(EVIDENCE_UNSCRUBBED)),
            "{:?}",
            done.notes
        );
        assert_eq!(done.released, Some((TASK.to_string(), Release::KeepHalted)));
    }

    /// Whether `text` holds `word` as a whole token (no ASCII letter, digit, `-` or `_` beside
    /// it), ASCII case-insensitively.
    fn holds_token(text: &str, word: &str) -> bool {
        text.split(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '_'))
            .any(|token| token.eq_ignore_ascii_case(word))
    }

    /// The give-back of a run whose events name every repository of a private project with a
    /// workflow host, in every form, scrubbed as `github prepare` sets it up.
    fn private_give_back(
        project_repository: Option<&str>,
        environment: &[(&str, &str)],
        cx: &TestAppContext,
    ) -> String {
        let fixture = bongos_hosted_model::plan::fixtures::private_with_host();
        let plan = fixture.build().unwrap();
        let origin = project_repository.map(|slug| bongos_forge::RepoRef::parse(slug).unwrap());
        let scrub_source = EvidenceScrubSource::of(&fixture.hosted, &plan, origin.as_ref());
        let scrub = scrub_source.scrub(|name| {
            environment
                .iter()
                .find(|(variable, _)| *variable == name)
                .map(|(_, value)| value.to_string())
        });
        let dir = TempDir::new().unwrap();
        let line = serde_json::json!({
            "event": "push",
            "keys": ["app", "APP", "(app)"],
            "slugs": ["owner/app", "Owner/Project-Repo"],
            "names": ["project-repo", "PROJECT-REPO"],
            "urls": [
                "https://example.com/owner/app.git",
                "git@example.com:owner/app.git",
                "https://github.com/owner/project-repo.git",
                "git@github.com:owner/project-repo.git",
            ],
            "host": "actions-host at https://example.com/owner/actions-host.git",
            "words": "apply happy my_app",
        })
        .to_string();
        let source = source(&dir, &[&line]);
        let remote = holding();
        let writer = Arc::<SharedEvidence>::default();
        let mut evidence = at_give_back(&writer, source, T0);
        evidence.scrub = Ok(scrub);
        let done = give_back(&remote, Some(evidence), cx);
        assert!(done.evidence_written, "{}", done.text());
        remote.body(&key()).unwrap()
    }

    #[gpui::test]
    fn evidence_a_give_back_holds_no_private_repository_name(cx: &mut TestAppContext) {
        let _notes = ClaimNotes::scoped();
        let body = private_give_back(Some("owner/project-repo"), &[], cx);
        for slug in ["owner/app", "owner/project-repo"] {
            assert!(!body.to_ascii_lowercase().contains(slug), "{slug}: {body}");
        }
        for name in ["app", "project-repo"] {
            assert!(!holds_token(&body, name), "{name}: {body}");
        }
        assert!(body.contains("<repository 1>"), "{body}");
        assert!(body.contains("<repository 2>"), "{body}");
        assert!(!body.contains("<repository 3>"), "{body}");
        // The workflow host is kept whole, and so are words a key is part of.
        assert!(body.contains("owner/actions-host"), "{body}");
        assert!(body.contains("apply happy my_app"), "{body}");
    }

    #[gpui::test]
    fn evidence_without_an_origin_the_project_repository_url_of_the_settings_is_scrubbed(
        cx: &mut TestAppContext,
    ) {
        let _notes = ClaimNotes::scoped();
        let url = "https://github.com/owner/project-repo.git";
        let body = private_give_back(None, &[("PROJECT_REPOSITORY", url)], cx);
        assert!(
            !body.to_ascii_lowercase().contains("project-repo"),
            "{body}"
        );
        assert!(!holds_token(&body, "app"), "{body}");
        // With neither an origin nor the variable, only the code repositories are scrubbed.
        let body = private_give_back(None, &[], cx);
        assert!(!holds_token(&body, "app"), "{body}");
        assert!(holds_token(&body, "project-repo"), "{body}");
    }

    #[test]
    fn evidence_the_scrub_is_refused_without_a_source() {
        assert_eq!(
            scrub_of(None, |_| None).err().as_deref(),
            Some(EVIDENCE_UNSCRUBBED)
        );
        let source = EvidenceScrubSource::default();
        assert!(scrub_of(Some(&source), |_| None).is_ok());
    }

    /// A waiter whose first wait ends the tick's write still in flight, as its background task
    /// would; it counts its waits.
    #[derive(Default)]
    struct FinishingWaiter {
        flight: std::sync::Mutex<Option<EvidenceFlight>>,
        waits: std::sync::Mutex<usize>,
    }

    impl RetryWaiter for FinishingWaiter {
        fn jitter(&self) -> f64 {
            1.0
        }

        fn wait(&self, _delay: std::time::Duration) -> Task<()> {
            *self.waits.lock().unwrap() += 1;
            if let Some(flight) = self.flight.lock().unwrap().take() {
                flight.finish(&WriteResult::Written);
            }
            Task::ready(())
        }
    }

    fn forced(
        writer: &Arc<SharedEvidence>,
        remote: &FakeRemote,
        now: u64,
        source: &EvidenceSource,
        waiter: &dyn RetryWaiter,
    ) -> Result<bool, String> {
        evidence_now(
            writer,
            &on(),
            now,
            Some(source),
            &Scrub::default(),
            true,
            remote,
            retry(),
            waiter,
        )
    }

    #[test]
    fn evidence_a_forced_write_waits_for_the_ticks_write_in_flight_and_then_writes() {
        let dir = TempDir::new().unwrap();
        let source = source(&dir, &[r#"{"event":"one"}"#]);
        let remote = FakeRemote::default();
        let writer = Arc::<SharedEvidence>::default();
        let flight =
            begin_evidence(&writer, &on(), T0, Some(&source), &Scrub::default(), false).unwrap();
        add_event(&source, r#"{"event":"final"}"#);
        let waiter = FinishingWaiter {
            flight: std::sync::Mutex::new(Some(flight)),
            ..FinishingWaiter::default()
        };
        assert_eq!(forced(&writer, &remote, T0 + 1, &source, &waiter), Ok(true));
        assert_eq!(*waiter.waits.lock().unwrap(), 1);
        assert!(remote.body(&key()).unwrap().contains("final"));
    }

    #[test]
    fn evidence_a_forced_write_whose_wait_runs_out_is_reported_not_skipped() {
        let dir = TempDir::new().unwrap();
        let source = source(&dir, &[r#"{"event":"one"}"#]);
        let remote = FakeRemote::default();
        let writer = Arc::<SharedEvidence>::default();
        let _flight =
            begin_evidence(&writer, &on(), T0, Some(&source), &Scrub::default(), false).unwrap();
        add_event(&source, r#"{"event":"final"}"#);
        let waiter = InstantWaiter::default();
        let written = forced(&writer, &remote, T0 + 1, &source, &waiter);
        assert_eq!(
            written.err(),
            Some(bongos_hosted::evidence::Outcome::InFlight.text())
        );
        assert_eq!(
            waiter.delays.lock().unwrap().len(),
            FORCED_EVIDENCE_WAITS as usize
        );
        assert_eq!(swaps(&remote), 0);
    }

    fn repository(name: &str, token: &str, read_token: Option<&str>) -> PlanRepository {
        PlanRepository {
            name: name.to_string(),
            url: format!("https://example.invalid/{name}"),
            default_branch: None,
            merge_method: "squash".to_string(),
            merge_is_ship: false,
            deployments: false,
            token: token.to_string(),
            read_token: read_token.map(str::to_string),
            is_host: false,
            tokens: Vec::new(),
        }
    }

    fn names(names: &[&str]) -> std::collections::BTreeSet<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    #[test]
    fn evidence_the_scrub_source_collects_every_token_name() {
        let mut hosted = HostedSettings::default();
        hosted.workflow_host = Some("workflows".to_string());
        hosted.tokens = Tokens {
            project: Some("PROJECT_TOKEN".to_string()),
            project_repository: Some("PROJECT_REPO_TOKEN".to_string()),
            actions: Some("ACTIONS_SECRET".to_string()),
            wake: Some("WAKE_TOKEN".to_string()),
            agent: Some("AGENT_TOKEN".to_string()),
        };
        let plan = HostedPlan {
            repositories: vec![
                repository("app-code", "APP_TOKEN", Some("APP_READ_TOKEN")),
                repository("workflows", "WF_TOKEN", None),
            ],
            ..HostedPlan::default()
        };
        let source = EvidenceScrubSource::of(&hosted, &plan, None);
        assert_eq!(
            source.secret_names,
            names(&[
                "GITHUB_TOKEN",
                "ACTIONS_API_TOKEN",
                "PROJECT_TOKEN",
                "PROJECT_REPO_TOKEN",
                "ACTIONS_SECRET",
                "WAKE_TOKEN",
                "AGENT_TOKEN",
                "APP_TOKEN",
                "APP_READ_TOKEN",
                "WF_TOKEN",
            ])
        );
        let keys: Vec<&str> = source
            .repositories
            .iter()
            .map(|(key, _)| key.as_str())
            .collect();
        assert_eq!(keys, ["app-code", "workflows"]);
        assert_eq!(source.workflow_host.as_deref(), Some("workflows"));
        assert_eq!(
            source.project_repository_variable.as_deref(),
            Some("PROJECT_REPO_TOKEN")
        );

        // The Actions credential as the job's own token is scrubbed as that token, not as a name.
        hosted.tokens.actions = Some(JOB_TOKEN.to_string());
        hosted.tokens.agent = Some(String::new());
        let source = EvidenceScrubSource::of(&hosted, &plan, None);
        assert!(!source.secret_names.contains(JOB_TOKEN));
        assert!(!source.secret_names.contains(""));
        assert!(source.secret_names.contains("GITHUB_TOKEN"));
        assert!(!source.secret_names.contains("ACTIONS_SECRET"));

        // With no tokens set, the job's token and the Actions variable are still scrubbed.
        let source =
            EvidenceScrubSource::of(&HostedSettings::default(), &HostedPlan::default(), None);
        assert_eq!(
            source.secret_names,
            names(&["GITHUB_TOKEN", "ACTIONS_API_TOKEN"])
        );
    }

    #[test]
    fn evidence_the_scrub_source_of_the_single_token_fixtures_is_as_before() {
        let fixture = bongos_hosted_model::plan::fixtures::private_with_host();
        let plan = fixture.build().unwrap();
        let source = EvidenceScrubSource::of(&fixture.hosted, &plan, None);
        assert_eq!(
            source.secret_names,
            names(&[
                "GITHUB_TOKEN",
                "ACTIONS_API_TOKEN",
                "PROJECT_TOKEN",
                "PROJECT_REPOSITORY",
                "ACTIONS_TOKEN",
                "WAKE_TOKEN",
                "APP_TOKEN",
                "APP_READ_TOKEN",
                "HOST_TOKEN",
            ])
        );
    }

    #[test]
    fn evidence_holding_the_ship_secret_is_scrubbed() {
        const SHIP: &str = "ghp_shipvalue0123456789";
        const WORK: &str = "ghp_workvalue0123456789";
        let fixture = bongos_hosted_model::plan::fixtures::named_tokens();
        let plan = fixture.build().unwrap();
        let source = EvidenceScrubSource::of(&fixture.hosted, &plan, None);
        assert!(source.secret_names.contains("APP_SHIP_TOKEN"));
        assert!(source.secret_names.contains("APP_WORK_TOKEN"));
        let scrub = source.scrub(|name| match name {
            "APP_SHIP_TOKEN" => Some(SHIP.to_string()),
            "APP_WORK_TOKEN" => Some(WORK.to_string()),
            _ => None,
        });
        let text = scrub.text(&format!("merged with {SHIP}; pushed with {WORK}"));
        assert!(!text.contains(SHIP), "{text}");
        assert!(!text.contains(WORK), "{text}");
        let secrets = scrub.secrets(&format!("token={SHIP}"));
        assert!(!secrets.contains(SHIP), "{secrets}");
    }
}

// Reading the evidence of a run from the remote: whatever engine wrote it, fresh, or none.
mod evidence_reads {
    use bongos_hosted::evidence::evidence_name;
    use bongos_project_repo_model::authority::RecordKey;

    use crate::job_verbs::read_evidence;
    use bongos_lanes::test_support::FakeRemote;

    const RUN: &str = "0193f2a4-7c1e-7b10-9f00-0000000000e2";

    #[test]
    fn evidence_read_returns_the_record_another_engine_wrote() {
        // The remote is shared: the writer's engine and this reader hold nothing else in common.
        let remote = FakeRemote::default();
        remote.put(
            RecordKey::Hosted(evidence_name(RUN)),
            "reason = \"node failed\"\n".to_string(),
        );
        let read = smol::block_on(read_evidence(&remote, RUN));
        assert_eq!(read, Ok(Some("reason = \"node failed\"\n".to_string())));
        // Fresh: a record changed after the first read is seen by the next one.
        remote.put(RecordKey::Hosted(evidence_name(RUN)), "second".to_string());
        assert_eq!(
            smol::block_on(read_evidence(&remote, RUN)),
            Ok(Some("second".to_string()))
        );
        assert_eq!(*remote.reads.lock(), 2);
    }

    #[test]
    fn evidence_read_of_a_run_with_no_record_is_absent() {
        let remote = FakeRemote::default();
        assert_eq!(smol::block_on(read_evidence(&remote, RUN)), Ok(None));
    }

    #[test]
    fn evidence_read_refuses_a_bad_run_id_without_reading() {
        let remote = FakeRemote::default();
        for bad in ["", "a/b", "..", "a..b", "a b", "a\nb"] {
            assert!(
                smol::block_on(read_evidence(&remote, bad)).is_err(),
                "{bad:?}"
            );
        }
        assert_eq!(*remote.reads.lock(), 0);
    }
}
