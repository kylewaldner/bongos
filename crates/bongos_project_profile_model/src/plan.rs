//! The install plan of a profile: one line per install action, in order, each saying exactly
//! what the action will do on this machine (full paths, the full command line, every variable
//! and secret name, never a value) and whether its end state already holds.
//!
//! [`build`] is pure over a snapshot of the machine ([`PlanMachine`]): the token scope, the
//! lane directories, and the state of every path [`paths_needed`] names, looked at by the
//! caller. Scripts and templates come from `files`, the profile folder the plan is made from
//! (the confirmed copy when one exists).

use std::collections::{BTreeMap, BTreeSet};

use crate::catalog::glob_matches;
use crate::confirmation::{Files, normalize, sha256_hex};
use crate::format::{Install, Profile, RunCommand, Variable};
use crate::manifest::{ActionKind, Entry, Manifest, PathState};
use crate::tokens::{TokenScope, expand};
use crate::validate::is_action_id;

/// The extension of an environment file.
pub const ENV_EXTENSION: &str = "env";

/// What the plan reads of the machine.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct PlanMachine {
    pub scope: TokenScope,
    /// `linux` or `macos`.
    pub os: String,
    /// The directories `{loc.lanes.<kind>.*.<dir>}` stands for, by `lanes.<kind>.*.<dir>`.
    pub lane_dirs: BTreeMap<String, Vec<String>>,
    /// The folder of the profile's environment files.
    pub env_dir: String,
    /// The state of each path of [`paths_needed`]; a path not here is missing.
    pub paths: BTreeMap<String, PathState>,
    /// The secrets only the engine may hold; a variable bound to one is a problem of its line.
    pub engine_only: BTreeSet<String>,
}

impl PlanMachine {
    fn state(&self, path: &str) -> PathState {
        self.paths.get(path).cloned().unwrap_or(PathState::Missing)
    }
}

/// The plan of an install.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallPlan {
    /// What does not match the profile's expected host and system; empty when it matches.
    pub machine_check: Vec<String>,
    /// The scope the plan expanded tokens with; templates are rendered with it again.
    pub scope: TokenScope,
    pub lines: Vec<PlanLine>,
}

/// Where a line stands before the install.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LineState {
    /// The action will run.
    Will,
    /// Its end state holds and an install recorded it: nothing runs.
    AlreadySatisfied,
    /// A different thing is at `path`; it is replaced only when the person chooses so.
    Replaces { path: String },
    /// What it makes is already there and no install recorded it: it is adopted, never
    /// removed by an uninstall, unless the person marks it "bongos created this".
    Exists { path: String },
}

/// How an uninstall reverses a line.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Undo {
    /// Exactly: the manifest says what was made.
    Exact,
    /// By the action's declared undo script.
    Declared,
    /// It is not reversed.
    None,
}

/// A drive a planned directory must be on.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DriveRef {
    pub name: String,
    pub mount: String,
    pub role: Option<String>,
    pub hint: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlannedDir {
    pub path: String,
    pub drive: Option<DriveRef>,
}

/// What a line's action does, with every token expanded.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Planned {
    MakeDirectory {
        dirs: Vec<PlannedDir>,
    },
    MakeLink {
        path: String,
        target: String,
    },
    WriteFile {
        path: String,
        /// The template, a path inside the profile folder.
        template: String,
        /// The sha256 of the rendered file.
        sha256: String,
    },
    SetVariable {
        scope: String,
        path: String,
        /// The whole file; it never holds a secret value.
        text: String,
        names: Vec<String>,
    },
    RunCommand {
        script: String,
        args: Vec<String>,
        cwd: Option<String>,
        skip_if: Option<String>,
        undo: Option<String>,
        continue_on_failure: bool,
        /// The command line as shown and recorded.
        text: String,
        /// The sha256 of the script in the profile folder the plan was made from.
        sha256: String,
    },
    InstallTimer {
        timer: String,
    },
}

/// One line of the plan.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlanLine {
    pub action_id: String,
    pub kind: ActionKind,
    /// The exact text shown to the person.
    pub text: String,
    pub state: LineState,
    pub undo: Undo,
    pub secret_names: Vec<String>,
    pub variable_names: Vec<String>,
    /// Why the action cannot run as written; it fails with this message.
    pub problem: Option<String>,
    pub action: Planned,
}

impl PlanLine {
    /// Whether a failure of this line lets the install go on.
    pub fn continue_on_failure(&self) -> bool {
        matches!(
            self.action,
            Planned::RunCommand {
                continue_on_failure: true,
                ..
            }
        )
    }
}

/// The paths whose state [`build`] reads.
pub fn paths_needed(profile: &Profile, files: &Files, machine: &PlanMachine) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for action in &profile.install {
        let (planned, _) = resolve(profile, files, machine, action);
        match planned {
            Some(Planned::MakeDirectory { dirs }) => {
                out.extend(dirs.into_iter().map(|dir| dir.path))
            }
            Some(Planned::MakeLink { path, .. })
            | Some(Planned::WriteFile { path, .. })
            | Some(Planned::SetVariable { path, .. }) => {
                out.insert(path);
            }
            Some(Planned::RunCommand { .. }) | Some(Planned::InstallTimer { .. }) | None => {}
        }
    }
    out
}

/// The plan of installing `profile` on `machine`, given what `manifest` (the profile's
/// manifest on this machine, if any) recorded. `files` is the profile folder scripts and
/// templates come from.
pub fn build(
    profile: &Profile,
    files: &Files,
    manifest: Option<&Manifest>,
    machine: &PlanMachine,
) -> InstallPlan {
    let lines = profile
        .install
        .iter()
        .map(|action| line(profile, files, manifest, machine, action))
        .collect();
    InstallPlan {
        machine_check: machine_check(profile, machine),
        scope: machine.scope.clone(),
        lines,
    }
}

fn machine_check(profile: &Profile, machine: &PlanMachine) -> Vec<String> {
    let mut problems = Vec::new();
    if let Some(host) = &profile.expects.host
        && !glob_matches(host, &machine.scope.host)
    {
        problems.push(format!(
            "project profile expects host {host}; this is {}",
            machine.scope.host
        ));
    }
    if let Some(os) = &profile.expects.os
        && !os.eq_ignore_ascii_case(&machine.os)
    {
        problems.push(format!(
            "project profile expects os {os}; this is {}",
            machine.os
        ));
    }
    problems
}

fn kind_of(action: &Install) -> ActionKind {
    if action.make_directory.is_some() {
        ActionKind::MakeDirectory
    } else if action.make_link.is_some() {
        ActionKind::MakeLink
    } else if action.write_file.is_some() {
        ActionKind::WriteFile
    } else if action.set_variable.is_some() {
        ActionKind::SetVariable
    } else if action.install_timer.is_some() {
        ActionKind::InstallTimer
    } else {
        ActionKind::RunCommand
    }
}

fn line(
    profile: &Profile,
    files: &Files,
    manifest: Option<&Manifest>,
    machine: &PlanMachine,
    action: &Install,
) -> PlanLine {
    let kind = kind_of(action);
    let entry = manifest.and_then(|manifest| manifest.entry(&action.id));
    let (planned, mut problem) = resolve(profile, files, machine, action);
    // The id names files beside the manifest; an id that validation would refuse never runs.
    if !is_action_id(&action.id) {
        problem = Some(format!("install id `{}` is not [a-z0-9-]+", action.id));
    }
    let Some(planned) = planned else {
        return PlanLine {
            action_id: action.id.clone(),
            kind,
            text: format!("{} {}", kind.label(), action.id),
            state: LineState::Will,
            undo: Undo::None,
            secret_names: Vec::new(),
            variable_names: Vec::new(),
            problem: problem.or_else(|| Some("the action names nothing to do".to_string())),
            action: Planned::InstallTimer {
                timer: String::new(),
            },
        };
    };
    let mut secret_names = Vec::new();
    let mut variable_names = Vec::new();
    let (text, state, undo) = match &planned {
        Planned::MakeDirectory { dirs } => {
            let paths: Vec<&str> = dirs.iter().map(|dir| dir.path.as_str()).collect();
            let all_there =
                !paths.is_empty() && paths.iter().all(|path| machine.state(path).is_directory());
            let state = if all_there {
                held(entry, paths.join(", "))
            } else {
                LineState::Will
            };
            (
                format!("make directory {}", paths.join(", ")),
                state,
                Undo::Exact,
            )
        }
        Planned::MakeLink { path, target } => {
            let state = match machine.state(path) {
                PathState::Missing => LineState::Will,
                PathState::Link { target: found, .. } if found == *target => {
                    held(entry, path.clone())
                }
                _ => LineState::Replaces { path: path.clone() },
            };
            (format!("make link {path} -> {target}"), state, Undo::Exact)
        }
        Planned::WriteFile {
            path,
            template,
            sha256,
        } => {
            let state = match machine.state(path) {
                PathState::Missing => LineState::Will,
                PathState::File { sha256: found } if found == *sha256 => held(entry, path.clone()),
                _ => LineState::Replaces { path: path.clone() },
            };
            (
                format!("write file {path} from {template}"),
                state,
                Undo::Exact,
            )
        }
        Planned::SetVariable {
            scope,
            path,
            text,
            names,
        } => {
            let ours = entry.is_some_and(|entry| entry.state.is_done());
            let state = match machine.state(path) {
                PathState::File { sha256 } if ours && sha256 == sha256_hex(text.as_bytes()) => {
                    LineState::AlreadySatisfied
                }
                _ => LineState::Will,
            };
            let mut shown = Vec::new();
            for variable in in_scope(profile, scope) {
                match &variable.secret {
                    Some(secret) => {
                        if machine.engine_only.contains(secret) {
                            problem = Some(format!(
                                "variable {} is bound to the engine-only secret {secret}, which \
                                 no node may get",
                                variable.name
                            ));
                        }
                        secret_names.push(secret.clone());
                        shown.push(format!("{} (from secret {secret})", variable.name));
                    }
                    None if variable.unset == Some(true) => {
                        shown.push(format!("{} (unset)", variable.name))
                    }
                    None if variable.path_add.is_some() => {
                        shown.push(format!("{} (added to)", variable.name))
                    }
                    None => shown.push(variable.name.clone()),
                }
            }
            variable_names = names.clone();
            (
                format!(
                    "set variables of scope {scope} in {path}: {}",
                    if shown.is_empty() {
                        "none".to_string()
                    } else {
                        shown.join(", ")
                    }
                ),
                state,
                Undo::Exact,
            )
        }
        Planned::RunCommand {
            skip_if,
            undo,
            cwd,
            text,
            sha256,
            ..
        } => {
            let done_before = entry.is_some_and(|entry| {
                entry.state.is_done()
                    && entry
                        .command
                        .as_ref()
                        .is_some_and(|command| command.text == *text && command.sha256 == *sha256)
            });
            let state = if skip_if.is_none() && done_before {
                LineState::AlreadySatisfied
            } else {
                LineState::Will
            };
            let mut shown = format!("run {text}");
            if let Some(cwd) = cwd {
                shown.push_str(&format!(" in {cwd}"));
            }
            if let Some(skip_if) = skip_if {
                shown.push_str(&format!(" (skipped when {skip_if} succeeds)"));
            }
            match undo {
                Some(undo) => shown.push_str(&format!(" (undo: {undo})")),
                None => shown.push_str(" (no undo)"),
            }
            let undo = if undo.is_some() {
                Undo::Declared
            } else {
                Undo::None
            };
            (shown, state, undo)
        }
        Planned::InstallTimer { timer } => {
            let mut shown = format!("install timer {timer}");
            let logged_out = profile
                .timers
                .get(timer)
                .is_some_and(|timer| timer.logged_out == Some(true));
            if logged_out && machine.os.eq_ignore_ascii_case("macos") {
                shown.push_str(" (on macOS timers run only while you are logged in)");
            }
            (shown, LineState::Will, Undo::Exact)
        }
    };
    secret_names.sort();
    secret_names.dedup();
    PlanLine {
        action_id: action.id.clone(),
        kind,
        text,
        state,
        undo,
        secret_names,
        variable_names,
        problem,
        action: planned,
    }
}

/// The state of a line whose end state holds: recorded as done by an install, or there before
/// any install recorded it. An entry that did not end well is run again to settle it.
fn held(entry: Option<&Entry>, path: String) -> LineState {
    match entry {
        Some(entry) if entry.state.is_done() => LineState::AlreadySatisfied,
        Some(_) => LineState::Will,
        None => LineState::Exists { path },
    }
}

/// The variables of `scope`, in the profile's order.
fn in_scope<'a>(profile: &'a Profile, scope: &'a str) -> impl Iterator<Item = &'a Variable> {
    profile
        .variable
        .iter()
        .filter(move |variable| variable.scope == scope)
}

/// The expanded action, or why it cannot be planned. A problem may come with an action, which
/// then fails with it.
fn resolve(
    profile: &Profile,
    files: &Files,
    machine: &PlanMachine,
    action: &Install,
) -> (Option<Planned>, Option<String>) {
    let scope = &machine.scope;
    if let Some(items) = &action.make_directory {
        let mut dirs = Vec::new();
        let mut problem = None;
        for item in items {
            match directories(profile, machine, item) {
                Ok(found) => dirs.extend(found),
                Err(error) => {
                    problem.get_or_insert(error);
                }
            }
        }
        if problem.is_none()
            && let Some(dir) = dirs.iter().find(|dir| {
                let state = machine.state(&dir.path);
                !state.is_directory() && state != PathState::Missing
            })
        {
            problem = Some(format!("{} exists and is not a directory", dir.path));
        }
        return (Some(Planned::MakeDirectory { dirs }), problem);
    }
    if let Some(name) = &action.make_link {
        let Some(link) = profile.links.get(name) else {
            return (None, Some(format!("link '{name}' is not in [links]")));
        };
        return match (expand(&link.path, scope), expand(&link.target, scope)) {
            (Ok(path), Ok(target)) => {
                let problem = absolute(&path).err();
                (Some(Planned::MakeLink { path, target }), problem)
            }
            (Err(error), _) | (_, Err(error)) => (None, Some(format!("link '{name}': {error}"))),
        };
    }
    if let Some(write) = &action.write_file {
        let path = match expand(&write.path, scope) {
            Ok(path) => path,
            Err(error) => return (None, Some(format!("write_file path: {error}"))),
        };
        let (sha256, problem) = match render(files, &write.template, scope) {
            Ok(bytes) => (sha256_hex(&bytes), absolute(&path).err()),
            Err(error) => (String::new(), Some(error)),
        };
        return (
            Some(Planned::WriteFile {
                path,
                template: write.template.clone(),
                sha256,
            }),
            problem,
        );
    }
    if let Some(variable_scope) = &action.set_variable {
        let path = format!(
            "{}/{}.{ENV_EXTENSION}",
            machine.env_dir.trim_end_matches('/'),
            env_file_stem(variable_scope)
        );
        let (text, names, mut problem) = match env_text(profile, variable_scope, scope) {
            Ok((text, names)) => (text, names, None),
            Err(error) => (String::new(), Vec::new(), Some(error)),
        };
        if !machine.env_dir.starts_with('/') {
            problem.get_or_insert(format!(
                "the folder of environment files `{}` is not an absolute path",
                machine.env_dir
            ));
        }
        return (
            Some(Planned::SetVariable {
                scope: variable_scope.clone(),
                path,
                text,
                names,
            }),
            problem,
        );
    }
    if let Some(timer) = &action.install_timer {
        return (
            Some(Planned::InstallTimer {
                timer: timer.clone(),
            }),
            None,
        );
    }
    if let Some(command) = &action.run_command {
        return run_command(files, scope, command);
    }
    (None, None)
}

fn run_command(
    files: &Files,
    scope: &TokenScope,
    command: &RunCommand,
) -> (Option<Planned>, Option<String>) {
    let mut problem = None;
    let mut inside = |script: &str| -> String {
        match normalize(script) {
            Some(path) if files.contains_key(&path) => path,
            Some(path) => {
                problem.get_or_insert(format!("script {script} is not in the profile folder"));
                path
            }
            None => {
                problem.get_or_insert(format!(
                    "script {script} is outside the profile folder; only a script inside it runs"
                ));
                script.to_string()
            }
        }
    };
    let script = inside(&command.script);
    let skip_if = command.skip_if.as_deref().map(&mut inside);
    let undo = command.undo.as_deref().map(&mut inside);
    let mut args = Vec::new();
    for arg in &command.args {
        match expand(arg, scope) {
            Ok(arg) => args.push(arg),
            Err(error) => {
                problem.get_or_insert(format!("argument {arg}: {error}"));
                args.push(arg.clone());
            }
        }
    }
    let cwd = match command.cwd.as_deref().map(|cwd| expand(cwd, scope)) {
        Some(Ok(cwd)) => Some(cwd),
        Some(Err(error)) => {
            problem.get_or_insert(format!("cwd: {error}"));
            None
        }
        None => None,
    };
    let sha256 = files
        .get(&script)
        .map(|bytes| sha256_hex(bytes))
        .unwrap_or_default();
    let text = std::iter::once(script.as_str())
        .chain(args.iter().map(String::as_str))
        .map(quote)
        .collect::<Vec<_>>()
        .join(" ");
    (
        Some(Planned::RunCommand {
            script,
            args,
            cwd,
            skip_if,
            undo,
            continue_on_failure: command.continue_on_failure,
            text,
            sha256,
        }),
        problem,
    )
}

/// A word of a command line as a POSIX shell reads it.
fn quote(word: &str) -> String {
    if !word.is_empty()
        && word
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./:=@%+,".contains(c))
    {
        word.to_string()
    } else {
        single_quoted(word)
    }
}

/// `text` in single quotes, each `'` written `'\''`: valid for POSIX `sh` and systemd's
/// `EnvironmentFile`.
pub fn single_quoted(text: &str) -> String {
    format!("'{}'", text.replace('\'', "'\\''"))
}

fn absolute(path: &str) -> Result<(), String> {
    if path.starts_with('/') {
        Ok(())
    } else {
        Err(format!("{path} is not an absolute path"))
    }
}

/// The directories a `make_directory` item stands for: a location name, or a path with tokens
/// where `{loc.lanes.<kind>.*.<dir>}` stands for that directory of every lane of the kind.
fn directories(
    profile: &Profile,
    machine: &PlanMachine,
    item: &str,
) -> Result<Vec<PlannedDir>, String> {
    let (text, named_drive) = match profile.locations.named.get(item) {
        Some(location) => (location.path.as_str(), location.drive.as_deref()),
        None => (item, None),
    };
    let expanded = expand(text, &machine.scope).map_err(|error| format!("{item}: {error}"))?;
    let mut paths = vec![expanded];
    while let Some(at) = paths.iter().position(|path| path.contains("{loc.lanes.")) {
        let path = paths.remove(at);
        let open = path.find("{loc.lanes.").unwrap_or_default();
        let close = path[open..]
            .find('}')
            .map(|close| open + close)
            .ok_or_else(|| format!("{item}: a token has no closing brace"))?;
        let key = &path[open + "{loc.".len()..close];
        let lanes = machine
            .lane_dirs
            .get(key)
            .filter(|dirs| !dirs.is_empty())
            .ok_or_else(|| format!("{item}: no lane has the directory {{loc.{key}}}"))?;
        for dir in lanes.iter().rev() {
            paths.insert(at, format!("{}{dir}{}", &path[..open], &path[close + 1..]));
        }
    }
    let mut out = Vec::new();
    for path in paths {
        if path.contains('{') {
            return Err(format!("{item}: {path} still has a token"));
        }
        absolute(&path)?;
        let drive = named_drive
            .map(str::to_string)
            .or_else(|| drive_holding(machine, &path));
        let drive = match drive {
            Some(name) => {
                let declared = profile
                    .drives
                    .get(&name)
                    .ok_or_else(|| format!("{item}: drive '{name}' is not in [drives]"))?;
                let mount = machine
                    .scope
                    .drives
                    .get(&name)
                    .cloned()
                    .ok_or_else(|| format!("{item}: drive '{name}' has no mount path"))?;
                Some(DriveRef {
                    name,
                    mount,
                    role: declared.role.clone(),
                    hint: declared.hint.clone(),
                })
            }
            None => None,
        };
        out.push(PlannedDir { path, drive });
    }
    Ok(out)
}

/// The drive whose mount path holds `path`, the longest when several do.
fn drive_holding(machine: &PlanMachine, path: &str) -> Option<String> {
    machine
        .scope
        .drives
        .iter()
        .filter(|(_, mount)| std::path::Path::new(path).starts_with(mount.as_str()))
        .max_by_key(|(_, mount)| mount.len())
        .map(|(name, _)| name.clone())
}

/// The rendered bytes of `template` of `files`: its text with every token expanded.
pub fn render(files: &Files, template: &str, scope: &TokenScope) -> Result<Vec<u8>, String> {
    let Some(path) = normalize(template) else {
        return Err(format!("template {template} is outside the profile folder"));
    };
    let Some(bytes) = files.get(&path) else {
        return Err(format!("template {template} is not in the profile folder"));
    };
    let text =
        std::str::from_utf8(bytes).map_err(|_| format!("template {template} is not UTF-8 text"))?;
    expand(text, scope)
        .map(String::into_bytes)
        .map_err(|error| format!("template {template}: {error}"))
}

/// The file name (without extension) of the environment file of `scope`: the scope with every
/// character but letters, digits, `-`, `_`, `.` and `:` written `_`.
pub fn env_file_stem(scope: &str) -> String {
    scope
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | ':') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

/// The environment file of `scope` and the names it holds. A plain value is a line
/// `NAME='value'`; a variable backed by a secret is only a comment naming the secret (its value
/// is resolved when used, never written); `path_add` and `unset` are comments too.
pub fn env_text(
    profile: &Profile,
    variable_scope: &str,
    scope: &TokenScope,
) -> Result<(String, Vec<String>), String> {
    let mut text = format!(
        "# Environment of scope {variable_scope}, written by bongos for project profile {}.\n",
        scope.profile
    );
    let mut names = Vec::new();
    for variable in in_scope(profile, variable_scope) {
        let name = &variable.name;
        if !crate::manifest::is_variable_name(name) {
            return Err(format!("`{name}` is not a variable name"));
        }
        if let Some(secret) = &variable.secret {
            text.push_str(&format!("# {name} from secret {secret}\n"));
        } else if variable.unset == Some(true) {
            text.push_str(&format!("# unset {name}\n"));
        } else if let Some(dirs) = &variable.path_add {
            let dirs: Result<Vec<String>, _> = dirs.iter().map(|dir| expand(dir, scope)).collect();
            let dirs = dirs.map_err(|error| format!("variable {name}: {error}"))?;
            text.push_str(&format!("# {name} += {}\n", dirs.join(":")));
        } else if let Some(value) = &variable.value {
            let value =
                expand(value, scope).map_err(|error| format!("variable {name}: {error}"))?;
            if value.contains('\n') {
                return Err(format!("variable {name} has a line break in its value"));
            }
            text.push_str(&format!("{name}={}\n", single_quoted(&value)));
        } else {
            return Err(format!("variable {name} sets nothing"));
        }
        if !names.contains(name) {
            names.push(name.clone());
        }
    }
    Ok((text, names))
}
