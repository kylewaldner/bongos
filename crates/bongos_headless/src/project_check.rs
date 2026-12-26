//! `project check [<checkout>] [--json] [--machine]`: the definitions check over a checkout on
//! disk, in a home and data directory of its own.
//!
//! Before anything is read, the command makes a unique empty folder in `TMPDIR` and makes it this
//! process's data directory and `HOME` (and the XDG folders), so nothing of the person's settings
//! or state is read; the folder is removed when the command ends, on every path. The settings
//! values are the shipped ones. `--machine` reads some facts of this machine, read-only, from the
//! real folders, whose locations are taken before the redirect: the installed project profiles,
//! the workflow names of the profile layer (the only workflow layer read), the protected locations and the MCP server
//! names in the agent CLIs' configuration files (never their credentials or tokens).
//!
//! It reads the checkout and writes nothing to it. It starts no process and opens no socket or
//! network connection.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use bongos_definitions_check::{MachineFacts, check, load_checkout};
use bongos_definitions_check_model::{ExitClass, Report, render_json, render_text};
use bongos_project_repo::{CheckSettings, LOCATIONS_FILE, RepositoryLocations};
use bongos_project_repo_model::checks::SizeLimits;
use bongos_workflow::mcp::{self, Lister};
use bongos_workflow_model::definition::AgentKind;
use bongos_workflow_model::layers::{self, LayerDirs};

const COMMAND: &str = "bongos-headless project check";

/// The environment variables that name a home or data folder; each is pointed at the command's
/// own folder.
const HOME_VARIABLES: [&str; 5] = [
    "HOME",
    "XDG_CONFIG_HOME",
    "XDG_DATA_HOME",
    "XDG_STATE_HOME",
    "XDG_CACHE_HOME",
];

/// Variables that would take the data or state folder elsewhere; each is removed.
const REMOVED_VARIABLES: [&str; 4] = [
    "BONGOS_DATA_DIR",
    "FLATPAK_XDG_DATA_HOME",
    "FLATPAK_XDG_STATE_HOME",
    "FLATPAK_XDG_CONFIG_HOME",
];

/// What the command line asks for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Request {
    checkout: PathBuf,
    json: bool,
    machine: bool,
}

/// What `args` (without the program name) ask for: `None` when they are not `project check`,
/// else the request or the usage problem.
pub(crate) fn parse(args: &[String]) -> Option<Result<Request, String>> {
    let [project, word, rest @ ..] = args else {
        return None;
    };
    if project != "project" || word != "check" {
        return None;
    }
    let mut checkout = None;
    let mut json = false;
    let mut machine = false;
    for argument in rest {
        match argument.as_str() {
            "--json" => json = true,
            "--machine" => machine = true,
            flag if flag.starts_with('-') && flag != "-" => {
                return Some(Err(format!("unknown option `{flag}`")));
            }
            path => {
                if checkout.is_some() {
                    return Some(Err(format!("more than one checkout given (`{path}`)")));
                }
                checkout = Some(PathBuf::from(path));
            }
        }
    }
    Some(Ok(Request {
        checkout: checkout.unwrap_or_else(|| PathBuf::from(".")),
        json,
        machine,
    }))
}

/// Runs `project check` when `args` ask for it and returns its exit code; `None` otherwise.
pub(crate) fn run_if_invoked(args: &[String]) -> Option<ExitCode> {
    let request = match parse(args)? {
        Ok(request) => request,
        Err(problem) => {
            eprintln!("{COMMAND}: {problem}\nusage: {COMMAND} [<checkout>] [--json] [--machine]");
            return Some(exit(ExitClass::CannotRun));
        }
    };
    // The real folders are located before anything is redirected.
    let real = request.machine.then(RealDirs::of_environment);
    let home = match tempfile::Builder::new()
        .prefix("bongos-project-check-")
        .tempdir()
    {
        Ok(home) => home,
        Err(error) => {
            eprintln!("{COMMAND}: cannot make a temporary home in TMPDIR: {error}");
            return Some(exit(ExitClass::CannotRun));
        }
    };
    redirect(home.path());
    let outcome = std::panic::catch_unwind(|| run(&request, real.as_ref()));
    // Removed before exiting, whatever happened above.
    let removed = home.close();
    let class = match outcome {
        Ok(class) => class,
        Err(_) => ExitClass::CannotRun,
    };
    if let Err(error) = removed {
        eprintln!("{COMMAND}: cannot remove the temporary home: {error}");
        return Some(exit(ExitClass::CannotRun));
    }
    Some(exit(class))
}

fn exit(class: ExitClass) -> ExitCode {
    ExitCode::from(u8::try_from(class.code()).unwrap_or(2))
}

/// Makes `home` this process's data folder, `HOME` and XDG folders.
fn redirect(home: &Path) {
    for name in REMOVED_VARIABLES {
        // SAFETY: called from `main` before any other thread is started.
        unsafe { std::env::remove_var(name) };
    }
    for name in HOME_VARIABLES {
        // SAFETY: called from `main` before any other thread is started.
        unsafe { std::env::set_var(name, home) };
    }
    paths::set_custom_data_dir(&home.to_string_lossy());
}

fn run(request: &Request, real: Option<&RealDirs>) -> ExitClass {
    let settings = CheckSettings::shipped();
    let defaults = SizeLimits::default();
    let limits = SizeLimits {
        text_file_limit_bytes: settings.u64_at(
            "project_repository.text_file_limit_bytes",
            defaults.text_file_limit_bytes,
        ),
        image_limit_bytes: settings.u64_at(
            "project_repository.image_limit_bytes",
            defaults.image_limit_bytes,
        ),
    };
    let checkout = &request.checkout;
    let (files, load_problems) = match load_checkout(checkout, &limits) {
        Ok(loaded) => loaded,
        Err(error) => {
            eprintln!("{COMMAND}: {}: {error}", checkout.display());
            return ExitClass::CannotRun;
        }
    };
    let name = std::fs::canonicalize(checkout).unwrap_or_else(|_| checkout.clone());
    let facts = match real {
        Some(real) => real.machine_facts(&name),
        None => MachineFacts::none(),
    };
    let checked = check(&files, &facts, &settings);
    let mut problems = load_problems;
    problems.extend(checked.problems);
    let report = Report::new(
        name.to_string_lossy(),
        problems,
        checked.machine_checks_ran,
        checked.machine_checks_not_run,
        checked.not_checked,
    );
    let text = if request.json {
        render_json(&report)
    } else {
        render_text(&report)
    };
    if let Err(error) = std::io::stdout().write_all(text.as_bytes()) {
        eprintln!("{COMMAND}: cannot write the report: {error}");
        return ExitClass::CannotRun;
    }
    report.exit_class()
}

/// The person's real folders, located from the environment as the app locates them.
#[derive(Clone, Debug)]
struct RealDirs {
    home: Option<PathBuf>,
    data: Option<PathBuf>,
    state: Option<PathBuf>,
}

impl RealDirs {
    fn of_environment() -> Self {
        let home = dirs::home_dir();
        let data = bongos_server_model::data_dir_override(None)
            .map(PathBuf::from)
            .or_else(|| default_data_dir(home.as_deref()));
        Self {
            state: default_state_dir(home.as_deref()),
            data,
            home,
        }
    }

    /// The facts read from these folders, read-only. A fact whose folder is unknown is not read.
    fn machine_facts(&self, checkout: &Path) -> MachineFacts {
        let mut facts = MachineFacts::none();
        if let Some(state) = &self.state {
            let store = bongos_project_profile::store::Store::new(
                state.join(bongos_project_profile::store::STORE_DIR),
            );
            let slugs: BTreeSet<String> = store
                .installed()
                .into_iter()
                .filter(|installed| installed.manifest.is_ok())
                .map(|installed| installed.slug)
                .collect();
            facts.installed_profiles = Some(slugs.into_iter().collect());
            if let Some(data) = &self.data
                && let Ok(record) = RepositoryLocations::load(state.join(LOCATIONS_FILE))
            {
                facts.protected_locations = Some(bongos_approvals::protected_locations(
                    record.locations(),
                    state,
                    data,
                ));
            }
        }
        if let Some(home) = &self.home {
            facts.workflow_layers = Some(profile_layer_names(home));
            let location = mcp::Location::new(checkout, home);
            let servers: BTreeMap<AgentKind, BTreeSet<String>> =
                [AgentKind::Claude, AgentKind::Codex]
                    .into_iter()
                    .map(|cli| (cli, mcp::discover(cli, false, &NoLister, &location).servers))
                    .collect();
            facts.mcp_servers = Some(servers);
        }
        facts
    }
}

/// The workflow names of the profile layer (`~/.bongos/workflows`), by name and folder.
fn profile_layer_names(home: &Path) -> BTreeSet<String> {
    let dirs = LayerDirs {
        profile: Some(bongos_workflow::definitions::profile_dir(home)),
        ..LayerDirs::default()
    };
    let mut names = BTreeSet::new();
    for resolved in layers::resolve(&dirs).resolved {
        if let Some(folder) = resolved.dir.file_name() {
            names.insert(folder.to_string_lossy().into_owned());
        }
        names.insert(resolved.name);
    }
    names
}

/// Never asked: discovery reads the configuration files and starts no CLI.
struct NoLister;

impl Lister for NoLister {
    fn list(&self, _cli: AgentKind, _cwd: &Path) -> Option<String> {
        None
    }
}

fn default_data_dir(home: Option<&Path>) -> Option<PathBuf> {
    if cfg!(target_os = "macos") {
        Some(
            home?
                .join("Library/Application Support")
                .join(paths::APP_NAME),
        )
    } else if cfg!(any(target_os = "linux", target_os = "freebsd")) {
        let base = std::env::var_os("FLATPAK_XDG_DATA_HOME")
            .map(PathBuf::from)
            .or_else(dirs::data_local_dir)?;
        Some(base.join(paths::APP_NAME_LOWERCASE))
    } else {
        Some(dirs::data_local_dir()?.join(paths::APP_NAME))
    }
}

fn default_state_dir(home: Option<&Path>) -> Option<PathBuf> {
    if cfg!(target_os = "macos") {
        Some(home?.join(".local/state").join(paths::APP_NAME))
    } else if cfg!(any(target_os = "linux", target_os = "freebsd")) {
        let base = std::env::var_os("FLATPAK_XDG_STATE_HOME")
            .map(PathBuf::from)
            .or_else(dirs::state_dir)?;
        Some(base.join(paths::APP_NAME_LOWERCASE))
    } else {
        Some(dirs::data_local_dir()?.join(paths::APP_NAME))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strings(args: &[&str]) -> Vec<String> {
        args.iter().map(|arg| arg.to_string()).collect()
    }

    #[test]
    fn parse_takes_only_project_check() {
        assert_eq!(parse(&strings(&["project", "hand-over"])), None);
        assert_eq!(parse(&strings(&["project"])), None);
        assert_eq!(parse(&strings(&["checks", "check"])), None);
        assert_eq!(
            parse(&strings(&["project", "check"])),
            Some(Ok(Request {
                checkout: PathBuf::from("."),
                json: false,
                machine: false,
            }))
        );
        assert_eq!(
            parse(&strings(&[
                "project",
                "check",
                "--json",
                "/repo",
                "--machine"
            ])),
            Some(Ok(Request {
                checkout: PathBuf::from("/repo"),
                json: true,
                machine: true,
            }))
        );
        assert!(matches!(
            parse(&strings(&["project", "check", "a", "b"])),
            Some(Err(_))
        ));
        assert!(matches!(
            parse(&strings(&["project", "check", "--frob"])),
            Some(Err(_))
        ));
    }
}
