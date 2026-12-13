//! How a review is entered and left: `task: new review` (a pasted pull request URL makes a review
//! task, fetches the pull request, opens the Review tab and then the start dialog), `review: start`,
//! `review: open`, `review: exit`, `review: switch pr`, `review: diff against trunk` and
//! `review: ask agent`, and the `review` chip of a task row while a Review tab of the task is open.
//!
//! The pull requests of a task are its `result` when the kind is `pr` or `prs`. A pasted URL is read
//! by [`parse_pr_ref`] before anything is created or run, and is never put in a shell string.
//! Only operation names and pull request keys are logged, never bodies.
//!
//! The picker for a task of several pull requests is a model ([`PrPickerModel`]); a host installed
//! with [`set_picker_host`] shows it and calls [`choose`] with the pull request picked.

use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::time::SystemTime;

use bongos_review_model::{PrKey, parse_pr_ref};
use bongos_work::{
    Focus, Repository, RowChipsRegistry, RowChipsSource, WorkSettings, WorkStore,
    github_repository, resolve_repository, task_at_point,
};
use bongos_work_model::commands::{self, Context as WorkContext, NewTask, Write};
use bongos_work_model::store::{Project, WorkTree};
use bongos_work_model::{Kind, ResultKind, ResultState, TaskFile, TaskResult};
use gpui::{App, Context, Entity, Global, SharedString, Task, Window};
use settings::Settings as _;
use workspace::Workspace;
use workspace::item::WeakItemHandle;

use crate::actions::{OFF_MESSAGE, show_toast};
use crate::settings::ReviewSettings;
use crate::store::{PrData, PrSession, ReviewStore};
use crate::surface::ReviewSurface;
use crate::view::{ChecksTone, ReviewView, base_label, format_age, stacked_parent};

/// What `task: new review` says when there is no project to put the review in.
pub const NO_PROJECT: &str = "create a project first";

/// The name of the chip a task row shows while a Review tab of the task is open.
pub const CHIP_SOURCE: &str = "review";

/// The action a test sees `task: new review` run when a repository of the project has the pull request.
#[cfg(test)]
const START_ACTION: &str = "task::Start";

/// The action `review: ask agent` runs on the task.
const ASK_ACTION: &str = "chat::NewReview";

// ---------------------------------------------------------------------------------------------
// Reading what the task holds

/// The pull request `text` names, or the message to show. Runs before any process starts and
/// before any task is made; text with options or shell text is refused.
pub fn parse_review_url(text: &str) -> Result<PrKey, String> {
    parse_pr_ref(text).map_err(|error| error.to_string())
}

/// The pull requests of a task, in order: its `result` when the kind is `pr` or `prs`. Anything
/// that is not a pull request is left out; so is a repeat.
pub fn review_prs(file: &TaskFile) -> Vec<PrKey> {
    let Some(result) = file
        .result
        .as_ref()
        .filter(|result| matches!(result.kind, ResultKind::Pr | ResultKind::Prs))
    else {
        return Vec::new();
    };
    let mut keys: Vec<PrKey> = Vec::new();
    for url in result.url.iter().chain(result.urls.iter()) {
        if let Ok(key) = parse_pr_ref(url.trim())
            && !keys.contains(&key)
        {
            keys.push(key);
        }
    }
    keys
}

/// The project a new review goes in: the one whose repositories include `matched` (the name of
/// the repository that has the pull request), else the one `focused` is in, else the only
/// project. `None` when there is no project.
pub fn choose_project<'a>(
    tree: &'a WorkTree,
    matched: Option<&str>,
    focused: Option<&str>,
) -> Option<&'a Project> {
    let usable = || {
        tree.projects
            .iter()
            .filter(|project| !project.file.as_ref().is_some_and(|file| file.archived))
    };
    if let Some(name) = matched
        && let Some(project) = usable().find(|project| {
            project
                .file
                .as_ref()
                .is_some_and(|file| file.repositories.iter().any(|repo| repo == name))
        })
    {
        return Some(project);
    }
    if let Some(id) = focused
        && let Some(project) = usable().find(|project| {
            project
                .task
                .walk()
                .into_iter()
                .any(|task| task.id() == Some(id))
        })
    {
        return Some(project);
    }
    usable().next()
}

// ---------------------------------------------------------------------------------------------
// The picker model

/// One row of the picker.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrPickerItem {
    pub key: PrKey,
    pub number: u64,
    /// Empty until the pull request was fetched.
    pub title: String,
    /// The pull request's own branch; empty until fetched.
    pub head_branch: String,
    pub draft: bool,
    /// `None` until fetched.
    pub checks: Option<ChecksTone>,
    /// `checks 5/6`, or `no checks`; empty until fetched.
    pub checks_label: String,
    /// "3 minutes ago"; empty until fetched.
    pub age: String,
    /// Whether the open Review tab shows this pull request.
    pub this_tab: bool,
    /// Where the pull request is in its stack, from the bottom (1), and how long the stack is.
    pub stack_position: Option<(usize, usize)>,
    /// What the preview says; `None` until fetched.
    pub detail: Option<PrDetail>,
}

/// What the preview of a fetched pull request shows beyond its row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrDetail {
    pub author: String,
    pub files: usize,
    pub added: u64,
    pub removed: u64,
    /// The branch the pull request merges into.
    pub base: String,
    /// The number of the pull request this one is stacked on.
    pub stacked_on: Option<u64>,
    /// The whole stack from the bottom: number and title; empty when not stacked.
    pub stack: Vec<(u64, String)>,
}

/// The stack `pr` is in, from the bottom, `pr` included. Empty when it is not stacked.
fn stack_chain(
    pr: &bongos_review_model::PullRequest,
    stack: &[bongos_review_model::StackEntry],
) -> Vec<(u64, String)> {
    if stack.is_empty() {
        return Vec::new();
    }
    let mut chain = vec![(pr.key.number(), pr.title.clone())];
    let mut base = pr.base_ref.clone();
    // The bound guards a cycle of branch names.
    for _ in 0..=stack.len() {
        match stack.iter().find(|entry| entry.head_ref == base) {
            Some(entry)
                if !chain
                    .iter()
                    .any(|(number, _)| *number == entry.key.number()) =>
            {
                chain.insert(0, (entry.key.number(), entry.title.clone()));
                base = entry.base_ref.clone();
            }
            _ => break,
        }
    }
    let mut head = pr.head_ref.clone();
    for _ in 0..=stack.len() {
        match stack.iter().find(|entry| entry.base_ref == head) {
            Some(entry)
                if !chain
                    .iter()
                    .any(|(number, _)| *number == entry.key.number()) =>
            {
                chain.push((entry.key.number(), entry.title.clone()));
                head = entry.head_ref.clone();
            }
            _ => break,
        }
    }
    chain
}

/// What the picker marks the pull request of the open tab with.
pub const THIS_TAB: &str = "(this tab)";

impl PrPickerItem {
    /// A row for a pull request that was not fetched.
    pub fn unfetched(key: PrKey, this_tab: bool) -> Self {
        Self {
            number: key.number(),
            key,
            title: String::new(),
            head_branch: String::new(),
            draft: false,
            checks: None,
            checks_label: String::new(),
            age: String::new(),
            this_tab,
            stack_position: None,
            detail: None,
        }
    }

    /// A row from a fetched copy, as of `now`.
    pub fn from_data(data: &PrData, now: SystemTime, this_tab: bool) -> Self {
        let pr = &data.pr;
        let mut depth = 1;
        let mut parent = stacked_parent(pr, &data.stack);
        // The bound guards a cycle of branch names.
        while let Some(entry) = parent {
            depth += 1;
            if depth > data.stack.len() + 1 {
                break;
            }
            parent = data
                .stack
                .iter()
                .find(|other| other.head_ref == entry.base_ref && other.key != entry.key);
        }
        let stack_position = (!data.stack.is_empty()).then_some((depth, data.stack.len() + 1));
        Self {
            key: pr.key.clone(),
            number: pr.key.number(),
            title: pr.title.clone(),
            head_branch: pr.head_ref.to_string(),
            draft: pr.is_draft,
            checks: Some(crate::view::ChecksBadge::new(pr.checks).tone()),
            checks_label: crate::view::ChecksBadge::new(pr.checks).text(),
            age: format_age(data.fetched_at, now),
            this_tab,
            stack_position,
            detail: Some(PrDetail {
                author: pr.author.clone(),
                files: data.files.len(),
                added: data.files.iter().map(|file| file.added).sum(),
                removed: data.files.iter().map(|file| file.removed).sum(),
                base: pr.base_ref.to_string(),
                stacked_on: stacked_parent(pr, &data.stack).map(|entry| entry.key.number()),
                stack: stack_chain(pr, &data.stack),
            }),
        }
    }

    /// `(this tab)` for the pull request of the open tab.
    pub fn marker(&self) -> Option<&'static str> {
        self.this_tab.then_some(THIS_TAB)
    }

    fn matches(&self, query: &str) -> bool {
        let query = query.trim().trim_start_matches('#').to_lowercase();
        if query.is_empty() {
            return true;
        }
        self.number.to_string().contains(&query)
            || self.title.to_lowercase().contains(&query)
            || self.head_branch.to_lowercase().contains(&query)
    }
}

/// What the preview of the selected row shows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrPreview {
    pub item: PrPickerItem,
    /// `2/3`: the place in the stack, when the pull request is stacked.
    pub stack: Option<String>,
}

/// The data of the picker: the rows, the filter and the selection. It draws nothing.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PrPickerModel {
    items: Vec<PrPickerItem>,
    query: String,
    /// The indexes of `items` the query keeps.
    visible: Vec<usize>,
    /// An index of `visible`.
    selected: usize,
    /// The label of the diff against trunk, `against <default> (cumulative)`, when it is on.
    trunk: Option<String>,
    /// The task the pull requests belong to; empty when the model was made by hand.
    task_id: String,
}

/// The footer of the picker while the diff is against the trunk.
pub const CUMULATIVE_FOOTER: &str = "cumulative diff";

impl PrPickerModel {
    /// A picker over `items`, the selection on the pull request of the open tab (else the first).
    /// `trunk` is the trunk label while the diff is against the trunk.
    pub fn new(items: Vec<PrPickerItem>, trunk: Option<String>) -> Self {
        let selected = items.iter().position(|item| item.this_tab).unwrap_or(0);
        let visible = (0..items.len()).collect();
        Self {
            items,
            query: String::new(),
            visible,
            selected,
            trunk,
            task_id: String::new(),
        }
    }

    /// The same picker, for the task `task_id`.
    pub fn for_task(mut self, task_id: &str) -> Self {
        self.task_id = task_id.to_string();
        self
    }

    pub fn task_id(&self) -> &str {
        &self.task_id
    }

    pub fn items(&self) -> &[PrPickerItem] {
        &self.items
    }

    pub fn query(&self) -> &str {
        &self.query
    }

    /// The rows the filter keeps, in order.
    pub fn visible(&self) -> Vec<&PrPickerItem> {
        self.visible
            .iter()
            .map(|&index| &self.items[index])
            .collect()
    }

    /// Filters by number (`#12` or `12`), title or head branch; keeps the selected pull request
    /// selected when it still shows, else selects the first row.
    pub fn set_query(&mut self, query: &str) {
        let before = self.selected_item().map(|item| item.key.clone());
        self.query = query.to_string();
        self.visible = (0..self.items.len())
            .filter(|&index| self.items[index].matches(query))
            .collect();
        self.selected = before
            .and_then(|key| {
                self.visible
                    .iter()
                    .position(|&index| self.items[index].key == key)
            })
            .unwrap_or(0);
    }

    pub fn selected_item(&self) -> Option<&PrPickerItem> {
        self.visible
            .get(self.selected)
            .map(|&index| &self.items[index])
    }

    /// The selected place among the visible rows.
    pub fn selected_index(&self) -> usize {
        self.selected
    }

    pub fn select(&mut self, index: usize) {
        if index < self.visible.len() {
            self.selected = index;
        }
    }

    /// Moves the selection by `delta` rows, wrapping around.
    pub fn move_selection(&mut self, delta: isize) {
        let len = self.visible.len() as isize;
        if len > 0 {
            self.selected = (self.selected as isize + delta).rem_euclid(len) as usize;
        }
    }

    /// `2/4`: the selected row among the visible ones; `0/0` when none shows.
    pub fn position_label(&self) -> String {
        if self.visible.is_empty() {
            "0/0".to_string()
        } else {
            format!("{}/{}", self.selected + 1, self.visible.len())
        }
    }

    pub fn preview(&self) -> Option<PrPreview> {
        let item = self.selected_item()?.clone();
        let stack = item
            .stack_position
            .map(|(position, total)| format!("{position}/{total}"));
        Some(PrPreview { item, stack })
    }

    /// `against <default> (cumulative)` while the diff is against the trunk.
    pub fn trunk(&self) -> Option<&str> {
        self.trunk.as_deref()
    }

    /// `cumulative diff` while the diff is against the trunk.
    pub fn footer(&self) -> Option<&'static str> {
        self.trunk.as_ref().map(|_| CUMULATIVE_FOOTER)
    }

    /// The pull request to open: the selected one.
    pub fn confirm(&self) -> Option<PrKey> {
        self.selected_item().map(|item| item.key.clone())
    }
}

/// What a picker is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PickerPurpose {
    /// `review: start`: opens the chosen pull request in a Review tab.
    Start,
    /// `review: switch pr`: the open tab shows the chosen pull request.
    Switch,
}

/// Shows a picker: given the model, what it is for and the workspace. When the user picks a row
/// the host calls [`choose`].
pub type PickerHost =
    Rc<dyn Fn(PrPickerModel, PickerPurpose, &mut Workspace, &mut Window, &mut Context<Workspace>)>;

struct PickerHostGlobal(Option<PickerHost>);

impl Global for PickerHostGlobal {}

/// Installs the host that shows pickers (`None` removes it).
pub fn set_picker_host(host: Option<PickerHost>, cx: &mut App) {
    cx.set_global(PickerHostGlobal(host));
}

/// The picker over the pull requests of the task `task_id`, as of `now`. The pull request of the
/// Review tab of the task, if open, is marked, and the picker has the trunk label while that tab
/// diffs against the trunk.
pub fn picker_model(task_id: &str, keys: &[PrKey], now: SystemTime, cx: &App) -> PrPickerModel {
    let tab = ReviewSurface::for_task(task_id, cx);
    let current = tab.as_ref().map(|tab| tab.read(cx).key(cx));
    let store = cx
        .try_global::<crate::store::GlobalReviewStore>()
        .map(|s| s.0.clone());
    let items = keys
        .iter()
        .map(|key| {
            let this_tab = current.as_ref() == Some(key);
            match store
                .as_ref()
                .and_then(|store| store.read(cx).session_data(task_id, key, cx))
            {
                Some(data) => PrPickerItem::from_data(&data, now, this_tab),
                None => PrPickerItem::unfetched(key.clone(), this_tab),
            }
        })
        .collect();
    PrPickerModel::new(items, tab.and_then(|tab| trunk_label(&tab, cx))).for_task(task_id)
}

/// `against <default> (cumulative)` while `view` diffs against the trunk.
pub fn trunk_label(view: &Entity<ReviewView>, cx: &App) -> Option<String> {
    let view = view.read(cx);
    if !view.trunk_diff() {
        return None;
    }
    let data = view.session.read(cx).data()?;
    Some(base_label(&data.pr, &data.stack, true))
}

/// Shows the picker over the pull requests of the task `task_id` through the installed host.
/// Returns the model that was shown; `None` when no host is installed.
pub fn open_picker(
    workspace: &mut Workspace,
    task_id: &str,
    keys: &[PrKey],
    purpose: PickerPurpose,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Option<PrPickerModel> {
    let host = cx.try_global::<PickerHostGlobal>()?.0.clone()?;
    let model = picker_model(task_id, keys, SystemTime::now(), cx);
    host(model.clone(), purpose, workspace, window, cx);
    Some(model)
}

// ---------------------------------------------------------------------------------------------
// Opening and leaving the tab

/// The item that was active when review mode was entered, by task.
#[derive(Default)]
struct Previous(HashMap<String, Box<dyn WeakItemHandle>>);

impl Global for Previous {}

/// Opens the Review tab of `key` for the task, or shows `key` in the tab the task has in this
/// workspace. Records the item that was active, for `review: exit`.
pub fn open_tab(
    workspace: &mut Workspace,
    task_id: &str,
    key: PrKey,
    repository: Option<PathBuf>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> anyhow::Result<Entity<ReviewView>> {
    let existing = workspace
        .items_of_type::<ReviewView>(cx)
        .find(|view| view.read(cx).task_id() == task_id);
    if let Some(view) = existing {
        if view.read(cx).key(cx) != key {
            view.update(cx, |view, cx| view.switch_pr(key, cx))?;
        }
        workspace.activate_item(&view, true, true, window, cx);
        return Ok(view);
    }
    let previous = workspace.active_item(cx).map(|item| item.downgrade_item());
    let view = ReviewView::open_in_workspace(workspace, task_id, key, repository, window, cx)?;
    if let Some(previous) = previous {
        cx.default_global::<Previous>()
            .0
            .insert(task_id.to_string(), previous);
    }
    Ok(view)
}

/// `review: exit`: closes the Review tab and shows the item that was active when review mode was
/// entered. Returns whether a tab was closed.
pub fn exit(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) -> bool {
    let Some(view) = workspace.active_item_as::<ReviewView>(cx) else {
        return false;
    };
    let task_id = view.read(cx).task_id().to_string();
    let previous = cx
        .default_global::<Previous>()
        .0
        .remove(&task_id)
        .and_then(|weak| weak.upgrade());
    let id = view.entity_id();
    workspace.active_pane().update(cx, |pane, cx| {
        pane.remove_item(id, false, false, window, cx);
    });
    if let Some(previous) = previous {
        workspace.activate_item(previous.as_ref(), true, true, window, cx);
    }
    true
}

/// What a picker choice does: opens the pull request (`Start`) or switches the open tab to it
/// (`Switch`).
pub fn choose(
    workspace: &mut Workspace,
    task_id: &str,
    purpose: PickerPurpose,
    key: PrKey,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Result<Entity<ReviewView>, String> {
    if !ReviewSettings::get_global(cx).enabled {
        return Err(OFF_MESSAGE.to_string());
    }
    if !task_prs(task_id, cx).contains(&key) {
        return Err(format!("{key} is not a pull request of this review"));
    }
    let repository = repository_of(task_id, cx);
    let result = match purpose {
        PickerPurpose::Switch => match workspace
            .active_item_as::<ReviewView>(cx)
            .filter(|view| view.read(cx).task_id() == task_id)
        {
            Some(view) => view
                .update(cx, |view, cx| view.switch_pr(key, cx))
                .map(|()| view),
            None => open_tab(workspace, task_id, key, repository, window, cx),
        },
        PickerPurpose::Start => open_tab(workspace, task_id, key, repository, window, cx),
    };
    result.map_err(|error| error.to_string())
}

/// The path of the repository of the task, when one is configured for it.
fn repository_of(task_id: &str, cx: &App) -> Option<PathBuf> {
    let tree = WorkStore::global(cx)?.read(cx).snapshot()?;
    let repositories = &WorkSettings::get_global(cx).repositories;
    resolve_repository(&tree, task_id, repositories)
        .map(|repository| bongos_work::expand_home(&repository.path))
}

// ---------------------------------------------------------------------------------------------
// Actions

/// Runs the action `name` in the window. Returns whether it was available. (A test records the
/// names instead.)
fn dispatch_by_name(name: &str, window: &mut Window, cx: &mut App) -> bool {
    #[cfg(test)]
    {
        let _ = &window;
        cx.default_global::<tests_support::Dispatched>()
            .0
            .push(name.to_string());
        return true;
    }
    #[cfg(not(test))]
    {
        let Ok(action) = cx.build_action(name, None) else {
            return false;
        };
        if !window.is_action_available(action.as_ref(), cx) {
            return false;
        }
        window.dispatch_action(action, cx);
        true
    }
}

/// Runs `task: start` on the task `task_id` itself, without the picker the command asks with, so
/// the review has its worktree when its start dialog opens. (A test records the action's name.)
fn start_new_task(
    task_id: &str,
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> bool {
    #[cfg(test)]
    {
        let _ = (task_id, &workspace, &window);
        cx.default_global::<tests_support::Dispatched>()
            .0
            .push(START_ACTION.to_string());
        true
    }
    #[cfg(not(test))]
    {
        bongos_work::start_task(task_id, workspace, window, cx);
        true
    }
}

/// The names of the actions [`dispatch_by_name`] ran, for tests.
#[cfg(test)]
pub(crate) mod tests_support {
    #[derive(Default)]
    pub(crate) struct Dispatched(pub Vec<String>);

    impl gpui::Global for Dispatched {}
}

/// The review task `review: start`, `review: open` and the others act on: the task of the active
/// Review tab, else the task at point.
fn review_task(
    workspace: &Workspace,
    window: &Window,
    cx: &App,
) -> Result<(String, Vec<PrKey>), String> {
    if let Some(view) = workspace.active_item_as::<ReviewView>(cx) {
        let task_id = view.read(cx).task_id().to_string();
        let keys = task_prs(&task_id, cx);
        let keys = if keys.is_empty() {
            vec![view.read(cx).key(cx)]
        } else {
            keys
        };
        return Ok((task_id, keys));
    }
    let Some(task_id) = task_at_point(workspace, window, cx) else {
        return Err("Focus a review task first".to_string());
    };
    let tree = WorkStore::global(cx)
        .and_then(|store| store.read(cx).snapshot())
        .ok_or("Work is not ready")?;
    let file = tree
        .task_by_id(&task_id)
        .and_then(|task| task.file.as_ref())
        .filter(|file| file.kind == Kind::Review)
        .ok_or("The focused task is not a review")?;
    let keys = review_prs(file);
    if keys.is_empty() {
        return Err("This review has no pull request yet".to_string());
    }
    Ok((task_id, keys))
}

fn task_prs(task_id: &str, cx: &App) -> Vec<PrKey> {
    WorkStore::global(cx)
        .and_then(|store| store.read(cx).snapshot())
        .and_then(|tree| {
            tree.task_by_id(task_id)
                .and_then(|task| task.file.as_ref().map(review_prs))
        })
        .unwrap_or_default()
}

/// `review: start`: opens the pull request of the review task, or asks which when there are
/// several. A review task without a worktree is started here too; its workflows refuse with the
/// reason, in the start dialog.
pub fn start(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let (task_id, keys) = match review_task(workspace, window, cx) {
        Ok(found) => found,
        Err(message) => return show_toast(workspace, message, cx),
    };
    if keys.len() > 1 {
        if open_picker(workspace, &task_id, &keys, PickerPurpose::Start, window, cx).is_none() {
            show_toast(
                workspace,
                "There is no picker to choose a pull request".into(),
                cx,
            );
        }
        return;
    }
    let key = keys[0].clone();
    match choose(workspace, &task_id, PickerPurpose::Start, key, window, cx) {
        Ok(view) => {
            refresh_in_background(&view, cx);
        }
        Err(message) => show_toast(workspace, message, cx),
    }
}

fn refresh_in_background(view: &Entity<ReviewView>, cx: &mut App) {
    let session: Entity<PrSession> = view.read(cx).session.clone();
    // The session keeps the running refresh.
    drop(session.update(cx, |session, cx| session.refresh(cx)));
}

/// `review: open`: opens the Review tab of the first pull request of the review task.
pub fn open(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let (task_id, keys) = match review_task(workspace, window, cx) {
        Ok(found) => found,
        Err(message) => return show_toast(workspace, message, cx),
    };
    if let Err(message) = choose(
        workspace,
        &task_id,
        PickerPurpose::Start,
        keys[0].clone(),
        window,
        cx,
    ) {
        show_toast(workspace, message, cx);
    }
}

/// `review: switch pr`: the picker over the pull requests of the task of the active Review tab.
pub fn switch_pr(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    if workspace.active_item_as::<ReviewView>(cx).is_none() {
        return show_toast(workspace, "Open a Review tab first".to_string(), cx);
    }
    let (task_id, keys) = match review_task(workspace, window, cx) {
        Ok(found) => found,
        Err(message) => return show_toast(workspace, message, cx),
    };
    if open_picker(
        workspace,
        &task_id,
        &keys,
        PickerPurpose::Switch,
        window,
        cx,
    )
    .is_none()
    {
        show_toast(
            workspace,
            "There is no picker to choose a pull request".into(),
            cx,
        );
    }
}

/// `review: diff against trunk`: swaps the diff base of the active Review tab between the base
/// and the trunk. Returns the label of the top bar after the swap.
pub fn diff_against_trunk(
    workspace: &mut Workspace,
    cx: &mut Context<Workspace>,
) -> Option<String> {
    let view = workspace.active_item_as::<ReviewView>(cx)?;
    view.update(cx, |view, cx| view.toggle_trunk_diff(cx));
    let label = view.read(cx).top_bar(cx).map(|bar| bar.base_label);
    if let Some(label) = &label {
        show_toast(workspace, label.clone(), cx);
    }
    label
}

/// `review: ask agent`: starts the review chat (`chat::NewReview`) on the task of the active
/// Review tab. Returns the task.
pub fn ask_agent(
    workspace: &mut Workspace,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Option<String> {
    let Some(view) = workspace.active_item_as::<ReviewView>(cx) else {
        show_toast(workspace, "Open a Review tab first".to_string(), cx);
        return None;
    };
    let task_id = view.read(cx).task_id().to_string();
    if let Some(focus) = Focus::global(cx) {
        focus.update(cx, |focus, cx| focus.set(Some(task_id.clone()), cx));
    }
    if !dispatch_by_name(ASK_ACTION, window, cx) {
        show_toast(
            workspace,
            "The review chat is not available".to_string(),
            cx,
        );
        return None;
    }
    Some(task_id)
}

// ---------------------------------------------------------------------------------------------
// `task: new review`

/// What `task: new review` made.
pub struct Opened {
    pub task_id: String,
    pub key: PrKey,
    pub view: Entity<ReviewView>,
    /// Why the first fetch did not give a copy; the tab is open offline.
    pub offline: Option<String>,
    /// Whether `task: start` was run (a repository of the project has the pull request).
    pub started: bool,
}

fn new_review_task(
    key: &PrKey,
    repository: Option<String>,
    parent: String,
) -> impl Fn(&WorkTree, &WorkContext) -> commands::Outcome + Send + 'static {
    let goal = format!("Review {key}");
    let url = key.url();
    move |tree, ctx| {
        let new = NewTask {
            goal: goal.clone(),
            kind: Some(Kind::Review),
            repository: repository.clone(),
            todos: None,
            work_kind: None,
        };
        let mut change = commands::new_child(tree, ctx, &parent, new)?;
        let dir = change.dir.clone();
        for write in &mut change.writes {
            if let Write::Task { dir: written, file } = write
                && *written == dir
            {
                file.result = Some(TaskResult {
                    kind: ResultKind::Pr,
                    url: Some(url.clone()),
                    state: Some(ResultState::Open),
                    urls: Vec::new(),
                    extra: Default::default(),
                });
            }
        }
        Ok(change)
    }
}

/// `task: new review`: reads the URL, makes the review task in the project of the pull request's
/// repository (else the focused project), runs `task: start` when a repository of the project has
/// the pull request, fetches the pull request once, opens the Review tab and then the start dialog.
/// A URL that is not a pull request, or no project, makes nothing. A failed first fetch keeps the
/// task and opens the tab offline.
pub fn new_review(
    workspace: &mut Workspace,
    text: &str,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> Task<Result<Opened, String>> {
    if !ReviewSettings::get_global(cx).enabled {
        return Task::ready(Err(OFF_MESSAGE.to_string()));
    }
    let key = match parse_review_url(text) {
        Ok(key) => key,
        Err(message) => return Task::ready(Err(message)),
    };
    let _ = &workspace;
    let Some(store) = WorkStore::global(cx) else {
        return Task::ready(Err(NO_PROJECT.to_string()));
    };
    let Some(tree) = store.read(cx).snapshot() else {
        return Task::ready(Err("Work is not ready".to_string()));
    };
    let focused = Focus::global(cx).and_then(|focus| focus.read(cx).task_id().map(str::to_string));
    let repositories: Vec<Repository> = WorkSettings::get_global(cx).repositories.clone();
    let fs = store.read(cx).fs();
    let github = format!("{}/{}", key.owner(), key.repo());
    log::info!("review: new review of {key}");
    cx.spawn_in(window, async move |workspace, cx| {
        let matched = github_repository(fs, &repositories, &github).await;
        let parent = choose_project(
            &tree,
            matched.as_ref().map(|r| r.name.as_str()),
            focused.as_deref(),
        )
        .and_then(|project| project.task.id().map(str::to_string))
        .ok_or_else(|| NO_PROJECT.to_string())?;
        let command = new_review_task(&key, matched.as_ref().map(|r| r.name.clone()), parent);
        let ctx = WorkContext::new("review", bongos_work_model::now());
        let written = store.update(cx, |store, cx| store.write(ctx, command, cx));
        let change = written.await.map_err(|error| error.to_string())?;
        let task_id = change
            .task_file(&change.dir)
            .map(|file| file.id.clone())
            .ok_or("The review task was not made")?;
        log::info!("review: made the task {task_id} for {key}");

        let repository = matched.as_ref().map(|r| bongos_work::expand_home(&r.path));
        let started = workspace
            .update_in(cx, |workspace, window, cx| {
                if matched.is_none() {
                    return false;
                }
                if let Some(focus) = Focus::global(cx) {
                    focus.update(cx, |focus, cx| focus.set(Some(task_id.clone()), cx));
                }
                start_new_task(&task_id, workspace, window, cx)
            })
            .map_err(|error| error.to_string())?;

        let session = workspace
            .update(cx, |_, cx| {
                let store = ReviewStore::global(cx);
                store
                    .update(cx, |store, cx| {
                        store.session(&task_id, key.clone(), repository.clone(), cx)
                    })
                    .map_err(|error| error.to_string())
            })
            .map_err(|error| error.to_string())??;
        // One refresh is one `fetch_pr` and one `fetch_threads`.
        let refreshed = session.update(cx, |session, cx| session.refresh(cx));
        let offline = refreshed.await.message();

        workspace
            .update_in(cx, |workspace, window, cx| {
                let view = open_tab(workspace, &task_id, key.clone(), repository, window, cx)
                    .map_err(|error| error.to_string())?;
                if let Some(message) = &offline {
                    show_toast(workspace, message.clone(), cx);
                }
                crate::start_dialog::open(workspace, &view, window, cx);
                Ok(Opened {
                    task_id,
                    key,
                    view,
                    offline,
                    started,
                })
            })
            .map_err(|error| error.to_string())?
    })
}

/// Runs `task: new review` on the text of the minibuffer answer, toasting a refusal.
pub fn run_new_review(
    workspace: &mut Workspace,
    text: &str,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let task = new_review(workspace, text, window, cx);
    cx.spawn(async move |workspace, cx| {
        if let Err(message) = task.await {
            workspace
                .update(cx, |workspace, cx| show_toast(workspace, message, cx))
                .ok();
        }
    })
    .detach();
}

/// `task: new review` from the command palette: asks for the URL, then [`run_new_review`].
pub fn ask_and_run(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    if !ReviewSettings::get_global(cx).enabled {
        return show_toast(workspace, OFF_MESSAGE.to_string(), cx);
    }
    bongos_work::ask(
        workspace,
        "Review which pull request (URL)",
        "",
        false,
        Box::new(|text, workspace, window, cx| run_new_review(workspace, &text, window, cx)),
        window,
        cx,
    );
}

// ---------------------------------------------------------------------------------------------
// The live-mode source

/// The `review` chip of a task row while a Review tab of the task is open.
struct ReviewChips;

impl RowChipsSource for ReviewChips {
    fn chips(&self, task_id: &str, cx: &App) -> Vec<SharedString> {
        if ReviewSettings::get_global(cx).enabled && ReviewSurface::for_task(task_id, cx).is_some()
        {
            vec![SharedString::from("review")]
        } else {
            Vec::new()
        }
    }
}

/// Registers the `review` chip source.
pub fn init(cx: &mut App) {
    RowChipsRegistry::add_source(CHIP_SOURCE, Rc::new(ReviewChips), cx);
}
