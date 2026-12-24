use settings::{RegisterSetting, Settings, SettingsContent, WorkRepositoryContent};

/// The default of a repository's `branch_template`: the branch is named after the task.
pub const DEFAULT_BRANCH_TEMPLATE: &str = "{slug}";

/// The `work` settings (user level only: the tree is per machine).
#[derive(Clone, Debug, PartialEq, RegisterSetting)]
pub struct WorkSettings {
    /// While false, nothing under `~/.bongos` is read or watched.
    pub enabled: bool,
    /// Default width of the Work window, in pixels.
    pub default_width: f32,
    /// Days without activity after which an open item fades.
    pub fade_after_days: f64,
    /// Days without activity after which an open item is stale.
    pub stale_after_days: f64,
    /// The repositories tasks can name.
    pub repositories: Vec<Repository>,
    /// The worktree root template of repositories without their own; `None` is the central
    /// directory.
    pub default_worktree_root: Option<String>,
    /// Whether dependency edges between tasks that are not siblings are read and written.
    pub cross_task_edges: bool,
}

/// One entry of `work.repositories`, with its defaults filled in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Repository {
    pub name: String,
    /// The path of the primary checkout, as written (it may start with `~`).
    pub path: String,
    /// Prepares a fresh worktree of the repository.
    pub setup_command: Option<String>,
    /// Whether a merged PR completes the ships todo of a task in this repository.
    pub merge_is_ship: bool,
    /// Whether the repository deploys. Without deployments a new task defaults to `pr-merge`.
    pub deployments: bool,
    /// The branch name of a task; `{slug}` stands for its slug.
    pub branch_template: String,
    /// The worktree root template of the repository's tasks; `None` uses
    /// [`WorkSettings::default_worktree_root`].
    pub worktree_root: Option<String>,
    /// The clone URL the project declares for the repository; `None` for a machine entry the
    /// project does not declare.
    pub url: Option<String>,
    /// The default branch the project declares, read before the checkout's `origin/HEAD`.
    pub default_branch: Option<String>,
    /// The merge method the project declares (`squash`, `merge` or `rebase`).
    pub merge_method: Option<String>,
    /// The token name the project declares for pushing and merging.
    pub token: Option<String>,
}

impl Repository {
    /// Whether the repository has a checkout path on this machine.
    pub fn has_path(&self) -> bool {
        !self.path.trim().is_empty()
    }
}

impl From<&WorkRepositoryContent> for Repository {
    fn from(content: &WorkRepositoryContent) -> Self {
        Self {
            name: content.name.clone(),
            path: content.path.clone(),
            setup_command: content.setup_command.clone(),
            merge_is_ship: content.merge_is_ship.unwrap_or(true),
            deployments: content.deployments.unwrap_or(true),
            branch_template: content
                .branch_template
                .clone()
                .unwrap_or_else(|| DEFAULT_BRANCH_TEMPLATE.to_string()),
            worktree_root: template(content.worktree_root.as_deref()),
            url: None,
            default_branch: None,
            merge_method: None,
            token: None,
        }
    }
}

impl Settings for WorkSettings {
    fn from_settings(content: &SettingsContent) -> Self {
        let work = content.work.clone().expect("default.json defines `work`");
        Self {
            enabled: work.enabled.expect("default.json defines `work.enabled`"),
            default_width: work
                .default_width
                .expect("default.json defines `work.default_width`"),
            fade_after_days: work
                .fade_after_days
                .expect("default.json defines `work.fade_after_days`"),
            stale_after_days: work
                .stale_after_days
                .expect("default.json defines `work.stale_after_days`"),
            repositories: work
                .repositories
                .expect("default.json defines `work.repositories`")
                .iter()
                .map(Repository::from)
                .collect(),
            default_worktree_root: template(work.default_worktree_root.as_deref()),
            cross_task_edges: work.cross_task_edges.unwrap_or(true),
        }
    }
}

/// A worktree root template as set; an empty or blank one counts as unset.
fn template(text: Option<&str>) -> Option<String> {
    text.filter(|text| !text.trim().is_empty())
        .map(str::to_string)
}

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::TestAppContext;
    use settings::SettingsStore;

    #[gpui::test]
    fn test_a_settings_file_with_the_removed_dock_key_loads_without_error(cx: &mut TestAppContext) {
        cx.update(|cx| {
            let mut store = SettingsStore::new(cx, &settings::default_settings());
            let parsed = store.set_user_settings(
                r#"{ "work": { "dock": "right", "default_width": 500, "fade_after_days": 2.5 } }"#,
                cx,
            );
            parsed.expect("a user file with `work.dock` loads");
            cx.set_global(store);
            WorkSettings::register(cx);
            let settings = WorkSettings::get_global(cx);
            assert_eq!(settings.default_width, 500.0);
            assert_eq!(settings.fade_after_days, 2.5);
        });
    }
}
