//! Pure state machine for the save, copy and move flow of scratch buffers.
//!
//! The flow has a "where" step, an optional quick project name step and a note
//! name step. It holds data only: no disk, no clock, no UI.

use bongos_scratch_model::{
    NameError, default_from_buffer_name, next_numbered, safe_component, same_name,
    validate_note_name,
};

/// What the flow is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Purpose {
    Save,
    Copy,
    Move,
}

/// A project the note can go to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectRef {
    pub id: String,
    pub name: String,
}

/// A project together with the names of its existing notes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectEntry {
    pub project: ProjectRef,
    pub notes: Vec<String>,
}

/// Everything the flow needs to know when it starts.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Setup {
    pub purpose: Purpose,
    pub projects: Vec<ProjectEntry>,
    /// Names of the existing global scratch notes.
    pub scratch_notes: Vec<String>,
    /// Names already used by projects.
    pub used_project_names: Vec<String>,
    /// The project the source note belongs to, if any.
    pub source_project: Option<ProjectRef>,
    /// The source note's current name (copy and move).
    pub source_name: Option<String>,
    /// The buffer's name (save only).
    pub buffer_name: Option<String>,
}

/// Where the note is going.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    Project {
        project: ProjectRef,
    },
    /// A project that is created quickly from just a name.
    NewProject {
        title: String,
    },
    Scratch,
}

/// The step the flow is on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Step {
    Where,
    NewProjectName,
    NoteName { target: Target },
}

/// A row of the first step.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Row {
    Project(ProjectRef),
    MakeNewProject,
    SaveAsScratchNote,
    SaveAsFile,
}

impl Row {
    /// The text shown for the row.
    pub fn label(&self) -> &str {
        match self {
            Row::Project(project) => &project.name,
            Row::MakeNewProject => "Make a new project",
            Row::SaveAsScratchNote => "Save as a scratch note",
            Row::SaveAsFile => "Save as a file",
        }
    }
}

/// Where a finished flow puts the note.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Destination {
    ProjectNote { project: ProjectRef, name: String },
    NewProject { title: String, name: String },
    ScratchNote { name: String },
    File,
}

/// What a finished flow asks the caller to do.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum FlowResult {
    Destination(Destination),
    /// Hand off to the full new project flow.
    FullSetup,
}

/// Why typed input was refused. The flow stays as it was.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refusal {
    Invalid(NameError),
    Taken { name: String },
    ProjectTaken { name: String },
}

impl Refusal {
    /// A message for the modal.
    pub fn message(&self) -> String {
        match self {
            Refusal::Invalid(error) => error.to_string(),
            Refusal::Taken { name } => format!("A note named {name} already exists here"),
            Refusal::ProjectTaken { name } => format!("A project named {name} already exists"),
        }
    }
}

/// The result of moving the flow forward.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Advance {
    Next(Flow),
    Done(FlowResult),
}

/// The state of one save, copy or move flow.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Flow {
    setup: Setup,
    step: Step,
}

impl Flow {
    /// Starts at the "where" step.
    pub fn new(setup: Setup) -> Self {
        Self {
            setup,
            step: Step::Where,
        }
    }

    pub fn purpose(&self) -> Purpose {
        self.setup.purpose
    }

    pub fn step(&self) -> &Step {
        &self.step
    }

    /// The rows of the first step for a query, matched case-insensitively.
    pub fn rows(&self, query: &str) -> Vec<Row> {
        let own = match self.setup.purpose {
            Purpose::Move => self.setup.source_project.as_ref(),
            _ => None,
        };
        let projects = self
            .setup
            .projects
            .iter()
            .map(|entry| &entry.project)
            .filter(|project| own != Some(*project))
            .map(|project| Row::Project(project.clone()));
        let fixed: &[Row] = match self.setup.purpose {
            Purpose::Save => &[Row::MakeNewProject, Row::SaveAsScratchNote, Row::SaveAsFile],
            _ => &[Row::MakeNewProject],
        };
        let query = query.to_lowercase();
        projects
            .chain(fixed.iter().cloned())
            .filter(|row| row.label().to_lowercase().contains(&query))
            .collect()
    }

    /// Picks a row of the first step.
    pub fn choose(&self, row: &Row) -> Advance {
        let step = match row {
            Row::Project(project) => Step::NoteName {
                target: Target::Project {
                    project: project.clone(),
                },
            },
            Row::MakeNewProject => Step::NewProjectName,
            Row::SaveAsScratchNote => Step::NoteName {
                target: Target::Scratch,
            },
            Row::SaveAsFile => return Advance::Done(FlowResult::Destination(Destination::File)),
        };
        Advance::Next(self.with_step(step))
    }

    /// The name used when the input is left empty.
    pub fn hint(&self) -> String {
        match &self.step {
            Step::Where => String::new(),
            Step::NewProjectName => next_numbered("project", &self.setup.used_project_names),
            Step::NoteName { target } => {
                if self.setup.purpose != Purpose::Save {
                    if let Some(name) = &self.setup.source_name {
                        return name.clone();
                    }
                }
                if self.setup.purpose == Purpose::Save {
                    if let Some(name) = self
                        .setup
                        .buffer_name
                        .as_deref()
                        .and_then(default_from_buffer_name)
                    {
                        return name;
                    }
                }
                match target {
                    Target::Project { project } => next_numbered(
                        &format!("scratch-{}", safe_component(&project.name)),
                        &self.taken(target),
                    ),
                    Target::NewProject { title } => next_numbered(
                        &format!("scratch-{}", safe_component(title)),
                        &[] as &[&str],
                    ),
                    Target::Scratch => next_numbered("scratch", &self.taken(target)),
                }
            }
        }
    }

    /// Submits typed input; empty input takes the hint. A refusal leaves the flow unchanged.
    pub fn submit(&self, input: &str) -> Result<Advance, Refusal> {
        let typed = input.trim();
        let name = if typed.is_empty() {
            self.hint()
        } else {
            typed.to_string()
        };
        validate_note_name(&name).map_err(Refusal::Invalid)?;
        match &self.step {
            Step::Where => Ok(Advance::Next(self.clone())),
            Step::NewProjectName => {
                if self
                    .setup
                    .used_project_names
                    .iter()
                    .any(|used| same_name(used, &name))
                {
                    return Err(Refusal::ProjectTaken { name });
                }
                Ok(Advance::Next(self.with_step(Step::NoteName {
                    target: Target::NewProject { title: name },
                })))
            }
            Step::NoteName { target } => {
                if self
                    .taken(target)
                    .iter()
                    .any(|taken| same_name(taken, &name))
                {
                    return Err(Refusal::Taken { name });
                }
                let destination = match target {
                    Target::Project { project } => Destination::ProjectNote {
                        project: project.clone(),
                        name,
                    },
                    Target::NewProject { title } => Destination::NewProject {
                        title: title.clone(),
                        name,
                    },
                    Target::Scratch => Destination::ScratchNote { name },
                };
                Ok(Advance::Done(FlowResult::Destination(destination)))
            }
        }
    }

    /// Asks for the full new project flow; only available on the project name step.
    pub fn full_setup(&self) -> Option<FlowResult> {
        (self.step == Step::NewProjectName).then_some(FlowResult::FullSetup)
    }

    /// Continues at the note name step once the full flow created `project`.
    pub fn project_created(&self, project: ProjectRef) -> Flow {
        self.with_step(Step::NoteName {
            target: Target::Project { project },
        })
    }

    /// Returns to the first step after the full flow was canceled.
    pub fn full_setup_canceled(&self) -> Flow {
        self.with_step(Step::Where)
    }

    /// Canceling yields nothing.
    pub fn cancel(self) -> Option<FlowResult> {
        None
    }

    fn with_step(&self, step: Step) -> Flow {
        Flow {
            setup: self.setup.clone(),
            step,
        }
    }

    fn taken(&self, target: &Target) -> Vec<String> {
        match target {
            Target::Project { project } => self
                .setup
                .projects
                .iter()
                .find(|entry| entry.project == *project)
                .map(|entry| entry.notes.clone())
                .unwrap_or_default(),
            Target::NewProject { .. } => Vec::new(),
            Target::Scratch => self.setup.scratch_notes.clone(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(name: &str) -> ProjectRef {
        ProjectRef {
            id: format!("id-{name}"),
            name: name.to_string(),
        }
    }

    fn entry(name: &str, notes: &[&str]) -> ProjectEntry {
        ProjectEntry {
            project: project(name),
            notes: notes.iter().map(|n| n.to_string()).collect(),
        }
    }

    fn setup(purpose: Purpose) -> Setup {
        Setup {
            purpose,
            projects: vec![
                entry("alpha", &["scratch-alpha-1", "Todo"]),
                entry("a/b", &[]),
            ],
            scratch_notes: vec!["scratch-1".into()],
            used_project_names: vec!["alpha".into(), "a/b".into(), "project-1".into()],
            source_project: Some(project("alpha")),
            source_name: Some("draft".into()),
            buffer_name: None,
        }
    }

    fn labels(flow: &Flow, query: &str) -> Vec<String> {
        flow.rows(query)
            .iter()
            .map(|r| r.label().to_string())
            .collect()
    }

    fn at_note(flow: &Flow, row: Row) -> Flow {
        match flow.choose(&row) {
            Advance::Next(next) => next,
            other => panic!("expected a next step, got {other:?}"),
        }
    }

    #[test]
    fn save_rows_list_projects_then_the_three_fixed_choices() {
        let flow = Flow::new(setup(Purpose::Save));
        assert_eq!(
            labels(&flow, ""),
            [
                "alpha",
                "a/b",
                "Make a new project",
                "Save as a scratch note",
                "Save as a file"
            ]
        );
    }

    #[test]
    fn query_fi_narrows_to_save_as_a_file_only() {
        let flow = Flow::new(setup(Purpose::Save));
        assert_eq!(labels(&flow, "fi"), ["Save as a file"]);
        assert_eq!(labels(&flow, "ALP"), ["alpha"]);
    }

    #[test]
    fn move_hides_the_own_project_and_copy_shows_it() {
        let moving = Flow::new(setup(Purpose::Move));
        assert_eq!(labels(&moving, ""), ["a/b", "Make a new project"]);
        let copying = Flow::new(setup(Purpose::Copy));
        assert_eq!(labels(&copying, ""), ["alpha", "a/b", "Make a new project"]);
    }

    #[test]
    fn hints_for_every_step() {
        let flow = Flow::new(setup(Purpose::Save));
        let in_alpha = at_note(&flow, Row::Project(project("alpha")));
        assert_eq!(in_alpha.hint(), "scratch-alpha-2");
        let in_slash = at_note(&flow, Row::Project(project("a/b")));
        assert_eq!(in_slash.hint(), "scratch-a-b-1");
        assert_eq!(at_note(&flow, Row::SaveAsScratchNote).hint(), "scratch-2");
        assert_eq!(at_note(&flow, Row::MakeNewProject).hint(), "project-2");
        for purpose in [Purpose::Copy, Purpose::Move] {
            let flow = Flow::new(setup(purpose));
            let next = at_note(&flow, Row::Project(project("a/b")));
            assert_eq!(next.hint(), "draft");
        }
        let mut named = setup(Purpose::Save);
        named.buffer_name = Some("*sql*".into());
        let flow = at_note(&Flow::new(named), Row::SaveAsScratchNote);
        assert_eq!(flow.hint(), "sql");
        let mut generated = setup(Purpose::Save);
        generated.buffer_name = Some("*scratch-2*".into());
        let flow = at_note(&Flow::new(generated), Row::SaveAsScratchNote);
        assert_eq!(flow.hint(), "scratch-2");
    }

    #[test]
    fn taken_and_invalid_names_are_refused_and_the_flow_is_unchanged() {
        let flow = at_note(
            &Flow::new(setup(Purpose::Save)),
            Row::Project(project("alpha")),
        );
        let before = flow.clone();
        let taken = flow.submit("todo").unwrap_err();
        assert_eq!(
            taken,
            Refusal::Taken {
                name: "todo".into()
            }
        );
        assert_eq!(taken.message(), "A note named todo already exists here");
        assert!(matches!(flow.submit("a/b"), Err(Refusal::Invalid(_))));
        assert_eq!(flow, before);
        assert_eq!(
            flow.submit("  fresh "),
            Ok(Advance::Done(FlowResult::Destination(
                Destination::ProjectNote {
                    project: project("alpha"),
                    name: "fresh".into(),
                }
            )))
        );
    }

    #[test]
    fn quick_project_name_is_refused_when_taken() {
        let flow = at_note(&Flow::new(setup(Purpose::Save)), Row::MakeNewProject);
        assert_eq!(
            flow.submit("ALPHA"),
            Err(Refusal::ProjectTaken {
                name: "ALPHA".into()
            })
        );
        let next = match flow.submit("") {
            Ok(Advance::Next(next)) => next,
            other => panic!("unexpected {other:?}"),
        };
        assert_eq!(
            next.submit("first"),
            Ok(Advance::Done(FlowResult::Destination(
                Destination::NewProject {
                    title: "project-2".into(),
                    name: "first".into(),
                }
            )))
        );
    }

    #[test]
    fn full_setup_result_and_continuing_after_the_project_is_created() {
        let flow = at_note(&Flow::new(setup(Purpose::Save)), Row::MakeNewProject);
        assert_eq!(flow.full_setup(), Some(FlowResult::FullSetup));
        assert_eq!(Flow::new(setup(Purpose::Save)).full_setup(), None);
        let created = flow.project_created(project("beta"));
        assert_eq!(created.hint(), "scratch-beta-1");
        assert_eq!(flow.full_setup_canceled().step(), &Step::Where);
    }

    #[test]
    fn cancel_yields_nothing() {
        assert_eq!(Flow::new(setup(Purpose::Save)).cancel(), None);
        let flow = at_note(&Flow::new(setup(Purpose::Save)), Row::SaveAsScratchNote);
        assert_eq!(flow.cancel(), None);
    }
}
