use std::collections::BTreeMap;

use crate::acted::{ActedBy, Actor};

const AT: u64 = 1_700_000_000;

fn vars(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
    let map: BTreeMap<String, String> = pairs
        .iter()
        .map(|(key, value)| (key.to_string(), value.to_string()))
        .collect();
    move |name| map.get(name).cloned()
}

fn acted(actor: Actor, reason: &str) -> ActedBy {
    ActedBy {
        actor,
        at: AT,
        reason: reason.to_string(),
    }
}

#[test]
fn acted_by_round_trips_through_toml_for_each_actor() {
    for actor in [
        Actor::Person {
            name: "kyle".to_string(),
        },
        Actor::Agent {
            name: "claude".to_string(),
        },
        Actor::Job {
            run: "run-7".to_string(),
        },
        Actor::CommandLine,
    ] {
        let value = acted(actor, "the build is fixed");
        let text = toml::to_string(&value).unwrap();
        assert!(text.contains("by = "), "{text}");
        assert!(text.contains("at = 1700000000"), "{text}");
        assert_eq!(toml::from_str::<ActedBy>(&text).unwrap(), value, "{text}");
    }
}

#[test]
fn an_empty_reason_reads_no_reason_given() {
    let value = acted(
        Actor::Person {
            name: "kyle".to_string(),
        },
        "",
    );
    assert_eq!(
        value.line(),
        "by kyle at 2023-11-14 22:13 UTC (no reason given)"
    );
    let value = acted(Actor::CommandLine, "done");
    assert_eq!(
        value.line(),
        "by the command line at 2023-11-14 22:13 UTC (done)"
    );
}

#[test]
fn from_vars_gives_job_agent_and_command_line() {
    assert_eq!(
        Actor::from_vars(&vars(&[("BONGOS_RUN_ID", "run-9")])),
        Actor::Job {
            run: "run-9".to_string()
        }
    );
    assert_eq!(
        Actor::from_vars(&vars(&[
            ("BONGOS_CHAT_ID", "chat-1"),
            ("BONGOS_CHAT_AGENT", "claude")
        ])),
        Actor::Agent {
            name: "claude".to_string()
        }
    );
    assert_eq!(Actor::from_vars(&vars(&[])), Actor::CommandLine);
}
