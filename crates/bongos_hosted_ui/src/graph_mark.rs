//! The task graph's worked-on mark, read from the task ref's owner: a lane of this machine and a
//! lane of a hosted run both mark the task; a hosted holder says it is on "github".

use bongos_lanes::remote_claims::TaskClaim;

/// Where the lane that holds a task runs, as the mark says it.
pub const HOSTED_PLACE: &str = bongos_lanes::HOSTED_PLACE;

/// The mark of a held task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkedOn {
    pub lane: String,
    /// Whether the holder is a hosted lane.
    pub hosted: bool,
}

impl WorkedOn {
    /// The mark's words: "worked on by build-1" or "worked on by build-2 (github)".
    pub fn text(&self) -> String {
        if self.hosted {
            format!("worked on by {} ({HOSTED_PLACE})", self.lane)
        } else {
            format!("worked on by {}", self.lane)
        }
    }
}

/// The mark of the task whose ref holds `owner`; `None` for a task nobody holds.
pub fn worked_on(owner: Option<&TaskClaim>) -> Option<WorkedOn> {
    let owner = owner?;
    let lane = owner.lane.as_ref()?;
    Some(WorkedOn {
        lane: lane.to_string(),
        hosted: owner.run.is_some() || owner.runs_on.as_deref() == Some(HOSTED_PLACE),
    })
}

/// The held tasks the task-graph section of the Lanes view marks: each task's name and the owner
/// of its ref, set by whatever reads the task refs.
#[derive(Default, Clone)]
pub struct HeldTasks(pub Vec<(String, TaskClaim)>);

impl gpui::Global for HeldTasks {}

impl HeldTasks {
    /// Records `held` as the tasks to mark.
    pub fn set(held: Vec<(String, TaskClaim)>, cx: &mut gpui::App) {
        cx.set_global(Self(held));
    }
}

/// The lines of the marks of `held`: "task-7: worked on by build-2 (github)". A task nobody
/// holds has none.
pub fn mark_lines(held: &[(String, TaskClaim)]) -> Vec<String> {
    held.iter()
        .filter_map(|(task, owner)| Some(format!("{task}: {}", worked_on(Some(owner))?.text())))
        .collect()
}

/// The Lanes view section that marks the tasks worked on, local and hosted.
pub struct WorkedOnSection;

impl bongos_lanes_ui::LanesViewSection for WorkedOnSection {
    fn key_context(&self) -> &'static str {
        "WorkedOn"
    }

    fn title(&self) -> String {
        "Tasks worked on".to_string()
    }

    fn rows(&self, cx: &gpui::App) -> Vec<String> {
        cx.try_global::<HeldTasks>()
            .map(|held| mark_lines(&held.0))
            .unwrap_or_default()
    }

    fn shown(&self, cx: &gpui::App) -> bool {
        !self.rows(cx).is_empty()
    }
}

/// Registers the section in the Lanes view.
pub fn register_section(cx: &mut gpui::App) {
    bongos_lanes_ui::LanesViewSections::register(std::sync::Arc::new(WorkedOnSection), cx);
}
