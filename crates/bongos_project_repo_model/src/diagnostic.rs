//! One finding about a file of `definitions/`: where it is, which rule produced it, how severe it
//! is and whether it depends on the machine. Pure data.

use serde::{Deserialize, Serialize};

use crate::definitions::Problem;

/// A position in a file. The column is carried but never printed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Span {
    pub line: u32,
    pub column: Option<u32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Severity {
    Error,
    Warning,
}

/// What a finding depends on besides the file itself.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum MachineDependence {
    Workflow(String),
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Diagnostic {
    /// Relative to `definitions/`; empty for the folder itself.
    pub file: String,
    pub span: Option<Span>,
    /// Left empty by producers.
    pub rule: String,
    pub severity: Severity,
    pub message: String,
    pub machine: Option<MachineDependence>,
}

impl Diagnostic {
    pub fn new(file: impl Into<String>, message: impl Into<String>) -> Self {
        Self {
            file: file.into(),
            span: None,
            rule: String::new(),
            severity: Severity::Error,
            message: message.into(),
            machine: None,
        }
    }

    pub fn at(mut self, line: u32) -> Self {
        self.span = Some(Span { line, column: None });
        self
    }

    pub fn machine_dependent_on(mut self, workflow: impl Into<String>) -> Self {
        self.machine = Some(MachineDependence::Workflow(workflow.into()));
        self
    }

    /// `problem` as a finding with no line, so [`Self::to_problem`] gives it back byte for byte.
    pub fn from_problem(problem: &Problem) -> Self {
        Self::new(problem.path.clone(), problem.reason.clone())
    }

    pub fn to_problem(&self) -> Problem {
        let reason = match self.span {
            Some(span) => format!("line {}: {}", span.line, self.message),
            None => self.message.clone(),
        };
        Problem {
            path: self.file.clone(),
            reason,
        }
    }

    /// The printed fields, in print order: file, line, rule, message.
    pub fn print_key(&self) -> (&str, Option<u32>, &str, &str) {
        (
            &self.file,
            self.span.map(|span| span.line),
            &self.rule,
            &self.message,
        )
    }

    /// Sorts by `print_key` and drops later items with an equal key.
    pub fn sort_and_dedup(items: &mut Vec<Diagnostic>) {
        items.sort_by(|a, b| a.print_key().cmp(&b.print_key()));
        items.dedup_by(|later, earlier| later.print_key() == earlier.print_key());
    }
}
