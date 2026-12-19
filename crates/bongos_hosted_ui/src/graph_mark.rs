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
