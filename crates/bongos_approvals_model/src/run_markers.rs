//! The run markers the engine gives the processes of a job, and the refusal of a person's command
//! that carries one: a job is never the person.

/// The run markers the engine gives its processes: agent steps (`BONGOS_RUN_ID`,
/// `BONGOS_RUN_NODE`, `BONGOS_TASK_ID`), lane programs (`BONGOS_LANE`, `BONGOS_LANE_KIND`), hooks
/// (`BONGOS_HOOK`, `BONGOS_JOB_RUN`, `BONGOS_TASK`) and chats (`BONGOS_CHAT_ID`,
/// `BONGOS_CHAT_AGENT`).
pub const RUN_MARKERS: [&str; 10] = [
    "BONGOS_RUN_ID",
    "BONGOS_RUN_NODE",
    "BONGOS_TASK_ID",
    "BONGOS_LANE",
    "BONGOS_LANE_KIND",
    "BONGOS_HOOK",
    "BONGOS_JOB_RUN",
    "BONGOS_TASK",
    "BONGOS_CHAT_ID",
    "BONGOS_CHAT_AGENT",
];

/// The markers whose value names the run, in the order they are preferred.
const RUN_ID_MARKERS: [&str; 3] = ["BONGOS_RUN_ID", "BONGOS_JOB_RUN", "BONGOS_CHAT_ID"];

/// The run a process belongs to when `var` (its environment) carries any of [`RUN_MARKERS`]: the
/// first non-empty value of the markers that name a run, else of any marker, else the marker's
/// name. `None` outside a job.
pub fn job_run(var: &dyn Fn(&str) -> Option<String>) -> Option<String> {
    let marker = RUN_MARKERS.iter().find(|name| var(name).is_some())?;
    Some(
        RUN_ID_MARKERS
            .iter()
            .chain(RUN_MARKERS.iter())
            .filter_map(|name| var(name))
            .map(|value| value.trim().to_string())
            .find(|value| !value.is_empty())
            .unwrap_or_else(|| marker.to_string()),
    )
}

/// The refusal of a person's command inside the job `run`.
pub fn inside_job_text(run: &str) -> String {
    format!(
        "Refused: this command runs inside a bongos job (run {run}); a job is never the person."
    )
}
