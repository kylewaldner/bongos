//! Provides hooks for customizing the behavior of the command palette.

#![deny(missing_docs)]

use std::{any::TypeId, rc::Rc};

use collections::{HashMap, HashSet, TypeIdHashSet};
use derive_more::{Deref, DerefMut};
use gpui::{
    Action, App, BorrowAppContext, Context, Global, Subscription, Task, WeakEntity, Window,
};
use settings::SettingsStore;
use workspace::Workspace;

/// Initializes the command palette hooks, then applies the [`FeatureGate`]s installed before
/// the filter existed, in install order.
pub fn init(cx: &mut App) {
    cx.set_global(GlobalCommandPaletteFilter::default());
    let pending = if cx.has_global::<GateRegistry>() {
        std::mem::take(&mut cx.global_mut::<GateRegistry>().pending)
    } else {
        Vec::new()
    };
    for (gate, observe) in pending {
        gate.start(observe, cx);
    }
}

/// What one group of a [`FeatureGate`] does with its action types.
#[derive(Clone, Copy)]
enum GroupRule {
    /// Shows the types while the predicate holds and hides them otherwise.
    Show(fn(&App) -> bool),
    /// Hides the types while the predicate holds and leaves them alone otherwise.
    HideWhen(fn(&App) -> bool),
}

struct GateGroup {
    types: Vec<TypeId>,
    rule: GroupRule,
}

/// Shows and hides groups of actions in the command palette from predicates over the app,
/// usually over settings. Groups apply in the order they are declared, so a later group wins
/// over an earlier one on the same action type.
pub struct FeatureGate {
    id: &'static str,
    groups: Vec<GateGroup>,
}

/// The gates installed in this app, and the ones waiting for the filter to exist.
#[derive(Default)]
struct GateRegistry {
    installed: Vec<(&'static str, Vec<TypeId>)>,
    /// Gates installed before [`init`], each with whether it observes the settings.
    pending: Vec<(FeatureGate, bool)>,
    /// How many times each gate has applied its groups.
    applied: HashMap<&'static str, usize>,
}

impl Global for GateRegistry {}

impl FeatureGate {
    /// Creates a gate named `id` whose first group shows `types` while `shown` holds and hides
    /// them otherwise.
    pub fn new(id: &'static str, types: Vec<TypeId>, shown: fn(&App) -> bool) -> Self {
        Self {
            id,
            groups: Vec::new(),
        }
        .group(types, shown)
    }

    /// Adds a group that shows `types` while `shown` holds and hides them otherwise.
    pub fn group(mut self, types: Vec<TypeId>, shown: fn(&App) -> bool) -> Self {
        self.groups.push(GateGroup {
            types,
            rule: GroupRule::Show(shown),
        });
        self
    }

    /// Adds a group that hides `types` while `hidden` holds and does nothing otherwise.
    pub fn hide_when(mut self, types: Vec<TypeId>, hidden: fn(&App) -> bool) -> Self {
        self.groups.push(GateGroup {
            types,
            rule: GroupRule::HideWhen(hidden),
        });
        self
    }

    /// Applies every group once, in declared order, in a single update of the filter. Does
    /// nothing while the filter does not exist.
    pub fn apply(&self, cx: &mut App) {
        *cx.default_global::<GateRegistry>()
            .applied
            .entry(self.id)
            .or_default() += 1;
        CommandPaletteFilter::update_global(cx, |filter, cx| {
            for group in &self.groups {
                match group.rule {
                    GroupRule::Show(shown) => {
                        if shown(cx) {
                            filter.show_action_types(&group.types);
                        } else {
                            filter.hide_action_types(&group.types);
                        }
                    }
                    GroupRule::HideWhen(hidden) => {
                        if hidden(cx) {
                            filter.hide_action_types(&group.types);
                        }
                    }
                }
            }
        });
    }

    /// Applies the gate now and again on every settings change. Installing an id twice does
    /// nothing the second time. Before [`init`], the gate waits and [`init`] installs it.
    pub fn install(self, cx: &mut App) {
        self.install_with(true, cx);
    }

    /// Applies the gate now (or at [`init`], if the filter does not exist yet) without watching
    /// the settings. Installing an id twice does nothing the second time.
    pub fn install_once(self, cx: &mut App) {
        self.install_with(false, cx);
    }

    fn install_with(self, observe: bool, cx: &mut App) {
        let registry = cx.default_global::<GateRegistry>();
        if registry.installed.iter().any(|(id, _)| *id == self.id) {
            return;
        }
        registry.installed.push((self.id, self.types()));
        if CommandPaletteFilter::try_global(cx).is_none() {
            cx.global_mut::<GateRegistry>()
                .pending
                .push((self, observe));
            return;
        }
        self.start(observe, cx);
    }

    fn start(self, observe: bool, cx: &mut App) {
        self.apply(cx);
        if observe {
            cx.observe_global::<SettingsStore>(move |cx| self.apply(cx))
                .detach();
        }
    }

    fn types(&self) -> Vec<TypeId> {
        self.groups
            .iter()
            .flat_map(|group| group.types.iter().copied())
            .collect()
    }
}

/// The ids of the installed [`FeatureGate`]s with every action type of their groups, in
/// install order. A gate installed before [`init`] is listed from the moment it is installed.
pub fn installed_gates(cx: &App) -> Vec<(&'static str, Vec<TypeId>)> {
    cx.try_global::<GateRegistry>()
        .map(|registry| registry.installed.clone())
        .unwrap_or_default()
}

/// How many times each installed [`FeatureGate`] has applied its groups, in install order. A
/// gate that follows the settings applies once per settings change.
pub fn gate_applications(cx: &App) -> Vec<(&'static str, usize)> {
    cx.try_global::<GateRegistry>()
        .map(|registry| {
            registry
                .installed
                .iter()
                .map(|(id, _)| (*id, registry.applied.get(id).copied().unwrap_or(0)))
                .collect()
        })
        .unwrap_or_default()
}

/// Registers the handler of `A` on `workspace`: it runs `handler` while `enabled` holds and
/// `off` otherwise, so an action hidden from the palette but bound to a key still answers.
pub fn register_gated_action<A: Action>(
    workspace: &mut Workspace,
    enabled: fn(&App) -> bool,
    off: fn(&mut Workspace, &mut Window, &mut Context<Workspace>),
    handler: impl Fn(&mut Workspace, &A, &mut Window, &mut Context<Workspace>) + 'static,
) {
    workspace.register_action(
        move |workspace, action: &A, window: &mut Window, cx: &mut Context<Workspace>| {
            if !enabled(cx) {
                off(workspace, window, cx);
            } else {
                handler(workspace, action, window, cx);
            }
        },
    );
}

#[cfg(test)]
mod tests;

/// A filter for the command palette.
#[derive(Default)]
pub struct CommandPaletteFilter {
    hidden_namespaces: HashSet<&'static str>,
    hidden_action_types: TypeIdHashSet,
    /// Actions that have explicitly been shown. These should be shown even if
    /// they are in a hidden namespace.
    shown_action_types: TypeIdHashSet,
}

#[derive(Deref, DerefMut, Default)]
struct GlobalCommandPaletteFilter(CommandPaletteFilter);

impl Global for GlobalCommandPaletteFilter {}

impl CommandPaletteFilter {
    /// Returns the global [`CommandPaletteFilter`], if one is set.
    pub fn try_global(cx: &App) -> Option<&CommandPaletteFilter> {
        cx.try_global::<GlobalCommandPaletteFilter>()
            .map(|filter| &filter.0)
    }

    /// Returns a mutable reference to the global [`CommandPaletteFilter`].
    pub fn global_mut(cx: &mut App) -> &mut Self {
        cx.global_mut::<GlobalCommandPaletteFilter>()
    }

    /// Updates the global [`CommandPaletteFilter`] using the given closure.
    pub fn update_global<F>(cx: &mut App, update: F)
    where
        F: FnOnce(&mut Self, &mut App),
    {
        if cx.has_global::<GlobalCommandPaletteFilter>() {
            cx.update_global(|this: &mut GlobalCommandPaletteFilter, cx| update(&mut this.0, cx))
        }
    }

    /// Calls `on_change` each time the global [`CommandPaletteFilter`] is updated. The
    /// subscription lasts until it is dropped or detached.
    pub fn observe(cx: &mut App, on_change: impl FnMut(&mut App) + 'static) -> Subscription {
        cx.observe_global::<GlobalCommandPaletteFilter>(on_change)
    }

    /// Returns whether the given [`Action`] is hidden by the filter.
    pub fn is_hidden(&self, action: &dyn Action) -> bool {
        let name = action.name();
        let namespace = name.split("::").next().unwrap_or("malformed action name");

        // If this action has specifically been shown then it should be visible.
        if self.shown_action_types.contains(&action.type_id()) {
            return false;
        }

        self.hidden_namespaces.contains(namespace)
            || self.hidden_action_types.contains(&action.type_id())
    }

    /// Hides all actions in the given namespace.
    pub fn hide_namespace(&mut self, namespace: &'static str) {
        self.hidden_namespaces.insert(namespace);
    }

    /// Shows all actions in the given namespace.
    pub fn show_namespace(&mut self, namespace: &'static str) {
        self.hidden_namespaces.remove(namespace);
    }

    /// Hides all actions with the given types.
    pub fn hide_action_types<'a>(&mut self, action_types: impl IntoIterator<Item = &'a TypeId>) {
        for action_type in action_types {
            self.hidden_action_types.insert(*action_type);
            self.shown_action_types.remove(action_type);
        }
    }

    /// Shows all actions with the given types.
    pub fn show_action_types<'a>(&mut self, action_types: impl IntoIterator<Item = &'a TypeId>) {
        for action_type in action_types {
            self.shown_action_types.insert(*action_type);
            self.hidden_action_types.remove(action_type);
        }
    }
}

/// The result of intercepting a command palette command.
#[derive(Debug)]
pub struct CommandInterceptItem {
    /// The action produced as a result of the interception.
    pub action: Box<dyn Action>,
    /// The display string to show in the command palette for this result.
    pub string: String,
    /// The character positions in the string that match the query.
    /// Used for highlighting matched characters in the command palette UI.
    pub positions: Vec<usize>,
}

/// The result of intercepting a command palette command.
#[derive(Default, Debug)]
pub struct CommandInterceptResult {
    /// The items
    pub results: Vec<CommandInterceptItem>,
    /// Whether or not to continue to show the normal matches
    pub exclusive: bool,
}

/// An interceptor for the command palette.
#[derive(Clone)]
pub struct GlobalCommandPaletteInterceptor(
    Rc<dyn Fn(&str, WeakEntity<Workspace>, &mut App) -> Task<CommandInterceptResult>>,
);

impl Global for GlobalCommandPaletteInterceptor {}

impl GlobalCommandPaletteInterceptor {
    /// Sets the global interceptor.
    ///
    /// This will override the previous interceptor, if it exists.
    pub fn set(
        cx: &mut App,
        interceptor: impl Fn(&str, WeakEntity<Workspace>, &mut App) -> Task<CommandInterceptResult>
        + 'static,
    ) {
        cx.set_global(Self(Rc::new(interceptor)));
    }

    /// Clears the global interceptor.
    pub fn clear(cx: &mut App) {
        if cx.has_global::<Self>() {
            cx.remove_global::<Self>();
        }
    }

    /// Intercepts the given query from the command palette.
    pub fn intercept(
        query: &str,
        workspace: WeakEntity<Workspace>,
        cx: &mut App,
    ) -> Option<Task<CommandInterceptResult>> {
        let interceptor = cx.try_global::<Self>()?;
        let handler = interceptor.0.clone();
        Some(handler(query, workspace, cx))
    }
}
