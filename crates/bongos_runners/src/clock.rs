//! The chart's clock: a unix-millisecond base taken once, plus the time the executor says has
//! passed since. Tests give a fixed base and move the fake executor's clock.

use std::time::{Instant, SystemTime, UNIX_EPOCH};

use gpui::BackgroundExecutor;

/// Unix milliseconds now, by a base and the executor's clock.
#[derive(Clone)]
pub struct Clock {
    base_ms: i64,
    start: Instant,
    executor: BackgroundExecutor,
    /// The local time zone's offset from UTC in minutes; `None` asks the system at `now`.
    utc_offset_minutes: Option<i32>,
}

impl Clock {
    /// The production clock: its base is the system time read once, here.
    pub fn system(executor: BackgroundExecutor) -> Self {
        let base_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |since| {
                i64::try_from(since.as_millis()).unwrap_or(i64::MAX)
            });
        Self::with_base(base_ms, None, executor)
    }

    /// A clock whose time starts at `base_ms`, with a fixed time zone offset when given.
    pub fn with_base(
        base_ms: i64,
        utc_offset_minutes: Option<i32>,
        executor: BackgroundExecutor,
    ) -> Self {
        Self {
            base_ms,
            start: executor.now(),
            executor,
            utc_offset_minutes,
        }
    }

    /// Unix milliseconds now.
    pub fn now_ms(&self) -> i64 {
        let elapsed = self.executor.now().saturating_duration_since(self.start);
        self.base_ms
            .saturating_add(i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX))
    }

    /// The local time zone's offset from UTC at `at_ms`, in minutes.
    pub fn utc_offset_minutes(&self, at_ms: i64) -> i32 {
        if let Some(offset) = self.utc_offset_minutes {
            return offset;
        }
        use chrono::{Local, Offset as _, TimeZone as _};
        Local
            .timestamp_millis_opt(at_ms)
            .single()
            .map_or(0, |time| time.offset().fix().local_minus_utc() / 60)
    }
}
