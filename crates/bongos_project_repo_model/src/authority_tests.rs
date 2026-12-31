use std::time::Duration;

use bongos_work_model::AuthorKind;

use crate::authority::*;

fn record(handoff: u64) -> AuthorityRecord {
    AuthorityRecord {
        system: GITHUB.to_string(),
        handoff,
        remote: Some("origin".to_string()),
        ..AuthorityRecord::default()
    }
}

fn engine(name: &str) -> EngineId {
    EngineId::new(name).expect("a valid engine id")
}

#[test]
fn a_file_without_the_table_is_local_at_handoff_zero() {
    let parsed = AuthorityRecord::parse_project_toml("name = \"x\"\n").expect("parses");
    assert_eq!(parsed.system, LOCAL);
    assert_eq!(parsed.handoff, 0);
    assert_eq!(parsed.remote, None);
    assert_eq!(parsed.landing, LandingPath::Lock);
    assert!(parsed.extra.is_empty());
}

#[test]
fn unknown_keys_round_trip_and_other_tables_are_not_touched() {
    let text = "[other]\nkeep = 1\n\n[authority]\nsystem = \"github\"\nhandoff = 2\nremote = \"origin\"\nlanding = \"pull-request\"\nfuture = [1, 2]\n";
    let parsed = AuthorityRecord::parse_project_toml(text).expect("parses");
    assert_eq!(parsed.landing, LandingPath::PullRequest);
    assert!(parsed.extra.contains_key("future"));
    let written = parsed.to_toml_string();
    assert!(!written.contains("keep"));
    assert_eq!(
        AuthorityRecord::parse_project_toml(&written).expect("reparses"),
        parsed
    );
}

#[test]
fn bad_types_and_words_name_the_key() {
    let cases = [
        ("[authority]\nsystem = 3\n", "system"),
        ("[authority]\nhandoff = \"1\"\n", "handoff"),
        ("[authority]\nhandoff = -1\n", "handoff"),
        ("[authority]\nremote = true\n", "remote"),
        ("[authority]\nlanding = 4\n", "landing"),
        ("[authority]\nlanding = \"fast\"\n", "landing"),
        ("authority = 5\n", "authority"),
    ];
    for (text, key) in cases {
        let error = AuthorityRecord::parse_project_toml(text).expect_err(text);
        assert!(error.to_string().contains(key), "{text}: {error}");
    }
    assert!(matches!(
        AuthorityRecord::parse_project_toml("= nope"),
        Err(AuthorityParseError::NotToml(_))
    ));
}

#[test]
fn landing_words_round_trip() {
    for path in [LandingPath::Lock, LandingPath::PullRequest] {
        assert_eq!(LandingPath::parse(path.as_str()), Some(path));
    }
    assert_eq!(LandingPath::parse("other"), None);
}

#[test]
fn schema_check_reads_up_to_its_own_and_refuses_newer() {
    assert!(check_schema(0).is_ok());
    assert!(check_schema(STATE_SCHEMA).is_ok());
    let error = check_schema(STATE_SCHEMA + 1).expect_err("newer");
    assert_eq!(
        error.to_string(),
        "the project's state was written by a newer bongos (schema 2; this bongos knows schema 1); \
         install a newer release"
    );
}

#[test]
fn every_ref_round_trips_and_has_the_documented_layout() {
    let keys = [
        (RecordKey::Meta, "refs/bongos/state/v1/meta"),
        (RecordKey::Task("t1".into()), "refs/bongos/state/v1/task/t1"),
        (
            RecordKey::Lane {
                engine: engine("e1"),
                lane: "lane-a".into(),
            },
            "refs/bongos/state/v1/lane/e1/lane-a",
        ),
        (RecordKey::Queue("q".into()), "refs/bongos/state/v1/queue/q"),
        (RecordKey::Pool("p".into()), "refs/bongos/state/v1/pool/p"),
        (
            RecordKey::Trigger("g".into()),
            "refs/bongos/state/v1/trigger/g",
        ),
        (
            RecordKey::Ledger(engine("e1")),
            "refs/bongos/state/v1/ledger/e1",
        ),
        (
            RecordKey::Inbox("i9".into()),
            "refs/bongos/state/v1/inbox/i9",
        ),
        (RecordKey::Handoff(3), "refs/bongos/state/v1/handoff/3"),
        (RecordKey::Lock("main".into()), "refs/bongos/locks/main"),
        (
            RecordKey::Hosted("pass".into()),
            "refs/bongos/state/v1/hosted/pass",
        ),
        (
            RecordKey::Group("01890a5d-group".into()),
            "refs/bongos/state/v1/group/01890a5d-group",
        ),
        (
            RecordKey::WorkAhead("01890a5d-leaf".into()),
            "refs/bongos/state/v1/workahead/01890a5d-leaf",
        ),
    ];
    for (key, name) in keys {
        assert_eq!(key.ref_name(), name);
        assert!(name.starts_with(refs::PREFIX));
        assert_eq!(RecordKey::parse_ref(name), Some(key));
    }
}

#[test]
fn refs_outside_the_layout_do_not_parse() {
    for name in [
        "",
        "refs/bongos/state/v1/",
        "refs/bongos/state/v2/meta",
        "refs/bongos/state/v1/task/",
        "refs/bongos/state/v1/task/a/b",
        "refs/bongos/state/v1/task/..",
        "refs/bongos/state/v1/task/.hidden",
        "refs/bongos/state/v1/handoff/x",
        "refs/bongos/state/v1/handoff/007",
        "refs/bongos/state/v1/lane/e1",
        "refs/bongos/state/v1/unknown/x",
        "refs/bongos/locks/a/b",
        "refs/bongos/state/v1/hosted/",
        "refs/bongos/state/v1/hosted/a/b",
        "refs/bongos/state/v1/hosted/..",
        "refs/bongos/state/v1/hosted/-x",
        "refs/bongos/state/v1/group/",
        "refs/bongos/state/v1/group/a/b",
        "refs/bongos/state/v1/group/..",
        "refs/bongos/state/v1/workahead/",
        "refs/bongos/state/v1/workahead/a/b",
        "refs/heads/main",
    ] {
        assert_eq!(RecordKey::parse_ref(name), None, "{name}");
    }
}

#[test]
fn bad_segments_are_rejected() {
    for bad in [
        "", "a/b", "a..b", "a b", "a\tb", "a\u{7}b", "-x", ".x", "a\nb",
    ] {
        assert!(validate_segment(bad).is_err(), "{bad:?}");
        assert!(RecordKey::Task(bad.into()).validated().is_err(), "{bad:?}");
        assert!(RecordKey::Lock(bad.into()).validated().is_err(), "{bad:?}");
        assert!(
            RecordKey::Hosted(bad.into()).validated().is_err(),
            "{bad:?}"
        );
        assert!(RecordKey::Group(bad.into()).validated().is_err(), "{bad:?}");
        assert!(
            RecordKey::WorkAhead(bad.into()).validated().is_err(),
            "{bad:?}"
        );
        assert!(EngineId::new(bad).is_err(), "{bad:?}");
        let lane = RecordKey::Lane {
            engine: engine("e"),
            lane: bad.into(),
        };
        assert!(lane.validated().is_err(), "{bad:?}");
    }
    assert!(RecordKey::Task("ok-1_x.y".into()).validated().is_ok());
}

#[test]
fn the_fetch_refspec_maps_the_prefix_to_the_mirror() {
    assert_eq!(refs::FETCH_REFSPEC, "+refs/bongos/*:refs/bongos-remote/*");
    assert_eq!(refs::MIRROR_PREFIX, "refs/bongos-remote/");
}

#[test]
fn engine_ids_serialize_as_plain_strings() {
    assert_eq!(engine("laptop").to_string(), "laptop");
    assert_eq!(engine("laptop").as_str(), "laptop");
    let lock = LockRecord {
        holder: engine("laptop"),
        purpose: "landing".into(),
        taken_at: 5,
        expiry_seconds: 60,
    };
    let text = lock.to_toml_string();
    assert!(text.contains("holder = \"laptop\""));
    assert_eq!(LockRecord::parse(&text).expect("parses"), lock);
    assert!(LockRecord::parse(&text.replace("laptop", "a b")).is_err());
}

fn ms(n: u64) -> Duration {
    Duration::from_millis(n)
}

#[test]
fn retry_delays_double_and_cap() {
    let policy = RetryPolicy::default();
    assert_eq!(
        (policy.max, policy.base_delay, policy.max_delay),
        (12, ms(200), ms(20000))
    );
    let expected = [200, 400, 800, 1600, 3200, 6400, 12800, 20000, 20000];
    for (attempt, want) in expected.iter().enumerate() {
        assert_eq!(
            policy.delay(attempt as u32, 1.0),
            ms(*want),
            "attempt {attempt}"
        );
    }
    assert_eq!(policy.delay(1, 0.0), ms(0));
    assert_eq!(policy.delay(1, 0.5), ms(200));
    assert_eq!(policy.delay(2, 0.25), ms(200));
}

#[test]
fn default_retries_suit_many_hosted_jobs_and_are_bounded() {
    let policy = RetryPolicy::default();
    assert!(policy.max >= 12, "{policy:?}");
    assert!(policy.max_delay >= Duration::from_secs(10), "{policy:?}");
    // The most a swap waits in all stays bounded.
    let total: Duration = (0..policy.max)
        .map(|attempt| policy.delay(attempt, 1.0))
        .sum();
    assert!(total <= Duration::from_secs(300), "{total:?}");
    assert_eq!(policy.total_delay(), total);
}

#[test]
fn a_release_policy_allows_more_retries_than_a_claim() {
    let policy = RetryPolicy::default();
    let release = policy.for_release();
    assert!(release.max > policy.max);
    assert_eq!(
        (release.base_delay, release.max_delay),
        (policy.base_delay, policy.max_delay)
    );
    let tiny = RetryPolicy {
        max: u32::MAX,
        ..policy
    };
    assert_eq!(tiny.for_release().max, u32::MAX);
}

#[test]
fn retry_delay_saturates_and_clamps_jitter() {
    let policy = RetryPolicy::default();
    assert_eq!(policy.delay(u32::MAX, 1.0), ms(20000));
    assert_eq!(policy.delay(1000, 1.0), ms(20000));
    assert_eq!(policy.delay(0, 7.0), ms(200));
    assert_eq!(policy.delay(0, -3.0), ms(0));
    assert_eq!(policy.delay(0, f64::NAN), ms(0));
    let huge = RetryPolicy {
        max: 1,
        base_delay: Duration::MAX,
        max_delay: Duration::MAX,
    };
    assert!(huge.delay(70, 1.0) > Duration::ZERO);
}

#[test]
fn retries_are_exhausted_at_the_maximum() {
    let policy = RetryPolicy::default();
    assert!(!policy.exhausted(11));
    assert!(policy.exhausted(12));
    assert!(policy.exhausted(13));
}

#[test]
fn provenance_labels_say_where_and_how_old() {
    let now = 1_000_000;
    assert_eq!(Provenance::Live.label(now), "");
    let remote = |ago| Provenance::Remote { at: now - ago }.label(now);
    assert_eq!(remote(4), "remote, 4 s ago");
    assert_eq!(remote(0), "remote, 0 s ago");
    assert_eq!(remote(59), "remote, 59 s ago");
    assert_eq!(remote(60), "remote, 1 min ago");
    assert_eq!(remote(3599), "remote, 59 min ago");
    assert_eq!(remote(3600), "remote, 1 h ago");
    assert_eq!(remote(86399), "remote, 23 h ago");
    assert_eq!(remote(86400), "remote, 1 d ago");
    let cache = Provenance::Cache {
        at: Some(now - 240),
    };
    assert_eq!(cache.label(now), "cache, 4 min ago");
    assert_eq!(
        Provenance::Cache { at: None }.label(now),
        "cache, never fetched"
    );
    assert_eq!(
        Provenance::Remote { at: now + 50 }.label(now),
        "remote, 0 s ago"
    );
}

fn lock(expiry_seconds: u64, taken_at: u64) -> LockRecord {
    LockRecord {
        holder: engine("e1"),
        purpose: "test".into(),
        taken_at,
        expiry_seconds,
    }
}

#[test]
fn a_lock_expires_by_the_readers_clock() {
    let lock = lock(100, 0);
    assert!(!lock.expired(1000, 1099));
    assert!(lock.expired(1000, 1100));
    assert!(lock.expired(1000, 5000));
    assert!(!lock.expired(1000, 900));
    assert!(!lock.expired(u64::MAX, 0));
    // The holder's own claim of when it took the lock changes nothing.
    assert_eq!(
        lock.expired(1000, 1100),
        self::lock(100, 999_999).expired(1000, 1100)
    );
}

#[test]
fn a_lock_is_due_for_renewal_past_half_its_expiry() {
    let lock = lock(100, 0);
    assert!(!lock.renew_due(1000, 1000));
    assert!(!lock.renew_due(1000, 1050));
    assert!(lock.renew_due(1000, 1051));
    assert!(!lock.renew_due(1000, 10));
}

#[test]
fn handoff_trailers_are_read_from_the_last_paragraph() {
    assert_eq!(
        parse_handoff_trailer("hand over\n\nBongos-Handoff: 3\n"),
        Some(3)
    );
    assert_eq!(
        parse_handoff_trailer("hand over\n\nSigned: x\nBongos-Handoff:7\n\n"),
        Some(7)
    );
    assert_eq!(
        parse_handoff_trailer("Bongos-Handoff: 3\n\nmore words"),
        None
    );
    assert_eq!(parse_handoff_trailer("subject only"), None);
    assert_eq!(parse_handoff_trailer("s\n\nBongos-Handoff: x"), None);
    assert_eq!(parse_handoff_trailer(""), None);
}

const KINDS: [AuthorKind; 6] = [
    AuthorKind::Person,
    AuthorKind::Agent,
    AuthorKind::Workflow,
    AuthorKind::Healer,
    AuthorKind::Unattributed,
    AuthorKind::PersonClaimed,
];

#[test]
fn classification_table() {
    let old = record(4);
    let changed_same_handoff = AuthorityRecord {
        system: LOCAL.into(),
        ..record(4)
    };
    for kind in KINDS {
        let person = kind == AuthorKind::Person;
        let refused_not_person = AuthorityChange::Refused(RefusalReason::NotAPerson);
        // Unchanged: allowed for everyone, with or without a trailer.
        assert_eq!(
            classify_authority_change(&old, &old, kind, None),
            AuthorityChange::Allowed
        );
        assert_eq!(
            classify_authority_change(&old, &old, kind, Some(9)),
            AuthorityChange::Allowed
        );
        // Changed without a handoff bump.
        let want = if person {
            AuthorityChange::Refused(RefusalReason::HandoffNotNext { old: 4, new: 4 })
        } else {
            refused_not_person.clone()
        };
        assert_eq!(
            classify_authority_change(&old, &changed_same_handoff, kind, Some(4)),
            want
        );
        // Handoff plus one, with the right trailer, without, and with a wrong one.
        let next = record(5);
        let (with, without, wrong) = if person {
            (
                AuthorityChange::Allowed,
                AuthorityChange::Refused(RefusalReason::MissingTrailer),
                AuthorityChange::Refused(RefusalReason::TrailerMismatch { trailer: 6, new: 5 }),
            )
        } else {
            (
                refused_not_person.clone(),
                refused_not_person.clone(),
                refused_not_person.clone(),
            )
        };
        assert_eq!(classify_authority_change(&old, &next, kind, Some(5)), with);
        assert_eq!(classify_authority_change(&old, &next, kind, None), without);
        assert_eq!(classify_authority_change(&old, &next, kind, Some(6)), wrong);
        // A jump of two.
        let jump = record(6);
        let want = if person {
            AuthorityChange::Refused(RefusalReason::HandoffNotNext { old: 4, new: 6 })
        } else {
            refused_not_person
        };
        assert_eq!(classify_authority_change(&old, &jump, kind, Some(6)), want);
    }
}

#[test]
fn a_project_with_no_table_can_go_to_handoff_one() {
    let none = AuthorityRecord::default();
    let new = record(1);
    assert_eq!(
        classify_authority_change(&none, &new, AuthorKind::Person, Some(1)),
        AuthorityChange::Allowed
    );
    assert_eq!(
        classify_authority_change(&none, &new, AuthorKind::Agent, Some(1)),
        AuthorityChange::Refused(RefusalReason::NotAPerson)
    );
}

#[test]
fn a_change_to_unknown_keys_alone_is_still_a_change() {
    let old = record(1);
    let mut new = old.clone();
    new.extra.insert("future".into(), toml::Value::Integer(1));
    assert_eq!(
        classify_authority_change(&old, &new, AuthorKind::Workflow, None),
        AuthorityChange::Refused(RefusalReason::NotAPerson)
    );
}

#[test]
fn refusals_read_as_plain_sentences() {
    assert_eq!(
        RefusalReason::NotAPerson.to_string(),
        "only a person can change the authority of a project"
    );
    assert_eq!(
        RefusalReason::HandoffNotNext { old: 4, new: 6 }.to_string(),
        "the handoff must go from 4 to 5, not to 6"
    );
    assert!(
        RefusalReason::MissingTrailer
            .to_string()
            .contains("Bongos-Handoff")
    );
    assert!(
        RefusalReason::TrailerMismatch { trailer: 6, new: 5 }
            .to_string()
            .contains("says 6")
    );
}

#[test]
fn the_source_note_is_empty_under_local_authority() {
    let now = 10_000;
    assert_eq!(source_note(&Provenance::Live, None, now), None);
    assert_eq!(
        source_note(&Provenance::Live, Some(Some(now - 5)), now),
        None
    );
}

#[test]
fn the_source_note_labels_remote_and_cache_with_the_injected_now() {
    let now = 10_000;
    assert_eq!(
        source_note(&Provenance::Remote { at: now - 4 }, None, now).as_deref(),
        Some("remote, 4 s ago")
    );
    assert_eq!(
        source_note(
            &Provenance::Cache {
                at: Some(now - 240)
            },
            None,
            now
        )
        .as_deref(),
        Some("cache, 4 min ago")
    );
}

#[test]
fn the_source_note_says_the_remote_is_unreachable_with_the_cache_age() {
    let now = 10_000;
    let cache = Provenance::Cache {
        at: Some(now - 180),
    };
    assert_eq!(
        source_note(&cache, Some(Some(now - 180)), now).as_deref(),
        Some("remote unreachable, showing cache from 3m ago")
    );
    assert_eq!(
        source_note(&Provenance::Cache { at: None }, Some(None), now).as_deref(),
        Some("remote unreachable, no fetch succeeded yet")
    );
}

#[test]
fn this_machine_only_is_worded_once_and_only_under_a_remote_authority() {
    assert_eq!(machine_only_note(true, true), Some(THIS_MACHINE_ONLY));
    assert_eq!(THIS_MACHINE_ONLY, "this machine only");
    assert_eq!(machine_only_note(true, false), None);
    assert_eq!(machine_only_note(false, true), None);
}

#[test]
fn hosted_keys_round_trip() {
    for name in [
        "pass",
        "verify",
        "pause",
        "cancel-50185135354",
        "firing-a1b2",
    ] {
        let key = RecordKey::Hosted(name.into()).validated().unwrap();
        let reference = key.ref_name();
        assert_eq!(reference, format!("refs/bongos/state/v1/hosted/{name}"));
        assert!(reference.starts_with(&RecordKind::Hosted.ref_prefix()));
        assert!(RecordKind::Hosted.includes(&key));
        assert_eq!(RecordKey::parse_ref(&reference), Some(key));
    }
    assert!(!RecordKind::Hosted.includes(&RecordKey::Task("pass".into())));
}
