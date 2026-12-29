//! The Claude Code adapter (design D8), encoded from the step 4 spike on claude 2.1.319.
//!
//! Facts it rests on, as the spike found them:
//! - `--append-system-prompt-file` works but is not in `--help` (only `--append-system-prompt` is).
//!   It is treated as present from minimum version 2.1.319, which is known good; the first version
//!   that has it is unknown.
//! - `--resume <id>` works from any directory and appends to the original transcript file.
//! - `--resume <src> --fork-session --session-id <new uuid>` is accepted and names the file
//!   `<uuid>.jsonl` in the fork's cwd, so no id capture is needed for a fork on 2.1.319. An error
//!   exit on that combination means the fallback: fork without `--session-id` and read the new id
//!   from the newest transcript file of the cwd.
//! - `SessionStart` sources are `startup`, `resume` and `fork` (a fork fires `fork`, not `resume`);
//!   `clear` and `compact` are unverified. The settings file has one hook with no matcher, which
//!   matches every source.
//! - `claude auth status` prints JSON; only the boolean `loggedIn` is read. A nonzero exit, or
//!   anything but `true`, means not logged in. The logged-out shape was not exercised.
//! - The transcript of a session is `~/.claude/projects/<cwd slug>/<session id>.jsonl`, the slug
//!   being the cwd with every `/` and `.` replaced by `-`.
//! - With a chat channel, the settings file also runs the reporter on `SessionStart`,
//!   `UserPromptSubmit`, `Stop`, `Notification` and `PostToolUse`, and the session id comes from
//!   the `session_start` report, so no transcript is scanned.
//! - The bell setting key is `preferredNotifChannel` = `terminal_bell`, confirmed only by the CLI's
//!   settings schema; whether a bell reaches a terminal from a `--settings` file is unverified.

use std::path::{Path, PathBuf};

use crate::adapter::{
    Capabilities, CaptureQuery, Fallback, HiddenFlag, LaunchKind, LaunchPlan, LaunchSpec, Login,
    Shape, VersionRow, VersionTable, launch_env, note,
};
use crate::capture::{Candidate, created_at, is_uuid, pick_newest};
use crate::record::Agent;

/// `--help` hides these flags that the CLI accepts.
pub const HIDDEN_FLAGS: &[HiddenFlag] = &[HiddenFlag {
    flag: "--append-system-prompt-file",
    min_version: "2.1.319",
}];

/// What Claude Code can do by version, from the step 4 spike on 2.1.319 (every flag and `auth` row
/// was exercised or read from that binary's `--help`), plus the `hooks` row: `--settings` hooks
/// (`SessionStart`, the channel's reports) worked on 2.1.319, and a second row records 2.1.327, the
/// installed version, as verified. Every row sits at 2.1.319 because earlier versions were not tried, so the
/// first version that has each one is unknown. The launch code gates on these rows (`--mcp-config`
/// decides whether a chat gets the MCP server), so a flag it checks must have a row here.
pub const VERSION_TABLE: VersionTable = VersionTable::new(&[
    VersionRow {
        name: "--append-system-prompt-file",
        min_version: "2.1.319",
        verified: true,
    },
    VersionRow {
        name: "--append-system-prompt",
        min_version: "2.1.319",
        verified: true,
    },
    VersionRow {
        name: "--settings",
        min_version: "2.1.319",
        verified: true,
    },
    VersionRow {
        name: "--plugin-dir",
        min_version: "2.1.319",
        verified: true,
    },
    VersionRow {
        name: "--resume",
        min_version: "2.1.319",
        verified: true,
    },
    VersionRow {
        name: "--fork-session",
        min_version: "2.1.319",
        verified: true,
    },
    VersionRow {
        name: "--session-id",
        min_version: "2.1.319",
        verified: true,
    },
    VersionRow {
        name: "--name",
        min_version: "2.1.319",
        verified: true,
    },
    VersionRow {
        name: "--model",
        min_version: "2.1.319",
        verified: true,
    },
    VersionRow {
        name: "--mcp-config",
        min_version: "2.1.319",
        verified: true,
    },
    VersionRow {
        name: "auth",
        min_version: "2.1.319",
        verified: true,
    },
    VersionRow {
        name: HOOKS,
        min_version: "2.1.319",
        verified: true,
    },
    VersionRow {
        name: HOOKS,
        min_version: "2.1.327",
        verified: true,
    },
]);

/// The row name of settings hooks, which the chat channel needs.
pub const HOOKS: &str = "hooks";

/// The reporter mode Claude's hooks run (`bongos --chat-report claude-hook`), which reads the hook
/// input from stdin.
pub const HOOK_REPORT_MODE: &str = "claude-hook";

/// The hook events that run the reporter (D6), in settings order.
pub const REPORT_HOOK_EVENTS: &[&str] = &[
    "SessionStart",
    "UserPromptSubmit",
    "Stop",
    "Notification",
    "PostToolUse",
];

/// Seconds Claude gives one reporter run before it gives up on it.
pub const REPORT_HOOK_TIMEOUT_SECS: u64 = 5;

/// The settings key and value that turn on the terminal bell.
pub const BELL_KEY: &str = "preferredNotifChannel";
pub const BELL_VALUE: &str = "terminal_bell";

const SYSTEM_FILE_FLAG: &str = "--append-system-prompt-file";
const SYSTEM_TEXT_FLAG: &str = "--append-system-prompt";

pub struct ClaudeAdapter {
    command: String,
}

impl ClaudeAdapter {
    pub fn new(command: &str) -> Self {
        Self {
            command: command.to_string(),
        }
    }

    /// The capabilities of Claude Code `version` (the output of `--version`, if it ran) by
    /// [`VERSION_TABLE`]. An unreadable version gives none, so every fallback applies.
    pub fn capabilities(&self, version: Option<&str>) -> Capabilities {
        Capabilities::from_version(version, &VERSION_TABLE)
    }

    /// Pushes the injection flags; true when the settings file (and so its hooks) is passed.
    fn injection(
        &self,
        plan: &LaunchPlan,
        caps: &Capabilities,
        args: &mut Vec<String>,
        fallbacks: &mut Vec<Fallback>,
    ) -> bool {
        let mut settings = false;
        let files = &plan.files;
        if caps.has_flag(SYSTEM_FILE_FLAG) {
            args.push(SYSTEM_FILE_FLAG.to_string());
            args.push(files.system_path.to_string_lossy().into_owned());
        } else if caps.has_flag(SYSTEM_TEXT_FLAG) {
            // The one case where argv carries the system text, and so possibly the paths of shared
            // artifacts (never a human-only one): allowed by D8, labeled on the row.
            args.push(SYSTEM_TEXT_FLAG.to_string());
            args.push(files.system_text.clone());
            note(fallbacks, Fallback::SystemPromptAsText);
        } else {
            note(fallbacks, Fallback::SystemPromptUnavailable);
        }
        match (&files.settings_path, caps.has_flag("--settings")) {
            (Some(path), true) => {
                args.push("--settings".to_string());
                args.push(path.to_string_lossy().into_owned());
                settings = true;
            }
            _ => note(fallbacks, Fallback::ContextInSystemPrompt),
        }
        if caps.has_flag("--plugin-dir") {
            if let Some(dir) = &files.plugin_dir {
                args.push("--plugin-dir".to_string());
                args.push(dir.to_string_lossy().into_owned());
            }
        } else if files.has_skills {
            note(fallbacks, Fallback::SkillsAsText);
        }
        settings
    }
}

impl ClaudeAdapter {
    pub fn agent(&self) -> Agent {
        Agent::Claude
    }

    /// `version` is the output of `--version`, `help` that of `--help`.
    pub fn capabilities_from_help(&self, version: &str, help: &str) -> Capabilities {
        Capabilities::from_help(version, help, HIDDEN_FLAGS)
    }

    /// How the caller renders the files for these capabilities.
    pub fn shape(&self, caps: &Capabilities) -> Shape {
        Shape {
            skills_as_plugin: caps.has_flag("--plugin-dir"),
            context_in_system: !caps.has_flag("--settings"),
            native_fork: caps.has_flag("--fork-session"),
        }
    }

    pub fn launch(&self, plan: &LaunchPlan, caps: &Capabilities) -> LaunchSpec {
        let mut args: Vec<String> = Vec::new();
        let mut fallbacks = plan.force.clone();
        let mut capture = false;
        let session_id = plan.chat.session_id.as_deref();
        let push = |args: &mut Vec<String>, flag: &str, value: &str| {
            args.push(flag.to_string());
            args.push(value.to_string());
        };

        let mut resumed = false;
        let mut forked = false;
        match &plan.kind {
            LaunchKind::Resume => match session_id {
                Some(id) => {
                    push(&mut args, "--resume", id);
                    resumed = true;
                }
                None => note(&mut fallbacks, Fallback::RestartNoSession),
            },
            LaunchKind::Fork {
                source_session,
                native: true,
            } if caps.has_flag("--fork-session") => {
                push(&mut args, "--resume", source_session);
                args.push("--fork-session".to_string());
                forked = true;
            }
            LaunchKind::Fork { native: true, .. } => {
                note(&mut fallbacks, Fallback::ForkUnsupported)
            }
            LaunchKind::Fork { native: false, .. } | LaunchKind::New => {}
        }

        if !resumed {
            let skip_id = forked && fallbacks.contains(&Fallback::CaptureSessionId);
            match session_id {
                Some(id) if caps.has_flag("--session-id") && !skip_id => {
                    push(&mut args, "--session-id", id);
                }
                _ => {
                    note(&mut fallbacks, Fallback::CaptureSessionId);
                    capture = true;
                }
            }
            if caps.has_flag("--name") {
                push(&mut args, "--name", &plan.chat.name);
            } else {
                note(&mut fallbacks, Fallback::NameOmitted);
            }
        }

        let settings = self.injection(plan, caps, &mut args, &mut fallbacks);

        if let Some(model) = &plan.model {
            if caps.has_flag("--model") {
                push(&mut args, "--model", model);
            } else {
                note(&mut fallbacks, Fallback::ModelOmitted);
            }
        }
        args.extend(plan.extra_args.iter().cloned());

        // The channel needs its hooks, which only the settings file carries; a forced
        // `ChannelOff` (such as the relaunch after an early exit) drops it. Its values go only
        // into the environment, never into `args`.
        let channel_off = fallbacks
            .iter()
            .any(|fallback| matches!(fallback, Fallback::ChannelOff(_)));
        let channel = plan.channel.as_ref().filter(|_| settings && !channel_off);
        let mut env = launch_env(&plan.env);
        if let Some(channel) = channel {
            env.extend(channel.env(&plan.chat.id));
            // D11: the session id comes from the channel's `session_start` report, so the
            // transcript scan never runs.
            capture = false;
        }

        LaunchSpec {
            program: self.command.clone(),
            args,
            env,
            cwd: plan.chat.cwd.clone(),
            fallbacks,
            capture_session_id: capture,
            channel: channel.is_some(),
        }
    }

    /// The arguments (after the program) of an offline login check, or `None` when the CLI has
    /// none, in which case the health is Ready with "login not checked".
    pub fn login_probe(&self, caps: &Capabilities) -> Option<Vec<String>> {
        // Table-built capabilities answer `has`, help-derived ones `has_subcommand`.
        (caps.has_subcommand("auth") || caps.has("auth"))
            .then(|| vec!["auth".to_string(), "status".to_string()])
    }

    pub fn parse_login(&self, output: &str, status: i32) -> Login {
        if status != 0 {
            return Login::LoggedOut;
        }
        let logged_in = serde_json::from_str::<serde_json::Value>(output.trim())
            .ok()
            .and_then(|value| value.get("loggedIn").and_then(serde_json::Value::as_bool));
        match logged_in {
            Some(true) => Login::LoggedIn,
            _ => Login::LoggedOut,
        }
    }

    /// The session id of a conversation the CLI did not report, from its own files.
    pub fn capture_session_id(&self, query: &CaptureQuery) -> Option<String> {
        // The newest unclaimed transcript created since launch.
        pick_newest(transcripts(query))
    }
}

/// The longest directory name Claude uses as is; a longer one is cut and given a hash.
const MAX_PROJECT_SLUG_LEN: usize = 200;

/// The directory name Claude gives a cwd: every character that is not an ASCII letter or digit
/// (`/`, `.`, `_`, a space, any non-ASCII character) becomes `-`.
pub fn project_slug(cwd: &Path) -> String {
    cwd.to_string_lossy()
        .chars()
        .flat_map(|c| {
            // Claude's sanitizer is a JS `replace` without `/u`: one `-` per UTF-16 code unit.
            let (kept, dashes) = if c.is_ascii_alphanumeric() {
                (Some(c), 0)
            } else {
                (None, c.len_utf16())
            };
            kept.into_iter().chain(std::iter::repeat_n('-', dashes))
        })
        .collect()
}

/// The directories under `projects` that can hold the transcripts of a Claude session run in
/// `cwd`: the slug's own directory, or for a slug over 200 characters (which Claude cuts and
/// suffixes with `-<hash>`) every directory named with the first 200 characters and a `-`.
/// `None` when the path is not UTF-8 or the projects directory cannot be read.
pub fn project_dirs(projects: &Path, cwd: &Path) -> Option<Vec<PathBuf>> {
    cwd.to_str()?;
    let slug = project_slug(cwd);
    // The slug is ASCII, so its length counts UTF-16 code units.
    if slug.len() <= MAX_PROJECT_SLUG_LEN {
        return Some(vec![projects.join(slug)]);
    }
    let prefix = format!("{}-", &slug[..MAX_PROJECT_SLUG_LEN]);
    let mut dirs = Vec::new();
    for entry in std::fs::read_dir(projects).ok()? {
        let entry = entry.ok()?;
        if entry.file_name().to_string_lossy().starts_with(&prefix) {
            dirs.push(entry.path());
        }
    }
    Some(dirs)
}

/// The directory name Claude gives a cwd, or `None` when it cannot be known: Claude cuts a name
/// longer than 200 characters and adds a hash we do not reproduce, and a path that is not UTF-8
/// is not named by its lossy form.
pub fn project_slug_known(cwd: &Path) -> Option<String> {
    cwd.to_str()?;
    let slug = project_slug(cwd);
    (slug.len() <= MAX_PROJECT_SLUG_LEN).then_some(slug)
}

fn transcripts(query: &CaptureQuery) -> Vec<Candidate> {
    let dir = query
        .home
        .join(".claude")
        .join("projects")
        .join(project_slug(query.cwd));
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let path = entry.path();
            if path.extension()? != "jsonl" {
                return None;
            }
            let id = path.file_stem()?.to_str()?.to_string();
            let created = created_at(&path)?;
            (is_uuid(&id) && created >= query.since && !query.claimed.contains(&id))
                .then_some(Candidate { id, created })
        })
        .collect()
}
