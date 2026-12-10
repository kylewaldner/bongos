//! Tests of the tool-call policy events (`PolicyTally`, `PolicyConsented`): their serialized form
//! and their replay into `RunState`. The names are synthetic.

use crate::record::{Event, NodeKey, PolicyCounts, parse_log, replay};

fn tally(key: &NodeKey, refused: u32, counted: u32, stopped: u32, asked: &[&str]) -> Event {
    Event::PolicyTally {
        key: key.clone(),
        refused,
        counted,
        stopped,
        asked: asked.iter().map(|rule| rule.to_string()).collect(),
    }
}

#[test]
fn policy_tallies_read_back_and_replay_summed_per_key() {
    let work = NodeKey::new("work", 1);
    let review = NodeKey::new("review", 1);
    let events = vec![
        Event::Created,
        tally(&work, 2, 1, 0, &["ask-deploy"]),
        tally(&review, 0, 3, 0, &[]),
        tally(&work, 1, 0, 1, &[]),
    ];
    let text: String = events
        .iter()
        .map(|event| format!("{}\n", serde_json::to_string(event).unwrap()))
        .collect();
    assert!(
        text.lines()
            .nth(1)
            .unwrap()
            .starts_with(r#"{"event":"PolicyTally","key":"#),
        "{text}"
    );
    // An empty `asked` is left out of the line.
    assert!(!text.lines().nth(2).unwrap().contains("asked"), "{text}");
    let parsed = parse_log(text.as_bytes()).unwrap().events;
    assert_eq!(parsed, events);
    let state = replay(&parsed);
    assert_eq!(
        state.policy_tallies[&work],
        PolicyCounts {
            refused: 3,
            counted: 1,
            stopped: 1,
            tries: 2,
        }
    );
    assert_eq!(state.policy_tallies[&review].counted, 3);
    // The asked rules are the last tally's: the later try of `work` asked nothing.
    assert!(state.policy_asked[&work].is_empty());
    assert_eq!(replay(&parsed), state);
}

#[test]
fn a_policy_consent_is_run_state_and_replays() {
    let work = NodeKey::new("work", 1);
    let events = vec![
        Event::Created,
        tally(&work, 1, 0, 0, &["ask-deploy"]),
        Event::PolicyConsented {
            key: work.clone(),
            rule: "ask-deploy".to_string(),
            by: "kyle".to_string(),
        },
    ];
    let text: String = events
        .iter()
        .map(|event| format!("{}\n", serde_json::to_string(event).unwrap()))
        .collect();
    let parsed = parse_log(text.as_bytes()).unwrap().events;
    assert_eq!(parsed, events);
    let state = replay(&parsed);
    assert_eq!(
        state.policy_consents.iter().cloned().collect::<Vec<_>>(),
        vec!["ask-deploy".to_string()]
    );
    assert_eq!(state.policy_asked[&work], vec!["ask-deploy".to_string()]);
    // Another run's log holds no consent: nothing carries across runs.
    assert!(replay(&[Event::Created]).policy_consents.is_empty());
}
