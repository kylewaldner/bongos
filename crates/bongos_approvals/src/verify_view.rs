//! What `project: verify approvals` shows and keeps: the text of the read-only buffer made from
//! an [`ApprovalAudit`], the last result per project in `<data dir>/approvals/last-verify/`, the
//! warning the landing view shows after a failing run, and the dump `project: dump approvals`
//! writes. Everything here is a function of its inputs (an audit, a data directory, a time); the
//! walk itself never writes, and the last result is the only file the verify command writes.

use std::fmt::Write as _;
use std::path::{Path, PathBuf};

use bongos_approvals_model::LandingState;
use bongos_project_repo::{ApprovalAudit, AuditedLanding};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::{Deserialize, Serialize};

use crate::{approvals_dir, write_atomically};

/// The heading of the landings from before approvals were recorded; they are not failures.
pub const PRE_FEATURE_HEADING: &str = "No verifiable approval (landed before approval integrity)";

/// The progress line while the walk runs.
pub fn progress_line(judged: usize, total: usize) -> String {
    format!("Verifying approvals: {judged} of {total} landings judged (cancel to stop)")
}

fn failing_of(audit: &ApprovalAudit) -> impl Iterator<Item = &AuditedLanding> {
    audit
        .landings
        .iter()
        .filter(|landing| matches!(landing.state, LandingState::Failing { .. }))
}

fn short(commit: &str) -> &str {
    &commit[..commit.len().min(8)]
}

fn failing_line(landing: &AuditedLanding) -> String {
    let LandingState::Failing { claimed, reason } = &landing.state else {
        return String::new();
    };
    let claimed = if claimed.is_empty() {
        "no approver named"
    } else {
        claimed
    };
    format!(
        "  {} ({}): claimed by {claimed}: {reason}",
        landing.change_id,
        short(&landing.commit)
    )
}

fn plain_line(landing: &AuditedLanding, note: &str) -> String {
    format!(
        "  {} ({}): {note}",
        landing.change_id,
        short(&landing.commit)
    )
}

/// The buffer's text: the summary, then (in this order) the failing entries with change, claimed
/// approver and reason, the weaker ones, and the pre-feature ones. When nothing fails and the
/// walk finished it says "All N approvals check out" (not for zero landings, whose summary says
/// "checked 0 approvals"). A cancelled walk ends with a note that the result is partial.
pub fn render(audit: &ApprovalAudit) -> String {
    render_with_caveat(audit, None)
}

/// [`render`] with the platform's `caveat` (see `bongos_approvals_model::caveat`). While it
/// holds the buffer starts with the caveat line, prints no all-clear line, and lists the passing
/// approvals under a separate heading made of the caveat, each noted with the caveat; every
/// count stays as the audit made it.
pub fn render_with_caveat(audit: &ApprovalAudit, caveat: Option<&str>) -> String {
    let mut text = match caveat {
        Some(caveat) => format!("{caveat}\n{}\n", audit.summary()),
        None => format!("{}\n", audit.summary()),
    };
    if caveat.is_none() && audit.failing == 0 && !audit.cancelled && audit.checked > 0 {
        let _ = writeln!(
            text,
            "\nAll {} approval{} check out",
            audit.checked,
            if audit.checked == 1 { "" } else { "s" }
        );
    }
    if audit.failing > 0 {
        let _ = writeln!(text, "\nFailing ({})", audit.failing);
        for landing in failing_of(audit) {
            let _ = writeln!(text, "{}", failing_line(landing));
        }
    }
    if audit.weaker > 0 {
        let _ = writeln!(text, "\nWeaker ({})", audit.weaker);
        for landing in &audit.landings {
            if let LandingState::Weaker { reason } = &landing.state {
                let _ = writeln!(text, "{}", plain_line(landing, reason));
            }
        }
    }
    if let Some(caveat) = caveat {
        let held_back = audit
            .landings
            .iter()
            .filter(|landing| landing.state == LandingState::Ok)
            .count();
        if held_back > 0 {
            let _ = writeln!(text, "\n{caveat} ({held_back})");
            for landing in &audit.landings {
                if landing.state == LandingState::Ok {
                    let _ = writeln!(text, "{}", plain_line(landing, caveat));
                }
            }
        }
    }
    if audit.unattended > 0 {
        let _ = writeln!(text, "\nUnattended approvals ({})", audit.unattended);
        for landing in &audit.landings {
            if landing.state == LandingState::Unattended {
                let _ = writeln!(
                    text,
                    "{}",
                    plain_line(landing, "approved by the unattended approvals setting")
                );
            }
        }
    }
    if audit.pre_feature > 0 {
        let _ = writeln!(text, "\n{PRE_FEATURE_HEADING} ({})", audit.pre_feature);
        for landing in &audit.landings {
            if landing.state == LandingState::PreFeature {
                let _ = writeln!(
                    text,
                    "{}",
                    plain_line(landing, "landed before approval integrity")
                );
            }
        }
    }
    if audit.cancelled {
        let _ = writeln!(
            text,
            "\nPartial result: the walk was cancelled after {} landing{}; the rest were not checked",
            audit.checked,
            if audit.checked == 1 { "" } else { "s" }
        );
    }
    text
}

/// The last verify of a project, as kept in its file.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LastVerify {
    pub verified_at: String,
    pub checked: usize,
    pub failing: usize,
    pub weaker: usize,
    pub pre_feature: usize,
    pub cancelled: bool,
}

/// The directory of the last results below the data directory.
pub fn last_verify_dir(data_dir: &Path) -> PathBuf {
    approvals_dir(data_dir).join("last-verify")
}

/// A project id as a file name: anything but letters, digits, `-` and `_` becomes `_`, then a
/// hash of the raw id follows so that distinct ids never share a file.
pub(crate) fn file_stem(project_id: &str) -> String {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in project_id.bytes() {
        hash ^= u64::from(byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    let sanitized: String = project_id
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    format!("{sanitized}-{hash:016x}")
}

/// The path of `project_id`'s last result.
pub fn last_verify_path(data_dir: &Path, project_id: &str) -> PathBuf {
    last_verify_dir(data_dir).join(format!("{}.toml", file_stem(project_id)))
}

/// Keeps `audit` as the project's last result, taken at `now`. A walk cancelled with no failure
/// proves nothing, so it leaves the earlier result (and any warning) as it was; returns whether a
/// file was written.
pub fn write_last_verify(
    data_dir: &Path,
    project_id: &str,
    audit: &ApprovalAudit,
    now: DateTime<Utc>,
) -> std::io::Result<bool> {
    if audit.cancelled && audit.failing == 0 {
        return Ok(false);
    }
    let last = LastVerify {
        verified_at: now.to_rfc3339_opts(SecondsFormat::Secs, true),
        checked: audit.checked,
        failing: audit.failing,
        weaker: audit.weaker,
        pre_feature: audit.pre_feature,
        cancelled: audit.cancelled,
    };
    let text = toml::to_string(&last).map_err(std::io::Error::other)?;
    write_atomically(&last_verify_path(data_dir, project_id), text.as_bytes())?;
    Ok(true)
}

/// The project's last result; `None` when there is none or it does not read.
pub fn read_last_verify(data_dir: &Path, project_id: &str) -> Option<LastVerify> {
    let text = std::fs::read_to_string(last_verify_path(data_dir, project_id)).ok()?;
    toml::from_str(&text).ok()
}

/// The landing view's warning line: present only when the last verify found failures.
pub fn landing_warning(data_dir: &Path, project_id: &str) -> Option<String> {
    let last = read_last_verify(data_dir, project_id)?;
    (last.failing > 0).then(|| {
        format!(
            "{} approval{} failed the last verify ({}): run project: verify approvals",
            last.failing,
            if last.failing == 1 { "" } else { "s" },
            last.verified_at
        )
    })
}

#[derive(Serialize)]
struct DumpEntry<'a> {
    change: &'a str,
    commit: &'a str,
    landed_at: String,
    state: &'static str,
    claimed: &'a str,
    reason: &'a str,
    approvers: usize,
}

#[derive(Serialize)]
struct Dump<'a> {
    dumped_at: String,
    summary: String,
    landing: Vec<DumpEntry<'a>>,
}

/// The dump of `audit` as TOML: its summary and one table per landing.
pub fn dump_text(audit: &ApprovalAudit, now: DateTime<Utc>) -> String {
    let landing = audit
        .landings
        .iter()
        .map(|landing| {
            let (state, claimed, reason) = match &landing.state {
                LandingState::Ok => ("ok", "", ""),
                LandingState::Weaker { reason } => ("weaker", "", reason.as_str()),
                LandingState::Automatic => ("automatic", "", ""),
                LandingState::Unattended => ("unattended", "", ""),
                LandingState::PreFeature => ("pre-feature", "", ""),
                LandingState::Failing { claimed, reason } => {
                    ("failing", claimed.as_str(), reason.as_str())
                }
            };
            DumpEntry {
                change: &landing.change_id,
                commit: &landing.commit,
                landed_at: landing.landed_at.to_rfc3339_opts(SecondsFormat::Secs, true),
                state,
                claimed,
                reason,
                approvers: landing.approvers.len(),
            }
        })
        .collect();
    let dump = Dump {
        dumped_at: now.to_rfc3339_opts(SecondsFormat::Secs, true),
        summary: audit.summary(),
        landing,
    };
    toml::to_string(&dump).unwrap_or_default()
}

/// Writes the dump of `audit` to `<data dir>/approvals/dumps/<project>-<time>.toml` and returns
/// its path.
pub fn write_dump(
    data_dir: &Path,
    project_id: &str,
    audit: &ApprovalAudit,
    now: DateTime<Utc>,
) -> std::io::Result<PathBuf> {
    let stamp = now.format("%Y%m%dT%H%M%SZ");
    let path = approvals_dir(data_dir)
        .join("dumps")
        .join(format!("{}-{stamp}.toml", file_stem(project_id)));
    write_atomically(&path, dump_text(audit, now).as_bytes())?;
    Ok(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone as _;

    fn at(minutes: i64) -> DateTime<Utc> {
        Utc.with_ymd_and_hms(2030, 1, 1, 0, 0, 0).unwrap() + chrono::Duration::minutes(minutes)
    }

    fn landing(id: &str, state: LandingState) -> AuditedLanding {
        AuditedLanding {
            change_id: id.to_string(),
            commit: format!("{id}0123456789"),
            landed_at: at(0),
            state,
            approvers: Vec::new(),
        }
    }

    fn audit(states: Vec<LandingState>) -> ApprovalAudit {
        let mut audit = ApprovalAudit::default();
        for (index, state) in states.into_iter().enumerate() {
            audit.checked += 1;
            match &state {
                LandingState::Ok | LandingState::Automatic => {}
                LandingState::Unattended => audit.unattended += 1,
                LandingState::Weaker { .. } => audit.weaker += 1,
                LandingState::PreFeature => audit.pre_feature += 1,
                LandingState::Failing { .. } => audit.failing += 1,
            }
            audit.landings.push(landing(&format!("c{index}"), state));
        }
        audit
    }

    fn failing() -> LandingState {
        LandingState::Failing {
            claimed: "ana".into(),
            reason: "evidence differs from the commit's record".into(),
        }
    }

    #[test]
    fn the_buffer_lists_failing_then_weaker_then_pre_feature() {
        let text = render(&audit(vec![
            LandingState::PreFeature,
            LandingState::Weaker {
                reason: "paired".into(),
            },
            failing(),
            LandingState::Ok,
        ]));
        let failing_at = text.find("Failing (1)").unwrap();
        let weaker_at = text.find("Weaker (1)").unwrap();
        let pre_at = text.find(&format!("{PRE_FEATURE_HEADING} (1)")).unwrap();
        assert!(text.starts_with("checked 4 approvals, 1 failing, 1 weaker, 1 pre-feature"));
        assert!(failing_at < weaker_at && weaker_at < pre_at);
        assert!(text.contains("c2 (c2012345): claimed by ana: evidence differs"));
        assert!(!text.contains("check out"));
    }

    const CAVEAT: &str = "weaker (unconfined agents can reach the key)";

    #[test]
    fn the_buffer_starts_with_the_caveat_and_never_says_verified_while_it_holds() {
        let audit = audit(vec![LandingState::Ok, LandingState::Ok]);
        let text = render_with_caveat(&audit, Some(CAVEAT));
        assert!(text.starts_with(CAVEAT));
        assert!(text.starts_with(&format!("{CAVEAT}\n{}\n", audit.summary())));
        assert!(text.contains(&format!("\n{CAVEAT} (2)")));
        assert!(text.contains(&format!("c0 (c0012345): {CAVEAT}")));
        assert!(!text.contains("Weaker ("));
        assert!(!text.contains("verified") && !text.contains("check out"));
        assert!(!render(&audit).contains("Weaker"));
        assert!(!render(&audit).contains(CAVEAT));
    }

    #[test]
    fn the_caveat_changes_no_count() {
        let audit = audit(vec![LandingState::Ok, LandingState::PreFeature, failing()]);
        let plain = render(&audit);
        let caveated = render_with_caveat(&audit, Some(CAVEAT));
        assert_eq!(
            caveated
                .strip_prefix(&format!("{CAVEAT}\n"))
                .unwrap()
                .lines()
                .next(),
            plain.lines().next()
        );
        assert!(
            caveated.contains("Failing (1)")
                && caveated.contains(&format!("{PRE_FEATURE_HEADING} (1)"))
        );
        assert_eq!((audit.checked, audit.weaker, audit.failing), (3, 0, 1));
    }

    #[test]
    fn the_all_clear_line_names_the_count_and_never_counts_a_failure() {
        assert!(
            render(&audit(vec![LandingState::Ok, LandingState::Ok]))
                .contains("All 2 approvals check out")
        );
        assert!(!render(&audit(vec![LandingState::Ok, failing()])).contains("check out"));
        let none = render(&ApprovalAudit::default());
        assert!(none.contains("checked 0 approvals") && !none.contains("check out"));
    }

    #[test]
    fn a_cancelled_walk_shows_a_partial_note_and_no_all_clear() {
        let mut partial = audit(vec![LandingState::Ok]);
        partial.cancelled = true;
        let text = render(&partial);
        assert!(text.contains("Partial result: the walk was cancelled after 1 landing"));
        assert!(!text.contains("check out"));
    }

    #[test]
    fn the_dump_file_holds_every_landing() {
        let dir = tempfile::tempdir().unwrap();
        let audit = audit(vec![LandingState::Ok, failing()]);
        let path = write_dump(dir.path(), "p/1", &audit, at(5)).unwrap();
        assert!(path.starts_with(approvals_dir(dir.path()).join("dumps")));
        let name = path.file_name().unwrap().to_str().unwrap();
        assert!(name.starts_with("p_1-") && name.ends_with("-20300101T000500Z.toml"));
        assert_ne!(file_stem("p/1"), file_stem("p_1"));
        assert_ne!(
            last_verify_path(dir.path(), "p/1"),
            last_verify_path(dir.path(), "p_1")
        );
        let value: toml::Table = toml::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        let landings = value["landing"].as_array().unwrap();
        assert_eq!(landings.len(), 2);
        assert_eq!(landings[1]["state"].as_str(), Some("failing"));
        assert_eq!(landings[1]["claimed"].as_str(), Some("ana"));
    }
}
