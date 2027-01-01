//! The data of the definitions check: the files it reads, the problems it finds, and the text and
//! JSON reports it prints. Pure; no filesystem, no clock.

use std::collections::BTreeMap;
use std::sync::Mutex;

pub use bongos_project_repo_model::{Diagnostic, MachineDependence, Severity, Span};
use serde_json::{Map, Value, json};

/// The checkout-relative files of the definitions, read through a counter so a test can see that
/// each file is read once.
#[derive(Default)]
pub struct DefinitionFiles {
    files: BTreeMap<String, Vec<u8>>,
    reads: Mutex<BTreeMap<String, usize>>,
    skipped: Vec<(String, String)>,
}

impl DefinitionFiles {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn insert(&mut self, path: impl Into<String>, bytes: impl Into<Vec<u8>>) {
        self.files.insert(path.into(), bytes.into());
    }

    /// Records a file the reader left out, with the reason, so a check of these files can report
    /// it as a problem of its own.
    pub fn skip(&mut self, path: impl Into<String>, reason: impl Into<String>) {
        self.skipped.push((path.into(), reason.into()));
    }

    /// The files left out and why, in the order they were recorded.
    pub fn skipped(&self) -> &[(String, String)] {
        &self.skipped
    }

    /// The bytes of `path`, counting one read of it when it exists.
    pub fn read(&self, path: &str) -> Option<&[u8]> {
        let bytes = self.files.get(path)?;
        if let Ok(mut reads) = self.reads.lock() {
            *reads.entry(path.to_string()).or_insert(0) += 1;
        }
        Some(bytes.as_slice())
    }

    /// Every path, sorted.
    pub fn paths(&self) -> Vec<&str> {
        self.files.keys().map(String::as_str).collect()
    }

    pub fn len(&self) -> usize {
        self.files.len()
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// The number of reads of all files together.
    pub fn reads(&self) -> usize {
        self.reads
            .lock()
            .map(|reads| reads.values().sum())
            .unwrap_or(0)
    }

    /// The number of reads of `path`.
    pub fn reads_of(&self, path: &str) -> usize {
        self.reads
            .lock()
            .map(|reads| reads.get(path).copied().unwrap_or(0))
            .unwrap_or(0)
    }
}

/// Where a problem belongs; the order is the order of the report.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Group {
    Definitions,
    Machine,
    HostedOffline,
}

impl Group {
    /// The name in the JSON `group` field.
    pub fn name(self) -> &'static str {
        match self {
            Group::Definitions => "definitions",
            Group::Machine => "machine",
            Group::HostedOffline => "hosted-offline",
        }
    }

    fn heading(self) -> &'static str {
        match self {
            Group::Definitions => "Definitions",
            Group::Machine => "Depends on this machine",
            Group::HostedOffline => "Hosted set-up (offline check)",
        }
    }
}

/// The folder every finding's file is relative to.
pub const DEFINITIONS_DIR: &str = "definitions";

/// The file a report shows for `diagnostic`: `definitions/<file>`, or `definitions` for the folder
/// itself (an empty file).
pub fn shown_file(diagnostic: &Diagnostic) -> String {
    if diagnostic.file.is_empty() {
        DEFINITIONS_DIR.to_string()
    } else {
        format!("{DEFINITIONS_DIR}/{}", diagnostic.file)
    }
}

/// The line a report shows for `diagnostic`, when it has one.
pub fn shown_line(diagnostic: &Diagnostic) -> Option<u32> {
    diagnostic.span.map(|span| span.line)
}

/// A checkout-relative path (`definitions/x`, or `definitions` itself) relative to `definitions/`,
/// as a finding names its file. A path outside `definitions/` is returned as it is.
pub fn definitions_relative(path: &str) -> &str {
    if path == DEFINITIONS_DIR {
        return "";
    }
    path.strip_prefix(DEFINITIONS_DIR)
        .and_then(|rest| rest.strip_prefix('/'))
        .unwrap_or(path)
}

/// The text line of one problem: `file:line: rule: message`, or `file: rule: message` with no
/// line.
pub fn problem_line(diagnostic: &Diagnostic) -> String {
    let file = shown_file(diagnostic);
    match shown_line(diagnostic) {
        Some(line) => format!("{file}:{line}: {}: {}", diagnostic.rule, diagnostic.message),
        None => format!("{file}: {}: {}", diagnostic.rule, diagnostic.message),
    }
}

/// The printed fields of a problem, in sort order: group, shown file, line, rule, message.
fn print_key(group: Group, diagnostic: &Diagnostic) -> (Group, String, Option<u32>, &str, &str) {
    (
        group,
        shown_file(diagnostic),
        shown_line(diagnostic),
        &diagnostic.rule,
        &diagnostic.message,
    )
}

/// What the check does not look at, by default.
pub const DEFAULT_NOT_CHECKED: [&str; 8] = [
    "token reach",
    "secrets",
    "repository settings",
    "workflow files on the host",
    "project repository remote",
    "change-relative landing checks",
    "usage-dependent start rules",
    "files outside definitions/",
];

/// The machine checks that are not run by default.
pub const DEFAULT_MACHINE_NOT_RUN: [&str; 10] = [
    "mcp-servers",
    "spread-limit",
    "profile-layer",
    "installed-profiles",
    "protected-locations",
    "repositories-valid",
    "agent-clis",
    "mcp-exclude",
    "program-interpreters",
    "open-projects",
];

/// The process exit code of the command.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExitClass {
    Clean = 0,
    Problems = 1,
    CannotRun = 2,
}

impl ExitClass {
    pub fn code(self) -> i32 {
        self as i32
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Report {
    pub checkout: String,
    /// Sorted by the printed fields (group, shown file, line with unknown first, rule, message),
    /// without two entries whose printed fields are equal.
    pub problems: Vec<(Group, Diagnostic)>,
    pub machine_checks_ran: Vec<String>,
    pub machine_checks_not_run: Vec<String>,
    pub not_checked: Vec<String>,
}

impl Report {
    pub fn new(
        checkout: impl Into<String>,
        mut problems: Vec<(Group, Diagnostic)>,
        machine_checks_ran: Vec<String>,
        machine_checks_not_run: Vec<String>,
        not_checked: Vec<String>,
    ) -> Self {
        problems.sort_by(|(a_group, a), (b_group, b)| {
            print_key(*a_group, a).cmp(&print_key(*b_group, b))
        });
        problems.dedup_by(|(later_group, later), (earlier_group, earlier)| {
            print_key(*later_group, later) == print_key(*earlier_group, earlier)
        });
        Self {
            checkout: checkout.into(),
            problems,
            machine_checks_ran,
            machine_checks_not_run,
            not_checked,
        }
    }

    /// The number of problems in `group`.
    pub fn count(&self, group: Group) -> usize {
        self.in_group(group).count()
    }

    /// The problems of `group`, in report order.
    pub fn in_group(&self, group: Group) -> impl Iterator<Item = &Diagnostic> {
        self.problems
            .iter()
            .filter(move |(of, _)| *of == group)
            .map(|(_, diagnostic)| diagnostic)
    }

    pub fn is_clean(&self) -> bool {
        self.problems.is_empty()
    }

    pub fn exit_class(&self) -> ExitClass {
        if self.is_clean() {
            ExitClass::Clean
        } else {
            ExitClass::Problems
        }
    }
}

/// The report as text: problems by group, what was not checked, what ran, and a last line.
pub fn render_text(report: &Report) -> String {
    let mut out = String::new();
    for group in [Group::Definitions, Group::Machine, Group::HostedOffline] {
        if report.count(group) == 0 {
            continue;
        }
        out.push_str(group.heading());
        out.push('\n');
        for problem in report.in_group(group) {
            out.push_str(&problem_line(problem));
            out.push('\n');
        }
        out.push('\n');
    }
    for (heading, items) in [
        ("Not checked (needs GitHub)", &report.not_checked),
        ("Machine checks run", &report.machine_checks_ran),
        ("Machine checks not run", &report.machine_checks_not_run),
    ] {
        out.push_str(heading);
        out.push('\n');
        for item in items {
            out.push_str(&format!("  {item}\n"));
        }
        out.push('\n');
    }
    if report.is_clean() {
        out.push_str("definitions are clean\n");
    } else {
        out.push_str(&format!(
            "{} problems (definitions {}, machine {}, hosted offline {})\n",
            report.problems.len(),
            report.count(Group::Definitions),
            report.count(Group::Machine),
            report.count(Group::HostedOffline),
        ));
    }
    out
}

/// The report as one pretty JSON document with its keys in a fixed order.
pub fn render_json(report: &Report) -> String {
    let problems: Vec<Value> = report
        .problems
        .iter()
        .map(|(group, problem)| {
            json!({
                "file": shown_file(problem),
                "line": shown_line(problem),
                "rule": problem.rule,
                "message": problem.message,
                "group": group.name(),
            })
        })
        .collect();
    let mut document = Map::new();
    document.insert("schema".into(), json!("definitions-check 1"));
    document.insert("checkout".into(), json!(report.checkout));
    document.insert("clean".into(), json!(report.is_clean()));
    document.insert("problems".into(), Value::Array(problems));
    document.insert(
        "counts".into(),
        json!({
            "definitions": report.count(Group::Definitions),
            "machine": report.count(Group::Machine),
            "hosted_offline": report.count(Group::HostedOffline),
        }),
    );
    document.insert(
        "machine_checks".into(),
        json!({
            "ran": report.machine_checks_ran,
            "not_run": report.machine_checks_not_run,
        }),
    );
    document.insert("not_checked".into(), json!(report.not_checked));
    format!("{:#}\n", Value::Object(document))
}

#[cfg(test)]
mod tests;
