//! Live status lines of running program nodes another crate supplies: a source registered for a
//! `use` name answers, for a running key of such a node, the line the run view shows under it
//! ("waiting: test-slots, place 2, 4m", "running part 5 of 8, 4 kept") and an optional longer
//! detail. With no source registered a node shows no line.
//!
//! A key waiting for its admission (its pools, [`crate::admission`]) has no try yet; the source
//! registered with [`NodeStatusSources::register_waiting`] answers for those keys, whatever kind
//! of node they are ("waiting: gpu, place 2, held by run 42, 4m").

use std::collections::BTreeMap;
use std::rc::Rc;

use bongos_workflow_model::definition::NodeKind;
use bongos_workflow_model::{Definition, NodeKey};
use gpui::App;

use crate::extensions::EngineExtensions;

/// What a running node is doing now.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NodeStatus {
    /// One short line, shown under the node.
    pub line: String,
    pub detail: Option<String>,
}

/// Answers the live status of running keys of the nodes it is registered for.
pub trait NodeStatusSource: 'static {
    fn status(&self, run_id: &str, key: &NodeKey, cx: &App) -> Option<NodeStatus>;
}

/// The registered [`NodeStatusSource`]s, by the `use` name of their program nodes, the one that
/// answers for keys of any node whose graph edits are landing, and the one that answers
/// for keys waiting for their admission, held by [`EngineExtensions::node_status_sources`],
/// [`EngineExtensions::node_status_graph_edits`] and [`EngineExtensions::node_status_waiting`].
pub struct NodeStatusSources;

impl NodeStatusSources {
    /// Registers `source` for program nodes with `use = use_name`, for the life of the app.
    pub fn register(use_name: impl Into<String>, source: Rc<dyn NodeStatusSource>, cx: &mut App) {
        let use_name: String = use_name.into();
        EngineExtensions::update(cx, |extensions| {
            extensions.node_status_sources.insert(use_name, source)
        });
    }

    /// Registers `source` for the keys waiting for their admission, for the life of the app.
    pub fn register_waiting(source: Rc<dyn NodeStatusSource>, cx: &mut App) {
        EngineExtensions::update(cx, |extensions| extensions.node_status_waiting.set(source));
    }

    /// The status of each of `keys` (the run's keys waiting for their admission) that has one.
    pub fn waiting<'a>(
        run_id: &str,
        keys: impl IntoIterator<Item = &'a NodeKey>,
        cx: &App,
    ) -> BTreeMap<NodeKey, NodeStatus> {
        let Some(source) = EngineExtensions::try_read(cx)
            .and_then(|extensions| extensions.node_status_waiting.get())
        else {
            return BTreeMap::new();
        };
        keys.into_iter()
            .filter_map(|key| {
                source
                    .status(run_id, key, cx)
                    .map(|status| (key.clone(), status))
            })
            .collect()
    }

    /// The status of `key` of run `run_id`, when its node has a source and the source answers.
    pub fn status(
        definition: &Definition,
        run_id: &str,
        key: &NodeKey,
        cx: &App,
    ) -> Option<NodeStatus> {
        let node = definition.node(&key.node)?;
        if node.kind.value != NodeKind::Program {
            return None;
        }
        let use_name = &node.use_node.as_ref()?.value;
        let source = EngineExtensions::try_read(cx)?
            .node_status_sources
            .get(use_name)?;
        source.status(run_id, key, cx)
    }

    /// The status of each of `keys` (the run's keys in flight) that has one.
    pub fn running<'a>(
        definition: &Definition,
        run_id: &str,
        keys: impl IntoIterator<Item = &'a NodeKey>,
        cx: &App,
    ) -> BTreeMap<NodeKey, NodeStatus> {
        keys.into_iter()
            .filter_map(|key| {
                Self::status(definition, run_id, key, cx).map(|status| (key.clone(), status))
            })
            .collect()
    }

    /// Registers `source` for the keys of any node whose graph edits are landing, for the life of
    /// the app.
    pub fn register_graph_edits(source: Rc<dyn NodeStatusSource>, cx: &mut App) {
        EngineExtensions::update(cx, |extensions| {
            extensions.node_status_graph_edits.set(source)
        });
    }

    /// The status of each of `keys` (the run's keys whose graph edits are landing): the graph
    /// edits source's answer, else "landing graph edits".
    pub fn landing<'a>(
        run_id: &str,
        keys: impl IntoIterator<Item = &'a NodeKey>,
        cx: &App,
    ) -> BTreeMap<NodeKey, NodeStatus> {
        let source = EngineExtensions::try_read(cx)
            .and_then(|extensions| extensions.node_status_graph_edits.get());
        keys.into_iter()
            .map(|key| {
                let status = source
                    .as_ref()
                    .and_then(|source| source.status(run_id, key, cx))
                    .unwrap_or_else(|| NodeStatus {
                        line: crate::graph_edits::LANDING_GRAPH_EDITS.to_string(),
                        detail: None,
                    });
                (key.clone(), status)
            })
            .collect()
    }

    /// Tells the open run views that a status changed, so they read it again.
    pub fn changed(cx: &mut App) {
        crate::run_view::refresh_views(cx);
    }
}
