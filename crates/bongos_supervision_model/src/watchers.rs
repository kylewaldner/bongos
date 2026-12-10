//! Watcher declarations: the TOML files under `watchers/`, their parsing and validation.

use std::collections::BTreeMap;
use std::path::{Component, Path};

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Builtin {
    Stall,
    DeadProcess,
    Halt,
    LowDisk,
    MissingDrive,
    Heartbeat,
    QueueExhausted,
    WaitingTooLong,
    StuckHolder,
    Overrun,
    Starved,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Watches {
    Project,
    Lane,
    Run,
    Location,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Report,
    Alert,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum To {
    Healer,
    Environment,
    Person,
}

/// What a line is about.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    Project,
    Run(String),
    Lane(String),
    Location(String),
}

impl Target {
    pub fn id(&self) -> &str {
        match self {
            Target::Project => "",
            Target::Run(id) | Target::Lane(id) | Target::Location(id) => id,
        }
    }
}

/// A built-in watcher: its name, what it can watch and the threshold keys it reads.
pub struct BuiltinInfo {
    pub builtin: Builtin,
    pub name: &'static str,
    pub watches: &'static [Watches],
    pub threshold_keys: &'static [&'static str],
}

pub const BUILTINS: [BuiltinInfo; 11] = [
    BuiltinInfo {
        builtin: Builtin::Stall,
        name: "stall",
        watches: &[Watches::Run],
        threshold_keys: &["minutes"],
    },
    BuiltinInfo {
        builtin: Builtin::DeadProcess,
        name: "dead-process",
        watches: &[Watches::Run, Watches::Lane, Watches::Project],
        threshold_keys: &[],
    },
    BuiltinInfo {
        builtin: Builtin::Halt,
        name: "halt",
        watches: &[Watches::Run, Watches::Lane],
        threshold_keys: &[],
    },
    BuiltinInfo {
        builtin: Builtin::LowDisk,
        name: "low-disk",
        watches: &[Watches::Location],
        threshold_keys: &["min_bytes", "min_percent", "rearm_percent"],
    },
    BuiltinInfo {
        builtin: Builtin::MissingDrive,
        name: "missing-drive",
        watches: &[Watches::Location],
        threshold_keys: &[],
    },
    BuiltinInfo {
        builtin: Builtin::Heartbeat,
        name: "heartbeat",
        watches: &[Watches::Project],
        threshold_keys: &["minutes"],
    },
    BuiltinInfo {
        builtin: Builtin::QueueExhausted,
        name: "queue-exhausted",
        watches: &[Watches::Project],
        threshold_keys: &[],
    },
    BuiltinInfo {
        builtin: Builtin::WaitingTooLong,
        name: "waiting-too-long",
        watches: &[Watches::Run],
        threshold_keys: &["hours"],
    },
    BuiltinInfo {
        builtin: Builtin::StuckHolder,
        name: "stuck-holder",
        watches: &[Watches::Run],
        threshold_keys: &["hours"],
    },
    BuiltinInfo {
        builtin: Builtin::Overrun,
        name: "overrun",
        watches: &[Watches::Run],
        threshold_keys: &[],
    },
    BuiltinInfo {
        builtin: Builtin::Starved,
        name: "starved",
        watches: &[Watches::Project],
        threshold_keys: &[],
    },
];

/// Names kept for later built-ins; they are not known yet.
pub const RESERVED: [&str; 0] = [];

impl Builtin {
    pub fn from_name(name: &str) -> Option<Builtin> {
        BUILTINS
            .iter()
            .find(|info| info.name == name)
            .map(|info| info.builtin)
    }

    pub fn info(self) -> &'static BuiltinInfo {
        BUILTINS
            .iter()
            .find(|info| info.builtin == self)
            .expect("every built-in is listed")
    }

    pub fn name(self) -> &'static str {
        self.info().name
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ErrorKind {
    Syntax(String),
    UnknownKey(String),
    BadValue(String),
    UseXorProgram,
    UnknownBuiltin(String),
    ProgramOutsideWatchers(String),
    UnknownThreshold { builtin: String, key: String },
    HealerOnNonRun { builtin: String },
}

/// A problem in a declaration, with the file and the 1-based line of the offending key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DeclarationError {
    pub file: String,
    pub line: usize,
    pub kind: ErrorKind,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Declaration {
    pub file: String,
    pub enabled: bool,
    pub use_builtin: Option<String>,
    pub program: Option<String>,
    pub watches: Option<Watches>,
    pub only_workflows: Vec<String>,
    pub only_lanes: Vec<String>,
    pub interval_seconds: Option<u64>,
    pub severity: Option<Severity>,
    pub to: Option<To>,
    pub thresholds: BTreeMap<String, f64>,
    /// Line of each key, by dotted path (`to`, `thresholds.minutes`).
    pub lines: BTreeMap<String, usize>,
}

const TOP_KEYS: [&str; 9] = [
    "enabled",
    "use",
    "program",
    "watches",
    "only",
    "interval_seconds",
    "severity",
    "to",
    "thresholds",
];

fn find_line(text: &str, key: &str, from: usize) -> Option<usize> {
    text.lines()
        .enumerate()
        .skip(from)
        .find_map(|(index, line)| {
            let line = line.trim();
            let header = line
                .strip_prefix('[')
                .and_then(|rest| rest.split_once(']'))
                .is_some_and(|(name, _)| name.trim() == key);
            let assignment = line
                .strip_prefix(key)
                .is_some_and(|rest| rest.trim_start().starts_with('='));
            (header || assignment).then_some(index + 1)
        })
}

/// Parses a declaration; `file` is the name carried by every error.
pub fn parse(file: &str, text: &str) -> Result<Declaration, Vec<DeclarationError>> {
    let table: toml::Table = text.parse().map_err(|error: toml::de::Error| {
        let line = error
            .span()
            .map(|span| text[..span.start.min(text.len())].matches('\n').count() + 1)
            .unwrap_or(1);
        vec![DeclarationError {
            file: file.into(),
            line,
            kind: ErrorKind::Syntax(error.message().to_string()),
        }]
    })?;
    let mut errors = Vec::new();
    let mut decl = Declaration {
        file: file.into(),
        enabled: true,
        ..Declaration::default()
    };
    let mut err = |line: usize, kind: ErrorKind| {
        errors.push(DeclarationError {
            file: file.into(),
            line,
            kind,
        })
    };
    for (key, value) in &table {
        let line = find_line(text, key, 0).unwrap_or(1);
        decl.lines.insert(key.clone(), line);
        let bad = |what: &str| ErrorKind::BadValue(format!("`{key}` must be {what}"));
        match (key.as_str(), value) {
            ("enabled", toml::Value::Boolean(b)) => decl.enabled = *b,
            ("use", toml::Value::String(s)) => decl.use_builtin = Some(s.clone()),
            ("program", toml::Value::String(s)) => decl.program = Some(s.clone()),
            ("watches", toml::Value::String(s)) => {
                match serde_json::from_value(serde_json::json!(s)) {
                    Ok(w) => decl.watches = Some(w),
                    Err(_) => err(line, bad("project, lane, run or location")),
                }
            }
            ("severity", toml::Value::String(s)) => {
                match serde_json::from_value(serde_json::json!(s)) {
                    Ok(v) => decl.severity = Some(v),
                    Err(_) => err(line, bad("report or alert")),
                }
            }
            ("to", toml::Value::String(s)) => match serde_json::from_value(serde_json::json!(s)) {
                Ok(v) => decl.to = Some(v),
                Err(_) => err(line, bad("healer, environment or person")),
            },
            ("interval_seconds", toml::Value::Integer(n)) if *n > 0 => {
                decl.interval_seconds = Some(*n as u64)
            }
            ("only", toml::Value::Table(only)) => {
                for (sub, list) in only {
                    let sub_line = find_line(text, sub, line.saturating_sub(1)).unwrap_or(line);
                    let strings = list.as_array().map(|a| {
                        a.iter()
                            .filter_map(|v| v.as_str().map(String::from))
                            .collect()
                    });
                    match (sub.as_str(), strings) {
                        ("workflows", Some(v)) => decl.only_workflows = v,
                        ("lanes", Some(v)) => decl.only_lanes = v,
                        ("workflows" | "lanes", None) => err(
                            sub_line,
                            ErrorKind::BadValue(format!("`only.{sub}` must be a list")),
                        ),
                        _ => err(sub_line, ErrorKind::UnknownKey(format!("only.{sub}"))),
                    }
                }
            }
            ("thresholds", toml::Value::Table(thresholds)) => {
                for (sub, number) in thresholds {
                    let sub_line = find_line(text, sub, line).unwrap_or(line);
                    decl.lines.insert(format!("thresholds.{sub}"), sub_line);
                    match number
                        .as_float()
                        .or_else(|| number.as_integer().map(|n| n as f64))
                    {
                        Some(n) => {
                            decl.thresholds.insert(sub.clone(), n);
                        }
                        None => err(
                            sub_line,
                            ErrorKind::BadValue(format!("`thresholds.{sub}` must be a number")),
                        ),
                    }
                }
            }
            (name, _) if TOP_KEYS.contains(&name) => err(line, bad("of the right type")),
            (name, _) => err(line, ErrorKind::UnknownKey(name.into())),
        }
    }
    if errors.is_empty() {
        Ok(decl)
    } else {
        Err(errors)
    }
}

impl Declaration {
    fn line(&self, key: &str) -> usize {
        self.lines.get(key).copied().unwrap_or(1)
    }

    /// Checks the declaration against the built-ins; every error carries file and line.
    pub fn validate(&self) -> Vec<DeclarationError> {
        let mut errors = Vec::new();
        let mut err = |key: &str, kind: ErrorKind| {
            errors.push(DeclarationError {
                file: self.file.clone(),
                line: self.line(key),
                kind,
            })
        };
        let builtin = match (&self.use_builtin, &self.program) {
            (Some(_), None) | (None, Some(_)) => None,
            _ => {
                let key = if self.use_builtin.is_some() {
                    "program"
                } else {
                    "use"
                };
                err(key, ErrorKind::UseXorProgram);
                None
            }
        };
        let mut builtin = builtin;
        if let Some(name) = &self.use_builtin {
            match Builtin::from_name(name) {
                Some(found) => builtin = Some(found),
                None => err("use", ErrorKind::UnknownBuiltin(name.clone())),
            }
        }
        if let Some(program) = &self.program {
            let path = Path::new(program);
            let under = path.components().next() == Some(Component::Normal("watchers".as_ref()))
                && path.components().all(|c| matches!(c, Component::Normal(_)));
            if !under {
                err(
                    "program",
                    ErrorKind::ProgramOutsideWatchers(program.clone()),
                );
            }
        }
        if let Some(found) = builtin {
            let info = found.info();
            for key in self.thresholds.keys() {
                if !info.threshold_keys.contains(&key.as_str()) {
                    err(
                        &format!("thresholds.{key}"),
                        ErrorKind::UnknownThreshold {
                            builtin: info.name.into(),
                            key: key.clone(),
                        },
                    );
                }
            }
            if self.to == Some(To::Healer) && !info.watches.contains(&Watches::Run) {
                err(
                    "to",
                    ErrorKind::HealerOnNonRun {
                        builtin: info.name.into(),
                    },
                );
            }
        } else if self.program.is_some()
            && self.to == Some(To::Healer)
            && self.watches.is_some_and(|w| w != Watches::Run)
        {
            err(
                "to",
                ErrorKind::HealerOnNonRun {
                    builtin: "program".into(),
                },
            );
        }
        errors
    }

    pub fn builtin(&self) -> Option<Builtin> {
        self.use_builtin.as_deref().and_then(Builtin::from_name)
    }

    pub fn filter(&self) -> Filter {
        Filter {
            workflows: self.only_workflows.clone(),
            lanes: self.only_lanes.clone(),
        }
    }
}

/// The `only` restriction of a declaration; an empty list allows everything.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Filter {
    pub workflows: Vec<String>,
    pub lanes: Vec<String>,
}

impl Filter {
    pub fn applies_to_run(&self, workflow: &str, lane: &str) -> bool {
        (self.workflows.is_empty() || self.workflows.iter().any(|w| w == workflow))
            && (self.lanes.is_empty() || self.lanes.iter().any(|l| l == lane))
    }
}
