//! The platform statement: what a person's approval promises on this machine, given whether jobs
//! are confined here.

/// The platform the statement is made for.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Platform {
    Linux,
    MacOs,
    Other,
}

const CONFINED: &str = "A person's approval is signed with a key in your keyring. Confined jobs cannot write the run-state database, the master repository or the approval keys, and cannot reach the engine host or the keyring.";
const BEST_EFFORT: &str =
    "Confinement is best effort here, so approvals are only as strong as it is.";
const NOT_CONFINED: &str = "Jobs are not confined here, so a job could forge an approval's record; forged records still show as unverified, but a job could read the approval key.";
const AGENT_STEPS_NOT_CONFINED: &str = "Agent steps are not confined (confinement.agent_steps is off): an agent step, like an agent in a chat, can reach the keyring.";

/// The lines of the platform statement, in the order they are shown.
pub fn promise(platform: Platform, sandbox: bool, agent_steps_confined: bool) -> Vec<&'static str> {
    let mut lines = Vec::new();
    match (platform, sandbox) {
        (Platform::Linux, true) => lines.push(CONFINED),
        (Platform::MacOs, true) => {
            lines.push(CONFINED);
            lines.push(BEST_EFFORT);
        }
        _ => lines.push(NOT_CONFINED),
    }
    if !agent_steps_confined {
        lines.push(AGENT_STEPS_NOT_CONFINED);
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linux_with_sandbox_states_the_keyring_and_confinement_promise() {
        assert_eq!(promise(Platform::Linux, true, true), vec![CONFINED]);
        assert!(CONFINED.starts_with("A person's approval is signed with a key in your keyring."));
    }

    #[test]
    fn macos_with_sandbox_adds_the_best_effort_sentence() {
        assert_eq!(
            promise(Platform::MacOs, true, true),
            vec![
                CONFINED,
                "Confinement is best effort here, so approvals are only as strong as it is."
            ]
        );
    }

    #[test]
    fn without_a_sandbox_the_statement_says_jobs_are_not_confined() {
        let expected = vec![NOT_CONFINED];
        assert_eq!(promise(Platform::Linux, false, true), expected);
        assert_eq!(promise(Platform::MacOs, false, true), expected);
        assert_eq!(promise(Platform::Other, true, true), expected);
    }

    #[test]
    fn the_agent_steps_line_appears_only_when_agent_steps_are_not_confined() {
        assert_eq!(
            promise(Platform::Linux, true, false),
            vec![CONFINED, AGENT_STEPS_NOT_CONFINED]
        );
        assert!(!promise(Platform::Linux, true, true).contains(&AGENT_STEPS_NOT_CONFINED));
        assert_eq!(
            promise(Platform::Linux, false, false).last(),
            Some(&AGENT_STEPS_NOT_CONFINED)
        );
    }
}
