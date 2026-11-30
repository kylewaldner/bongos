//! A time zone for tests with daylight saving, because the workspace has no `chrono-tz`: US
//! Eastern for 2025 only. Clocks go from 02:00 to 03:00 on 2025-03-09 and from 02:00 back to 01:00
//! on 2025-11-02.

use std::fmt;

use chrono::{DateTime, FixedOffset, LocalResult, NaiveDate, NaiveDateTime, Offset, TimeZone};

const STANDARD: i32 = -5 * 3600;
const SUMMER: i32 = -4 * 3600;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Eastern;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct EasternOffset {
    summer: bool,
}

impl EasternOffset {
    fn seconds(self) -> i32 {
        if self.summer { SUMMER } else { STANDARD }
    }
}

impl fmt::Display for EasternOffset {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(if self.summer { "EDT" } else { "EST" })
    }
}

impl Offset for EasternOffset {
    fn fix(&self) -> FixedOffset {
        FixedOffset::east_opt(self.seconds()).unwrap()
    }
}

fn utc(year: i32, month: u32, day: u32, hour: u32) -> NaiveDateTime {
    NaiveDate::from_ymd_opt(year, month, day)
        .unwrap()
        .and_hms_opt(hour, 0, 0)
        .unwrap()
}

fn offset_at_utc(utc_time: &NaiveDateTime) -> EasternOffset {
    EasternOffset {
        summer: *utc_time >= utc(2025, 3, 9, 7) && *utc_time < utc(2025, 11, 2, 6),
    }
}

impl TimeZone for Eastern {
    type Offset = EasternOffset;

    fn from_offset(_: &EasternOffset) -> Self {
        Eastern
    }

    fn offset_from_local_date(&self, local: &NaiveDate) -> LocalResult<EasternOffset> {
        self.offset_from_local_datetime(&local.and_hms_opt(12, 0, 0).unwrap())
    }

    fn offset_from_local_datetime(&self, local: &NaiveDateTime) -> LocalResult<EasternOffset> {
        let valid = |summer: bool| {
            let offset = EasternOffset { summer };
            let as_utc = *local - chrono::Duration::seconds(i64::from(offset.seconds()));
            (offset_at_utc(&as_utc) == offset).then_some(offset)
        };
        // Summer time is the earlier instant of a repeated local time.
        match (valid(true), valid(false)) {
            (Some(summer), Some(standard)) => LocalResult::Ambiguous(summer, standard),
            (Some(only), None) | (None, Some(only)) => LocalResult::Single(only),
            (None, None) => LocalResult::None,
        }
    }

    fn offset_from_utc_date(&self, utc: &NaiveDate) -> EasternOffset {
        offset_at_utc(&utc.and_hms_opt(12, 0, 0).unwrap())
    }

    fn offset_from_utc_datetime(&self, utc: &NaiveDateTime) -> EasternOffset {
        offset_at_utc(utc)
    }
}

/// A local time on a date in 2025 (the first occurrence when it repeats).
pub fn at(month: u32, day: u32, hour: u32, minute: u32) -> DateTime<Eastern> {
    let local = NaiveDate::from_ymd_opt(2025, month, day)
        .unwrap()
        .and_hms_opt(hour, minute, 0)
        .unwrap();
    Eastern.from_local_datetime(&local).earliest().unwrap()
}
