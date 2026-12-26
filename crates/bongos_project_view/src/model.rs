//! The state every view of one project shares.

use std::rc::Rc;
use std::time::SystemTime;

use bongos_notes::NoteCounts;
use bongos_project_view_model::{
    Clock, NoteGroup, SystemClock, ViewKind, note_groups, project_name,
};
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
    /// The notes groups; `None` while notes are off.
    notes: Option<Vec<NoteGroup>>,
    /// The id of the project's top task, which owns the project's own notes.
    top_task: Option<String>,
    /// The time of the last rebuild, as the clock said it.
    now: Option<SystemTime>,
    _store: Option<Subscription>,
    _counts: Option<Subscription>,
}

impl ProjectViewModel {
    pub fn new(slug: &str, cx: &mut Context<Self>) -> Self {
        let store = WorkStore::global(cx).map(|store| {
            cx.subscribe(&store, |this, _, _: &WorkStoreEvent, cx| {
                this.mark_stale(cx)
            })
        });
        let counts = NoteCounts::global(cx)
            .map(|counts| cx.observe(&counts, |this, _, cx| this.mark_stale(cx)));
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
            notes: None,
            top_task: None,
            now: None,
            _store: store,
            _counts: counts,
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

    /// The groups of notes of the project, or `None` while notes are off.
    pub fn note_groups(&self) -> Option<&[NoteGroup]> {
        self.notes.as_deref()
    }

    /// The id of the project's top task.
    pub fn top_task(&self) -> Option<&str> {
        self.top_task.as_deref()
    }

    /// The time of the last rebuild.
    pub fn now(&self) -> Option<SystemTime> {
        self.now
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
        let (project, now, notes) = {
            let app: &App = cx;
            let tree = WorkStore::global(app).and_then(|store| store.read(app).snapshot());
            let project = tree
                .as_ref()
                .and_then(|tree| tree.projects.iter().find(|p| p.slug == self.slug).cloned());
            let notes = tree
                .as_ref()
                .zip(project.as_ref())
                .and_then(|(tree, project)| {
                    let counts = NoteCounts::global(app)?;
                    let counts = counts.read(app);
                    counts.tree()?;
                    Some(note_groups(project, tree, &|dir| {
                        counts.notes(dir).map(|scope| scope.entries.as_slice())
                    }))
                });
            (project, self.clock.now(), notes)
        };
        self.now = bongos_work_model::activity::to_utc(&now).map(SystemTime::from);
        self.notes = notes;
        match project {
            Some(project) => {
                self.exists = true;
                self.top_task = project.task.id().map(str::to_string);
                self.name = project_name(&project);
                self.repositories = project
                    .file
                    .as_ref()
                    .map(|file| file.repositories.clone())
                    .unwrap_or_default();
                let level = bongos_work_model::activity::to_utc(&now)
                    .zip(project.task.id())
                    .and_then(|(now, id)| project_level(id, now, cx))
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
                self.top_task = None;
                self.repositories.clear();
                self.level = Level::default();
                self.tasks.clear();
            }
        }
        cx.notify();
    }
}
