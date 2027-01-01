//! Process start times where the platform has no source for them.

/// Always `None`.
pub(super) fn start_time(_pid: u32) -> Option<u64> {
    None
}
