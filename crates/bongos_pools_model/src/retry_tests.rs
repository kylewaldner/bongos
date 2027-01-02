//! Self-healing retries: the record's serialized form, the words it shows, the delay between
//! rounds and the order of release versions.

use std::collections::BTreeMap;

use chrono::Utc;

use crate::queue::{Healing, Item, ItemState, Stamp};
use crate::retry::{
    EnvironmentEnd, ExhaustReason, ReleaseVersion, Retried, Retry, Target, Under, delay,
};
use crate::test_zone::Eastern;

/// 2027-01-01 14:20:00 UTC.
const NEXT_AT: u64 = 1_798_813_200;

fn item(state: ItemState, healing: Option<Healing>) -> Item {
    Item {
        scope: None,
        id: "id-1".to_string(),
        queue: "fixes".to_string(),
        seq: 1,
        fields: BTreeMap::new(),
        state,
        attempts: 0,
        claim: None,
        failures: Vec::new(),
        pushed: Stamp {
            by: "kim".to_string(),
            at: "2026-03-01T10:00:00Z".to_string(),
        },
        ended: None,
        unattended: None,
        refused: None,
        before: Vec::new(),
        after: Vec::new(),
        link_notes: Vec::new(),
        healing,
        areas: Vec::new(),
        paths: Vec::new(),
    }
}

fn end(attempt: u32, why: &str) -> EnvironmentEnd {
    EnvironmentEnd {
        attempt,
        run: format!("run-{attempt}"),
        why: why.to_string(),
        at: "2026-12-31T10:00:00Z".to_string(),
    }
}

fn with_retry(retry: Retry) -> Healing {
    Healing {
        retry: Some(retry),
        ..Healing::default()
    }
}

fn text(state: ItemState, healing: Healing) -> Option<String> {
    item(state, Some(healing)).retry_text(&Utc, 4)
}

const OLD_RECORD: &str = r#"id = "id-1"
queue = "fixes"
seq = 1
state = "exhausted"
attempts = 3

[fields]
task = "0190task"

[pushed]
by = "kim"
at = "2026-03-01T10:00:00Z"

[healing]
count = 1
depth = 1
subject = "0190task"
heals = 2

[[healing.stops]]
run = "0190run-a"
task = "0190task"
at = "2026-03-03T10:00:00Z"
evidence = "exit 1"
"#;

#[test]
fn an_old_record_round_trips_byte_for_byte() {
    let parsed: Item = toml::from_str(OLD_RECORD).unwrap();
    let healing = parsed.healing.as_ref().unwrap();
    assert!(healing.environment.is_empty());
    assert_eq!(healing.environment_count, 0);
    assert_eq!(healing.retry, None);
    assert_eq!(toml::to_string(&parsed).unwrap(), OLD_RECORD);
}

#[test]
fn a_record_without_the_new_fields_serializes_as_before() {
    let healing = Healing {
        count: 2,
        depth: 1,
        heals: 1,
        ..Healing::default()
    };
    assert_eq!(
        toml::to_string(&healing).unwrap(),
        "stops = []\ncount = 2\ndepth = 1\nheals = 1\n"
    );
    assert_eq!(
        toml::to_string(&Healing::default()).unwrap(),
        "stops = []\ncount = 0\ndepth = 0\nheals = 0\n"
    );
}

#[test]
fn a_record_with_the_new_fields_round_trips() {
    let healing = Healing {
        environment: vec![end(1, "lost runner"), end(2, "host down")],
        environment_count: 5,
        retry: Some(Retry {
            reason: ExhaustReason::Diagnosis {
                target: Target::Definitions,
                filed: Some("fixes#9".to_string()),
            },
            under: Some(Under {
                release: Some("0.42.1".to_string()),
                commit: Some("abcdef0123".to_string()),
                tree: None,
            }),
            rounds: 1,
            change_rounds: 2,
            next_at: Some(NEXT_AT),
            retried: Some(Retried::Schedule {
                round: 1,
                at: "2027-01-01T10:00:00Z".to_string(),
            }),
            round_release: Some("0.43.0".to_string()),
            tried: vec![Under::default()],
            spent: false,
        }),
        ..Healing::default()
    };
    let text = toml::to_string(&healing).unwrap();
    assert_eq!(toml::from_str::<Healing>(&text).unwrap(), healing, "{text}");
    let value = toml::Value::try_from(&healing).unwrap();
    assert_eq!(value.try_into::<Healing>().unwrap(), healing);
    let partial: Retry = toml::from_str("rounds = 1").unwrap();
    assert_eq!(partial.reason, ExhaustReason::Fix);
    assert_eq!(partial.rounds, 1);
    assert!(!partial.spent);
    let reason: Retry = toml::from_str("reason = \"environment\"").unwrap();
    assert_eq!(reason.reason, ExhaustReason::Environment);
}

#[test]
fn an_item_with_no_record_has_no_retry_text() {
    assert_eq!(item(ItemState::Exhausted, None).retry_text(&Utc, 4), None);
    assert_eq!(text(ItemState::Exhausted, Healing::default()), None);
    let other = Healing {
        environment: vec![end(1, "host down")],
        environment_count: 1,
        ..Healing::default()
    };
    assert_eq!(text(ItemState::Open, other), None);
}

#[test]
fn the_latest_attempt_that_lost_its_runner_is_named() {
    let healing = Healing {
        environment: vec![
            end(1, "lost runner"),
            end(2, "Lost_Runner: no heartbeat"),
            end(3, "host down"),
        ],
        environment_count: 3,
        ..Healing::default()
    };
    assert_eq!(
        text(ItemState::Open, healing),
        Some("attempt 2 lost its runner".to_string())
    );
}

#[test]
fn an_exhausted_item_says_why_and_under_what() {
    let retry = Retry {
        reason: ExhaustReason::Environment,
        under: Some(Under {
            release: Some("0.42.1".to_string()),
            commit: Some("ffffffffff".to_string()),
            tree: Some("1a2b3c4d5e6f".to_string()),
        }),
        ..Retry::default()
    };
    assert_eq!(
        text(ItemState::Exhausted, with_retry(retry.clone())),
        Some(
            "exhausted (environment); exhausted under release 0.42.1, definitions 1a2b3c4; \
             waits for a new release or definitions"
                .to_string()
        )
    );
    let commit_only = Retry {
        under: Some(Under {
            commit: Some("9f8e7d6c5b".to_string()),
            ..Under::default()
        }),
        ..retry.clone()
    };
    assert_eq!(
        text(ItemState::Exhausted, with_retry(commit_only)),
        Some(
            "exhausted (environment); exhausted under definitions 9f8e7d6; \
             waits for a new release or definitions"
                .to_string()
        )
    );
    let nothing_under = Retry {
        under: Some(Under::default()),
        ..retry
    };
    assert_eq!(
        text(ItemState::Exhausted, with_retry(nothing_under)),
        Some("exhausted (environment); waits for a new release or definitions".to_string())
    );
}

#[test]
fn a_spent_item_waits_for_a_person() {
    let retry = Retry {
        reason: ExhaustReason::Fix,
        spent: true,
        next_at: Some(NEXT_AT),
        ..Retry::default()
    };
    assert_eq!(
        text(ItemState::Exhausted, with_retry(retry)),
        Some("exhausted (fix); retries spent, waits for a person".to_string())
    );
}

#[test]
fn a_scheduled_item_names_its_next_round() {
    let retry = Retry {
        reason: ExhaustReason::Diagnosis {
            target: Target::Engine,
            filed: None,
        },
        rounds: 1,
        next_at: Some(NEXT_AT),
        ..Retry::default()
    };
    let healing = Healing {
        environment: vec![end(2, "lost runner")],
        environment_count: 1,
        ..with_retry(retry)
    };
    assert_eq!(
        text(ItemState::Exhausted, healing.clone()),
        Some(
            "attempt 2 lost its runner; exhausted (diagnosis); next retry at 2027-01-01 14:20 \
             UTC, round 2 of 4, or at the next release or definitions change"
                .to_string()
        )
    );
    let mut summer = healing;
    summer.environment.clear();
    // 2025-07-01 12:00 UTC is 08:00 in summer time.
    summer.retry.as_mut().unwrap().next_at = Some(1_751_371_200);
    assert_eq!(
        item(ItemState::Exhausted, Some(summer)).retry_text(&Eastern, 3),
        Some(
            "exhausted (diagnosis); next retry at 2025-07-01 08:00 EDT, round 2 of 3, or at the \
             next release or definitions change"
                .to_string()
        )
    );
}

#[test]
fn an_open_round_names_its_release() {
    let retry = Retry {
        round_release: Some("0.43.0".to_string()),
        ..Retry::default()
    };
    assert_eq!(
        text(ItemState::Open, with_retry(retry.clone())),
        Some("runs on release 0.43.0 or newer".to_string())
    );
    assert_eq!(text(ItemState::Done, with_retry(retry)), None);
}

#[test]
fn a_retried_item_says_what_retried_it() {
    let release = Retry {
        retried: Some(Retried::Release {
            release: "0.43.0".to_string(),
            at: "2027-01-01T10:00:00Z".to_string(),
        }),
        ..Retry::default()
    };
    assert_eq!(
        text(ItemState::Claimed, with_retry(release.clone())),
        Some("retried after release 0.43.0".to_string())
    );
    assert_eq!(release.retried.unwrap().at(), "2027-01-01T10:00:00Z");
    let definitions = Retry {
        retried: Some(Retried::Definitions {
            tree: "9f8e7d6c5b4a".to_string(),
            at: "2027-01-01T10:00:00Z".to_string(),
        }),
        ..Retry::default()
    };
    assert_eq!(
        text(ItemState::Done, with_retry(definitions)),
        Some("retried after definitions 9f8e7d6".to_string())
    );
}

#[test]
fn the_delay_grows_by_the_factor_and_saturates() {
    let minutes: Vec<u64> = (0..5).map(|n| delay(30, 2, n)).collect();
    assert_eq!(minutes, vec![30, 60, 120, 240, 480]);
    assert_eq!(delay(30, 1, 0), 30);
    assert_eq!(delay(30, 1, 1000), 30);
    assert_eq!(delay(30, 0, 0), 30);
    assert_eq!(delay(30, 0, 3), 0);
    assert_eq!(delay(0, 5, 3), 0);
    assert_eq!(delay(30, 2, 64), u64::MAX);
    assert_eq!(delay(30, 2, u32::MAX), u64::MAX);
    assert_eq!(delay(u64::MAX, 2, 1), u64::MAX);
    assert_eq!(delay(u64::MAX, 0, u32::MAX), 0);
}

fn version(text: &str) -> ReleaseVersion {
    ReleaseVersion::parse(text).unwrap_or_else(|| panic!("{text} parses"))
}

#[test]
fn release_versions_order_by_precedence() {
    let ordered = [
        "0.9.9",
        "0.42.1",
        "0.43.0-alpha",
        "0.43.0-alpha.1",
        "0.43.0-alpha.beta",
        "0.43.0-beta.2",
        "0.43.0-beta.11",
        "0.43.0-rc.1",
        "0.43.0",
        "0.43.1",
        "1.0.0",
        "10.0.0",
    ];
    for pair in ordered.windows(2) {
        assert!(version(pair[0]) < version(pair[1]), "{pair:?}");
    }
    assert_eq!(version("v0.43.0"), version("0.43.0"));
    assert_eq!(version("0.43.0+linux"), version("0.43.0"));
    assert_eq!(version("0.43.0-rc.1").to_string(), "0.43.0-rc.1");
    assert!(version("0.43.0-rc.1").is_prerelease());
    assert!(!version("0.43.0").is_prerelease());
}

#[test]
fn an_unparsable_version_is_none() {
    for text in [
        "",
        "0.43",
        "0.43.0.1",
        "a.b.c",
        "01.2.3",
        "1.2.3-",
        "1.2.3-rc..1",
        "1.2.3-rc.01",
        "1.2.3+",
        "-1.2.3",
        "1.2.3-r$",
        "nightly",
    ] {
        assert_eq!(ReleaseVersion::parse(text), None, "{text}");
    }
}
