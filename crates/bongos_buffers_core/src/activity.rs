//! How a buffer's [`Activity`] shows as a status dot.

use bongos_buffers_model::Activity;
use ui::DotState;

/// The dot that shows `activity`, or `None` when it shows no dot.
pub fn dot(activity: Activity) -> Option<DotState> {
    match activity {
        Activity::Running => Some(DotState::InProgress),
        Activity::Waiting => Some(DotState::NeedsYou),
        Activity::Idle => Some(DotState::Done),
        Activity::Exited => Some(DotState::Ring),
        Activity::None => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dot_maps_each_activity() {
        assert_eq!(dot(Activity::Running), Some(DotState::InProgress));
        assert_eq!(dot(Activity::Waiting), Some(DotState::NeedsYou));
        assert_eq!(dot(Activity::Idle), Some(DotState::Done));
        assert_eq!(dot(Activity::Exited), Some(DotState::Ring));
        assert_eq!(dot(Activity::None), None);
    }
}
