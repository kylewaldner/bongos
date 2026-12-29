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

/// The contributor that stands for every rule registered through the registration functions
/// (`DefinitionFolders`, `CheckKinds`, `LandingChecks`): those rules are added where it stands.
pub const LEGACY_CONTRIBUTOR: &str = "legacy-registrations";

/// The rules installed in the app: the contributors in the order they were installed, the facts
/// they read, the settings the set was last built with, and that set. A build runs every
/// contributor into a fresh set, which then replaces the installed one in one assignment, so a
/// reader never sees a partly built set; a reader holding the old set keeps it whole.
#[derive(Clone)]
pub struct InstalledRules {
    contributors: Vec<Contributor>,
    open_projects: Option<OpenProjects>,
    workflow_layers: Option<LayerDirs>,
    settings: CheckSettings,
    /// What the registration functions registered, added at [`LEGACY_CONTRIBUTOR`]'s place.
    legacy: DefinitionRuleSet,
    set: Arc<DefinitionRuleSet>,
}

impl gpui::Global for InstalledRules {}

/// No contributors, built with the shipped settings.
impl Default for InstalledRules {
    fn default() -> Self {
        Self::new(CheckSettings::shipped())
    }
}

impl InstalledRules {
    /// No contributors and no facts, with `settings`.
    pub fn new(settings: CheckSettings) -> Self {
        let mut rules = Self {
            contributors: Vec::new(),
            open_projects: None,
            workflow_layers: None,
            settings,
            legacy: DefinitionRuleSet::default(),
            set: Arc::default(),
        };
        rules.rebuild();
        rules
    }

    /// The set installed now.
    pub fn set(&self) -> Arc<DefinitionRuleSet> {
        self.set.clone()
    }

    /// The settings the installed set was built with.
    pub fn settings(&self) -> &CheckSettings {
        &self.settings
    }

    /// The installed contributors' names, in install order.
    pub fn contributor_names(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.contributors.iter().map(|contributor| contributor.name)
    }

    /// Installs `contributor` in the place of the one of its name, or after the others, and
    /// rebuilds.
    pub fn install(&mut self, contributor: Contributor) {
        self.put(contributor);
        self.rebuild();
    }

    /// Sets the open projects the contributors read, and rebuilds.
    pub fn set_open_projects(&mut self, open_projects: OpenProjects) {
        self.open_projects = Some(open_projects);
        self.rebuild();
    }

    /// Sets the workflow layers the contributors read, and rebuilds.
    pub fn set_workflow_layers(&mut self, layers: LayerDirs) {
        self.workflow_layers = Some(layers);
        self.rebuild();
    }

    /// Rebuilds with `settings` when they differ from the last ones; whether it rebuilt. When
    /// the settings could not be read, the last settings and set stay, and the failure is
    /// logged.
    pub fn rebuild_with(&mut self, settings: anyhow::Result<CheckSettings>) -> bool {
        match settings {
            Ok(settings) if settings == self.settings => false,
            Ok(settings) => {
                self.settings = settings;
                self.rebuild();
                true
            }
            Err(error) => {
                log::error!("the definition rules keep their last settings: {error:#}");
                false
            }
        }
    }

    /// Replaces what the registration functions registered, installing
    /// [`LEGACY_CONTRIBUTOR`] when it is not, and rebuilds.
    pub(crate) fn set_legacy(&mut self, legacy: DefinitionRuleSet) {
        self.legacy = legacy;
        if !self
            .contributors
            .iter()
            .any(|contributor| contributor.name == LEGACY_CONTRIBUTOR)
        {
            self.put(Contributor {
                name: LEGACY_CONTRIBUTOR,
                contribute: |_, _| {},
            });
        }
        self.rebuild();
    }

    fn put(&mut self, contributor: Contributor) {
        match self
            .contributors
            .iter_mut()
            .find(|known| known.name == contributor.name)
        {
            Some(known) => *known = contributor,
            None => self.contributors.push(contributor),
        }
    }

    /// The context the contributors read.
    pub fn context(&self) -> RuleContext {
        let mut context = RuleContext::new(self.settings.clone());
        if let Some(open_projects) = &self.open_projects {
            context = context.with_open_projects(open_projects.clone());
        }
        if let Some(layers) = &self.workflow_layers {
            context = context.with_workflow_layers(layers.clone());
        }
        context
    }

    /// A fresh set: every contributor run, in install order, over [`Self::context`]. Reads
    /// nothing but the context.
    pub fn build(&self) -> DefinitionRuleSet {
        let context = self.context();
        let mut set = DefinitionRuleSet::new(context.clone());
        for contributor in &self.contributors {
            if contributor.name == LEGACY_CONTRIBUTOR {
                set.add_rules_of(&self.legacy);
            } else {
                (contributor.contribute)(&mut set, &context);
            }
        }
        set
    }

    fn rebuild(&mut self) {
        let set = self.build();
        self.set = Arc::new(set);
    }
}

/// Installs `contributor` in the app's rules (in the place of the one of its name) and rebuilds
/// them.
pub fn install_contributor(contributor: Contributor, cx: &mut gpui::App) {
    cx.default_global::<InstalledRules>().install(contributor);
}

/// Sets the open projects the app's rules read, and rebuilds them.
pub fn set_open_projects(open_projects: OpenProjects, cx: &mut gpui::App) {
    cx.default_global::<InstalledRules>()
        .set_open_projects(open_projects);
}

/// Sets the workflow layers the app's rules read, and rebuilds them.
pub fn set_workflow_layers(layers: LayerDirs, cx: &mut gpui::App) {
    cx.default_global::<InstalledRules>()
        .set_workflow_layers(layers);
}

/// The rule set installed in the app now; an empty one when nothing installed one.
pub fn installed_rules(cx: &gpui::App) -> Arc<DefinitionRuleSet> {
    cx.try_global::<InstalledRules>()
        .map(InstalledRules::set)
        .unwrap_or_default()
}

/// Rebuilds the app's rules when the live settings differ from the ones they were built with.
pub(crate) fn refresh_settings(cx: &mut gpui::App) {
    let live = CheckSettings::try_live(cx);
    cx.default_global::<InstalledRules>().rebuild_with(live);
}

/// Replaces the app's rules registered through the registration functions with `legacy`.
pub(crate) fn set_legacy(legacy: DefinitionRuleSet, cx: &mut gpui::App) {
    cx.default_global::<InstalledRules>().set_legacy(legacy);
}
