//! Which project a command names, and what the project's own files say about how it runs.

use bongos_project_repo_model::layout::{DEFINITIONS_DIR, PROFILES_DIR, STATE_DIR};

use super::*;

/// Whether the text of a `project.toml` names the `github` authority (`[authority] system`);
/// `None` when it does not parse.
pub fn names_github_authority(project_toml: &str) -> Option<bool> {
    let table: toml::Table = toml::from_str(project_toml).ok()?;
    Some(
        table
            .get("authority")
            .and_then(|authority| authority.get("system"))
            .and_then(toml::Value::as_str)
            == Some("github"),
    )
}

/// The `[runner.settings]` of the one profile among `profiles` (folder name and text of each
/// `profile.toml` on `main`) whose `[runner] labels` holds `label`, as JSON user settings, as the
/// engine host selects it. `None` when no profile or several list the label (the engine host
/// refuses to start then, and says why). A profile that does not parse lists no label.
pub fn runner_settings_of(label: &str, profiles: &[(String, String)]) -> Option<Value> {
    let mut matching = profiles.iter().filter_map(|(name, text)| {
        let file = format!("{DEFINITIONS_DIR}/{PROFILES_DIR}/{name}/profile.toml");
        bongos_project_profile_model::parse_profile(&file, text)
            .ok()
            .filter(|profile| profile.runner.labels.iter().any(|known| known == label))
    });
    let profile = matching.next()?;
    if matching.next().is_some() {
        return None;
    }
    serde_json::to_value(&profile.runner.settings).ok()
}

/// Whether `named` matches a registered project by id, folder or name.
fn registered_match(named: &str, projects: &[ProjectRef], env: &dyn Env) -> bool {
    let as_path = env.current_dir().join(named);
    projects.iter().any(|project| {
        project.id == named
            || project.folder == as_path
            || project.folder == Path::new(named)
            || project.name == named
    })
}

/// The project of the checkout `info`: its state is the `state` folder of the checkout's cache
/// directory.
fn checkout_project(info: &CheckoutInfo, env: &dyn Env) -> ProjectRef {
    ProjectRef {
        id: info.id.clone(),
        name: info.path.file_name().map_or_else(
            || info.id.clone(),
            |name| name.to_string_lossy().into_owned(),
        ),
        folder: info.path.clone(),
        // The engine of a checkout keeps its state (and its `host.json`) in the cache's `state`
        // folder, as the cache's record of locations says.
        state: bongos_core::paths::checkout_cache_dir(&env.state_dir(), &info.path).join(STATE_DIR),
        checkout: Some(info.path.clone()),
    }
}

/// The project named by `--project`, else the one whose folder holds the current directory, else
/// the only one.
pub(super) fn select_project(named: Option<&str>, env: &dyn Env) -> Result<ProjectRef, String> {
    let projects = env.projects()?;
    // A path that names a checkout selects it unless a registered project matches first; this
    // runs before the empty-machine refusal, so it works with nothing registered.
    if let Some(named) = named
        && !registered_match(named, &projects, env)
        && let Some(info) = env.checkout(&env.current_dir().join(named))
    {
        return Ok(checkout_project(&info, env));
    }
    if projects.is_empty() {
        return Err("no project is set up on this machine".to_string());
    }
    let list = |projects: &[ProjectRef]| {
        projects
            .iter()
            .map(|project| {
                format!(
                    "  {} ({}, {})",
                    project.name,
                    project.id,
                    project.folder.display()
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    if let Some(named) = named {
        let cwd = env.current_dir();
        let as_path = cwd.join(named);
        let matches: Vec<&ProjectRef> = projects
            .iter()
            .filter(|project| {
                project.id == named
                    || project.folder == as_path
                    || project.folder == Path::new(named)
            })
            .collect();
        let matches = if matches.is_empty() {
            projects
                .iter()
                .filter(|project| project.name == named)
                .collect()
        } else {
            matches
        };
        return match matches.as_slice() {
            [project] => Ok((*project).clone()),
            [] => Err(format!(
                "no project {named}; the projects are:\n{}",
                list(&projects)
            )),
            several => Err(format!(
                "{named} names several projects; use an id:\n{}",
                list(
                    &several
                        .iter()
                        .map(|project| (*project).clone())
                        .collect::<Vec<_>>()
                )
            )),
        };
    }
    let cwd = env.current_dir();
    let containing = projects
        .iter()
        .filter(|project| cwd.starts_with(&project.folder))
        .max_by_key(|project| project.folder.components().count());
    if let Some(project) = containing {
        return Ok(project.clone());
    }
    match projects.as_slice() {
        [only] => Ok(only.clone()),
        _ => Err(format!(
            "the current directory is in no project; pass --project, one of:\n{}",
            list(&projects)
        )),
    }
}
