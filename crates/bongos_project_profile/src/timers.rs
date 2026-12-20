//! Timers in the machine's scheduler: what an install needs to put one there, what verify asks
//! of it afterwards, and the environment a trigger's run gets from the installed environment
//! file of the timer's scope.
//!
//! The scheduler is reached through [`SchedulerRunner`], so tests answer from a fake and start
//! no real tool. A timer's variables are installed and never live: [`env_edits`] reads only the
//! environment file the install wrote, resolving a `secret` comment when it is asked for, and
//! no lane job ever gets them.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use bongos_lanes_model::EnvEdit;
use bongos_pools_model::schedule::{Schedule, Weekday, parse_timer};
use bongos_project_profile_model::confirmation::sha256_hex;
use bongos_project_profile_model::format::Timer;
use bongos_project_profile_model::manifest::{TimerRecord, is_variable_name};
use bongos_project_profile_model::scheduler::{Adapter, Slot, shipped};
use gpui::App;
use regex::Regex;

use crate::engine_only::EngineOnlySecrets;

pub fn init(_cx: &mut App) {}

/// What a scheduler command did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Exec {
    /// It started and exited 0.
    pub success: bool,
    /// Its standard output, then its standard error; why it could not start when it did not.
    pub output: String,
}

/// Runs the commands of a scheduler adapter. Blocks; callers run it off the main thread.
pub trait SchedulerRunner: Send + Sync + 'static {
    fn run(&self, argv: &[String]) -> Exec;
}

/// Starts the real commands, with no input.
pub struct RealRunner;

impl SchedulerRunner for RealRunner {
    #[allow(clippy::disallowed_methods)]
    fn run(&self, argv: &[String]) -> Exec {
        let Some((program, args)) = argv.split_first() else {
            return Exec {
                success: false,
                output: "no command".to_string(),
            };
        };
        let ran = std::process::Command::new(program)
            .args(args)
            .stdin(std::process::Stdio::null())
            .output();
        match ran {
            Ok(output) => Exec {
                success: output.status.success(),
                output: format!(
                    "{}{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                ),
            },
            Err(error) => Exec {
                success: false,
                output: error.to_string(),
            },
        }
    }
}

/// What installing a timer asks of the machine besides the confirmed profile.
#[derive(Clone)]
pub struct TimerSetup {
    pub runner: Arc<dyn SchedulerRunner>,
    /// The adapters bongos ships.
    pub shipped: Vec<Adapter>,
    /// Finds the bongos command; the app's own resolver on a real machine.
    pub cli: Arc<dyn Fn() -> Result<PathBuf, String> + Send + Sync>,
    pub home: String,
    pub xdg_config_home: String,
    pub user: String,
    pub uid: u32,
}

impl TimerSetup {
    /// This machine's: real commands, the shipped adapters and the resolver of the CLI.
    pub fn here() -> Self {
        let home = paths::home_dir().to_string_lossy().into_owned();
        let xdg_config_home = std::env::var("XDG_CONFIG_HOME")
            .ok()
            .filter(|value| value.starts_with('/'))
            .unwrap_or_else(|| format!("{home}/.config"));
        let user = std::env::var("USER")
            .or_else(|_| std::env::var("LOGNAME"))
            .unwrap_or_default();
        #[cfg(unix)]
        let uid = {
            use std::os::unix::fs::MetadataExt as _;
            std::fs::metadata(&home).map(|m| m.uid()).unwrap_or(0)
        };
        #[cfg(not(unix))]
        let uid = 0;
        Self {
            runner: Arc::new(RealRunner),
            shipped: shipped(),
            cli: Arc::new(|| crate::cli_path::resolve().map_err(|error| error.to_string())),
            home,
            xdg_config_home,
            user,
            uid,
        }
    }
}

/// The slots of a profile timer: each time on each day, or the interval.
pub fn slots(timer: &Timer) -> Result<Vec<Slot>, String> {
    let strings = |items: &[String]| {
        toml::Value::Array(items.iter().cloned().map(toml::Value::String).collect())
    };
    let mut table = toml::Table::new();
    if !timer.at.is_empty() {
        table.insert("at".to_string(), strings(&timer.at));
    }
    if !timer.days.is_empty() {
        table.insert("days".to_string(), strings(&timer.days));
    }
    if let Some(every) = &timer.every {
        table.insert("every".to_string(), toml::Value::String(every.clone()));
    }
    Ok(match parse_timer(&table)? {
        Schedule::Every(every) => vec![Slot::Every {
            seconds: every.as_secs(),
        }],
        Schedule::At { times, days } => {
            let days: Vec<Option<u8>> = match days {
                Some(days) => days.into_iter().map(|day| Some(weekday(day))).collect(),
                None => vec![None],
            };
            let mut slots = Vec::new();
            for day in days {
                for time in &times {
                    slots.push(Slot::At {
                        hour: time.hour,
                        minute: time.minute,
                        weekday: day,
                    });
                }
            }
            slots
        }
    })
}

/// Sunday is 0.
fn weekday(day: Weekday) -> u8 {
    match day {
        Weekday::Sun => 0,
        Weekday::Mon => 1,
        Weekday::Tue => 2,
        Weekday::Wed => 3,
        Weekday::Thu => 4,
        Weekday::Fri => 5,
        Weekday::Sat => 6,
    }
}

/// The first line of a command's output, for a message.
pub fn first_line(output: &str) -> &str {
    output
        .lines()
        .find(|line| !line.trim().is_empty())
        .unwrap_or("")
        .trim()
}

/// Whether `pattern` (a regular expression) finds something in `text`.
pub fn matches(pattern: &str, text: &str) -> bool {
    Regex::new(pattern).is_ok_and(|regex| regex.is_match(text))
}

/// The state of an installed timer: `Err` is the message of the failed check, `Ok` the note
/// with the next run when the scheduler tells it.
pub fn check(record: &TimerRecord, runner: &dyn SchedulerRunner) -> Result<Option<String>, String> {
    if !Path::new(&record.bongos_cli).is_file() {
        return Err(format!(
            "the bongos command at {} is missing; install again",
            record.bongos_cli
        ));
    }
    for file in &record.files {
        match std::fs::read(&file.path) {
            Ok(bytes) => {
                if sha256_hex(&bytes) != file.sha256 {
                    return Err("unit file differs from what was installed".to_string());
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                return Err("not installed".to_string());
            }
            Err(error) => return Err(format!("{} cannot be read: {error}", file.path)),
        }
    }
    let status = runner.run(&record.status);
    if !status.success {
        return Err("not installed".to_string());
    }
    if !matches(&record.enabled_pattern, &status.output) {
        return Err("installed but disabled".to_string());
    }
    let next = Regex::new(&record.next_pattern)
        .ok()
        .and_then(|regex| regex.captures(&status.output))
        .and_then(|captures| captures.get(1))
        .map(|next| next.as_str().trim())
        .filter(|next| !next.is_empty() && *next != "0");
    Ok(next.map(|next| format!("next run {next}")))
}

/// One line of an installed environment file.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Line {
    Value { name: String, value: String },
    Secret { name: String, secret: String },
    Prepend { dirs: Vec<PathBuf> },
    Unset { name: String },
}

/// `'text'` written by `single_quoted` back to the text.
fn unquote(text: &str) -> String {
    match text
        .strip_prefix('\'')
        .and_then(|rest| rest.strip_suffix('\''))
    {
        Some(inner) => inner.replace("'\\''", "'"),
        None => text.to_string(),
    }
}

fn lines(text: &str) -> Vec<Line> {
    let mut out = Vec::new();
    for line in text.lines() {
        let line = line.trim();
        if let Some(comment) = line.strip_prefix('#') {
            let comment = comment.trim();
            if let Some(name) = comment.strip_prefix("unset ") {
                if is_variable_name(name.trim()) {
                    out.push(Line::Unset {
                        name: name.trim().to_string(),
                    });
                }
                continue;
            }
            let words: Vec<&str> = comment.split_whitespace().collect();
            match words.as_slice() {
                [name, "from", "secret", secret] if is_variable_name(name) => {
                    out.push(Line::Secret {
                        name: name.to_string(),
                        secret: secret.to_string(),
                    });
                }
                ["PATH", "+=", dirs] => {
                    out.push(Line::Prepend {
                        dirs: dirs.split(':').map(PathBuf::from).collect(),
                    });
                }
                _ => {}
            }
        } else if let Some((name, value)) = line.split_once('=')
            && is_variable_name(name.trim())
        {
            out.push(Line::Value {
                name: name.trim().to_string(),
                value: unquote(value.trim()),
            });
        }
    }
    out
}

/// The edits of the environment file text of a timer's scope, in file order. `secret` resolves a
/// secret by name at this moment; a secret that does not resolve sets nothing. A secret of
/// `engine_only` is never resolved: the line gives an [`EnvEdit::Refused`].
pub fn env_edits(
    text: &str,
    secret: &dyn Fn(&str) -> Option<String>,
    engine_only: &EngineOnlySecrets,
) -> Vec<EnvEdit> {
    lines(text)
        .into_iter()
        .filter_map(|line| match line {
            Line::Value { name, value } => Some(EnvEdit::Set { name, value }),
            Line::Secret {
                name,
                secret: wanted,
            } if engine_only.contains(&wanted) => Some(EnvEdit::Refused {
                name,
                secret: wanted,
            }),
            Line::Secret {
                name,
                secret: wanted,
            } => secret(&wanted).map(|value| EnvEdit::secret(name, wanted, value)),
            Line::Prepend { dirs } => Some(EnvEdit::PrependPath { dirs }),
            Line::Unset { name } => Some(EnvEdit::Unset { name }),
        })
        .collect()
}
