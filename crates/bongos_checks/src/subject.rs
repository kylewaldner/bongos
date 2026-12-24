//! The subject id of a project run: the id the checks of a run that belongs to no task are
//! recorded under.

/// What a run's subject id starts with, before the run id.
pub const RUN_SUBJECT_PREFIX: &str = "run-";

/// The subject id of the run `run`.
pub fn run_subject(run: &str) -> String {
    format!("{RUN_SUBJECT_PREFIX}{run}")
}

/// The run id of a subject id made by [`run_subject`]; `None` for any other id.
pub fn run_of_subject(id: &str) -> Option<&str> {
    id.strip_prefix(RUN_SUBJECT_PREFIX)
        .filter(|run| !run.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_run_subject_round_trips() {
        assert_eq!(run_subject("abc"), "run-abc");
        assert_eq!(run_of_subject(&run_subject("abc")), Some("abc"));
    }

    #[test]
    fn an_id_without_the_prefix_or_the_run_is_refused() {
        assert_eq!(run_of_subject("task-1"), None);
        assert_eq!(run_of_subject("run-"), None);
        assert_eq!(run_of_subject(""), None);
    }
}
