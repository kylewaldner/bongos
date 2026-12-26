//! `project: new`, `project: archive` and `project: unarchive`. A project's history lives in its
//! top group's `task.toml`, so each command writes that file next to `project.toml`.

use super::{Change, Context, Outcome, Write};
use crate::layout;
use crate::slug::{slugify, unique_slug};
use crate::store::{Project, WorkTree};
use crate::types::{DocsHome, Extra, Kind, ProjectFile, TaskFile};

/// What `project: new` asks for.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct NewProject {
    pub title: String,
    /// Names of repositories from the settings.
    pub repositories: Vec<String>,
}

/// `project: new`: `projects/<slug>/` with `project.toml` and the top group's `task.toml`.
pub fn project_new(tree: &WorkTree, ctx: &Context, new: NewProject) -> Outcome {
    let title = new.title.trim();
    if title.is_empty() {
        return Err("a project needs a title".to_string());
    }
    let taken: Vec<&str> = tree
        .projects
        .iter()
        .map(|project| project.slug.as_str())
        .collect();
    let slug = unique_slug(&slugify(title), &taken);
    let dir = layout::project_dir(&tree.root, &slug);

    let mut project = ProjectFile::new(title);
    project.repositories = new.repositories;
    let mut task = TaskFile::new(title, Kind::Other);
    task.created = ctx.at;
    let entry = ctx.entry("project created", Some(title.to_string()));
    task.history.push(entry.clone());
    Ok(Change {
        dir: dir.clone(),
        writes: vec![
            Write::Task {
                dir: dir.clone(),
                file: task,
            },
            Write::Project { dir, file: project },
        ],
        entry,
        moves: Vec::new(),
    })
}

fn set_archived(tree: &WorkTree, ctx: &Context, slug: &str, archived: bool) -> Outcome {
    let project: &Project = tree
        .projects
        .iter()
        .find(|project| project.slug == slug)
        .ok_or_else(|| format!("no project is named {slug}"))?;
    // Errors in `project.toml` are badges on the top group, so this guards both files.
    project
        .task
        .check_writable()
        .map_err(|refused| refused.to_string())?;
    let (Some(file), Some(task)) = (&project.file, &project.task.file) else {
        return Err(format!("{slug} has no project.toml or task.toml"));
    };
    if file.archived == archived {
        let state = if archived { "archived" } else { "not archived" };
        return Err(format!("{slug} is already {state}"));
    }
    let mut file = file.clone();
    file.archived = archived;
    let mut task = task.clone();
    let event = if archived {
        "project archived"
    } else {
        "project unarchived"
    };
    let entry = ctx.entry(event, None);
    task.history.push(entry.clone());
    let dir = project.task.dir.clone();
    Ok(Change {
        dir: dir.clone(),
        writes: vec![
            Write::Task {
                dir: dir.clone(),
                file: task,
            },
            Write::Project { dir, file },
        ],
        entry,
        moves: Vec::new(),
    })
}

/// `project: archive`: the project moves to the Closed section.
pub fn project_archive(tree: &WorkTree, ctx: &Context, slug: &str) -> Outcome {
    set_archived(tree, ctx, slug, true)
}

/// `project: unarchive`.
pub fn project_unarchive(tree: &WorkTree, ctx: &Context, slug: &str) -> Outcome {
    set_archived(tree, ctx, slug, false)
}

/// Key of the `[code_repository.<name>]` tables in `project.toml`'s extra keys.
const CODE_REPOSITORY_KEY: &str = "code_repository";

/// Edits `project.toml` of the project `slug` with `edit` (which returns the history event and its
/// detail, or a refusal) and writes it with the top group's `task.toml` carrying the history entry.
fn edit_project(
    tree: &WorkTree,
    ctx: &Context,
    slug: &str,
    edit: impl FnOnce(&mut ProjectFile) -> Result<(&'static str, String), String>,
) -> Outcome {
    let project: &Project = tree
        .projects
        .iter()
        .find(|project| project.slug == slug)
        .ok_or_else(|| format!("no project is named {slug}"))?;
    project
        .task
        .check_writable()
        .map_err(|refused| refused.to_string())?;
    let (Some(file), Some(task)) = (&project.file, &project.task.file) else {
        return Err(format!("{slug} has no project.toml or task.toml"));
    };
    let mut file = file.clone();
    let (event, detail) = edit(&mut file)?;
    let mut task = task.clone();
    let entry = ctx.entry(event, Some(detail));
    task.history.push(entry.clone());
    let dir = project.task.dir.clone();
    Ok(Change {
        dir: dir.clone(),
        writes: vec![
            Write::Task {
                dir: dir.clone(),
                file: task,
            },
            Write::Project { dir, file },
        ],
        entry,
        moves: Vec::new(),
    })
}

/// `project: attach repository`: appends `name` to the project's `repositories`. A name the
/// project already lists is refused.
pub fn project_attach_repository(
    tree: &WorkTree,
    ctx: &Context,
    slug: &str,
    name: &str,
) -> Outcome {
    let name = name.trim();
    if name.is_empty() {
        return Err("a repository needs a name".to_string());
    }
    edit_project(tree, ctx, slug, |file| {
        if file.repositories.iter().any(|existing| existing == name) {
            return Err(format!("{slug} already has the repository {name}"));
        }
        file.repositories.push(name.to_string());
        Ok(("repository attached", name.to_string()))
    })
}

/// `project: detach repository`: removes `name` from the project's `repositories` and its
/// `[code_repository.<name>]` table. Other extra keys stay, and so do the tasks' files and
/// worktrees. Detaching the last repository leaves a project with none.
pub fn project_detach_repository(
    tree: &WorkTree,
    ctx: &Context,
    slug: &str,
    name: &str,
) -> Outcome {
    let name = name.trim();
    edit_project(tree, ctx, slug, |file| {
        let Some(at) = file
            .repositories
            .iter()
            .position(|existing| existing == name)
        else {
            return Err(format!("{name} is already removed from {slug}"));
        };
        file.repositories.remove(at);
        if let Some(toml::Value::Table(tables)) = file.extra.get_mut(CODE_REPOSITORY_KEY) {
            tables.remove(name);
            if tables.is_empty() {
                file.extra.remove(CODE_REPOSITORY_KEY);
            }
        }
        Ok(("repository detached", name.to_string()))
    })
}

fn docs_home_extra(home: &DocsHome) -> &Extra {
    match home {
        DocsHome::Git { extra, .. } | DocsHome::Notion { extra, .. } => extra,
    }
}

fn with_extra(home: DocsHome, extra: Extra) -> DocsHome {
    match home {
        DocsHome::Git { path, .. } => DocsHome::Git { path, extra },
        DocsHome::Notion { page, .. } => DocsHome::Notion { page, extra },
    }
}

/// `project: set docs home`: writes `docs_home` of the project named by `project_id` (its slug,
/// its task id or its project id). A `home` without extra keys inherits those of the existing
/// value, so switching between git and Notion and back loses nothing. Setting the value it
/// already has is refused, so `project.toml` is not rewritten.
pub fn set_docs_home(tree: &WorkTree, ctx: &Context, project_id: &str, home: DocsHome) -> Outcome {
    let project: &Project = tree
        .projects
        .iter()
        .find(|project| {
            project.slug == project_id
                || project.task.id() == Some(project_id)
                || project.file.as_ref().and_then(|file| file.id.as_deref()) == Some(project_id)
        })
        .ok_or_else(|| format!("no project is named {project_id}"))?;
    project
        .task
        .check_writable()
        .map_err(|refused| refused.to_string())?;
    let slug = &project.slug;
    let (Some(file), Some(task)) = (&project.file, &project.task.file) else {
        return Err(format!("{slug} has no project.toml or task.toml"));
    };
    let home = match (&file.docs_home, docs_home_extra(&home).is_empty()) {
        (Some(existing), true) => with_extra(home, docs_home_extra(existing).clone()),
        _ => home,
    };
    if file.docs_home.as_ref() == Some(&home) {
        return Err(format!("{slug} already has that docs home"));
    }
    let kind = match &home {
        DocsHome::Git { .. } => "git",
        DocsHome::Notion { .. } => "notion",
    };
    let mut file = file.clone();
    file.docs_home = Some(home);
    let mut task = task.clone();
    let entry = ctx.entry(&format!("docs home: {kind}"), None);
    task.history.push(entry.clone());
    let dir = project.task.dir.clone();
    Ok(Change {
        dir: dir.clone(),
        writes: vec![
            Write::Task {
                dir: dir.clone(),
                file: task,
            },
            Write::Project { dir, file },
        ],
        entry,
        moves: Vec::new(),
    })
}
