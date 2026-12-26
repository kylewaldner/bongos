//! The state every view of one project shares.

use std::rc::Rc;

use bongos_project_view_model::{Clock, SystemClock, ViewKind, project_name};
use bongos_work::graph::{Key, Level, LineKind, project_level};
use bongos_work::{WorkStore, WorkStoreEvent};
use gpui::{App, Context, SharedString, Subscription};

/// The active view of one project and the lines of its graph. It subscribes to the work store and
/// rebuilds the lines once per turn however many events arrive.
pub struct ProjectViewModel {
    slug: String,
    name: SharedString,
    active: ViewKind,
    exists: bool,
    repositories: Vec<String>,
    level: Level,
    /// Task ids of the rows, in order.
    tasks: Vec<String>,
    stale: bool,
    rebuilds: usize,
    clock: Rc<dyn Clock>,
    _store: Option<Subscription>,
}

impl ProjectViewModel {
    pub fn new(slug: &str, cx: &mut Context<Self>) -> Self {
        let store = WorkStore::global(cx).map(|store| {
            cx.subscribe(&store, |this, _, _: &WorkStoreEvent, cx| {
                this.mark_stale(cx)
            })
        });
        let mut this = Self {
            slug: slug.to_string(),
            name: SharedString::from(slug.to_string()),
            active: ViewKind::Graph,
            exists: false,
            repositories: Vec::new(),
            level: Level::default(),
            tasks: Vec::new(),
            stale: false,
            rebuilds: 0,
            clock: Rc::new(SystemClock),
            _store: store,
        };
        this.rebuild(cx);
        this
    }

    pub fn slug(&self) -> &str {
        &self.slug
    }

    /// The bare name of the project, never an id.
    pub fn name(&self) -> &SharedString {
        &self.name
    }

    pub fn active(&self) -> ViewKind {
        self.active
    }

    /// Whether the project is still in the tree.
    pub fn exists(&self) -> bool {
        self.exists
    }

    /// The repositories the project declares.
    pub fn repositories(&self) -> &[String] {
        &self.repositories
    }

    pub fn level(&self) -> &Level {
        &self.level
    }

    /// Whether the graph has no task to draw.
    pub fn is_empty(&self) -> bool {
        self.level.lines.is_empty()
    }

    /// The task ids of the rows, in order.
    pub fn tasks(&self) -> &[String] {
        &self.tasks
    }

    /// How many times the lines were rebuilt.
    pub fn rebuild_count(&self) -> usize {
        self.rebuilds
    }

    /// Replaces the clock the rows' fading is measured by.
    pub fn set_clock(&mut self, clock: Rc<dyn Clock>, cx: &mut Context<Self>) {
        self.clock = clock;
        self.mark_stale(cx);
    }

    pub fn set_active(&mut self, kind: ViewKind, cx: &mut Context<Self>) {
        if self.active != kind {
            self.active = kind;
            cx.notify();
        }
    }

    fn mark_stale(&mut self, cx: &mut Context<Self>) {
        if self.stale {
            return;
        }
        self.stale = true;
        let this = cx.weak_entity();
        cx.defer(move |cx| {
            this.update(cx, |this, cx| {
                if this.stale {
                    this.rebuild(cx);
                }
            })
            .ok();
        });
    }

    fn rebuild(&mut self, cx: &mut Context<Self>) {
        self.stale = false;
        self.rebuilds += 1;
        let (project, now) = {
            let app: &App = cx;
            let project = WorkStore::global(app)
                .and_then(|store| store.read(app).snapshot())
                .and_then(|tree| tree.projects.iter().find(|p| p.slug == self.slug).cloned());
            (project, self.clock.now())
        };
        match project {
            Some(project) => {
                self.exists = true;
                self.name = project_name(&project);
                self.repositories = project
                    .file
                    .as_ref()
                    .map(|file| file.repositories.clone())
                    .unwrap_or_default();
                let now = chrono::DateTime::parse_from_rfc3339(&now.to_string())
                    .map(|now| now.to_utc())
                    .unwrap_or_else(|_| chrono::Utc::now());
                let level = project
                    .task
                    .id()
                    .and_then(|id| project_level(id, now, cx))
                    .unwrap_or_default();
                self.tasks = level
                    .lines
                    .iter()
                    .filter(|line| line.kind == LineKind::Title)
                    .filter_map(|line| match &line.key {
                        Some(Key::Task(id)) => Some(id.clone()),
                        _ => None,
                    })
                    .collect();
                self.level = level;
            }
            None => {
                self.exists = false;
                self.repositories.clear();
                self.level = Level::default();
                self.tasks.clear();
            }
        }
        cx.notify();
    }
}
