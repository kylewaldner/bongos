//! The bounds of healing, as a pure decision: may another heal start for a job, given what the
//! job's rows say.

use std::fmt;

use crate::heal::Streak;

/// What a job's rows say, read before a heal for it starts.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct JobRows {
    /// Heals the job counted so far (`count/<job>`).
    pub count: u32,
    pub streak: Option<Streak>,
    /// Healing for the job ended (`ended/<job>`).
    pub ended: bool,
}

/// The bounds that decide it: `max_per_job` and `same_key_limit` of the workflow's effective
/// `[heal]`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    pub max_per_job: u32,
    pub same_key_limit: u32,
}

/// Why a heal may not start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Reason {
    /// The job's heal count reached `max_per_job`.
    MaxPerJob { job: String, count: u32, max: u32 },
    /// The same key came back after fixes `same_key_limit` times in a row.
    SameKey {
        job: String,
        key: String,
        limit: u32,
    },
    /// Healing for the job already ended.
    JobEnded,
}

impl fmt::Display for Reason {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Reason::MaxPerJob { job, count, max } => {
                write!(formatter, "job {job} already had {count} of {max} heals")
            }
            Reason::SameKey { job, key, limit } => write!(
                formatter,
                "in job {job} the failure {key} came back after a fix, {limit} times in a row"
            ),
            Reason::JobEnded => formatter.write_str("healing for the job already ended"),
        }
    }
}

/// The answer of [`admit`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Admission {
    Admit,
    Refuse(Reason),
}

/// Whether a heal of `job` for `key` may start. Refused when healing for the job ended, when
/// the job's count reached `max_per_job`, or when `key` is the streak's key and a fix landed for
/// it between each two of its `same_key_limit` occurrences in a row. The streak's `count` is the
/// fixes landed for its key, so the occurrence about to start is number `count + 1`: with a limit
/// of 2 the first failure with the key after its fix is refused, with 3 the second.
pub fn admit(job: &str, key: &str, rows: &JobRows, limits: &Limits) -> Admission {
    if rows.ended {
        return Admission::Refuse(Reason::JobEnded);
    }
    if rows.count >= limits.max_per_job {
        return Admission::Refuse(Reason::MaxPerJob {
            job: job.to_string(),
            count: rows.count,
            max: limits.max_per_job,
        });
    }
    if let Some(streak) = &rows.streak
        && streak.key == key
        && streak.count > 0
        && streak.count + 1 >= limits.same_key_limit
    {
        return Admission::Refuse(Reason::SameKey {
            job: job.to_string(),
            key: key.to_string(),
            limit: limits.same_key_limit,
        });
    }
    Admission::Admit
}
