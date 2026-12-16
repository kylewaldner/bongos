//! The Pools, Queues and Triggers sections of the Lanes view (key contexts `LanesPoolsSection`,
//! `LanesQueuesSection` and `LanesTriggersSection`, each with its own focus handle, deeper than
//! the view's `LanesView`). The rows and the facts they are made of are the engine's
//! (`bongos_pools::lanes_sections`).
//!
//! `queue: show`, `trigger: show` and `pool: release` are carried out by the handlers registered
//! with [`SectionActions`], which the feature's actions register; without one the view says the
//! action is not available.

use std::sync::{Arc, Mutex};

use bongos_lanes_ui::{LanesViewSection, LanesViewSections, SectionActions, SectionCommand};
use bongos_pools::lanes_sections::{
    POOL_RELEASE, POOLS_CONTEXT, PoolsViewSource, QUEUE_SHOW, QUEUES_CONTEXT, Row, TRIGGER_SHOW,
    TRIGGERS_CONTEXT, Target, pool_rows_with, queue_rows, trigger_rows,
};
use bongos_wait_graph::{ItemRef, WaitGraph};
use gpui::{App, Div, InteractiveElement as _, Stateful};

/// What `enter` does on a row with `target`.
pub fn target_command(target: &Target) -> Option<SectionCommand> {
    match target {
        Target::None | Target::Hold { run: None, .. } => None,
        Target::Run(run) | Target::Hold { run: Some(run), .. } => {
            Some(SectionCommand::OpenRun(run.clone()))
        }
        Target::Queue(name) => Some(SectionCommand::Action {
            action: QUEUE_SHOW.to_string(),
            subject: name.clone(),
        }),
        Target::Trigger(name) => Some(SectionCommand::Action {
            action: TRIGGER_SHOW.to_string(),
            subject: name.clone(),
        }),
    }
}

#[derive(Default)]
struct SectionState {
    rows: Vec<Row>,
    point: Option<usize>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Which {
    Pools,
    Queues,
    Triggers,
}

/// One of the three sections of the Lanes view.
pub struct FactsSection {
    which: Which,
    source: Arc<dyn PoolsViewSource>,
    state: Arc<Mutex<SectionState>>,
}

impl FactsSection {
    fn new(which: Which, source: Arc<dyn PoolsViewSource>) -> FactsSection {
        FactsSection {
            which,
            source,
            state: Arc::default(),
        }
    }

    /// The Pools section.
    pub fn pools(source: Arc<dyn PoolsViewSource>) -> FactsSection {
        Self::new(Which::Pools, source)
    }

    /// The Queues section.
    pub fn queues(source: Arc<dyn PoolsViewSource>) -> FactsSection {
        Self::new(Which::Queues, source)
    }

    /// The Triggers section.
    pub fn triggers(source: Arc<dyn PoolsViewSource>) -> FactsSection {
        Self::new(Which::Triggers, source)
    }
}

impl LanesViewSection for FactsSection {
    fn key_context(&self) -> &'static str {
        match self.which {
            Which::Pools => POOLS_CONTEXT,
            Which::Queues => QUEUES_CONTEXT,
            Which::Triggers => TRIGGERS_CONTEXT,
        }
    }

    fn title(&self) -> String {
        match self.which {
            Which::Pools => "Pools",
            Which::Queues => "Queues",
            Which::Triggers => "Triggers",
        }
        .to_string()
    }

    fn rows(&self, cx: &App) -> Vec<String> {
        let rows = match self.source.facts(cx) {
            Ok(facts) => match self.which {
                Which::Pools => {
                    let now = facts.now.timestamp_millis();
                    pool_rows_with(&facts, &|waiter| {
                        let item = ItemRef::PoolRequest {
                            host: waiter.holder.host,
                            id: waiter.request,
                        };
                        WaitGraph::arrival_text(&waiter.holder.project, &item, now, cx)
                    })
                }
                Which::Queues => queue_rows(&facts),
                Which::Triggers => trigger_rows(&facts),
            },
            Err(error) => {
                log::debug!("lanes view: {} are not shown: {error:#}", self.title());
                Vec::new()
            }
        };
        let texts = rows.iter().map(|row| row.text.clone()).collect();
        self.state.lock().unwrap().rows = rows;
        texts
    }

    fn decorate(&self, element: Stateful<Div>) -> Stateful<Div> {
        if self.which != Which::Pools {
            return element;
        }
        let state = self.state.clone();
        element.on_action(move |_: &crate::pool::Release, window, cx| {
            let hold = {
                let state = state.lock().unwrap();
                state
                    .point
                    .and_then(|row| state.rows.get(row))
                    .and_then(|row| match &row.target {
                        Target::Hold { id, .. } => Some(id.clone()),
                        _ => None,
                    })
            };
            match hold {
                Some(hold) => {
                    SectionActions::run(POOL_RELEASE, &hold, window, cx);
                }
                // Not on a hold: the workspace's `pool: release` offers the holds.
                None => cx.propagate(),
            }
        })
    }

    fn enter(&self, row: usize, _cx: &App) -> Option<SectionCommand> {
        target_command(&self.state.lock().unwrap().rows.get(row)?.target)
    }

    fn point_at(&self, row: Option<usize>) {
        self.state.lock().unwrap().point = row;
    }

    fn explain_item(&self, row: usize) -> Option<String> {
        self.state.lock().unwrap().rows.get(row)?.item.clone()
    }
}

/// Registers the three sections of the Lanes view, all reading `source`.
pub fn register_sections(source: Arc<dyn PoolsViewSource>, cx: &mut App) {
    LanesViewSections::register(Arc::new(FactsSection::pools(source.clone())), cx);
    LanesViewSections::register(Arc::new(FactsSection::queues(source.clone())), cx);
    LanesViewSections::register(Arc::new(FactsSection::triggers(source)), cx);
}
