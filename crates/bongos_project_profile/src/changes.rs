//! What differs between the active project profile and this machine's install of it.
//!
//! A landed change never touches the machine: the installed things stay as the last install
//! made them. This module plans master's active profile against the install manifest and says
//! which actions differ ([`crate::install::drift`]), and how master's files differ from the
//! copy the person confirmed. It only reads: the store, the machine's paths and memory.

use std::sync::Arc;

use bongos_project_profile_model::Profile;
use bongos_project_profile_model::confirmation::{Comparison, Files, compare};
use bongos_project_profile_model::plan::{PlanLine, PlanMachine};

use crate::install::{drift, drift_text, plan_here};
use crate::install_view::{diff_text, plan_machine};
use crate::lane_source::ProfileLaneSource;
use crate::store::Store;

/// What [`Changes`] is made from, taken from memory on the main thread.
pub(crate) struct PlanInputs {
    store: Store,
    project: String,
    slug: String,
    name: String,
    commit: String,
    profile: Arc<Profile>,
    files: Arc<Files>,
    machine: PlanMachine,
}

impl PlanInputs {
    /// The active profile of `project` at master; `None` with no active profile or before
    /// master is read.
    pub(crate) fn of(source: &ProfileLaneSource, project: &str) -> Option<Self> {
        let (active, at) = source.master_values(project)?;
        let profile = at.profiles.get(&active.slug)?.clone();
        let files = at.folders.get(&active.slug).cloned().unwrap_or_default();
        let machine = plan_machine(source, project, &active.slug, &active.commit, &at, &profile);
        Some(Self {
            store: source.profiles().store().clone(),
            project: project.to_string(),
            slug: active.slug,
            name: active.name,
            commit: active.commit,
            profile,
            files,
            machine,
        })
    }

    /// Reads the store and looks at the machine's paths. Blocks: runs off the main thread.
    pub(crate) fn changes(self) -> Changes {
        let manifest = self
            .store
            .read_manifest(&self.project, &self.slug)
            .unwrap_or_else(|error| {
                log::warn!(
                    "project profile: the manifest of {} in {} cannot be read: {error:#}",
                    self.slug,
                    self.project
                );
                None
            });
        let confirmed = self
            .store
            .read_confirmation(&self.project, &self.slug)
            .unwrap_or_else(|error| {
                log::warn!(
                    "project profile: the confirmation of {} in {} cannot be read: {error:#}",
                    self.slug,
                    self.project
                );
                None
            });
        let comparison = compare(&self.files, confirmed.as_ref());
        let diff = match &comparison {
            Comparison::Differs { changed, .. } => {
                diff_text(&self.files, confirmed.as_ref(), changed)
            }
            Comparison::Never | Comparison::Same => String::new(),
        };
        let installed = manifest.is_some();
        let differing = match &manifest {
            Some(manifest) => {
                let plan = plan_here(&self.profile, &self.files, Some(manifest), self.machine);
                drift(&plan)
            }
            None => Vec::new(),
        };
        Changes {
            slug: self.slug,
            name: self.name,
            commit: self.commit,
            installed,
            differing,
            comparison,
            diff,
        }
    }
}

/// The differences between master's active project profile and this machine's install of it.
#[derive(Clone, Debug)]
pub struct Changes {
    pub slug: String,
    pub name: String,
    pub commit: String,
    /// Whether an install of the profile was recorded here.
    pub installed: bool,
    /// The actions whose end state the install did not record, as master now has them.
    pub differing: Vec<PlanLine>,
    pub comparison: Comparison,
    /// The unified diff of the files master changed since the person confirmed them.
    pub diff: String,
}

impl Changes {
    /// "changed since install: N actions differ"; `None` when nothing differs or nothing was
    /// installed.
    pub fn summary(&self) -> Option<String> {
        (!self.differing.is_empty()).then(|| drift_text(self.differing.len()))
    }

    /// The text of `project profile: show changes`: the differing actions, then the diff.
    pub fn text(&self) -> String {
        let short = self.commit.get(..12).unwrap_or(&self.commit);
        let mut out = format!(
            "Project profile {} ({}) at master {short}\n\n",
            self.name, self.slug
        );
        if !self.installed {
            out.push_str("Not installed here: nothing to compare with.\n");
            return out;
        }
        match self.summary() {
            Some(summary) => {
                out.push_str(&summary);
                out.push_str("\n\nActions that differ from what was installed:\n");
                for line in &self.differing {
                    out.push_str(&format!("  {}: {}\n", line.action_id, line.text));
                }
            }
            None => out.push_str("Every action matches what was installed.\n"),
        }
        if !self.diff.is_empty() {
            out.push_str("\nChanges to the files since you confirmed them:\n\n");
            out.push_str(&self.diff);
            if !self.diff.ends_with('\n') {
                out.push('\n');
            }
        }
        if self.summary().is_some() || !self.diff.is_empty() {
            out.push_str("\nRun project profile: install to review and apply them.\n");
        }
        out
    }
}
