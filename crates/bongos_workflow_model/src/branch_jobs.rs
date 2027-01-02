//! The branch jobs of a run's placed fan-outs, read from its log.

use crate::{Event, NodeKey};

/// Where one branch of a placed fan-out stands in a run's log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BranchStage {
    /// Placed in a hosted job.
    Placed,
    /// Its hosted job was lost and the driver gave it another round, which is not in the run's
    /// log; `round` is the round it runs in, `None` while it waits for the next one.
    Retrying { round: Option<u32> },
    /// Its job was lost (`lost`) or given back; it starts again here, as a first try.
    Returned { lost: bool, reason: String },
    /// The run runs it itself.
    InsideTheRun,
    /// Its result came back.
    Done,
    /// It finished with a failure; `label` is the failure's reason (`runner lost`,
    /// `job time limit reached`, ...).
    Failed { label: String },
}

/// One branch of a placed fan-out, as the Runs view lists it under its run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BranchJob {
    pub key: NodeKey,
    /// The placement request the branch was last placed under.
    pub request: String,
    pub index: u32,
    pub stage: BranchStage,
    /// The branch's job link, or its round's run link until the job is listed.
    pub link: Option<String>,
}

impl BranchJob {
    /// The state as the row says it.
    pub fn state_text(&self) -> String {
        match &self.stage {
            BranchStage::Placed => "running in a hosted job".to_string(),
            BranchStage::Retrying { round: None } => "lost, running again".to_string(),
            BranchStage::Retrying { round: Some(round) } => {
                format!("lost, running again (round {round})")
            }
            BranchStage::Returned { lost: true, reason } if !reason.is_empty() => {
                format!("lost, running again ({reason})")
            }
            BranchStage::Returned { lost: true, .. } => "lost, running again".to_string(),
            BranchStage::Returned {
                lost: false,
                reason,
            } if !reason.is_empty() => {
                format!("given back, running again ({reason})")
            }
            BranchStage::Returned { lost: false, .. } => "given back, running again".to_string(),
            BranchStage::InsideTheRun => "inside the run".to_string(),
            BranchStage::Done => "done".to_string(),
            BranchStage::Failed { label } => format!("failed ({label})"),
        }
    }

    /// The row: "branch  each  1  lost, running again (runner lost)  https://...".
    pub fn text(&self) -> String {
        let mut parts = vec![
            "branch".to_string(),
            self.key.node.clone(),
            self.index.to_string(),
            self.state_text(),
        ];
        parts.extend(self.link.clone());
        parts.join("  ")
    }
}

/// The branch jobs listed under a run, from its log: each key of a `FanPlaced`, in key order, with
/// what became of it (`FanReturned`, a later start in the run itself, its finish). `link_of`
/// gives a branch's job link from its request and key, from the progress the lane published.
pub fn branch_jobs(
    events: &[Event],
    link_of: &dyn Fn(&str, &NodeKey) -> Option<String>,
) -> Vec<BranchJob> {
    let mut jobs: std::collections::BTreeMap<NodeKey, (String, BranchStage)> =
        std::collections::BTreeMap::new();
    for event in events {
        match event {
            Event::FanPlaced { request, keys, .. } => {
                for key in keys {
                    jobs.insert(key.clone(), (request.clone(), BranchStage::Placed));
                }
            }
            Event::FanReturned { key, reason, lost } => {
                if let Some((_, stage)) = jobs.get_mut(key) {
                    *stage = BranchStage::Returned {
                        lost: *lost,
                        reason: reason.clone(),
                    };
                }
            }
            Event::NodeStarted { key, .. } => {
                if let Some((_, stage)) = jobs.get_mut(key)
                    && matches!(stage, BranchStage::Returned { .. })
                {
                    *stage = BranchStage::InsideTheRun;
                }
            }
            Event::NodeFinished { key, failure, .. } => {
                if let Some((_, stage)) = jobs.get_mut(key) {
                    *stage = match failure {
                        Some(failure) => BranchStage::Failed {
                            label: failure.reason.label().to_string(),
                        },
                        None => BranchStage::Done,
                    };
                }
            }
            _ => {}
        }
    }
    jobs.into_iter()
        .map(|(key, (request, stage))| BranchJob {
            index: key.branch.last().map_or(0, |(_, index)| *index),
            link: link_of(&request, &key),
            key,
            request,
            stage,
        })
        .collect()
}
