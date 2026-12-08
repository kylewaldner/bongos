//! What a heal run did, read from its replayed state, and the verdict of its `check` node.
//!
//! The shipped `heal` workflow runs `triage`, then `fix`, `check` and one of the two review
//! nodes (`review`, or `review_raised` one tier up), and ends at `landable`, `proposal`,
//! `escalated` or `refused`. Both loops back into `fix` are bounded routes: when one is used up
//! the run ends `escalated` (or fails `loop bound reached`), which reads as "fix rounds used up"
//! when the check sent it back and "review rounds used up" when a review did.

use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use bongos_workflow_model::record::{EndState, FinishedNode};
use bongos_workflow_model::{FailureReason, RunState};

use crate::FileSet;
use crate::compat::DECLARATION_FILE;
use crate::glob::Globs;
use crate::protected::{ProtectedSection, violations};

pub const TRIAGE_NODE: &str = "triage";
pub const FIX_NODE: &str = "fix";
pub const CHECK_NODE: &str = "check";
/// The review node at the effective review tier.
pub const REVIEW_NODE: &str = "review";
/// The review node one tier up.
pub const RAISED_REVIEW_NODE: &str = "review_raised";
pub const REVIEW_NODES: [&str; 2] = [REVIEW_NODE, RAISED_REVIEW_NODE];

pub const LANDABLE_END: &str = "landable";
pub const PROPOSAL_END: &str = "proposal";
pub const ESCALATED_END: &str = "escalated";
pub const REFUSED_END: &str = "refused";

pub const FIX_ROUNDS_USED_UP: &str = "escalated: fix rounds used up";
pub const REVIEW_ROUNDS_USED_UP: &str = "escalated: review rounds used up";
pub const PERMISSION_DENIED: &str = "escalated: permission denied";
pub const REVIEW_BLOCKED: &str = "escalated: the review blocked the change";

/// Where policy files live, relative to the definitions folder.
pub const POLICY_PREFIX: &str = "policy/";

/// What the `heal-check` node says of the working copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CheckVerdict {
    /// Valid, nothing protected touched, and no test failed.
    Pass,
    /// A changed workflow does not validate or a test failed: back to `fix`.
    Fail,
    /// The change touches the protected section: a proposal, never a review.
    Protected,
}

impl CheckVerdict {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Pass => "pass",
            Self::Fail => "fail",
            Self::Protected => "protected",
        }
    }
}

/// The `heal-check` result.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CheckOutput {
    pub verdict: CheckVerdict,
    /// The healed workflow has no tests, or none of its cases gave a verdict.
    pub untested: bool,
    /// The review runs one tier up: untested, or the change touches the routing table, a policy
    /// file, the compatibility declaration or a declared shared-state path.
    pub raise_review: bool,
    pub problems: Vec<String>,
    pub refusals: Vec<String>,
}

fn yes_no(value: bool) -> &'static str {
    if value { "yes" } else { "no" }
}

impl CheckOutput {
    /// The node's result as the shipped definition declares it.
    pub fn to_result(&self) -> Value {
        json!({
            "verdict": self.verdict.as_str(),
            "untested": yes_no(self.untested),
            "review": if self.raise_review { "raised" } else { "standard" },
            "problems": self.problems,
            "refusals": self.refusals,
        })
    }

    /// Reads a result written by [`Self::to_result`].
    pub fn from_result(value: &Value) -> Option<Self> {
        let verdict = match value.get("verdict")?.as_str()? {
            "pass" => CheckVerdict::Pass,
            "fail" => CheckVerdict::Fail,
            "protected" => CheckVerdict::Protected,
            _ => return None,
        };
        Some(Self {
            verdict,
            untested: value.get("untested").and_then(Value::as_str) == Some("yes"),
            raise_review: value.get("review").and_then(Value::as_str) == Some("raised"),
            problems: strings(value.get("problems")),
            refusals: strings(value.get("refusals")),
        })
    }
}

fn strings(value: Option<&Value>) -> Vec<String> {
    value
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| item.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// How one test case of the healed workflow ended in test mode.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CaseVerdict {
    Passed,
    Failed,
    /// Skipped (a live case) or no verdict (a program node could not run in the sandbox).
    NoVerdict,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaseReport {
    pub name: String,
    pub verdict: CaseVerdict,
    pub why: String,
    /// The test-mode refusals the case recorded.
    pub refusals: Vec<String>,
}

/// The healed workflow's tests.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TestsReport {
    /// The workflow has no `tests/` folder.
    Untested,
    Cases(Vec<CaseReport>),
}

impl TestsReport {
    /// No case gave a verdict.
    pub fn untested(&self) -> bool {
        match self {
            Self::Untested => true,
            Self::Cases(cases) => cases
                .iter()
                .all(|case| case.verdict == CaseVerdict::NoVerdict),
        }
    }
}

/// What raises the review one tier besides being untested.
#[derive(Debug, Clone, Copy, Default)]
pub struct ReviewRaising<'a> {
    /// The routing table, relative to the definitions folder, when it is inside it.
    pub routing_table: Option<&'a str>,
    /// The shared-state globs of the compatibility declaration.
    pub shared: &'a [String],
}

/// Whether a change of `paths` (relative to the definitions folder) is reviewed one tier up.
pub fn raises_review(paths: &[&str], untested: bool, raising: ReviewRaising<'_>) -> bool {
    if untested {
        return true;
    }
    let shared = Globs::lossy(raising.shared);
    paths.iter().any(|path| {
        Some(*path) == raising.routing_table
            || path.starts_with(POLICY_PREFIX)
            || *path == DECLARATION_FILE
            || shared.is_match(path)
    })
}

/// What the `check` node decides from.
pub struct CheckInput<'a> {
    /// The definitions on master and in the working copy's commit.
    pub master: &'a FileSet,
    pub change: &'a FileSet,
    pub section: &'a ProtectedSection,
    /// The problems `workflow: validate` found in the changed workflows.
    pub validation: Vec<String>,
    /// The healed workflow's tests; `None` when they were not run.
    pub tests: Option<TestsReport>,
    pub raising: ReviewRaising<'a>,
}

/// The paths that differ between `master` and `change`.
pub fn changed_paths<'a>(master: &'a FileSet, change: &'a FileSet) -> Vec<&'a str> {
    let mut paths: Vec<&str> = master
        .paths()
        .chain(change.paths())
        .filter(|path| master.get(path) != change.get(path))
        .collect();
    paths.sort_unstable();
    paths.dedup();
    paths
}

/// The protected violations of the change, as the check reports them. Run before the tests: a
/// protected change is a proposal whatever its tests say.
pub fn protected_problems(input: &CheckInput<'_>) -> Vec<String> {
    violations(input.master, input.change, input.section)
        .into_iter()
        .map(|violation| match violation.key {
            Some(key) => format!(
                "touches the protected section: {}: {}: {key}",
                violation.rule, violation.path
            ),
            None => format!(
                "touches the protected section: {}: {}",
                violation.rule, violation.path
            ),
        })
        .collect()
}

/// The check's verdict: protected first, then validation, then the tests.
pub fn evaluate(input: CheckInput<'_>) -> CheckOutput {
    let protected = protected_problems(&input);
    let untested = input.tests.as_ref().is_some_and(TestsReport::untested);
    let paths = changed_paths(input.master, input.change);
    let raise_review = raises_review(&paths, untested, input.raising);
    let refusals: Vec<String> = match &input.tests {
        Some(TestsReport::Cases(cases)) => cases
            .iter()
            .flat_map(|case| case.refusals.iter().cloned())
            .collect(),
        _ => Vec::new(),
    };
    let (verdict, problems) = if !protected.is_empty() {
        (CheckVerdict::Protected, protected)
    } else if !input.validation.is_empty() {
        (CheckVerdict::Fail, input.validation)
    } else {
        let failed: Vec<String> = match &input.tests {
            Some(TestsReport::Cases(cases)) => cases
                .iter()
                .filter(|case| case.verdict == CaseVerdict::Failed)
                .map(|case| format!("test {} failed: {}", case.name, case.why))
                .collect(),
            _ => Vec::new(),
        };
        if failed.is_empty() {
            (CheckVerdict::Pass, Vec::new())
        } else {
            (CheckVerdict::Fail, failed)
        }
    };
    CheckOutput {
        verdict,
        untested,
        raise_review,
        problems,
        refusals,
    }
}

/// The last `fix` result.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct FixResult {
    pub summary: String,
    pub files: Vec<String>,
    /// The fix says the change is safe to run beside the old version.
    pub safe: bool,
    pub reason: String,
    pub proposal: bool,
    pub proposal_why: Option<String>,
    /// What the try learned so far, for a hand-off to a fresh healer; empty when it said nothing.
    pub notes_so_far: Option<String>,
}

impl FixResult {
    fn from_result(value: &Value) -> Self {
        let text = |field: &str| {
            value
                .get(field)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string()
        };
        Self {
            summary: text("summary"),
            files: strings(value.get("files")),
            safe: text("compatibility_safe") == "yes",
            reason: text("compatibility_reason"),
            proposal: text("proposal") == "yes",
            proposal_why: value
                .get("proposal_why")
                .and_then(Value::as_str)
                .map(str::to_string),
            notes_so_far: value
                .get("notes_so_far")
                .and_then(Value::as_str)
                .filter(|text| !text.trim().is_empty())
                .map(str::to_string),
        }
    }
}

/// The last review.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReviewResult {
    pub node: String,
    pub verdict: String,
    pub findings: Vec<String>,
    /// The session id the runner recorded for the review try.
    pub session: Option<String>,
}

/// Where the heal run ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HealEnding {
    /// Still running (or paused, or held).
    Running,
    /// The review said ship.
    Landable,
    /// The check found the protected section touched, or the fix asked for a proposal.
    Proposal { why: String },
    /// A bound was used up, the review blocked, a fix was denied, or the run failed.
    Escalated { why: String },
    /// Triage found no cause.
    Refused { why: String },
}

impl HealEnding {
    /// A recurring key's landable result becomes a proposal: a person decides (D15). Any other
    /// ending, and any ending of a key that did not recur, is unchanged.
    pub fn for_recurrence(self, recurring: bool) -> HealEnding {
        match self {
            HealEnding::Landable if recurring => HealEnding::Proposal {
                why: "proposal: the failure key recurred, a person decides".into(),
            },
            other => other,
        }
    }
}

/// What the coordinator reads of a heal run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HealRunReading {
    pub ending: HealEnding,
    pub fix: Option<FixResult>,
    /// The session id of every `fix` try, in order, without repeats.
    pub fix_sessions: Vec<String>,
    pub review: Option<ReviewResult>,
    pub check: Option<CheckOutput>,
    /// How many `fix` tries finished, and how many reviews.
    pub fix_rounds: u32,
    pub review_rounds: u32,
}

fn last<'a>(state: &'a RunState, nodes: &[&str]) -> Option<&'a FinishedNode> {
    state
        .finished
        .iter()
        .rev()
        .find(|finished| nodes.contains(&finished.key.node.as_str()) && finished.succeeded())
}

/// Reads the replayed state of a heal run.
pub fn read(state: &RunState) -> HealRunReading {
    let mut fix_sessions: Vec<String> = Vec::new();
    for finished in &state.finished {
        if finished.key.node == FIX_NODE
            && let Some(session) = &finished.session_id
            && !fix_sessions.contains(session)
        {
            fix_sessions.push(session.clone());
        }
    }
    let count = |nodes: &[&str]| {
        state
            .finished
            .iter()
            .filter(|finished| nodes.contains(&finished.key.node.as_str()) && finished.succeeded())
            .count() as u32
    };
    let fix = last(state, &[FIX_NODE])
        .and_then(|finished| finished.result.as_ref())
        .map(FixResult::from_result);
    let review = last(state, &REVIEW_NODES).map(review_of);
    let check = last(state, &[CHECK_NODE])
        .and_then(|finished| finished.result.as_ref())
        .and_then(CheckOutput::from_result);
    let ending = ending(state, fix.as_ref(), review.as_ref(), check.as_ref());
    HealRunReading {
        ending,
        fix,
        fix_sessions,
        review,
        check,
        fix_rounds: count(&[FIX_NODE]),
        review_rounds: count(&REVIEW_NODES),
    }
}

fn review_of(finished: &FinishedNode) -> ReviewResult {
    let result = finished.result.clone().unwrap_or(Value::Null);
    ReviewResult {
        node: finished.key.node.clone(),
        verdict: result
            .get("verdict")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string(),
        findings: strings(result.get("findings")),
        session: finished.session_id.clone(),
    }
}

/// Every `fix` result of the run, oldest first.
pub fn fix_results(state: &RunState) -> Vec<FixResult> {
    state
        .finished
        .iter()
        .filter(|finished| finished.key.node == FIX_NODE && finished.succeeded())
        .filter_map(|finished| finished.result.as_ref())
        .map(FixResult::from_result)
        .collect()
}

/// Every review of the run (either review node), oldest first.
pub fn review_results(state: &RunState) -> Vec<ReviewResult> {
    state
        .finished
        .iter()
        .filter(|finished| {
            REVIEW_NODES.contains(&finished.key.node.as_str()) && finished.succeeded()
        })
        .map(review_of)
        .collect()
}

fn bound_used_up(node: &str) -> String {
    if REVIEW_NODES.contains(&node) {
        REVIEW_ROUNDS_USED_UP.to_string()
    } else {
        FIX_ROUNDS_USED_UP.to_string()
    }
}

fn ending(
    state: &RunState,
    fix: Option<&FixResult>,
    review: Option<&ReviewResult>,
    check: Option<&CheckOutput>,
) -> HealEnding {
    if state.cancelled {
        return HealEnding::Escalated {
            why: "escalated: the heal run was cancelled".into(),
        };
    }
    let Some((end_state, failure)) = &state.ended else {
        return HealEnding::Running;
    };
    if *end_state == EndState::Succeeded {
        return HealEnding::Landable;
    }
    let Some(failure) = failure else {
        return HealEnding::Escalated {
            why: "escalated: the heal run failed".into(),
        };
    };
    let from = failure
        .node
        .as_ref()
        .map(|key| key.node.as_str())
        .unwrap_or_default();
    match failure.reason {
        FailureReason::FailureEndReached => {
            let end = failure.detail.split(':').next().unwrap_or_default().trim();
            match end {
                PROPOSAL_END if from == CHECK_NODE => HealEnding::Proposal {
                    why: match check {
                        Some(check) if !check.problems.is_empty() => {
                            format!("proposal: {}", check.problems.join("; "))
                        }
                        _ => "proposal: the change touches the protected section".into(),
                    },
                },
                PROPOSAL_END => HealEnding::Proposal {
                    why: match fix.and_then(|fix| fix.proposal_why.clone()) {
                        Some(why) if !why.trim().is_empty() => format!("proposal: {why}"),
                        _ => "proposal: the fix asked for a person".into(),
                    },
                },
                REFUSED_END => HealEnding::Refused {
                    why: "refused: triage stated no cause".into(),
                },
                _ if from == CHECK_NODE => HealEnding::Escalated {
                    why: FIX_ROUNDS_USED_UP.into(),
                },
                _ if REVIEW_NODES.contains(&from) => HealEnding::Escalated {
                    why: match review.map(|review| review.verdict.as_str()) {
                        Some("block") => REVIEW_BLOCKED.into(),
                        _ => REVIEW_ROUNDS_USED_UP.into(),
                    },
                },
                _ => HealEnding::Escalated {
                    why: format!("escalated: {}", failure.detail),
                },
            }
        }
        FailureReason::LoopBoundReached => HealEnding::Escalated {
            why: bound_used_up(from),
        },
        // The denial is quoted as the runner recorded it, never reworded.
        FailureReason::PermissionDenied => HealEnding::Escalated {
            why: format!("{PERMISSION_DENIED}: {}", failure.detail),
        },
        reason => HealEnding::Escalated {
            why: format!("escalated: {}: {}", reason.label(), failure.detail),
        },
    }
}
