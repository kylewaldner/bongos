//! Derives every cap of a project from one number, `caps.hosted_jobs`.
//!
//! The function is pure: it reads the settings and the project's kind names and returns the
//! numbers with where each came from. Nothing here reads a clock. Division rounds down and all
//! arithmetic saturates.
//!
//! Two modes. When the file writes `caps.hosted_jobs` (budget mode), every cap the file does not
//! write derives from it. Otherwise (legacy mode) every cap keeps today's default and only
//! `fan_room` derives, from `caps.account_jobs`. A written cap always wins.
//!
//! A kind's cap on the lanes left after the fan room: a fixed kind gets its count; a `min` kind
//! gets what the fixed kinds and the other minimums leave, never below its own minimum; a `rest`
//! kind gets what the fixed kinds and all minimums leave, which may be 0.

use crate::{Caps, HostedSettings, KindShare};

/// Where a derived number came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Source {
    /// The file wrote it.
    Written,
    /// Computed from `caps.hosted_jobs` or, for the fan room, from the account jobs.
    Derived,
    /// Today's default, kept in legacy mode.
    Default,
    /// Computed, then cut down from this number so the fixed kind shares fit.
    Clamped { from: u32 },
}

/// A number and its source.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Value {
    pub number: u32,
    pub source: Source,
}

/// Every cap of a project, with the kind caps.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Derived {
    pub account: Value,
    pub reserve: Value,
    pub total: Value,
    pub fan_out: Value,
    pub max_branches: Value,
    pub spread_limit: Value,
    pub fan_room: Value,
    /// Not derived: written or default.
    pub wait_minutes: Value,
    /// Each kind, its share form and its computed cap, in the order of the `kinds` argument.
    pub shares: Vec<(String, KindShare, u32)>,
    /// The jobs left for kinds once the fan room is kept: `total - fan_room`.
    pub lanes_room: u32,
    /// Written values that do not fit, kept as written.
    pub warnings: Vec<String>,
}

fn pick(settings: &HostedSettings, path: &str, written: u32, otherwise: Value) -> Value {
    if settings.written(path) {
        Value {
            number: written,
            source: Source::Written,
        }
    } else {
        otherwise
    }
}

/// Derives the caps of `settings` for a project with the hosted `kinds`.
pub fn derive(settings: &HostedSettings, kinds: &[String]) -> Derived {
    let caps = &settings.caps;
    let budget = settings.written("caps.hosted_jobs");
    let n = if budget {
        caps.hosted_jobs.unwrap_or(caps.account_jobs)
    } else {
        caps.account_jobs
    };
    let derived = |number: u32| {
        if budget {
            Value {
                number,
                source: Source::Derived,
            }
        } else {
            Value {
                number,
                source: Source::Default,
            }
        }
    };

    let account = pick(settings, "caps.account_jobs", caps.account_jobs, {
        if budget {
            derived(n)
        } else {
            Value {
                number: caps.account_jobs,
                source: Source::Default,
            }
        }
    });
    let reserve = pick(
        settings,
        "caps.reserve_jobs",
        caps.reserve_jobs,
        if budget {
            derived(n / 5)
        } else {
            derived(caps.reserve_jobs)
        },
    );
    let total = pick(
        settings,
        "caps.total",
        caps.total,
        if budget {
            derived(n.saturating_sub(reserve.number))
        } else {
            derived(caps.total)
        },
    );
    let fan_out = pick(
        settings,
        "caps.fan_out",
        caps.fan_out,
        if budget {
            derived((total.number / 2).max(1))
        } else {
            derived(caps.fan_out)
        },
    );
    let max_branches = pick(
        settings,
        "fan.max_branches",
        settings.fan.max_branches,
        if budget {
            derived(total.number)
        } else {
            derived(settings.fan.max_branches)
        },
    );
    let spread_limit = Value {
        number: fan_out.number.min(max_branches.number).min(total.number),
        source: Source::Derived,
    };
    let wait_minutes = pick(
        settings,
        "fan.wait_minutes",
        settings.fan.wait_minutes,
        Value {
            number: settings.fan.wait_minutes,
            source: Source::Default,
        },
    );

    // The share form of each kind: as written, else Rest in budget mode, else today's fixed 1.
    let form = |kind: &str| -> KindShare {
        match caps.shares.get(kind) {
            Some(share) => *share,
            None if budget => KindShare::Rest,
            None => KindShare::Fixed(
                caps.kinds
                    .get(kind)
                    .copied()
                    .unwrap_or(Caps::DEFAULT_KIND_CAP),
            ),
        }
    };
    let forms: Vec<(String, KindShare)> = kinds
        .iter()
        .map(|kind| (kind.clone(), form(kind)))
        .collect();
    // Written forms outside `kinds` still take room from the lanes.
    let mut fixed_sum = 0u32;
    let mut min_sum = 0u32;
    for share in caps.shares.values() {
        match share {
            KindShare::Fixed(count) => fixed_sum = fixed_sum.saturating_add(*count),
            KindShare::Min(count) => min_sum = min_sum.saturating_add(*count),
            KindShare::Rest => {}
        }
    }
    for (kind, share) in &forms {
        if caps.shares.contains_key(kind) {
            continue;
        }
        if let KindShare::Fixed(count) = share {
            fixed_sum = fixed_sum.saturating_add(*count);
        }
    }

    let mut warnings = Vec::new();

    // The fan room: at most a quarter of N and the fan-out, and at least 1 when two jobs fit.
    let mut wanted = (n / 4).min(fan_out.number);
    if total.number >= 2 {
        wanted = wanted.max(1);
    }
    let room_left = total.number.saturating_sub(fixed_sum);
    let fan_room = if settings.written("caps.fan_room") {
        Value {
            number: caps.fan_room.unwrap_or(wanted),
            source: Source::Written,
        }
    } else if wanted > room_left {
        warnings.push(format!(
            "fan room {wanted} is cut to {room_left}: kind shares of {fixed_sum} leave only that much of total {}",
            total.number
        ));
        Value {
            number: room_left,
            source: Source::Clamped { from: wanted },
        }
    } else {
        Value {
            number: wanted,
            source: if budget {
                Source::Derived
            } else {
                Source::Default
            },
        }
    };
    // In legacy mode the derived fan room is still derived, not a default.
    let fan_room = if matches!(fan_room.source, Source::Default) {
        Value {
            source: Source::Derived,
            ..fan_room
        }
    } else {
        fan_room
    };

    if fixed_sum
        .saturating_add(min_sum)
        .saturating_add(fan_room.number)
        > total.number
    {
        warnings.push(format!(
            "kind shares {} and fan room {} are above total {}; fans may wait on lanes",
            fixed_sum.saturating_add(min_sum),
            fan_room.number,
            total.number
        ));
    }

    let lanes_room = total.number.saturating_sub(fan_room.number);
    let shares = forms
        .into_iter()
        .map(|(kind, share)| {
            let cap = match share {
                KindShare::Fixed(count) => count,
                KindShare::Min(own) => lanes_room
                    .saturating_sub(fixed_sum)
                    .saturating_sub(min_sum.saturating_sub(own))
                    .max(own),
                KindShare::Rest => lanes_room.saturating_sub(fixed_sum).saturating_sub(min_sum),
            };
            (kind, share, cap)
        })
        .collect();

    Derived {
        account,
        reserve,
        total,
        fan_out,
        max_branches,
        spread_limit,
        fan_room,
        wait_minutes,
        shares,
        lanes_room,
        warnings,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn settings(text: &str) -> HostedSettings {
        HostedSettings::parse(&format!("schema = 1\n{text}")).expect("settings parse")
    }

    fn kinds(names: &[&str]) -> Vec<String> {
        names.iter().map(|name| name.to_string()).collect()
    }

    fn value(number: u32, source: Source) -> Value {
        Value { number, source }
    }

    #[test]
    fn budget_table_at_20_and_40() {
        let one = kinds(&["implement"]);
        let d = derive(&settings("[caps]\nhosted_jobs = 20\n"), &one);
        assert_eq!(d.account, value(20, Source::Derived));
        assert_eq!(d.reserve, value(4, Source::Derived));
        assert_eq!(d.total, value(16, Source::Derived));
        assert_eq!(d.fan_out, value(8, Source::Derived));
        assert_eq!(d.max_branches, value(16, Source::Derived));
        assert_eq!(d.spread_limit.number, 8);
        assert_eq!(d.fan_room, value(5, Source::Derived));
        assert_eq!(d.lanes_room, 11);
        assert_eq!(
            d.shares,
            vec![("implement".to_string(), KindShare::Rest, 11)]
        );
        assert_eq!(d.wait_minutes, value(30, Source::Default));
        assert!(d.warnings.is_empty());

        let d = derive(&settings("[caps]\nhosted_jobs = 40\n"), &one);
        assert_eq!(d.account.number, 40);
        assert_eq!(d.reserve.number, 8);
        assert_eq!(d.total.number, 32);
        assert_eq!(d.fan_out.number, 16);
        assert_eq!(d.max_branches.number, 32);
        assert_eq!(d.spread_limit.number, 16);
        assert_eq!(d.fan_room, value(10, Source::Derived));
        assert_eq!(
            d.shares,
            vec![("implement".to_string(), KindShare::Rest, 22)]
        );
    }

    #[test]
    fn legacy_mode_keeps_todays_defaults() {
        let d = derive(&settings(""), &kinds(&["implement"]));
        assert_eq!(d.account, value(20, Source::Default));
        assert_eq!(d.reserve, value(4, Source::Default));
        assert_eq!(d.total, value(16, Source::Default));
        assert_eq!(d.fan_out, value(8, Source::Default));
        assert_eq!(d.max_branches, value(16, Source::Default));
        assert_eq!(d.spread_limit.number, 8);
        assert_eq!(d.wait_minutes, value(30, Source::Default));
        assert_eq!(d.fan_room, value(5, Source::Derived));
        assert_eq!(
            d.shares,
            vec![("implement".to_string(), KindShare::Fixed(1), 1)]
        );
        assert!(d.warnings.is_empty());
    }

    #[test]
    fn a_project_writing_every_cap_keeps_them_and_clamps_fan_room() {
        let text = "[caps]\nhosted_jobs = 20\naccount_jobs = 24\nreserve_jobs = 2\ntotal = 12\nfan_out = 6\n[caps.kind]\nimplement = 8\nfinish = 2\n[fan]\nmax_branches = 10\nwait_minutes = 15\n";
        let d = derive(&settings(text), &kinds(&["implement", "finish"]));
        assert_eq!(d.account, value(24, Source::Written));
        assert_eq!(d.reserve, value(2, Source::Written));
        assert_eq!(d.total, value(12, Source::Written));
        assert_eq!(d.fan_out, value(6, Source::Written));
        assert_eq!(d.max_branches, value(10, Source::Written));
        assert_eq!(d.spread_limit.number, 6);
        assert_eq!(d.wait_minutes, value(15, Source::Written));
        assert_eq!(d.fan_room, value(2, Source::Clamped { from: 5 }));
        assert_eq!(d.lanes_room, 10);
        assert_eq!(
            d.shares,
            vec![
                ("implement".to_string(), KindShare::Fixed(8), 8),
                ("finish".to_string(), KindShare::Fixed(2), 2),
            ]
        );
        assert_eq!(d.warnings.len(), 1);
        assert!(d.warnings[0].contains("fan room 5 is cut to 2"));
    }

    #[test]
    fn a_partly_written_project_derives_the_rest() {
        let d = derive(
            &settings("[caps]\nhosted_jobs = 30\nreserve_jobs = 0\n"),
            &kinds(&["a"]),
        );
        assert_eq!(d.account, value(30, Source::Derived));
        assert_eq!(d.reserve, value(0, Source::Written));
        assert_eq!(d.total, value(30, Source::Derived));
        assert_eq!(d.fan_out, value(15, Source::Derived));
        assert_eq!(d.max_branches, value(30, Source::Derived));
        assert_eq!(d.fan_room, value(7, Source::Derived));
        assert_eq!(d.shares, vec![("a".to_string(), KindShare::Rest, 23)]);
    }

    #[test]
    fn minimums_and_rest_shares_compute_their_caps() {
        let text = "[caps]\nhosted_jobs = 20\n[caps.kind]\nfixed = 3\nlow = { min = 2 }\nhigh = { min = 1 }\nrest = \"rest\"\n";
        let d = derive(
            &settings(text),
            &kinds(&["fixed", "low", "high", "rest", "unwritten"]),
        );
        assert_eq!(d.lanes_room, 11);
        assert_eq!(
            d.shares,
            vec![
                ("fixed".to_string(), KindShare::Fixed(3), 3),
                ("low".to_string(), KindShare::Min(2), 7),
                ("high".to_string(), KindShare::Min(1), 6),
                ("rest".to_string(), KindShare::Rest, 5),
                ("unwritten".to_string(), KindShare::Rest, 5),
            ]
        );
        assert!(d.warnings.is_empty());
    }

    #[test]
    fn written_shares_above_total_warn_and_are_kept() {
        let text =
            "[caps]\nhosted_jobs = 20\nfan_room = 5\n[caps.kind]\na = 8\nb = 4\nc = \"rest\"\n";
        let d = derive(&settings(text), &kinds(&["a", "b", "c"]));
        assert_eq!(d.fan_room, value(5, Source::Written));
        assert_eq!(d.lanes_room, 11);
        assert_eq!(d.shares[0].2, 8);
        assert_eq!(d.shares[1].2, 4);
        assert_eq!(d.shares[2].2, 0);
        assert_eq!(
            d.warnings,
            vec!["kind shares 12 and fan room 5 are above total 16; fans may wait on lanes"]
        );
    }
}
