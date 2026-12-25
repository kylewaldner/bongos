//! The width of a sized spread fan: the work to do, the budget and the configured range.

/// The slots a fan may use.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Budget {
    /// Free slots on the machines the fan may use; the width is clamped to the range.
    Free(u32),
    /// Slots of a local-only fan; used as they are when there is no work to size by.
    Local(u32),
}

/// The work a fan has: `count` items (unknown when `None`), `per_branch` items for each branch.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Work {
    pub count: Option<u64>,
    pub per_branch: u32,
}

/// The width of a fan between `min` and `max` (`max` is raised to `min` when below it).
///
/// With `work`, the branches the work needs, capped by the budget; without it, the free slots
/// clamped to the range, or the local slots unchanged. The same inputs give the same width.
pub fn fan_width(min: u32, max: u32, budget: Budget, work: Option<Work>) -> u32 {
    let max = max.max(min);
    let value = match budget {
        Budget::Free(value) | Budget::Local(value) => value,
    };
    match work {
        None => match budget {
            Budget::Free(free) => clamp_width(free, min, max),
            Budget::Local(local) => local,
        },
        Some(work) => {
            let need = work
                .count
                .unwrap_or(0)
                .div_ceil(u64::from(work.per_branch.max(1)));
            let need = u32::try_from(need).unwrap_or(u32::MAX);
            need.min(value).max(min).min(max)
        }
    }
}

// The same logic as `clamp_width` in `bongos_workflow`, which this crate cannot reach.
fn clamp_width(free: u32, min_width: u32, max_width: u32) -> u32 {
    free.max(min_width).min(max_width.max(min_width))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn work(count: Option<u64>, per_branch: u32) -> Option<Work> {
        Some(Work { count, per_branch })
    }

    #[test]
    fn fan_width_table() {
        let cases = [
            (
                "3 crates, budget 8",
                (1, 12, Budget::Free(8), work(Some(3), 1)),
                3,
            ),
            (
                "100 files, budget 6",
                (1, 12, Budget::Free(6), work(Some(100), 10)),
                6,
            ),
            (
                "budget 20, need 10",
                (1, 12, Budget::Free(20), work(Some(100), 10)),
                10,
            ),
            ("count 0", (2, 12, Budget::Free(8), work(Some(0), 10)), 2),
            ("missing count", (2, 12, Budget::Free(8), work(None, 10)), 2),
            (
                "min above max",
                (5, 3, Budget::Free(8), work(Some(100), 1)),
                5,
            ),
            ("min above max, no work", (5, 3, Budget::Free(8), None), 5),
            (
                "count saturates",
                (1, 12, Budget::Free(8), work(Some(u64::MAX), 1)),
                8,
            ),
            (
                "saturates under a big max",
                (1, u32::MAX, Budget::Free(u32::MAX), work(Some(u64::MAX), 1)),
                u32::MAX,
            ),
            (
                "per_branch 0 is 1",
                (1, 12, Budget::Free(8), work(Some(5), 0)),
                5,
            ),
            (
                "local with work",
                (1, 12, Budget::Local(4), work(Some(100), 1)),
                4,
            ),
            ("free, no work", (2, 6, Budget::Free(9), None), 6),
            (
                "local, no work, unclamped",
                (2, 6, Budget::Local(9), None),
                9,
            ),
        ];
        for (label, (min, max, budget, work), want) in cases {
            let got = fan_width(min, max, budget, work);
            assert_eq!(got, want, "{label}");
            assert_eq!(fan_width(min, max, budget, work), got, "{label} repeats");
        }
        for free in [0, 1, 5, 9, 40] {
            assert_eq!(
                fan_width(2, 6, Budget::Free(free), None),
                clamp_width(free, 2, 6)
            );
        }
    }
}
