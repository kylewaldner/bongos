//! Scheduler adapters: a small TOML description of how to install a timer on one operating
//! system's scheduler (which files to write, which commands to run, how to read the state),
//! and the pure rendering of an adapter for one trigger of one project. Nothing here reads a
//! file, starts a process or looks at the clock; the caller supplies the context and runs the
//! commands.
//!
//! The templates use a closed list of tokens. Values are escaped for the kind of text they
//! land in (`quote = "systemd"` or `"xml"` for a file, none for an argv, which no shell reads),
//! so a name holding a quote cannot break a unit file or a plist. The names that make up a
//! unit name or a label are reduced to `[a-z0-9-]`.

use std::collections::BTreeMap;
use std::fmt;

use serde::{Deserialize, Serialize};

use crate::format::ProfileProblem;

/// The schema number of an adapter file.
pub const SCHEMA: u32 = 1;

/// The adapters this app ships, by name, with their text.
const SHIPPED: [(&str, &str); 2] = [
    (
        "systemd-user",
        include_str!("../../../assets/project_profile/schedulers/systemd-user.toml"),
    ),
    (
        "launchd-agent",
        include_str!("../../../assets/project_profile/schedulers/launchd-agent.toml"),
    ),
];

/// The shipped adapters, in the order they are tried when a profile names none.
pub fn shipped() -> Vec<Adapter> {
    SHIPPED
        .iter()
        .filter_map(|(name, text)| parse_adapter(&format!("{name}.toml"), text).ok())
        .collect()
}

/// The text of the shipped adapter `name`.
pub fn shipped_text(name: &str) -> Option<&'static str> {
    SHIPPED
        .iter()
        .find(|(shipped, _)| *shipped == name)
        .map(|(_, text)| *text)
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Adapter {
    pub schema: u32,
    pub name: String,
    /// `linux` or `macos`, as `std::env::consts::OS` spells them.
    pub os: String,
    /// Argv lists; the adapter is available when every one exits 0.
    #[serde(default)]
    pub detect: Vec<Vec<String>>,
    /// Template of the unit name (`{project}`, `{profile}` and `{trigger}` only).
    pub unit: String,
    #[serde(default, rename = "file")]
    pub files: Vec<FileSpec>,
    pub slot: SlotSpec,
    pub commands: Commands,
    #[serde(default)]
    pub logged_out: Option<LoggedOut>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FileSpec {
    pub path: String,
    pub template: String,
    #[serde(default)]
    pub quote: Quote,
}

/// How values are escaped in a file.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Quote {
    /// Plain text of a systemd unit.
    #[default]
    Systemd,
    Xml,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SlotSpec {
    /// A slot at a time of day.
    pub at: String,
    /// A slot at a time of a weekday.
    pub at_day: String,
    /// A slot every N seconds; an empty template means the scheduler cannot express it.
    pub every: String,
    pub join: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Commands {
    pub activate: Vec<Vec<String>>,
    pub deactivate: Vec<Vec<String>>,
    #[serde(default)]
    pub after_remove: Vec<Vec<String>>,
    pub status: Vec<String>,
    pub enabled_pattern: String,
    pub next_pattern: String,
}

/// Whether timers run while the user is logged out, and how to change it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LoggedOut {
    pub query: Vec<String>,
    pub on_pattern: String,
    pub enable: Vec<String>,
    pub disable: Vec<String>,
}

const BASE_TOKENS: [&str; 10] = [
    "unit",
    "label",
    "trigger",
    "project",
    "project_name",
    "profile",
    "home",
    "xdg_config_home",
    "user",
    "uid",
];
const TEMPLATE_TOKENS: [&str; 4] = ["exec_quoted", "exec_xml", "slots", "catch_up"];
const CLOCK_TOKENS: [&str; 6] = ["HH", "MM", "H", "M", "Dow", "dow_num"];

#[derive(Clone, Copy, PartialEq, Eq)]
enum Field {
    Unit,
    Path,
    Template,
    SlotAt,
    SlotEvery,
    /// Commands that run after a file is written or removed.
    Command,
    /// Commands that read state.
    Query,
}

impl Field {
    fn allows(self, token: &str) -> bool {
        match self {
            Self::Unit => matches!(token, "project" | "profile" | "trigger"),
            Self::Path | Self::Query => BASE_TOKENS.contains(&token),
            Self::Template => BASE_TOKENS.contains(&token) || TEMPLATE_TOKENS.contains(&token),
            Self::SlotAt => BASE_TOKENS.contains(&token) || CLOCK_TOKENS.contains(&token),
            Self::SlotEvery => BASE_TOKENS.contains(&token) || token == "seconds",
            Self::Command => BASE_TOKENS.contains(&token) || token == "file",
        }
    }
}

/// The names of the tokens in `text`, or the text from an unclosed brace.
fn tokens_of(text: &str) -> Result<Vec<&str>, String> {
    let mut names = Vec::new();
    let mut rest = text;
    while let Some(open) = rest.find('{') {
        let after = &rest[open + 1..];
        let Some(close) = after.find('}') else {
            return Err(format!("`{}` has no closing brace", &rest[open..]));
        };
        names.push(&after[..close]);
        rest = &after[close + 1..];
    }
    Ok(names)
}

fn check_template(text: &str, field: Field, what: &str, problems: &mut Vec<String>) {
    match tokens_of(text) {
        Err(reason) => problems.push(format!("{what}: {reason}")),
        Ok(names) => {
            for name in names {
                if !field.allows(name) {
                    problems.push(format!("{what}: token `{{{name}}}` is not available here"));
                }
            }
        }
    }
}

fn check_argv(argv: &[String], field: Field, what: &str, problems: &mut Vec<String>) {
    if argv.first().is_none_or(|program| program.is_empty()) {
        problems.push(format!("{what}: a command needs a program"));
    }
    for arg in argv {
        check_template(arg, field, what, problems);
    }
}

fn check_argvs(lists: &[Vec<String>], field: Field, what: &str, problems: &mut Vec<String>) {
    for (index, argv) in lists.iter().enumerate() {
        check_argv(argv, field, &format!("{what}[{index}]"), problems);
    }
}

fn check_pattern(pattern: &str, what: &str, problems: &mut Vec<String>) {
    if let Err(error) = regex::Regex::new(pattern) {
        problems.push(format!("{what}: bad pattern: {error}"));
    }
}

impl Adapter {
    /// Every reason this adapter cannot be used; empty when it can.
    pub fn problems(&self) -> Vec<String> {
        let mut problems = Vec::new();
        if self.schema != SCHEMA {
            problems.push(format!(
                "schema {} is not supported; this version reads schema {SCHEMA}",
                self.schema
            ));
        }
        if self.name.is_empty() || !self.name.chars().all(is_name_char) {
            problems.push("name: use only a-z, 0-9 and `-`".to_string());
        }
        if self.os.is_empty() {
            problems.push("os: needs a value".to_string());
        }
        for (index, argv) in self.detect.iter().enumerate() {
            let what = format!("detect[{index}]");
            if argv.first().is_none_or(|program| program.is_empty()) {
                problems.push(format!("{what}: a command needs a program"));
            }
            for arg in argv {
                if arg.contains('{') {
                    problems.push(format!("{what}: no token is available here"));
                }
            }
        }
        check_template(&self.unit, Field::Unit, "unit", &mut problems);
        let literal = strip_tokens(&self.unit);
        if !literal.chars().all(is_name_char) {
            problems.push("unit: the text around tokens may hold only a-z, 0-9 and `-`".into());
        }
        if self.files.is_empty() {
            problems.push("file: at least one `[[file]]` is needed".to_string());
        }
        for (index, file) in self.files.iter().enumerate() {
            let what = format!("file[{index}]");
            check_template(
                &file.path,
                Field::Path,
                &format!("{what}.path"),
                &mut problems,
            );
            if !(file.path.starts_with("{home}") || file.path.starts_with("{xdg_config_home}")) {
                problems.push(format!(
                    "{what}.path: must start with `{{home}}` or `{{xdg_config_home}}`"
                ));
            }
            check_template(
                &file.template,
                Field::Template,
                &format!("{what}.template"),
                &mut problems,
            );
        }
        check_template(&self.slot.at, Field::SlotAt, "slot.at", &mut problems);
        check_template(
            &self.slot.at_day,
            Field::SlotAt,
            "slot.at_day",
            &mut problems,
        );
        check_template(
            &self.slot.every,
            Field::SlotEvery,
            "slot.every",
            &mut problems,
        );
        let commands = &self.commands;
        check_argvs(
            &commands.activate,
            Field::Command,
            "commands.activate",
            &mut problems,
        );
        check_argvs(
            &commands.deactivate,
            Field::Command,
            "commands.deactivate",
            &mut problems,
        );
        check_argvs(
            &commands.after_remove,
            Field::Command,
            "commands.after_remove",
            &mut problems,
        );
        check_argv(
            &commands.status,
            Field::Query,
            "commands.status",
            &mut problems,
        );
        check_pattern(
            &commands.enabled_pattern,
            "commands.enabled_pattern",
            &mut problems,
        );
        check_pattern(
            &commands.next_pattern,
            "commands.next_pattern",
            &mut problems,
        );
        if let Some(logged_out) = &self.logged_out {
            check_argv(
                &logged_out.query,
                Field::Query,
                "logged_out.query",
                &mut problems,
            );
            check_argv(
                &logged_out.enable,
                Field::Query,
                "logged_out.enable",
                &mut problems,
            );
            check_argv(
                &logged_out.disable,
                Field::Query,
                "logged_out.disable",
                &mut problems,
            );
            check_pattern(
                &logged_out.on_pattern,
                "logged_out.on_pattern",
                &mut problems,
            );
        }
        problems
    }
}

fn is_name_char(c: char) -> bool {
    c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'
}

/// `text` without its `{...}` tokens.
fn strip_tokens(text: &str) -> String {
    let mut out = String::new();
    let mut rest = text;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        match rest[open..].find('}') {
            Some(close) => rest = &rest[open + close + 1..],
            None => return out,
        }
    }
    out.push_str(rest);
    out
}

/// Parses and validates an adapter file. The first problem is returned, with its line when
/// the TOML itself is wrong (line 1 otherwise).
pub fn parse_adapter(file: &str, text: &str) -> Result<Adapter, ProfileProblem> {
    let adapter: Adapter = toml::from_str(text).map_err(|error| {
        let line = error
            .span()
            .map(|span| text[..span.start.min(text.len())].matches('\n').count() + 1)
            .unwrap_or(1);
        ProfileProblem::error(file, line, error.message())
    })?;
    match adapter.problems().into_iter().next() {
        Some(reason) => Err(ProfileProblem::error(file, 1, reason)),
        None => Ok(adapter),
    }
}

/// One moment a timer fires.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Slot {
    /// At `hour:minute`, on `weekday` (0 is Sunday) or every day.
    At {
        hour: u8,
        minute: u8,
        weekday: Option<u8>,
    },
    /// Every `seconds` seconds.
    Every { seconds: u64 },
}

/// What a rendering needs to know. Nothing here is read from the machine by the renderer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Context {
    /// The project id (its first 12 hex digits).
    pub project: String,
    pub project_name: String,
    pub profile: String,
    pub trigger: String,
    /// The program and its arguments.
    pub exec: Vec<String>,
    pub slots: Vec<Slot>,
    pub catch_up: bool,
    pub home: String,
    /// `$XDG_CONFIG_HOME`, else `{home}/.config`.
    pub xdg_config_home: String,
    pub user: String,
    pub uid: u32,
}

/// The `exec` argv of a scheduled trigger.
pub fn trigger_exec(cli: &str, trigger: &str, project: &str) -> Vec<String> {
    [
        "trigger",
        "fire",
        trigger,
        "--scheduled",
        "--project",
        project,
    ]
    .into_iter()
    .map(str::to_string)
    .fold(vec![cli.to_string()], |mut argv, arg| {
        argv.push(arg);
        argv
    })
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedFile {
    pub path: String,
    pub contents: String,
}

/// An adapter rendered for one trigger.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rendered {
    pub unit: String,
    pub label: String,
    pub files: Vec<RenderedFile>,
    /// The slot lines, joined (as `{slots}` was filled for a plain-text file).
    pub slots: String,
    pub activate: Vec<Vec<String>>,
    pub deactivate: Vec<Vec<String>>,
    pub after_remove: Vec<Vec<String>>,
    pub status: Vec<String>,
    pub logged_out: Option<RenderedLoggedOut>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RenderedLoggedOut {
    pub query: Vec<String>,
    pub enable: Vec<String>,
    pub disable: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum RenderError {
    UnknownToken(String),
    Unterminated(String),
    NoSlots,
    /// The adapter has no template for this kind of slot.
    SlotNotSupported(&'static str),
    BadSlot(String),
    NoCommand,
}

impl fmt::Display for RenderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownToken(name) => write!(f, "unknown token `{{{name}}}`"),
            Self::Unterminated(text) => write!(f, "`{text}` has no closing brace"),
            Self::NoSlots => write!(f, "the trigger has no time to fire at"),
            Self::SlotNotSupported(kind) => {
                write!(f, "this scheduler cannot express a slot of kind `{kind}`")
            }
            Self::BadSlot(why) => write!(f, "bad time: {why}"),
            Self::NoCommand => write!(f, "nothing to run"),
        }
    }
}

impl std::error::Error for RenderError {}

/// How a substituted value is written.
#[derive(Clone, Copy)]
enum Mode {
    Text(Quote),
    /// A path: the names that could hold a separator are reduced to name characters.
    Path,
    /// An argument of an argv, which no shell reads.
    Argv,
}

struct Values {
    unit: String,
    label: String,
    file: Option<String>,
    context: Context,
    exec_quoted: String,
    exec_xml: String,
    slots: Option<String>,
    clock: BTreeMap<&'static str, String>,
}

impl Values {
    fn get(&self, name: &str, mode: Mode) -> Result<String, RenderError> {
        let context = &self.context;
        let named = |value: &str| match mode {
            Mode::Path => sanitize(value),
            _ => escape(value, mode),
        };
        let plain = |value: &str| escape(value, mode);
        Ok(match name {
            "unit" => self.unit.clone(),
            "label" => self.label.clone(),
            "file" => self
                .file
                .clone()
                .ok_or(RenderError::NoCommand)
                .map(|file| plain(&file))?,
            "trigger" => named(&context.trigger),
            "project" => named(&context.project),
            "profile" => named(&context.profile),
            "project_name" => plain(&context.project_name),
            "home" => plain(&context.home),
            "xdg_config_home" => plain(&context.xdg_config_home),
            "user" => plain(&context.user),
            "uid" => context.uid.to_string(),
            "exec_quoted" => self.exec_quoted.clone(),
            "exec_xml" => self.exec_xml.clone(),
            "catch_up" => context.catch_up.to_string(),
            "slots" => self
                .slots
                .clone()
                .ok_or_else(|| RenderError::UnknownToken(name.to_string()))?,
            other => match self.clock.get(other) {
                Some(value) => value.clone(),
                None => return Err(RenderError::UnknownToken(other.to_string())),
            },
        })
    }

    fn fill(&self, template: &str, mode: Mode) -> Result<String, RenderError> {
        let mut out = String::with_capacity(template.len());
        let mut rest = template;
        while let Some(open) = rest.find('{') {
            out.push_str(&rest[..open]);
            let after = &rest[open + 1..];
            let Some(close) = after.find('}') else {
                return Err(RenderError::Unterminated(rest[open..].to_string()));
            };
            out.push_str(&self.get(&after[..close], mode)?);
            rest = &after[close + 1..];
        }
        out.push_str(rest);
        Ok(out)
    }
}

/// `value` with everything but `[a-z0-9-]` replaced by `-`.
fn sanitize(value: &str) -> String {
    value
        .chars()
        .map(|c| {
            let c = c.to_ascii_lowercase();
            if is_name_char(c) { c } else { '-' }
        })
        .collect()
}

fn escape(value: &str, mode: Mode) -> String {
    match mode {
        Mode::Text(Quote::Systemd) => escape_systemd(value),
        Mode::Text(Quote::Xml) => escape_xml(value),
        Mode::Path | Mode::Argv => value.to_string(),
    }
}

fn escape_systemd(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '%' => out.push_str("%%"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out
}

/// One argument of an `ExecStart=` line: double-quoted, with `%` doubled (a unit specifier)
/// and `$` doubled (an environment reference).
fn quote_systemd_arg(arg: &str) -> String {
    let mut out = String::with_capacity(arg.len() + 2);
    out.push('"');
    for c in arg.chars() {
        match c {
            '$' => out.push_str("$$"),
            c => out.push_str(&escape_systemd(&c.to_string())),
        }
    }
    out.push('"');
    out
}

fn escape_xml(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for c in value.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&apos;"),
            // Control characters other than whitespace are not valid in XML 1.0.
            c if c.is_control() && !matches!(c, '\n' | '\r' | '\t') => {}
            c => out.push(c),
        }
    }
    out
}

const DAYS: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];

impl Adapter {
    /// Renders the adapter for `context`. Pure: the caller writes the files and runs the
    /// commands.
    pub fn render(&self, context: &Context) -> Result<Rendered, RenderError> {
        if context.slots.is_empty() {
            return Err(RenderError::NoSlots);
        }
        let mut values = Values {
            unit: String::new(),
            label: format!(
                "bongos.{}.{}.{}",
                sanitize(&context.project),
                sanitize(&context.profile),
                sanitize(&context.trigger)
            ),
            file: None,
            context: context.clone(),
            exec_quoted: context
                .exec
                .iter()
                .map(|arg| quote_systemd_arg(arg))
                .collect::<Vec<_>>()
                .join(" "),
            exec_xml: context
                .exec
                .iter()
                .map(|arg| format!("<string>{}</string>", escape_xml(arg)))
                .collect::<Vec<_>>()
                .join("\n"),
            slots: None,
            clock: BTreeMap::new(),
        };
        values.unit = values.fill(&self.unit, Mode::Path)?;

        let mut files = Vec::new();
        let mut slot_lines = None;
        for spec in &self.files {
            let path = values.fill(&spec.path, Mode::Path)?;
            let lines = self.slot_lines(&mut values, Mode::Text(spec.quote))?;
            values.slots = Some(lines.clone());
            let contents = values.fill(&spec.template, Mode::Text(spec.quote))?;
            values.slots = None;
            slot_lines.get_or_insert(lines);
            files.push(RenderedFile { path, contents });
        }

        let argvs = |lists: &[Vec<String>], values: &mut Values| {
            let mut out = Vec::new();
            for argv in lists {
                if argv.iter().any(|arg| arg.contains("{file}")) {
                    for file in &files {
                        values.file = Some(file.path.clone());
                        out.push(fill_argv(argv, values)?);
                    }
                    values.file = None;
                } else {
                    out.push(fill_argv(argv, values)?);
                }
            }
            Ok::<_, RenderError>(out)
        };
        let commands = &self.commands;
        let activate = argvs(&commands.activate, &mut values)?;
        let deactivate = argvs(&commands.deactivate, &mut values)?;
        let after_remove = argvs(&commands.after_remove, &mut values)?;
        let status = fill_argv(&commands.status, &values)?;
        let logged_out = match &self.logged_out {
            Some(logged_out) => Some(RenderedLoggedOut {
                query: fill_argv(&logged_out.query, &values)?,
                enable: fill_argv(&logged_out.enable, &values)?,
                disable: fill_argv(&logged_out.disable, &values)?,
            }),
            None => None,
        };
        Ok(Rendered {
            unit: values.unit,
            label: values.label,
            files,
            slots: slot_lines.unwrap_or_default(),
            activate,
            deactivate,
            after_remove,
            status,
            logged_out,
        })
    }

    fn slot_lines(&self, values: &mut Values, mode: Mode) -> Result<String, RenderError> {
        let mut lines = Vec::new();
        let slots = values.context.slots.clone();
        for slot in slots {
            values.clock.clear();
            let template = match slot {
                Slot::At {
                    hour,
                    minute,
                    weekday,
                } => {
                    if hour > 23 || minute > 59 {
                        return Err(RenderError::BadSlot(format!("{hour}:{minute}")));
                    }
                    values.clock.insert("HH", format!("{hour:02}"));
                    values.clock.insert("MM", format!("{minute:02}"));
                    values.clock.insert("H", hour.to_string());
                    values.clock.insert("M", minute.to_string());
                    match weekday {
                        Some(day) => {
                            let Some(name) = DAYS.get(usize::from(day)) else {
                                return Err(RenderError::BadSlot(format!("weekday {day}")));
                            };
                            values.clock.insert("Dow", name.to_string());
                            values.clock.insert("dow_num", day.to_string());
                            &self.slot.at_day
                        }
                        None => &self.slot.at,
                    }
                }
                Slot::Every { seconds } => {
                    if seconds == 0 {
                        return Err(RenderError::BadSlot("every 0 seconds".to_string()));
                    }
                    if self.slot.every.is_empty() {
                        return Err(RenderError::SlotNotSupported("every"));
                    }
                    values.clock.insert("seconds", seconds.to_string());
                    &self.slot.every
                }
            };
            lines.push(values.fill(template, mode)?);
        }
        values.clock.clear();
        Ok(lines.join(&self.slot.join))
    }
}

fn fill_argv(argv: &[String], values: &Values) -> Result<Vec<String>, RenderError> {
    if argv.is_empty() {
        return Err(RenderError::NoCommand);
    }
    argv.iter()
        .map(|arg| values.fill(arg, Mode::Argv))
        .collect()
}
