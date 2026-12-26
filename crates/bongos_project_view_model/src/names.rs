//! What a project is called on screen.

use bongos_work_model::store::Project;
use gpui::SharedString;

/// The title of the project's `project.toml` when it has one that is not blank, else the project's
/// slug. The file's id is never used.
pub fn project_name(project: &Project) -> SharedString {
    let title = project
        .file
        .as_ref()
        .map(|file| file.title.trim())
        .filter(|title| !title.is_empty());
    match title {
        Some(title) => SharedString::from(title.to_string()),
        None => SharedString::from(project.slug.clone()),
    }
}

#[cfg(test)]
pub(crate) mod test_support {
    use bongos_work_model::ProjectFile;
    use bongos_work_model::fixtures;
    use bongos_work_model::store::Project;

    pub const UUID: &str = "0193e5a0-7b1c-7cc2-9d4e-5f6a7b8c9d0e";

    pub fn project(slug: &str, title: &str, repositories: &[&str]) -> Project {
        let mut project = fixtures::project(slug, Vec::new());
        let mut file = ProjectFile::new(title);
        file.id = Some(UUID.to_string());
        file.repositories = repositories.iter().map(|name| name.to_string()).collect();
        project.file = Some(file);
        project
    }
}

#[cfg(test)]
mod tests {
    use super::test_support::{UUID, project};
    use super::*;
    use crate::empty::{no_repositories_text, no_tasks_lines};

    #[test]
    fn names_never_show_the_project_id() {
        let project = project("alpha", "Alpha Project", &[]);
        let name = project_name(&project);
        assert_eq!(name.as_ref(), "Alpha Project");
        assert!(!name.contains(UUID));
        let [first, second] = no_tasks_lines(&name, "C-c w n");
        assert!(!first.contains(UUID) && !second.contains(UUID));
        assert!(!no_repositories_text().contains(UUID));
    }

    #[test]
    fn blank_title_falls_back_to_the_slug() {
        for title in ["", "   ", "\t\n"] {
            let project = project("alpha", title, &[]);
            assert_eq!(project_name(&project).as_ref(), "alpha");
        }
        let mut project = project("alpha", "x", &[]);
        project.file = None;
        assert_eq!(project_name(&project).as_ref(), "alpha");
    }
}
