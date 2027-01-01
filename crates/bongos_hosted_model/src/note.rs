//! What a hosted run leaves on the claim of the task it gave back: the run that holds a claim
//! ([`HostedRun`]) and the note a given-back task keeps for the next run ([`HostedNote`]).
//!
//! A hosted job that ends before its task is done (the provider's job time limit, a cancel, a
//! lost runner, a usage limit) gives the task back with a note: how many tries the task has had
//! on its current tree, and how the last one ended. [`after`] gives the next note from the last
//! one; [`reached`] says whether the task has had as many tries as it may.

use serde::{Deserialize, Serialize};

use crate::healing::Ending;

/// The variable that carries the id of the hosted run a job belongs to.
pub const RUN_ID_ENV: &str = "BONGOS_HOSTED_RUN_ID";
/// The variable that carries the attempt of that run (1 for the first, more for a re-run).
pub const RUN_ATTEMPT_ENV: &str = "BONGOS_HOSTED_RUN_ATTEMPT";
/// The variable that carries the address where a person sees that run.
pub const RUN_URL_ENV: &str = "BONGOS_HOSTED_RUN_URL";

/// The start of the name of a claim marker, `claimed-<run id>`, under `hosted/`: written in the
/// swap of a hosted run's task claim and kept after the claim is given back, so the dispatcher's
/// next pass knows the run claimed work even when it never saw the claim held. The pass deletes
/// it once its own record names the run.
pub const CLAIMED_PREFIX: &str = "claimed-";

/// The name, under `hosted/`, of the claim marker of the hosted run `run_id`.
pub fn claimed_name(run_id: &str) -> String {
    format!("{CLAIMED_PREFIX}{run_id}")
}

/// The hosted run that took a claim: its id, its attempt and where a person sees it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostedRun {
    pub run_id: String,
    pub attempt: u32,
    pub url: String,
}

impl HostedRun {
    /// The run named by the three variables, each read through `var`; `None` unless all three
    /// are set and not empty and the attempt is a number.
    pub fn from_vars(var: impl Fn(&str) -> Option<String>) -> Option<Self> {
        let read = |name: &str| var(name).filter(|value| !value.is_empty());
        Some(Self {
            run_id: read(RUN_ID_ENV)?,
            attempt: read(RUN_ATTEMPT_ENV)?.trim().parse().ok()?,
            url: read(RUN_URL_ENV)?,
        })
    }

    /// The run named by this process's environment, if any.
    pub fn from_env() -> Option<Self> {
        Self::from_vars(|name| std::env::var(name).ok())
    }
}

/// How a hosted run ended without finishing its task.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum EndClass {
    /// The provider stopped the job at its time limit.
    JobTimeLimit,
    /// The run was cancelled.
    Cancelled,
    /// The runner went away mid-job.
    RunnerLost,
    /// A usage limit stopped the work.
    UsageLimit,
    /// A fan-out found no free hosted job under its wait policy, and the run was given back.
    FanWaited,
    /// The workflow reached a `give_back` end: the task goes back to the queue, and the try does
    /// not count.
    GivenBack,
    /// The lane's agent is logged out (its agent token was refused or has expired): the task
    /// goes back uncounted, as for a usage limit with no reset time, but the end never adds to
    /// `usage_ends`, so it never halts the task.
    AgentLoggedOut,
}

/// The note a given-back task keeps on its claim for the next run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HostedNote {
    /// The tries that count since the tree last changed; 0 when none counted yet (every end
    /// since the change was a usage limit or the first cancel).
    pub attempts: u32,
    /// How the last run ended.
    pub class: EndClass,
    /// The tree the task was at when the last run ended.
    pub tree: String,
    /// The cancels since the tree last changed.
    pub cancels: u32,
    /// The queue item that holds the task while a heal works on it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub held_by: Option<String>,
    /// How the stop that this note belongs to was ended, once it was.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ending: Option<Ending>,
    /// The job-time-limit ends that made progress (the tree changed since the note before),
    /// kept across tree changes until an end of another kind; 0 when none.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub limit_ends: u32,
    /// The usage-limit ends with no reset time in a row on this task, kept across tree changes;
    /// 0 when none. A usage limit with a reset time and any counted end clear it.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub usage_ends: u32,
    /// The workflow give-backs in a row on this task, kept across tree changes; 0 when none.
    /// Any other end clears it.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub give_backs: u32,
}

fn is_zero(value: &u32) -> bool {
    *value == 0
}

/// How one run ended, as [`after`] reads it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RunEnd {
    pub class: EndClass,
    /// The task was given back because a usage limit was reached, or because a fan-out found
    /// no free hosted job ([`EndClass::FanWaited`]): the try does not count.
    pub usage_limit: bool,
    /// A cancel record existed for the run: the end is a cancel, whatever its class. The first
    /// cancel since the tree last changed does not count; later ones do.
    pub cancel_recorded: bool,
    /// Whether a usage limit ([`EndClass::UsageLimit`]) that ended the run named its reset time.
    pub reset: UsageReset,
}

/// Whether the usage limit that ended a run named when it resets, as [`after`] counts it in
/// `usage_ends`. Read only for an [`EndClass::UsageLimit`] end.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UsageReset {
    /// It named a reset time (or the end was no usage limit): `usage_ends` is cleared.
    #[default]
    Named,
    /// It named none: the end adds one to `usage_ends`.
    NotNamed,
    /// Whether it named one is not known (a later job gives back a dead run's claim): the end
    /// does not count, and `usage_ends` is kept.
    Unknown,
}

/// The note after a run that ended as `end` with the task at `tree`, given the note `prev` the
/// claim held. A changed tree (or no note before) starts the count again: attempts and cancels
/// from 0, so a counted end makes attempts 1. Then a usage-limit give-back leaves attempts and
/// cancels as they are; a cancel adds a cancel and counts only when it is not the first; any
/// other end counts.
///
/// A job-time-limit end that made progress (the tree differs from the one the earlier note
/// recorded) is not a try: it clears attempts and cancels and adds one to `limit_ends`, which
/// carries across tree changes until an end of another kind changes the tree.
pub fn after(prev: Option<&HostedNote>, end: RunEnd, tree: &str) -> HostedNote {
    let progressed = prev.is_some_and(|prev| prev.tree != tree);
    let (attempts, cancels) = match prev {
        Some(prev) if prev.tree == tree => (prev.attempts, prev.cancels),
        _ => (0, 0),
    };
    let carried_limit_ends = prev.map_or(0, |prev| prev.limit_ends);
    let limit_end = end.class == EndClass::JobTimeLimit
        && progressed
        && !end.usage_limit
        && !end.cancel_recorded;
    let (attempts, cancels, limit_ends) = if limit_end {
        (0, 0, carried_limit_ends.saturating_add(1))
    } else {
        let limit_ends = if progressed { 0 } else { carried_limit_ends };
        let (attempts, cancels) = if end.usage_limit || end.class == EndClass::GivenBack {
            (attempts, cancels)
        } else if end.cancel_recorded {
            let cancels = cancels.saturating_add(1);
            let counted = if cancels > 1 {
                attempts.saturating_add(1)
            } else {
                attempts
            };
            (counted, cancels)
        } else {
            (attempts.saturating_add(1), cancels)
        };
        (attempts, cancels, limit_ends)
    };
    let carried_usage_ends = prev.map_or(0, |prev| prev.usage_ends);
    let usage_ends = match (end.class, end.reset) {
        (EndClass::UsageLimit, UsageReset::NotNamed) => carried_usage_ends.saturating_add(1),
        (EndClass::UsageLimit, UsageReset::Unknown)
        | (EndClass::FanWaited | EndClass::GivenBack | EndClass::AgentLoggedOut, _) => {
            carried_usage_ends
        }
        _ => 0,
    };
    let give_backs = if end.class == EndClass::GivenBack {
        prev.map_or(0, |prev| prev.give_backs).saturating_add(1)
    } else {
        0
    };
    HostedNote {
        attempts,
        class: end.class,
        tree: tree.to_string(),
        cancels,
        held_by: None,
        ending: None,
        limit_ends,
        usage_ends,
        give_backs,
    }
}

/// Whether the task of `note` has had `max_attempts` tries or more, `max_limit_ends`
/// time-limit ends that made progress, or `max_attempts` usage-limit ends in a row with no
/// reset time, or `max_give_backs` workflow give-backs in a row.
pub fn reached(
    note: &HostedNote,
    max_attempts: u32,
    max_limit_ends: u32,
    max_give_backs: u32,
) -> bool {
    note.attempts >= max_attempts
        || note.limit_ends >= max_limit_ends
        || note.usage_ends >= max_attempts
        || note.give_backs >= max_give_backs
}

#[cfg(test)]
mod tests {
    use super::*;

    fn end(class: EndClass) -> RunEnd {
        RunEnd {
            class,
            usage_limit: false,
            cancel_recorded: false,
            reset: UsageReset::Named,
        }
    }

    fn no_reset_limit() -> RunEnd {
        RunEnd {
            reset: UsageReset::NotNamed,
            ..usage_limit()
        }
    }

    fn usage_limit() -> RunEnd {
        RunEnd {
            usage_limit: true,
            ..end(EndClass::UsageLimit)
        }
    }

    fn cancel() -> RunEnd {
        RunEnd {
            cancel_recorded: true,
            ..end(EndClass::Cancelled)
        }
    }

    // The note as it was serialized before `held_by` and `ending` existed.
    const OLD_JSON: &str = r#"{"attempts":2,"class":"runner-lost","tree":"tree-a","cancels":1}"#;

    #[test]
    fn an_old_note_parses_and_serializes_unchanged() {
        let note: HostedNote = serde_json::from_str(OLD_JSON).unwrap();
        assert_eq!((note.held_by.clone(), note.ending.clone()), (None, None));
        assert_eq!(serde_json::to_string(&note).unwrap(), OLD_JSON);
        let toml_text = "attempts = 2\nclass = \"runner-lost\"\ntree = \"tree-a\"\ncancels = 1\n";
        let note: HostedNote = toml::from_str(toml_text).unwrap();
        assert_eq!(note.ending, None);
        assert_eq!(toml::to_string(&note).unwrap(), toml_text);
    }

    #[test]
    fn a_note_with_the_new_fields_round_trips() {
        for ending in [
            Ending::Retried { attempt: 2 },
            Ending::Healing,
            Ending::FixQueued {
                item: "fixes#3".to_string(),
            },
        ] {
            let note = HostedNote {
                attempts: 1,
                class: EndClass::Cancelled,
                tree: "t".to_string(),
                cancels: 0,
                held_by: Some("fixes#3".to_string()),
                ending: Some(ending),
                limit_ends: 2,
                usage_ends: 1,
                give_backs: 2,
            };
            let json = serde_json::to_string(&note).unwrap();
            assert_eq!(serde_json::from_str::<HostedNote>(&json).unwrap(), note);
            let text = toml::to_string(&note).unwrap();
            assert_eq!(toml::from_str::<HostedNote>(&text).unwrap(), note);
        }
    }

    fn note_at(tree: &str) -> HostedNote {
        after(None, end(EndClass::RunnerLost), tree)
    }

    #[test]
    fn a_time_limit_end_that_made_progress_does_not_count_as_a_try() {
        let first = after(
            Some(&note_at("tree-a")),
            end(EndClass::JobTimeLimit),
            "tree-b",
        );
        assert_eq!((first.attempts, first.cancels, first.limit_ends), (0, 0, 1));
        let second = after(Some(&first), end(EndClass::JobTimeLimit), "tree-c");
        assert_eq!((second.attempts, second.limit_ends), (0, 2));
        assert!(!reached_with(&second, 3, 3));
    }

    fn reached_with(note: &HostedNote, max_attempts: u32, max_limit_ends: u32) -> bool {
        reached(note, max_attempts, max_limit_ends, 3)
    }

    #[test]
    fn time_limit_ends_without_progress_still_reach_the_stop() {
        let mut note = after(None, end(EndClass::JobTimeLimit), "tree-a");
        assert_eq!((note.attempts, note.limit_ends), (1, 0));
        for _ in 0..2 {
            note = after(Some(&note), end(EndClass::JobTimeLimit), "tree-a");
        }
        assert_eq!(note.attempts, 3);
        assert!(reached_with(&note, 3, 6));
    }

    #[test]
    fn the_limit_ends_bound_is_reached_at_max_limit_ends() {
        let mut note = note_at("tree-0");
        for step in 1..=3 {
            note = after(
                Some(&note),
                end(EndClass::JobTimeLimit),
                &format!("tree-{step}"),
            );
            assert_eq!(reached_with(&note, 3, 3), step == 3, "after end {step}");
        }
        assert_eq!((note.attempts, note.limit_ends), (0, 3));
    }

    #[test]
    fn other_ends_carry_limit_ends_on_one_tree_and_reset_them_on_a_new_tree() {
        let limited = after(
            Some(&note_at("tree-a")),
            end(EndClass::JobTimeLimit),
            "tree-b",
        );
        let lost = after(Some(&limited), end(EndClass::RunnerLost), "tree-b");
        assert_eq!((lost.attempts, lost.limit_ends), (1, 1));
        let moved = after(Some(&lost), end(EndClass::RunnerLost), "tree-c");
        assert_eq!((moved.attempts, moved.limit_ends), (1, 0));
    }

    #[test]
    fn a_note_without_limit_ends_round_trips_and_one_with_it_keeps_it() {
        let note: HostedNote = serde_json::from_str(OLD_JSON).unwrap();
        assert_eq!(note.limit_ends, 0);
        assert_eq!(serde_json::to_string(&note).unwrap(), OLD_JSON);
        let with = HostedNote {
            limit_ends: 4,
            ..note
        };
        let json = serde_json::to_string(&with).unwrap();
        assert!(json.contains("\"limit_ends\":4"), "{json}");
        assert_eq!(serde_json::from_str::<HostedNote>(&json).unwrap(), with);
    }

    #[test]
    fn three_usage_limit_ends_with_no_reset_time_reach_the_stop() {
        let mut note = after(None, no_reset_limit(), "tree-a");
        for step in 1..=3 {
            assert_eq!(reached(&note, 3, 6, 3), step == 3, "after end {step}");
            assert_eq!((note.attempts, note.usage_ends), (0, step));
            if step < 3 {
                note = after(Some(&note), no_reset_limit(), "tree-a");
            }
        }
    }

    #[test]
    fn a_fan_wait_keeps_attempts_and_usage_ends() {
        let first = after(None, end(EndClass::RunnerLost), "tree-a");
        let limited = after(Some(&first), no_reset_limit(), "tree-a");
        let fan = RunEnd {
            usage_limit: true,
            ..end(EndClass::FanWaited)
        };
        let waited = after(Some(&limited), fan, "tree-a");
        assert_eq!((waited.attempts, waited.usage_ends), (1, 1));
    }

    #[test]
    fn given_back_ends_are_not_tries_and_reach_max_give_backs() {
        let first = after(None, end(EndClass::RunnerLost), "tree-a");
        assert_eq!(first.give_backs, 0);
        let mut note = first;
        for step in 1..=3u32 {
            note = after(Some(&note), end(EndClass::GivenBack), "tree-a");
            assert_eq!((note.attempts, note.give_backs), (1, step));
            assert_eq!(reached(&note, 9, 9, 3), step == 3, "after give-back {step}");
        }
        let other = after(Some(&note), end(EndClass::RunnerLost), "tree-a");
        assert_eq!((other.attempts, other.give_backs), (2, 0));
        assert!(!reached(&other, 9, 9, 3));
    }

    #[test]
    fn logged_out_agent_ends_are_not_tries_and_never_reach() {
        let logged_out = RunEnd {
            usage_limit: true,
            ..end(EndClass::AgentLoggedOut)
        };
        let mut note = after(None, logged_out, "tree-a");
        for step in 1..=5u32 {
            note = after(Some(&note), logged_out, "tree-a");
            assert_eq!(
                (note.attempts, note.usage_ends, note.give_backs),
                (0, 0, 0),
                "after end {step}"
            );
            assert!(!reached(&note, 3, 6, 3), "after end {step}");
        }
    }

    #[test]
    fn a_usage_limit_with_a_reset_time_does_not_reach_and_resets_usage_ends() {
        let mut note = after(None, no_reset_limit(), "tree-a");
        note = after(Some(&note), no_reset_limit(), "tree-a");
        assert_eq!(note.usage_ends, 2);
        let reset = after(Some(&note), usage_limit(), "tree-a");
        assert_eq!(reset.usage_ends, 0);
        assert!(!reached(&reset, 3, 6, 3));
    }

    #[test]
    fn a_usage_limit_whose_reset_time_is_not_known_keeps_usage_ends_and_does_not_count() {
        let mut note = after(None, no_reset_limit(), "tree-a");
        note = after(Some(&note), no_reset_limit(), "tree-a");
        let unknown = RunEnd {
            reset: UsageReset::Unknown,
            ..usage_limit()
        };
        let kept = after(Some(&note), unknown, "tree-a");
        assert_eq!((kept.attempts, kept.usage_ends), (0, 2));
    }

    #[test]
    fn a_note_without_usage_ends_round_trips() {
        let note: HostedNote = serde_json::from_str(OLD_JSON).unwrap();
        assert_eq!(note.usage_ends, 0);
        assert_eq!(serde_json::to_string(&note).unwrap(), OLD_JSON);
    }

    #[test]
    fn three_ends_on_one_tree_reach_three_attempts() {
        let first = after(None, end(EndClass::JobTimeLimit), "tree-a");
        let second = after(Some(&first), end(EndClass::RunnerLost), "tree-a");
        let third = after(Some(&second), end(EndClass::JobTimeLimit), "tree-a");
        assert_eq!([first.attempts, second.attempts, third.attempts], [1, 2, 3]);
        assert_eq!(third.class, EndClass::JobTimeLimit);
        assert!(!reached(&second, 3, 6, 3));
        assert!(reached(&third, 3, 6, 3));
    }

    #[test]
    fn attempts_restart_when_the_tree_changed() {
        let first = after(None, end(EndClass::JobTimeLimit), "tree-a");
        let second = after(Some(&first), end(EndClass::JobTimeLimit), "tree-a");
        let cancelled = after(Some(&second), cancel(), "tree-a");
        assert_eq!((cancelled.attempts, cancelled.cancels), (2, 1));

        let moved = after(Some(&cancelled), end(EndClass::RunnerLost), "tree-b");
        assert_eq!(moved.attempts, 1);
        assert_eq!(moved.cancels, 0, "cancels restart with the tree");
        assert_eq!(moved.tree, "tree-b");
    }

    #[test]
    fn a_usage_limit_and_the_first_cancel_do_not_count_a_second_cancel_does() {
        let first = after(None, end(EndClass::JobTimeLimit), "tree-a");
        let limited = after(Some(&first), usage_limit(), "tree-a");
        assert_eq!((limited.attempts, limited.cancels), (1, 0));
        assert_eq!(limited.class, EndClass::UsageLimit);

        let first_cancel = after(Some(&limited), cancel(), "tree-a");
        assert_eq!((first_cancel.attempts, first_cancel.cancels), (1, 1));
        let second_cancel = after(Some(&first_cancel), cancel(), "tree-a");
        assert_eq!((second_cancel.attempts, second_cancel.cancels), (2, 2));

        // On a new tree, nothing that does not count makes an attempt.
        let fresh_limit = after(None, usage_limit(), "tree-a");
        assert_eq!(fresh_limit.attempts, 0);
        let fresh_cancel = after(Some(&second_cancel), cancel(), "tree-b");
        assert_eq!((fresh_cancel.attempts, fresh_cancel.cancels), (0, 1));
    }

    #[test]
    fn a_run_is_read_only_from_all_three_variables() {
        let vars = |set: &[(&str, &str)]| {
            let set: Vec<(String, String)> = set
                .iter()
                .map(|(name, value)| (name.to_string(), value.to_string()))
                .collect();
            move |name: &str| {
                set.iter()
                    .find(|(set_name, _)| set_name == name)
                    .map(|(_, value)| value.clone())
            }
        };
        let all = [
            (RUN_ID_ENV, "4242"),
            (RUN_ATTEMPT_ENV, "2"),
            (RUN_URL_ENV, "https://example.invalid/runs/4242"),
        ];
        assert_eq!(
            HostedRun::from_vars(vars(&all)),
            Some(HostedRun {
                run_id: "4242".to_string(),
                attempt: 2,
                url: "https://example.invalid/runs/4242".to_string(),
            })
        );
        assert_eq!(HostedRun::from_vars(vars(&all[..2])), None);
        assert_eq!(HostedRun::from_vars(vars(&all[1..])), None);
        let not_a_number = [all[0], (RUN_ATTEMPT_ENV, "two"), all[2]];
        assert_eq!(HostedRun::from_vars(vars(&not_a_number)), None);
    }
}
