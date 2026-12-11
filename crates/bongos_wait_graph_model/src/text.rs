//! The sentence a chain reads as, and the breakers a cycle offers. Both use item labels and link
//! kinds only, never an age or a time, so the same graph always gives the same text.

use std::collections::BTreeSet;

use crate::{Chain, ChainEnd, EdgeKind, ItemRef, Link};

impl Chain {
    /// The chain as one sentence: "Strip picker step 1 waits for area `editor`, held by Modal
    /// minibuffer, which waits for Strip picker step 1". The first link's label starts it, each
    /// later link follows as ", which ...", and the last link's edge names the end.
    pub fn text(&self) -> String {
        let Some(first) = self.links.first() else {
            return end_noun(&self.end).to_string();
        };
        let mut out = first.label.clone();
        for (at, link) in self.links.iter().enumerate() {
            out.push_str(if at == 0 { " " } else { ", which " });
            let last = at + 1 == self.links.len();
            if !last {
                out.push_str(&to_item(link, &self.links[at + 1].label));
            } else if self.more > 0 {
                out.push_str(&format!(
                    "waits through {} more links to {}",
                    self.more,
                    end_noun(&self.end)
                ));
            } else {
                out.push_str(&self.last_clause(link));
            }
        }
        out
    }

    /// The chain one link per line, each as the same wording [`Chain::text`] uses; a chain that
    /// goes on past its last link ends with a line saying how many links more.
    pub fn lines(&self) -> Vec<String> {
        let mut lines = Vec::new();
        for (at, link) in self.links.iter().enumerate() {
            let clause = match self.links.get(at + 1) {
                Some(next) => to_item(link, &next.label),
                None if self.more > 0 => "waits on the next link".to_string(),
                None => self.last_clause(link),
            };
            lines.push(format!("{} {clause}", link.label));
        }
        if self.more > 0 {
            lines.push(format!(
                "... {} more links to {}",
                self.more,
                end_noun(&self.end)
            ));
        }
        lines
    }

    fn last_clause(&self, link: &Link) -> String {
        let verb = match &self.end {
            ChainEnd::Nothing => return "has nothing recorded".to_string(),
            ChainEnd::Cycle { back_to } => {
                let label = self
                    .links
                    .iter()
                    .find(|other| &other.item == back_to)
                    .map_or_else(|| back_to.key(), |other| other.label.clone());
                return to_item(link, &label);
            }
            ChainEnd::Running => "waits for running work",
            ChainEnd::Timer => "waits for a timer",
            ChainEnd::Person => "needs you",
            ChainEnd::Never => "cannot arrive",
            ChainEnd::OtherProject => "waits on another project",
        };
        if link.why.is_empty() {
            format!("{verb} ({})", kind_word(link.kind))
        } else {
            format!("{verb} ({}: {})", kind_word(link.kind), link.why)
        }
    }
}

fn end_noun(end: &ChainEnd) -> &'static str {
    match end {
        ChainEnd::Running => "running work",
        ChainEnd::Timer => "a timer",
        ChainEnd::Person => "a person",
        ChainEnd::Cycle { .. } => "a cycle",
        ChainEnd::Never => "something that cannot arrive",
        ChainEnd::OtherProject => "another project",
        ChainEnd::Nothing => "nothing recorded",
    }
}

fn kind_word(kind: EdgeKind) -> &'static str {
    match kind {
        EdgeKind::Pool => "pool",
        EdgeKind::Holder => "holder",
        EdgeKind::Dependency => "dependency",
        EdgeKind::Area => "area",
        EdgeKind::Owner => "owner",
        EdgeKind::Gate => "gate",
        EdgeKind::Question => "question",
        EdgeKind::Stop => "stop",
        EdgeKind::Prerequisite => "prerequisite",
        EdgeKind::Claim => "claim",
        EdgeKind::Pin => "pin",
        EdgeKind::Capacity => "capacity",
        EdgeKind::Environment => "environment",
    }
}

/// How `link`'s item waits for the item labeled `next`.
pub(crate) fn to_item(link: &Link, next: &str) -> String {
    let why = link.why.as_str();
    match link.kind {
        EdgeKind::Area if why.is_empty() => format!("waits for an area held by {next}"),
        EdgeKind::Area => format!("waits for area `{why}`, held by {next}"),
        EdgeKind::Pool if why.is_empty() => format!("waits in a pool for {next}"),
        EdgeKind::Pool => format!("waits in pool `{why}` for {next}"),
        EdgeKind::Holder => format!("is a hold of {next}"),
        EdgeKind::Dependency => format!("waits for {next}"),
        EdgeKind::Owner => format!("waits for its owner {next}"),
        EdgeKind::Gate => format!("waits at a gate on {next}"),
        EdgeKind::Question => format!("waits for an answer from {next}"),
        EdgeKind::Stop => format!("is stopped by {next}"),
        EdgeKind::Prerequisite => format!("waits for prerequisite {next}"),
        EdgeKind::Claim => format!("is claimed by {next}"),
        EdgeKind::Pin => format!("is pinned to {next}"),
        EdgeKind::Capacity => format!("waits for capacity held by {next}"),
        EdgeKind::Environment => format!("waits for the environment of {next}"),
    }
}

/// The ways to break a cycle given as its `links` (each waits for the next, the last for the
/// first), by link kind. They are raised, never run: Area offers `task: drop` on the holder and an
/// `[[exempt]]` entry; Owner offers `lanes: adopt` on the holder `holder` names; Pool and Holder
/// offer `pool: release` on the hold and `workflow: cancel` on the holder's run (a link with no
/// pool path at either end, a run waiting into its request, offers none); Gate, Question and Stop
/// offer an answer. Dependency, Prerequisite, Claim, Pin, Capacity and Environment links offer
/// none. `label` names an item that may not be on the cycle (a hold's run). In link order, without
/// repeats.
///
/// `holder` gives, for an Owner link, the label of the halted or blocked job run its unit holds
/// (one on the cycle, or one waiting for a person or for never), or `None`: an Owner link whose
/// unit holds no such run (a unit waiting for its leaf, or for a run that is running) offers no
/// `lanes: adopt`, since adopt only takes a stopped or halted task.
pub(crate) fn breakers(
    links: &[Link],
    label: impl Fn(&ItemRef) -> String,
    holder: impl Fn(&Link) -> Option<String>,
) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for (at, link) in links.iter().enumerate() {
        let next = &links[(at + 1) % links.len()];
        let found = match link.kind {
            EdgeKind::Area => {
                let area = if link.why.is_empty() {
                    String::new()
                } else {
                    format!(" for area `{}`", link.why)
                };
                vec![
                    format!("`task: drop` on {}", next.label),
                    format!(
                        "an `[[exempt]]` entry{area} between {} and {}",
                        link.label, next.label
                    ),
                ]
            }
            // Only where the unit holds a halted or blocked run: see the doc comment above.
            EdgeKind::Owner => holder(link)
                .map(|run| {
                    format!(
                        "`lanes: adopt` on {run}: reruns the holder; its task stays in flight, so \
                         this row stays cannot arrive until it finishes"
                    )
                })
                .into_iter()
                .collect(),
            // A run waiting into its own request names no hold; the request's link to the hold
            // (or the hold's link to its run) offers the breakers.
            EdgeKind::Pool | EdgeKind::Holder => {
                match [link, next].into_iter().find_map(|end| match &end.item {
                    ItemRef::PoolPath { path, .. } => Some((end, path)),
                    _ => None,
                }) {
                    Some((hold, path)) => {
                        let run = match &next.item {
                            ItemRef::Run(_) => next.label.clone(),
                            _ => label(&ItemRef::Run(path.owner.0.clone())),
                        };
                        vec![
                            format!("`pool: release` on {}", hold.label),
                            format!("`workflow: cancel` on {run}"),
                        ]
                    }
                    None => Vec::new(),
                }
            }
            EdgeKind::Gate | EdgeKind::Question | EdgeKind::Stop => vec![format!(
                "the Waits tab's `a` or `bongos wait answer` for {}",
                link.label
            )],
            EdgeKind::Dependency
            | EdgeKind::Prerequisite
            | EdgeKind::Claim
            | EdgeKind::Pin
            | EdgeKind::Capacity
            | EdgeKind::Environment => Vec::new(),
        };
        for breaker in found {
            if seen.insert(breaker.clone()) {
                out.push(breaker);
            }
        }
    }
    out
}
