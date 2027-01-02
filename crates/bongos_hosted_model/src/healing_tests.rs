use crate::healing::*;

fn facts(workflow: &str, task: &str, reason: &str, class: &str) -> StopFacts {
    StopFacts {
        run: Some("42".into()),
        workflow: Some(workflow.into()),
        task: Some(task.into()),
        reason: reason.into(),
        class: class.into(),
        source: StopSource::Halt,
        evidence: None,
        extra: StopExtra::default(),
    }
}

fn plain() -> StopFacts {
    facts("wf", "build", "stalled", "task")
}

#[test]
fn the_signature_is_the_known_answer() {
    // printf 'wf\0build\0stalled\0task' | sha256sum, first 16 digits.
    assert_eq!(plain().signature(), "f3f23436382dff20");
    let empty = StopFacts {
        workflow: None,
        task: None,
        ..facts("", "", "r", "c")
    };
    assert_eq!(empty.signature(), facts("", "", "r", "c").signature());
}

#[test]
fn the_signature_follows_the_four_facts_only() {
    let base = plain();
    let rebuilt = StopFacts {
        class: "task".into(),
        reason: "stalled".into(),
        task: Some("build".into()),
        workflow: Some("wf".into()),
        run: Some("7".into()),
        evidence: Some("hosted/evidence-7".into()),
        source: StopSource::Watcher("seen".into()),
        extra: StopExtra::default(),
    };
    assert_eq!(base.signature(), rebuilt.signature());
    assert_eq!(base.signature().len(), 16);
    for other in [
        facts("wf2", "build", "stalled", "task"),
        facts("wf", "test", "stalled", "task"),
        facts("wf", "build", "overrun", "task"),
        facts("wf", "build", "stalled", "environment"),
    ] {
        assert_ne!(base.signature(), other.signature());
    }
    // The parts are separated: moving text between them changes the signature.
    assert_ne!(
        facts("ab", "c", "r", "k").signature(),
        facts("a", "bc", "r", "k").signature()
    );
}

#[test]
fn only_a_person_can_answer_these_stops() {
    let secret = facts("wf", "t", "missing_secret", "environment");
    assert_eq!(
        secret.person_must_act(false),
        Some("a secret or a purchase")
    );
    let label = facts("wf", "t", "missing secret", "environment");
    assert_eq!(label.person_must_act(false), Some("a secret or a purchase"));
    let item = |name: &str| StopFacts {
        source: StopSource::Deferred {
            stop_item: Some(name.into()),
        },
        ..plain()
    };
    assert_eq!(
        item("secret").person_must_act(false),
        Some("a secret or a purchase")
    );
    let protected = "the protected section or a hosted declaration";
    assert_eq!(
        facts("wf", "t", "protected_path", "task").person_must_act(false),
        Some(protected)
    );
    assert_eq!(
        facts("wf", "t", "protected path touched", "task").person_must_act(false),
        Some(protected)
    );
    let approval = "an approval, a gate or a question with no default";
    assert_eq!(
        item("question-with-no-default").person_must_act(false),
        Some(approval)
    );
    assert_eq!(
        facts("wf", "t", "gate_cancelled", "task").person_must_act(false),
        Some(approval)
    );
    assert_eq!(item("deletions").person_must_act(false), None);
    assert_eq!(plain().person_must_act(false), None);
    assert_eq!(
        StopFacts {
            source: StopSource::Deferred { stop_item: None },
            ..plain()
        }
        .person_must_act(false),
        None
    );
}

#[test]
fn unattended_approvals_free_only_the_question_with_no_default() {
    let item = |name: &str| StopFacts {
        source: StopSource::Deferred {
            stop_item: Some(name.into()),
        },
        ..plain()
    };
    let secret = "a secret or a purchase";
    let protected = "the protected section or a hosted declaration";
    let approval = "an approval, a gate or a question with no default";
    // On: the question with no default answers itself.
    assert_eq!(item("question-with-no-default").person_must_act(true), None);
    // On: everything else a person alone can answer stays person-only.
    assert_eq!(
        facts("wf", "t", "missing_secret", "environment").person_must_act(true),
        Some(secret)
    );
    assert_eq!(item("secret").person_must_act(true), Some(secret));
    assert_eq!(
        facts("wf", "t", "protected_path", "task").person_must_act(true),
        Some(protected)
    );
    assert_eq!(
        facts("wf", "t", "gate_cancelled", "task").person_must_act(true),
        Some(approval)
    );
    assert_eq!(
        facts("wf", "t", "gate wait", "task").person_must_act(true),
        Some(approval)
    );
    // Off: as before.
    assert_eq!(
        item("question-with-no-default").person_must_act(false),
        Some(approval)
    );
    assert_eq!(item("secret").person_must_act(false), Some(secret));
    assert_eq!(
        facts("wf", "t", "protected_path", "task").person_must_act(false),
        Some(protected)
    );
    assert_eq!(
        facts("wf", "t", "gate_cancelled", "task").person_must_act(false),
        Some(approval)
    );
}

#[test]
fn a_third_fix_round_is_never_person_only() {
    let rounds = StopFacts {
        source: StopSource::Deferred {
            stop_item: Some("fix-rounds".into()),
        },
        ..plain()
    };
    assert_eq!(rounds.person_must_act(false), None);
    assert_eq!(rounds.person_must_act(true), None);
}

#[test]
fn automatic_ends_are_told_from_the_rest() {
    for reason in [
        "runner_lost",
        "runner lost",
        "job_time_limit",
        "job time limit reached",
        "job-time-limit",
        "cancelled",
        "usage_limit",
        "usage limit reached",
        "stalled",
        "overrun",
        "lost swap",
        "Runner Lost",
        "landing contended",
        "landing_contended",
    ] {
        assert!(StopFacts::is_automatic(reason), "{reason}");
        assert!(is_automatic(reason), "{reason}");
    }
    for reason in [
        "missing_secret",
        "protected_path",
        "gate_cancelled",
        "",
        "tests failed",
    ] {
        assert!(!StopFacts::is_automatic(reason), "{reason}");
    }
}

#[test]
fn an_ending_reads_and_round_trips() {
    assert_eq!(Ending::Retried { attempt: 2 }.to_string(), "retried");
    assert_eq!(Ending::Healing.to_string(), "healing");
    let queued = Ending::FixQueued {
        item: "fixes#3".into(),
    };
    assert_eq!(queued.to_string(), "fix queued: fixes#3");
    let json = serde_json::to_string(&queued).unwrap();
    assert_eq!(json, r#"{"kind":"fix_queued","item":"fixes#3"}"#);
    assert_eq!(serde_json::from_str::<Ending>(&json).unwrap(), queued);
    let json = serde_json::to_string(&Ending::Healing).unwrap();
    assert_eq!(json, r#"{"kind":"healing"}"#);
}

#[test]
fn a_sink_files_a_stop() {
    struct Sink(u32);
    impl StopSink for Sink {
        fn file(&mut self, stop: &StopFacts) -> Result<Filed, String> {
            self.0 += 1;
            Ok(Filed {
                id: stop.signature(),
                item: "fixes#1".into(),
                new: self.0 == 1,
                person: stop.person_must_act(false).is_some(),
                stops: self.0,
            })
        }
    }
    let mut sink = Sink(0);
    let first = sink.file(&plain()).unwrap();
    let again = sink.file(&plain()).unwrap();
    assert!(first.new && !again.new && !first.person);
    assert_eq!((first.id.as_str(), again.stops), ("f3f23436382dff20", 2));
}

#[test]
fn a_trigger_stop_source_round_trips() {
    let source = StopSource::Trigger {
        trigger: "nightly".into(),
    };
    let json = serde_json::to_string(&source).unwrap();
    assert_eq!(json, r#"{"trigger":{"trigger":"nightly"}}"#);
    assert_eq!(serde_json::from_str::<StopSource>(&json).unwrap(), source);
}

#[test]
fn the_signature_without_a_subject_is_pinned() {
    // Computed before the subject existed; it must never change.
    assert_eq!(plain().signature(), "f3f23436382dff20");
}

#[test]
fn a_subject_changes_the_signature() {
    let mut with = plain();
    with.extra.subject = Some("run:1".into());
    assert_ne!(with.signature(), plain().signature());
    // With a subject the workflow and task do not count.
    let mut other = facts("other", "test", "stalled", "task");
    other.extra.subject = Some("run:1".into());
    assert_eq!(with.signature(), other.signature());
}

#[test]
fn one_run_from_three_sources_gives_one_signature() {
    let job = StopFacts::time_limit("9", true, Some("n"), None, StopSource::Halt);
    let pass = StopFacts::time_limit("9", true, None, None, StopSource::Watcher("w".into()));
    let health = StopFacts::time_limit(
        "9",
        true,
        Some("n"),
        Some("build"),
        StopSource::Health(HealthStop::AttemptsReached),
    );
    assert_eq!(job.signature(), pass.signature());
    assert_eq!(job.signature(), health.signature());
    assert_eq!(health.task.as_deref(), Some("build"));
    let plain_run = StopFacts::time_limit("9", false, None, None, StopSource::Halt);
    assert_ne!(job.signature(), plain_run.signature());
    assert!(is_time_limit(" Job Time Limit "));
    assert!(is_time_limit(TIME_LIMIT_REASON));
    assert!(is_time_limit("job-time-limit"));
    assert!(is_time_limit("Job_Time_Limit_Reached"));
    assert!(is_time_limit("job  time   limit"));
    assert!(!is_time_limit("stalled"));
}

#[test]
fn facts_without_extra_deserialize() {
    let text = "reason = \"stalled\"\nclass = \"task\"\nsource = \"halt\"\n";
    let parsed: StopFacts = toml::from_str(text).unwrap();
    assert!(parsed.extra.is_empty());
    assert!(!toml::to_string(&parsed).unwrap().contains("extra"));
}

#[test]
fn sixty_test_lines_cap_to_fifty_and_ten_more() {
    let lines: Vec<String> = (0..60).map(|n| format!("t{n}")).collect();
    let (kept, more) = cap_tests(&lines);
    assert_eq!(kept.len(), ITEM_TESTS_CAP);
    assert_eq!(more, 10);
    assert_eq!(kept[0], "t0");
    assert_eq!(kept[49], "t49");
}

#[test]
fn a_long_test_line_is_cut() {
    let (kept, more) = cap_tests(["x".repeat(300)]);
    assert_eq!(more, 0);
    assert_eq!(kept[0], format!("{}...", "x".repeat(TEST_LINE_CHARS)));
    let (short, _) = cap_tests(["x".repeat(TEST_LINE_CHARS)]);
    assert_eq!(short[0].len(), TEST_LINE_CHARS);
}

#[test]
fn signature_ignores_branch_and_output() {
    let base = plain();
    let with = StopFacts {
        extra: StopExtra {
            branch: Some(bongos_pools_model::queue::TaskBranch {
                task: "build".into(),
                branch: "bongos/build".into(),
                tip: "abc".into(),
                ..Default::default()
            }),
            failing_output: Some("error: boom".into()),
            ..StopExtra::default()
        },
        ..plain()
    };
    assert!(!with.extra.is_empty());
    assert_eq!(base.signature(), with.signature());
}
