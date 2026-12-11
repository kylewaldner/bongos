//! What an agent can do with a diagram, at the model level: [`AgentApi::read_diagram`] reads a
//! diagram and its notes as one listing, and [`AgentApi::annotate_node`] appends a section to the
//! note of a box. For an agent a human-only diagram answers exactly as an unknown slug does (no
//! diagrams), so its existence is hidden too. Of a shared diagram an agent reaches only the
//! Markdown notes under `notes/<slug>/` that are themselves shared; a box whose note is human-only
//! reads as having none and refuses an annotation.
//!
//! An annotation is one note write and nothing else: the canvas file is not written (a note a box
//! does not name yet is still the box's note, by its file name). An existing note is appended to
//! with a compare before the rename, a new one is written whole, with the section in it, through
//! the manifest-aware writer of the work store, so a failure leaves the notes as they were. The
//! annotations of one process run one at a time, so two annotations of a box keep both sections.
//! Afterwards the store emits [`DiagramEvent::Changed`], which makes an open canvas read its notes
//! again and update its badges.

use std::collections::HashMap;
use std::fmt;
use std::path::PathBuf;
use std::sync::{Arc, LazyLock};

use bongos_diagram_model::Diagram;
use bongos_diagram_model::listing::{self, DiagramListing, NoteFacts, build, format_time};
use bongos_diagram_model::notes::{NoteHeader, new_note};
use bongos_review_model::{Clock, SystemClock};
use bongos_work::WorkStore;
use bongos_work_model::artifacts::manifest_visibility;
use bongos_work_model::commands::Context as WorkContext;
use bongos_work_model::{ArtifactsFile, Visibility};
use futures::lock::Mutex as AsyncMutex;
use gpui::{App, AppContext as _, Entity, Task};

use crate::notes::{self, Target};
use crate::store::artifacts::{diagram_visibility, task_default, write_box_note};
use crate::store::disk::{self, canvas_key};
use crate::store::{DiagramEvent, DiagramStore};

/// Held across each whole annotation, so the annotations of one process never overlap.
static ANNOTATE_LOCK: LazyLock<AsyncMutex<()>> = LazyLock::new(|| AsyncMutex::new(()));

/// The task a diagram belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TaskRef {
    pub id: String,
    /// The task's directory, where `diagrams/` and `notes/` are.
    pub dir: PathBuf,
}

/// Who an annotation is from. The section it adds is marked `(agent)` either way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Author {
    /// An agent: refused for a human-only diagram.
    Agent,
    /// The person at the keyboard, who may annotate their own human-only diagram.
    Person,
}

/// Why a call of the agent api did nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentError {
    /// The task has no such diagram for this caller: an agent gets this for a human-only diagram
    /// too, so the two cannot be told apart.
    NoDiagram {
        slug: String,
    },
    NoBox {
        id: String,
    },
    /// The note of the box is human-only, or is not a note an agent may write.
    NoteHidden {
        id: String,
    },
    BadName {
        name: String,
    },
    EmptyText,
    Failed(String),
}

impl fmt::Display for AgentError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NoDiagram { slug } => write!(f, "No diagrams: this task has no diagram {slug}"),
            Self::NoBox { id } => write!(f, "The diagram has no box {id}"),
            Self::NoteHidden { id } => {
                write!(f, "The note of the box {id} is not shared with agents")
            }
            Self::BadName { name } => write!(f, "{name} cannot name a diagram or a box"),
            Self::EmptyText => write!(f, "Nothing to add to the note"),
            Self::Failed(reason) => write!(f, "Could not write the note: {reason}"),
        }
    }
}

impl std::error::Error for AgentError {}

/// The note an annotation wrote.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Annotated {
    /// The note's path relative to the task's directory.
    pub note: String,
}

/// The agent api over a work store, a diagram store and a clock.
#[derive(Clone)]
pub struct AgentApi {
    work: Option<Entity<WorkStore>>,
    store: Option<Entity<DiagramStore>>,
    clock: Arc<dyn Clock>,
}

impl AgentApi {
    pub fn new(
        work: Option<Entity<WorkStore>>,
        store: Option<Entity<DiagramStore>>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        Self { work, store, clock }
    }

    /// The api over the global stores and the wall clock.
    pub fn global(cx: &App) -> Self {
        Self::new(
            WorkStore::global(cx),
            DiagramStore::global(cx),
            Arc::new(SystemClock),
        )
    }

    /// What `author` may reach of the diagram `slug` of `task`. Agents see shared diagrams only,
    /// and of those only the shared notes; when the work store cannot say, the diagram is not
    /// shared. A human-only diagram is answered like one that does not exist.
    fn check(
        &self,
        task: &TaskRef,
        slug: &str,
        author: Author,
        cx: &App,
    ) -> Result<Access, AgentError> {
        if author == Author::Person {
            return Ok(Access {
                dir: task.dir.clone(),
                rules: None,
            });
        }
        let missing = || AgentError::NoDiagram {
            slug: slug.to_string(),
        };
        let tree = self
            .work
            .as_ref()
            .and_then(|work| work.read(cx).snapshot())
            .ok_or_else(missing)?;
        let found = tree.task_by_id(&task.id).ok_or_else(missing)?;
        match diagram_visibility(found, slug) {
            Visibility::Shared => {}
            Visibility::HumanOnly => return Err(missing()),
        }
        // The task's own directory, not the one the caller named: the rules are this task's.
        Ok(Access {
            dir: found.dir.clone(),
            rules: Some(NoteRules {
                slug: slug.to_string(),
                manifest: found.artifacts.clone(),
                default: task_default(found),
            }),
        })
    }

    /// The diagram `slug` of `task` with its notes, for an agent. A task with no such diagram gives
    /// the listing of none ([`DiagramListing::none`]), not an error.
    pub fn read_diagram(
        &self,
        task: &TaskRef,
        slug: &str,
        cx: &mut App,
    ) -> Task<Result<DiagramListing, AgentError>> {
        let access = match check_name(slug).and_then(|()| self.check(task, slug, Author::Agent, cx))
        {
            Ok(access) => access,
            // A human-only diagram answers as an unknown one does.
            Err(AgentError::NoDiagram { slug }) => {
                return Task::ready(Ok(DiagramListing::none(&slug)));
            }
            Err(error) => return Task::ready(Err(error)),
        };
        let slug = slug.to_string();
        cx.background_spawn(async move { read_listing(&access, &slug) })
    }

    /// Appends a `## <date> (agent)` section holding `text` to the note of the box `box_id` of the
    /// diagram `slug` of `task`, making the note when the box has none, then tells the store.
    pub fn annotate_node(
        &self,
        task: &TaskRef,
        slug: &str,
        box_id: &str,
        text: &str,
        author: Author,
        cx: &mut App,
    ) -> Task<Result<Annotated, AgentError>> {
        let checked = check_name(slug)
            .and_then(|()| check_name(box_id))
            .and_then(|()| self.check(task, slug, author, cx))
            .and_then(|access| {
                if text.trim().is_empty() {
                    Err(AgentError::EmptyText)
                } else {
                    Ok(access)
                }
            });
        let access = match checked {
            Ok(access) => access,
            Err(error) => return Task::ready(Err(error)),
        };
        let api = self.clone();
        let task = TaskRef {
            id: task.id.clone(),
            dir: access.dir.clone(),
        };
        let (slug, id, text) = (slug.to_string(), box_id.to_string(), text.to_string());
        cx.spawn(async move |cx| {
            let _turn = ANNOTATE_LOCK.lock().await;
            let step = {
                let (access, slug, id, text, clock) = (
                    access.clone(),
                    slug.clone(),
                    id.clone(),
                    text.clone(),
                    api.clock.clone(),
                );
                cx.background_executor()
                    .spawn(async move { first_step(&access, &slug, &id, &text, clock.as_ref()) })
                    .await?
            };
            let note = match step {
                Step::Appended(note) => note,
                Step::Create { key, text: whole } => {
                    let work = api.work.clone().ok_or_else(|| {
                        AgentError::Failed(format!(
                            "could not check whether the diagram is human-only for {key}"
                        ))
                    })?;
                    let ctx = WorkContext::new("agent", bongos_work_model::now());
                    let write = cx.update(|cx| {
                        write_box_note(&work, ctx, &task.id, &task.dir, &slug, &id, whole, cx)
                    });
                    let made = write
                        .await
                        .map_err(|error| AgentError::Failed(error.to_string()))?;
                    // A note that was there when the write came is left as it is; the section is
                    // then appended to it.
                    let (made_key, clock, body) = (made.clone(), api.clock.clone(), text.clone());
                    cx.background_executor()
                        .spawn(async move {
                            ensure_section(&access, &made_key, &body, clock.as_ref())
                        })
                        .await?;
                    made
                }
            };
            if let Some(store) = &api.store {
                let dir = task.dir.clone();
                cx.update(|cx| {
                    store.update(cx, |_, cx| {
                        cx.emit(DiagramEvent::Changed { task_dir: dir });
                        cx.notify();
                    })
                });
            }
            Ok(Annotated { note })
        })
    }
}

/// [`AgentApi::read_diagram`] over the global stores.
pub fn read_diagram(
    task: &TaskRef,
    slug: &str,
    cx: &mut App,
) -> Task<Result<DiagramListing, AgentError>> {
    AgentApi::global(cx).read_diagram(task, slug, cx)
}

/// [`AgentApi::annotate_node`] over the global stores and the wall clock.
pub fn annotate_node(
    task: &TaskRef,
    slug: &str,
    box_id: &str,
    text: &str,
    author: Author,
    cx: &mut App,
) -> Task<Result<Annotated, AgentError>> {
    AgentApi::global(cx).annotate_node(task, slug, box_id, text, author, cx)
}

/// The text of the answer of [`read_diagram`] for an agent to read.
pub fn render(result: &Result<DiagramListing, AgentError>) -> String {
    match result {
        Ok(listing) => listing::render(listing),
        Err(error) => format!("{error}\n"),
    }
}

fn check_name(name: &str) -> Result<(), AgentError> {
    if notes::valid_box_id(name) {
        Ok(())
    } else {
        Err(AgentError::BadName {
            name: name.to_string(),
        })
    }
}

/// What the first, off-thread step of an annotation did.
enum Step {
    /// The box had a note: the section is appended already; its path.
    Appended(String),
    /// The box has none: this whole text is to be written as `key`.
    Create { key: String, text: String },
}

/// What a caller may reach: the directory of its task, and for an agent the rules of its notes.
#[derive(Clone)]
struct Access {
    dir: PathBuf,
    /// `None` for the person at the keyboard, who may reach every note.
    rules: Option<NoteRules>,
}

impl Access {
    /// The canvas of the diagram `slug`; `None` when there is no file. For an agent a canvas that
    /// is a symbolic link, or lies in a `diagrams` folder that is one, reads as no canvas at all:
    /// a shared canvas must not show what a link points at, which may be a human-only one.
    fn load_canvas(&self, slug: &str) -> Result<Option<Diagram>, AgentError> {
        let path = disk::canvas_path(&self.dir, slug);
        if self.rules.is_some() {
            let linked = |path: &std::path::Path| {
                std::fs::symlink_metadata(path).is_ok_and(|meta| meta.file_type().is_symlink())
            };
            if linked(&path) || linked(&disk::diagrams_dir(&self.dir)) {
                return Ok(None);
            }
        }
        disk::load(&path).map_err(|error| AgentError::Failed(error.to_string()))
    }

    /// The file of the note `note` when this caller may reach it. For an agent the note must be
    /// allowed by its rules and be a plain file (or a file still to be written) in the task's notes
    /// folder, reached through no symbolic link.
    fn reach(&self, note: &str) -> Option<PathBuf> {
        match &self.rules {
            None => notes::note_file(&self.dir, note),
            Some(rules) if rules.allows(note) => notes::agent_note_file(&self.dir, note),
            Some(_) => None,
        }
    }
}

/// Which notes of a shared diagram an agent may reach: Markdown files under `notes/<slug>/`,
/// written as their manifest key, that the task's manifest resolves as shared, the way the
/// artifact list does ([`manifest_visibility`]: every spelling of the path counts and one
/// human-only entry hides the note; a note it does not list takes the task's default).
#[derive(Clone)]
struct NoteRules {
    slug: String,
    manifest: Option<ArtifactsFile>,
    default: Visibility,
}

impl NoteRules {
    fn allows(&self, note: &str) -> bool {
        notes::agent_note_path(&self.slug, note)
            && manifest_visibility(self.manifest.as_ref(), note, self.default) == Visibility::Shared
    }
}

fn first_step(
    access: &Access,
    slug: &str,
    id: &str,
    body: &str,
    clock: &dyn Clock,
) -> Result<Step, AgentError> {
    let dir = access.dir.as_path();
    let diagram = access
        .load_canvas(slug)?
        .ok_or_else(|| AgentError::NoDiagram {
            slug: slug.to_string(),
        })?;
    let node = diagram
        .nodes
        .iter()
        .find(|node| node.id == id)
        .ok_or_else(|| AgentError::NoBox { id: id.to_string() })?;
    // The same note `read_listing` shows for the box: a hidden one is neither read nor written.
    let target = notes::target_of(dir, slug, node);
    let (Target::Existing(key) | Target::New(key)) = &target;
    let Some(file) = access.reach(key) else {
        return Err(AgentError::NoteHidden { id: id.to_string() });
    };
    match target {
        Target::Existing(key) => {
            notes::append_agent_section(&file, clock, body, &|| Ok(()))
                .map_err(|error| AgentError::Failed(format!("{key}: {error}")))?;
            Ok(Step::Appended(key))
        }
        Target::New(key) => {
            let base = new_note(
                &notes::box_title(node),
                &NoteHeader::for_node(&canvas_key(slug), node),
            );
            let (text, _) = notes::with_agent_section(&base, clock, body);
            Ok(Step::Create { key, text })
        }
    }
}

/// Appends the section to the note `key` unless the note holds it already.
fn ensure_section(
    access: &Access,
    key: &str,
    body: &str,
    clock: &dyn Clock,
) -> Result<(), AgentError> {
    let file = access
        .reach(key)
        .ok_or_else(|| AgentError::Failed(format!("{key} is not a note this caller may write")))?;
    let on_disk = std::fs::read_to_string(&file)
        .map_err(|error| AgentError::Failed(format!("{key}: {error}")))?;
    if on_disk.contains(body.trim_end()) {
        return Ok(());
    }
    notes::append_agent_section(&file, clock, body, &|| Ok(()))
        .map(|_| ())
        .map_err(|error| AgentError::Failed(format!("{key}: {error}")))
}

fn read_listing(access: &Access, slug: &str) -> Result<DiagramListing, AgentError> {
    let dir = access.dir.as_path();
    let Some(diagram) = access.load_canvas(slug)? else {
        return Ok(DiagramListing::none(slug));
    };
    let mut facts = HashMap::new();
    for node in &diagram.nodes {
        // The note an annotation of the box would append to, and only that one: when it is hidden
        // the box reads as having no note, even when another note of the box is shared.
        let Target::Existing(key) = notes::target_of(dir, slug, node) else {
            continue;
        };
        let named =
            node.bongos.as_ref().and_then(|meta| meta.note.as_deref()) == Some(key.as_str());
        if !named && !notes::valid_box_id(&node.id) {
            continue;
        }
        let Some(file) = access.reach(&key) else {
            continue;
        };
        let Ok(text) = std::fs::read_to_string(&file) else {
            continue;
        };
        let modified = std::fs::metadata(&file)
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|time| time.duration_since(std::time::UNIX_EPOCH).ok())
            .map(|since| format_time(since.as_secs()));
        facts.entry(node.id.clone()).or_insert(NoteFacts {
            path: key,
            modified,
            text,
        });
    }
    Ok(build(slug, &diagram, &facts))
}

/// Registers this part of diagrams; nothing to register: the api is called, not dispatched.
pub fn register(_cx: &mut App) {}

#[cfg(test)]
#[path = "agent_api_tests.rs"]
mod tests;
