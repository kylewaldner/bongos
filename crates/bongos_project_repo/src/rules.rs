//! What a definition rule set is built from: the settings, and the facts of this machine a rule
//! may read (the open projects, the workflow layers, a workflow resolver). A set built twice from
//! one context holds the same rules.

use std::sync::Arc;

use bongos_workflow_model::LayerDirs;

use crate::{CheckSettings, DefinitionRuleSet, WorkflowResolver};

/// The projects open on this machine, read when a rule asks.
pub type OpenProjects = Arc<dyn Fn() -> Vec<OpenProject> + Send + Sync>;

/// One project open on this machine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OpenProject {
    pub id: String,
    pub title: String,
}

/// What the contributors of a rule set read. Two contexts are equal when their settings and
/// layers are, and each source they hold is the same one.
#[derive(Clone)]
pub struct RuleContext {
    settings: CheckSettings,
    open_projects: Option<OpenProjects>,
    workflow_layers: Option<LayerDirs>,
    workflow_resolver: Option<WorkflowResolver>,
}

impl RuleContext {
    pub fn new(settings: CheckSettings) -> Self {
        Self {
            settings,
            open_projects: None,
            workflow_layers: None,
            workflow_resolver: None,
        }
    }

    pub fn with_open_projects(mut self, open_projects: OpenProjects) -> Self {
        self.open_projects = Some(open_projects);
        self
    }

    pub fn with_workflow_layers(mut self, layers: LayerDirs) -> Self {
        self.workflow_layers = Some(layers);
        self
    }

    pub fn with_workflow_resolver(mut self, resolver: WorkflowResolver) -> Self {
        self.workflow_resolver = Some(resolver);
        self
    }

    pub fn settings(&self) -> &CheckSettings {
        &self.settings
    }

    pub fn open_projects(&self) -> Option<&OpenProjects> {
        self.open_projects.as_ref()
    }

    pub fn workflow_layers(&self) -> Option<&LayerDirs> {
        self.workflow_layers.as_ref()
    }

    pub fn workflow_resolver(&self) -> Option<&WorkflowResolver> {
        self.workflow_resolver.as_ref()
    }
}

/// A context with no keys and no machine facts.
impl Default for RuleContext {
    fn default() -> Self {
        Self::new(CheckSettings::empty())
    }
}

impl PartialEq for RuleContext {
    fn eq(&self, other: &Self) -> bool {
        fn same<T: ?Sized>(a: Option<&Arc<T>>, b: Option<&Arc<T>>) -> bool {
            match (a, b) {
                (None, None) => true,
                (Some(a), Some(b)) => Arc::ptr_eq(a, b),
                _ => false,
            }
        }
        self.settings == other.settings
            && self.workflow_layers == other.workflow_layers
            && same(self.open_projects.as_ref(), other.open_projects.as_ref())
            && same(
                self.workflow_resolver.as_ref(),
                other.workflow_resolver.as_ref(),
            )
    }
}

impl std::fmt::Debug for RuleContext {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RuleContext")
            .field("settings", &self.settings)
            .field("open_projects", &self.open_projects.is_some())
            .field("workflow_layers", &self.workflow_layers)
            .field("workflow_resolver", &self.workflow_resolver.is_some())
            .finish()
    }
}

/// A crate's part of a rule set: what it adds to a set under construction, read from the
/// context.
#[derive(Clone, Copy)]
pub struct Contributor {
    pub name: &'static str,
    pub contribute: fn(&mut DefinitionRuleSet, &RuleContext),
}
