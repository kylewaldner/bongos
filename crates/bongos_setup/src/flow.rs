//! The first-run setup flow: a tab in the center pane that asks for the keybinding mode, the
//! prompt style and the repositories, one page at a time, and ends with a summary.
//!
//! [`FlowState`] is the whole of the flow without a window: the pages, the answers, the repositories
//! picked so far and the message of the last refused pick. [`SetupFlowView`] draws it and runs the
//! side effects (the pickers, the apply, closing the tab). Nothing is written until Finish or
//! Skip setup; closing the tab ends the flow as Skip setup does, once.

use std::cell::Cell;
use std::path::{Path, PathBuf};

use bongos_minibuffer::{Outcome, Session};
use bongos_setup_model::{
    ExistingEntry, KeymapChoice, NewEntry, PickedRepository, PromptStyleChoice, RepositoryHealth,
    SetupAnswers, git_check, health, marker_path, normalize, plan_add,
};
use bongos_work::{WorkPanel, WorkSettings};
use gpui::{
    AnyElement, App, Context, EventEmitter, FocusHandle, Focusable, IntoElement,
    ParentElement as _, PathPromptOptions, Render, SharedString, Styled as _, Task, WeakEntity,
    Window,
};
use settings::Settings as _;
use ui::{Color, Icon, IconName, Label, LabelCommon as _, LabelSize, prelude::*};
use workspace::item::Item;
use workspace::notifications::NotificationId;
use workspace::{SaveIntent, Toast, Workspace};

use crate::actions::SetupToast;
use crate::apply::{ApplyEnv, ApplyReport, apply_with, current_keymap, current_style};
use crate::controls::{
    ChoiceRow, ChoiceValue, keymap_choices, prompt_style_choices, repository_row, style_preview,
};

/// The title of the tab.
pub const TITLE: &str = "Setup";

/// The name of the prompt that asks for a repository path, listed in `minibuffer.enabled_for`.
pub const PATH_PROMPT_HOST: &str = "setup_repository_path";

/// The prompt that asks for a repository path.
pub const PATH_PROMPT: &str = "Repository: ";

/// The message under the list when nothing was typed.
pub const EMPTY_PATH_MESSAGE: &str = "Type the path of a folder";

/// A page of the flow.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Page {
    Keymap,
    PromptStyle,
    Repositories,
    Summary,
}

impl Page {
    /// The pages in order.
    pub const ALL: [Page; 4] = [
        Page::Keymap,
        Page::PromptStyle,
        Page::Repositories,
        Page::Summary,
    ];

    /// "Step N of 3" on the three question pages, nothing on the summary.
    pub fn step_text(self) -> Option<&'static str> {
        match self {
            Page::Keymap => Some("Step 1 of 3"),
            Page::PromptStyle => Some("Step 2 of 3"),
            Page::Repositories => Some("Step 3 of 3"),
            Page::Summary => None,
        }
    }

    /// The heading of the page.
    pub fn title(self) -> &'static str {
        match self {
            Page::Keymap => "Keybinding mode",
            Page::PromptStyle => "Prompt style",
            Page::Repositories => "Repositories",
            Page::Summary => "Summary",
        }
    }

    fn next(self) -> Option<Page> {
        match self {
            Page::Keymap => Some(Page::PromptStyle),
            Page::PromptStyle => Some(Page::Repositories),
            Page::Repositories => Some(Page::Summary),
            Page::Summary => None,
        }
    }

    fn previous(self) -> Option<Page> {
        match self {
            Page::Keymap => None,
            Page::PromptStyle => Some(Page::Keymap),
            Page::Repositories => Some(Page::PromptStyle),
            Page::Summary => Some(Page::Repositories),
        }
    }
}

/// A repository already in `work.repositories`: a fixed row of the Repositories page.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ListedRepository {
    pub name: String,
    /// The path as written in the settings.
    pub path: String,
    pub health: RepositoryHealth,
    /// The path a pick is compared with.
    canonical: PathBuf,
}

impl ListedRepository {
    pub fn new(name: &str, path: &str, home: &Path) -> Self {
        // Blank text is never normalized: it would stand for the current folder.
        let canonical = if path.trim().is_empty() {
            PathBuf::from(path)
        } else {
            normalize(path, home, home).unwrap_or_else(|_| PathBuf::from(path))
        };
        Self {
            name: name.to_string(),
            path: path.to_string(),
            health: health(path, home),
            canonical,
        }
    }
}

/// What the Summary page says.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Summary {
    /// One line per answer.
    pub answers: Vec<String>,
    /// "Saved to <settings file>".
    pub saved_to: String,
    /// "Setup state: <marker path>".
    pub setup_state: String,
}

/// The flow without a window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FlowState {
    page: Page,
    initial_keymap: KeymapChoice,
    initial_style: PromptStyleChoice,
    keymap: KeymapChoice,
    prompt_style: PromptStyleChoice,
    listed: Vec<ListedRepository>,
    picks: Vec<NewEntry>,
    refusal: Option<String>,
    home: PathBuf,
}

impl FlowState {
    /// A flow on its first page, preselected to `keymap` and `prompt_style`, with the repositories
    /// `listed` as fixed rows. `home` is what a typed `~` stands for.
    pub fn new(
        keymap: KeymapChoice,
        prompt_style: PromptStyleChoice,
        listed: Vec<ListedRepository>,
        home: PathBuf,
    ) -> Self {
        Self {
            page: Page::Keymap,
            initial_keymap: keymap,
            initial_style: prompt_style,
            keymap,
            prompt_style,
            listed,
            picks: Vec::new(),
            refusal: None,
            home,
        }
    }

    /// A flow preselected to the current settings: the base keymap, `minibuffer.style` and the
    /// entries of `work.repositories`. Those are `emacs`, `modal` and none on a fresh machine.
    pub fn from_app(home: PathBuf, cx: &App) -> Self {
        let listed = WorkSettings::get_global(cx)
            .repositories
            .iter()
            .map(|repository| ListedRepository::new(&repository.name, &repository.path, &home))
            .collect();
        Self::new(current_keymap(cx), current_style(cx), listed, home)
    }

    pub fn page(&self) -> Page {
        self.page
    }

    pub fn keymap(&self) -> KeymapChoice {
        self.keymap
    }

    pub fn prompt_style(&self) -> PromptStyleChoice {
        self.prompt_style
    }

    /// The repositories already in the settings, shown as fixed rows.
    pub fn listed(&self) -> &[ListedRepository] {
        &self.listed
    }

    /// The repositories picked in this flow, in the order they were picked.
    pub fn picks(&self) -> &[NewEntry] {
        &self.picks
    }

    /// Why the last pick was refused; it shows under the list.
    pub fn refusal(&self) -> Option<&str> {
        self.refusal.as_deref()
    }

    /// The keymap rows, the chosen one marked.
    pub fn keymap_rows(&self) -> Vec<ChoiceRow> {
        keymap_choices(self.keymap)
    }

    /// The prompt style rows, the chosen one marked.
    pub fn prompt_style_rows(&self) -> Vec<ChoiceRow> {
        let mut rows = prompt_style_choices();
        for row in &mut rows {
            row.selected = row.value == ChoiceValue::PromptStyle(self.prompt_style);
        }
        rows
    }

    /// Chooses the answer a row stands for.
    pub fn choose(&mut self, value: ChoiceValue) {
        match value {
            ChoiceValue::Keymap(choice) => self.keymap = choice,
            ChoiceValue::PromptStyle(choice) => self.prompt_style = choice,
        }
    }

    /// Moves to the next page, keeping the answers.
    pub fn next(&mut self) {
        if let Some(page) = self.page.next() {
            self.page = page;
            self.refusal = None;
        }
    }

    /// Moves to the previous page, keeping the answers.
    pub fn back(&mut self) {
        if let Some(page) = self.page.previous() {
            self.page = page;
            self.refusal = None;
        }
    }

    /// Takes the page's preselection (the value the flow started with; no new repositories) and
    /// moves on. On the summary there is nothing to take.
    pub fn skip(&mut self) {
        match self.page {
            Page::Keymap => self.keymap = self.initial_keymap,
            Page::PromptStyle => self.prompt_style = self.initial_style,
            Page::Repositories => self.picks.clear(),
            Page::Summary => return,
        }
        self.next();
    }

    /// Adds the folder typed or picked as `text`, or refuses it with a message that shows under
    /// the list and changes nothing else.
    pub fn add_path(&mut self, text: &str) -> Result<(), String> {
        match self.check_path(text) {
            Ok(entry) => {
                self.picks.push(entry);
                self.refusal = None;
                Ok(())
            }
            Err(message) => {
                self.refusal = Some(message.clone());
                Err(message)
            }
        }
    }

    /// [`add_path`](Self::add_path) for a path the folder picker returned.
    pub fn add_picked(&mut self, path: &Path) -> Result<(), String> {
        match path.to_str() {
            Some(text) => self.add_path(text),
            None => {
                let message = format!("{} is not a UTF-8 path", path.display());
                self.refusal = Some(message.clone());
                Err(message)
            }
        }
    }

    fn check_path(&self, text: &str) -> Result<NewEntry, String> {
        let text = text.trim();
        if text.is_empty() {
            return Err(EMPTY_PATH_MESSAGE.to_string());
        }
        let path = normalize(text, &self.home, &self.home)
            .map_err(|problem| format!("{text}: {problem}"))?;
        let shown = path.display();
        if path.to_str().is_none() {
            return Err(format!("{shown} is not a UTF-8 path"));
        }
        git_check(&path).map_err(|problem| format!("{shown}: {problem}"))?;
        if let Some(same) = self.picks.iter().find(|pick| pick.path == path) {
            return Err(format!("{shown}: Already picked as {}", same.name));
        }
        plan_add(&self.existing_entries(), &path).map_err(|refusal| format!("{shown}: {refusal}"))
    }

    /// The entries a new pick is named and compared against: the listed repositories, then the
    /// picks so far.
    fn existing_entries(&self) -> Vec<ExistingEntry> {
        self.listed
            .iter()
            .map(|listed| ExistingEntry {
                name: listed.name.clone(),
                path: listed.canonical.clone(),
            })
            .chain(self.picks.iter().map(|pick| ExistingEntry {
                name: pick.name.clone(),
                path: pick.path.clone(),
            }))
            .collect()
    }

    /// Takes a pick back out of the list.
    pub fn remove_pick(&mut self, index: usize) {
        if index < self.picks.len() {
            self.picks.remove(index);
            self.refusal = None;
        }
    }

    /// The answers Finish applies.
    pub fn answers(&self) -> SetupAnswers {
        SetupAnswers {
            keymap: self.keymap,
            prompt_style: self.prompt_style,
            repositories: self
                .picks
                .iter()
                .map(|pick| PickedRepository {
                    path: pick.path.clone(),
                })
                .collect(),
        }
    }

    /// The answers Skip setup applies: every page's preselection. On a fresh machine these are the
    /// defaults, which write nothing but the marker.
    pub fn skip_answers(&self) -> SetupAnswers {
        SetupAnswers {
            keymap: self.initial_keymap,
            prompt_style: self.initial_style,
            repositories: Vec::new(),
        }
    }

    /// What the Summary page says, with the files the apply writes.
    pub fn summary(&self, settings_file: &Path, state_marker: &Path) -> Summary {
        let mut answers = vec![
            format!("Keybinding mode: {}", keymap_title(self.keymap)),
            format!("Prompt style: {}", style_title(self.prompt_style)),
        ];
        if self.listed.is_empty() && self.picks.is_empty() {
            answers.push("Repositories: none".to_string());
        } else {
            answers.push("Repositories:".to_string());
            for listed in &self.listed {
                answers.push(format!("{} ({}, already listed)", listed.path, listed.name));
            }
            for pick in &self.picks {
                answers.push(format!("{} ({}, new)", pick.path.display(), pick.name));
            }
        }
        Summary {
            answers,
            saved_to: format!("Saved to {}", settings_file.display()),
            setup_state: format!("Setup state: {}", state_marker.display()),
        }
    }

    fn row_count(&self) -> usize {
        match self.page {
            Page::Keymap => self.keymap_rows().len(),
            Page::PromptStyle => self.prompt_style_rows().len(),
            Page::Repositories => self.picks.len() + 3,
            Page::Summary => 0,
        }
    }

    fn row_at(&self, index: usize) -> Option<FlowRow> {
        if index >= self.row_count() {
            return None;
        }
        match self.page {
            Page::Keymap | Page::PromptStyle => Some(FlowRow::Choice(index)),
            Page::Repositories => {
                let picks = self.picks.len();
                Some(match index.checked_sub(picks) {
                    None => FlowRow::Pick(index),
                    Some(0) => FlowRow::AddRepository,
                    Some(1) => FlowRow::TypePath,
                    Some(_) => FlowRow::Next,
                })
            }
            Page::Summary => None,
        }
    }

    /// The row the cursor starts on in a page: the chosen one of a choice page, else the first.
    fn first_row(&self) -> usize {
        let rows = match self.page {
            Page::Keymap => self.keymap_rows(),
            Page::PromptStyle => self.prompt_style_rows(),
            _ => return 0,
        };
        rows.iter().position(|row| row.selected).unwrap_or(0)
    }
}

/// A row the cursor can be on.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum FlowRow {
    Choice(usize),
    Pick(usize),
    AddRepository,
    TypePath,
    Next,
}

fn keymap_title(choice: KeymapChoice) -> String {
    keymap_choices(choice)
        .into_iter()
        .find(|row| row.value == ChoiceValue::Keymap(choice))
        .map(|row| row.title.to_string())
        .unwrap_or_default()
}

fn style_title(choice: PromptStyleChoice) -> String {
    prompt_style_choices()
        .into_iter()
        .find(|row| row.value == ChoiceValue::PromptStyle(choice))
        .map(|row| row.title.to_string())
        .unwrap_or_default()
}

/// How many applies the flows of this app started, for tests.
#[cfg(test)]
#[derive(Default)]
pub(crate) struct ApplyStarts(pub usize);

#[cfg(test)]
impl gpui::Global for ApplyStarts {}

/// The setup flow tab. One per workspace.
pub struct SetupFlowView {
    state: FlowState,
    /// The row that up, down and enter act on.
    cursor: usize,
    workspace: WeakEntity<Workspace>,
    env: ApplyEnv,
    focus_handle: FocusHandle,
    /// Whether the flow's one apply has started.
    applied: Cell<bool>,
}

impl SetupFlowView {
    /// A flow for `workspace`, preselected to the current settings, applying through `env`.
    pub fn new(workspace: WeakEntity<Workspace>, env: ApplyEnv, cx: &mut Context<Self>) -> Self {
        let state = FlowState::from_app(env.home.clone(), cx);
        let cursor = state.first_row();
        Self {
            state,
            cursor,
            workspace,
            env,
            focus_handle: cx.focus_handle(),
            applied: Cell::new(false),
        }
    }

    pub fn state(&self) -> &FlowState {
        &self.state
    }

    /// The settings file the apply writes.
    pub fn settings_file(&self) -> &'static Path {
        paths::settings_file().as_path()
    }

    /// The marker file the apply writes.
    pub fn marker_file(&self) -> PathBuf {
        marker_path(&self.env.state_dir)
    }

    /// What the Summary page says now.
    pub fn summary(&self) -> Summary {
        self.state
            .summary(self.settings_file(), &self.marker_file())
    }

    fn reset_cursor(&mut self, cx: &mut Context<Self>) {
        self.cursor = self.state.first_row();
        cx.notify();
    }

    /// Chooses the answer a row stands for.
    pub fn choose(&mut self, value: ChoiceValue, cx: &mut Context<Self>) {
        self.state.choose(value);
        cx.notify();
    }

    pub fn go_next(&mut self, cx: &mut Context<Self>) {
        self.state.next();
        self.reset_cursor(cx);
    }

    pub fn go_back(&mut self, cx: &mut Context<Self>) {
        self.state.back();
        self.reset_cursor(cx);
    }

    /// Skip: the page's preselection, and on to the next page. On the summary it is Skip setup.
    pub fn skip(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.state.page() == Page::Summary {
            self.skip_setup(window, cx);
            return;
        }
        self.state.skip();
        self.reset_cursor(cx);
    }

    pub fn add_path(&mut self, text: &str, cx: &mut Context<Self>) {
        self.state.add_path(text).ok();
        cx.notify();
    }

    pub fn add_picked(&mut self, path: &Path, cx: &mut Context<Self>) {
        self.state.add_picked(path).ok();
        cx.notify();
    }

    pub fn remove_pick(&mut self, index: usize, cx: &mut Context<Self>) {
        self.state.remove_pick(index);
        self.cursor = self.cursor.min(self.state.row_count().saturating_sub(1));
        cx.notify();
    }

    /// Finish: applies the answers, closes the tab and opens the Work panel.
    pub fn finish(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let answers = self.state.answers();
        self.apply_and_leave(answers, window, cx);
    }

    /// Skip setup: applies every page's preselection, closes the tab and opens the Work panel.
    pub fn skip_setup(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let answers = self.state.skip_answers();
        self.apply_and_leave(answers, window, cx);
    }

    fn start_apply(&self, answers: SetupAnswers, cx: &mut App) -> Task<ApplyReport> {
        #[cfg(test)]
        {
            cx.default_global::<ApplyStarts>().0 += 1;
        }
        apply_with(self.env.clone(), answers, cx)
    }

    /// Starts the flow's one apply; a second call does nothing.
    fn apply_and_leave(
        &mut self,
        answers: SetupAnswers,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.applied.replace(true) {
            return;
        }
        let applying = self.start_apply(answers, cx);
        let workspace = self.workspace.clone();
        let item_id = cx.entity_id();
        cx.spawn_in(window, async move |_, cx| {
            let report = applying.await;
            let closing = workspace.update_in(cx, |workspace, window, cx| {
                let pane = workspace.pane_for_item_id(item_id)?;
                Some(pane.update(cx, |pane, cx| {
                    pane.close_item_by_id(item_id, SaveIntent::Close, window, cx)
                }))
            });
            if let Ok(Some(closing)) = closing {
                closing.await.ok();
            }
            workspace
                .update_in(cx, |workspace, window, cx| {
                    if let Some(failed) = report.failed.first() {
                        workspace.show_toast(
                            Toast::new(
                                NotificationId::unique::<SetupToast>(),
                                format!("Setup could not finish: {}", failed.message),
                            ),
                            cx,
                        );
                    }
                    open_work_panel(workspace, window, cx);
                })
                .ok();
        })
        .detach();
    }

    /// "Add repository": the platform's folder picker, directories only, one.
    fn pick_folder(&mut self, cx: &mut Context<Self>) {
        let picked = cx.prompt_for_paths(PathPromptOptions {
            files: false,
            directories: true,
            multiple: false,
            prompt: Some("Add repository".into()),
        });
        cx.spawn(async move |this, cx| {
            let Ok(Ok(Some(paths))) = picked.await else {
                return;
            };
            let Some(path) = paths.into_iter().next() else {
                return;
            };
            this.update(cx, |this, cx| this.add_picked(&path, cx)).ok();
        })
        .detach();
    }

    /// "Type a path": a prompt, which also serves a keyboard user.
    pub fn type_path(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(workspace) = self.workspace.upgrade() else {
            return;
        };
        let this = cx.entity().downgrade();
        let session = Session::string(PATH_PROMPT_HOST, PATH_PROMPT)
            .inline()
            .accept(|text| !text.trim().is_empty(), EMPTY_PATH_MESSAGE)
            .on_confirm(move |outcome, _, cx| {
                if let Outcome::Input(text) = outcome {
                    this.update(cx, |this, cx| this.add_path(&text, cx)).ok();
                }
            });
        workspace.update(cx, |workspace, cx| {
            bongos_minibuffer::open(workspace, session, window, cx);
        });
    }

    fn choose_row(&mut self, index: usize, cx: &mut Context<Self>) {
        let rows = match self.state.page() {
            Page::Keymap => self.state.keymap_rows(),
            Page::PromptStyle => self.state.prompt_style_rows(),
            _ => return,
        };
        if let Some(row) = rows.get(index) {
            self.cursor = index;
            self.choose(row.value, cx);
        }
    }

    fn move_cursor(&mut self, by: isize, cx: &mut Context<Self>) {
        let last = self.state.row_count().saturating_sub(1);
        self.cursor = self.cursor.saturating_add_signed(by).min(last);
        cx.notify();
    }

    /// Enter: chooses the row under the cursor and moves on, or does what the row says.
    fn confirm(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        match self.state.row_at(self.cursor) {
            Some(FlowRow::Choice(index)) => {
                self.choose_row(index, cx);
                self.go_next(cx);
            }
            Some(FlowRow::Pick(index)) => self.remove_pick(index, cx),
            Some(FlowRow::AddRepository) => self.pick_folder(cx),
            Some(FlowRow::TypePath) => self.type_path(window, cx),
            Some(FlowRow::Next) => self.go_next(cx),
            None if self.state.page() == Page::Summary => self.finish(window, cx),
            None => {}
        }
    }

    fn choice_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors().clone();
        let rows = match self.state.page() {
            Page::PromptStyle => self.state.prompt_style_rows(),
            _ => self.state.keymap_rows(),
        };
        let mut list = v_flex().w_full().gap_1();
        for (index, row) in rows.iter().enumerate() {
            let mut inner = h_flex().gap_3().items_center();
            if let ChoiceValue::PromptStyle(style) = row.value {
                inner = inner.child(style_preview(style, cx));
            }
            let inner = inner.child(div().flex_1().child(row.render()));
            list = list.child(
                div()
                    .id(("setup-choice", index))
                    .w_full()
                    .p_2()
                    .rounded_md()
                    .border_1()
                    .border_color(if row.selected {
                        colors.border_focused
                    } else {
                        colors.border_transparent
                    })
                    .when(self.cursor == index, |element| {
                        element.bg(colors.element_selected)
                    })
                    .cursor_pointer()
                    .on_click(cx.listener(move |this, _, _, cx| this.choose_row(index, cx)))
                    .child(inner),
            );
        }
        list.into_any_element()
    }

    fn repository_list(&self, cx: &mut Context<Self>) -> AnyElement {
        let colors = cx.theme().colors().clone();
        let picks = self.state.picks().len();
        let mut list = v_flex().w_full().gap_1();
        list = list.child(
            Label::new(
                "Folders your tasks can name. Each must be a git repository; you can add more \
                 later in the settings.",
            )
            .size(LabelSize::Small)
            .color(Color::Muted),
        );
        for listed in self.state.listed() {
            list = list.child(
                div().w_full().p_2().child(repository_row(
                    Path::new(&listed.path),
                    &listed.health,
                    [Label::new("already listed")
                        .size(LabelSize::Small)
                        .color(Color::Muted)
                        .into_any_element()],
                )),
            );
        }
        for (index, pick) in self.state.picks().iter().enumerate() {
            list = list.child(
                div()
                    .id(("setup-pick", index))
                    .w_full()
                    .p_2()
                    .when(self.cursor == index, |element| {
                        element.bg(colors.element_selected)
                    })
                    .child(repository_row(
                        &pick.path,
                        &RepositoryHealth::Ok,
                        [Button::new(("setup-remove", index), "Remove")
                            .on_click(
                                cx.listener(move |this, _, _, cx| this.remove_pick(index, cx)),
                            )
                            .into_any_element()],
                    )),
            );
        }
        if let Some(refusal) = self.state.refusal() {
            list = list.child(
                div()
                    .w_full()
                    .px_2()
                    .child(Label::new(refusal.to_string()).color(Color::Error)),
            );
        }
        list.child(
            h_flex()
                .gap_2()
                .child(
                    div()
                        .when(self.cursor == picks, |element| {
                            element.bg(colors.element_selected)
                        })
                        .child(
                            Button::new("setup-add-repository", "Add repository")
                                .on_click(cx.listener(|this, _, _, cx| this.pick_folder(cx))),
                        ),
                )
                .child(
                    div()
                        .when(self.cursor == picks + 1, |element| {
                            element.bg(colors.element_selected)
                        })
                        .child(Button::new("setup-type-path", "Type a path").on_click(
                            cx.listener(|this, _, window, cx| this.type_path(window, cx)),
                        )),
                ),
        )
        .into_any_element()
    }

    fn summary_list(&self) -> AnyElement {
        let summary = self.summary();
        v_flex()
            .w_full()
            .gap_1()
            .children(summary.answers.into_iter().map(Label::new))
            .child(
                v_flex()
                    .pt_2()
                    .gap_0p5()
                    .child(Label::new(summary.saved_to).color(Color::Muted))
                    .child(Label::new(summary.setup_state).color(Color::Muted)),
            )
            .into_any_element()
    }
}

/// Opens the Work panel and focuses it, when the workspace has one.
fn open_work_panel(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    if workspace.panel::<WorkPanel>(cx).is_some() {
        workspace.focus_panel::<WorkPanel>(window, cx);
    }
}

/// Opens the setup flow in the active pane and activates it; the flow already open is activated
/// instead of a second one.
pub fn show(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let env = ApplyEnv::from_app(cx);
    show_with_env(workspace, env, window, cx);
}

/// [`show`] applying through `env`.
pub fn show_with_env(
    workspace: &mut Workspace,
    env: ApplyEnv,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let open = workspace.items_of_type::<SetupFlowView>(cx).next();
    if let Some(open) = open {
        workspace.activate_item(&open, true, true, window, cx);
        return;
    }
    let weak = cx.entity().downgrade();
    let view = cx.new(|cx| SetupFlowView::new(weak, env, cx));
    let pane = workspace.active_pane().clone();
    workspace.add_item(pane, Box::new(view), None, true, true, window, cx);
}

impl EventEmitter<()> for SetupFlowView {}

impl Focusable for SetupFlowView {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus_handle.clone()
    }
}

impl Render for SetupFlowView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let colors = cx.theme().colors().clone();
        let page = self.state.page();
        let mut header = v_flex().gap_1();
        if let Some(step) = page.step_text() {
            header = header.child(Label::new(step).size(LabelSize::Small).color(Color::Muted));
        }
        header = header.child(Label::new(page.title()).size(LabelSize::Large));
        let body = match page {
            Page::Keymap | Page::PromptStyle => self.choice_list(cx),
            Page::Repositories => self.repository_list(cx),
            Page::Summary => self.summary_list(),
        };
        let on_next = self.state.row_at(self.cursor) == Some(FlowRow::Next);
        let primary = if page == Page::Summary {
            Button::new("setup-finish", "Finish")
                .style(ButtonStyle::Filled)
                .on_click(cx.listener(|this, _, window, cx| this.finish(window, cx)))
        } else {
            Button::new("setup-next", "Next")
                .style(if on_next {
                    ButtonStyle::Filled
                } else {
                    ButtonStyle::Tinted(ui::TintColor::Accent)
                })
                .on_click(cx.listener(|this, _, _, cx| this.go_next(cx)))
        };
        let footer = h_flex()
            .w_full()
            .gap_2()
            .justify_between()
            .child(
                h_flex()
                    .gap_2()
                    .child(
                        Button::new("setup-back", "Back")
                            .disabled(page == Page::Keymap)
                            .on_click(cx.listener(|this, _, _, cx| this.go_back(cx))),
                    )
                    .child(
                        Button::new("setup-skip", "Skip")
                            .on_click(cx.listener(|this, _, window, cx| this.skip(window, cx))),
                    )
                    .child(
                        Button::new("setup-skip-setup", "Skip setup")
                            .style(ButtonStyle::Transparent)
                            .label_size(LabelSize::Small)
                            .on_click(
                                cx.listener(|this, _, window, cx| this.skip_setup(window, cx)),
                            ),
                    ),
            )
            .child(primary);
        div()
            .id("setup-flow")
            .key_context("SetupFlow")
            .track_focus(&self.focus_handle)
            .on_action(cx.listener(|this, _: &menu::SelectNext, _, cx| this.move_cursor(1, cx)))
            .on_action(
                cx.listener(|this, _: &menu::SelectPrevious, _, cx| this.move_cursor(-1, cx)),
            )
            .on_action(cx.listener(|this, _: &menu::Confirm, window, cx| this.confirm(window, cx)))
            .size_full()
            .overflow_y_scroll()
            .bg(colors.editor_background)
            .child(
                v_flex()
                    .mx_auto()
                    .w_full()
                    .max_w(px(640.))
                    .p_6()
                    .gap_4()
                    .child(header)
                    .child(body)
                    .child(footer),
            )
    }
}

impl Item for SetupFlowView {
    type Event = ();

    fn tab_content_text(&self, _: usize, _: &App) -> SharedString {
        TITLE.into()
    }

    fn tab_icon(&self, _: &Window, _: &App) -> Option<Icon> {
        Some(Icon::new(IconName::Settings))
    }

    /// Closing the tab ends the flow as Skip setup would, unless Finish or Skip setup already did.
    fn on_removed(&self, cx: &mut Context<Self>) {
        if self.applied.replace(true) {
            return;
        }
        self.start_apply(self.state.skip_answers(), cx).detach();
    }
}
