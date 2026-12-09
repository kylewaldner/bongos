//! The building blocks of the setup screens: the rows of the keymap and prompt style choices,
//! the schematic preview of a prompt style, the row of a repository, and the conversions between
//! the choices and the settings values they stand for.

use std::path::Path;

use bongos_setup_model::{KeymapChoice, PromptStyleChoice, RepositoryHealth};
use gpui::{AnyElement, App, IntoElement, ParentElement as _, SharedString, Styled as _, px};
use settings::{BaseKeymapContent, MinibufferStyleContent};
use ui::{Color, Label, LabelCommon as _, LabelSize, prelude::*};

/// The line under the Emacs choice.
pub const EMACS_LINE: &str =
    "`C-c` prefix and the bindings of features 06 to 17; modal prompts work with every keymap";

/// The line under the minibuffer choice.
pub const PROMPT_LINE: &str = "Prompts appear in the bottom strip; it covers commands, full repository searches and file finds";

/// What a [`ChoiceRow`] stands for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChoiceValue {
    Keymap(KeymapChoice),
    PromptStyle(PromptStyleChoice),
}

/// One row of a choice list: a title, one line of text and whether it is the current value.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChoiceRow {
    pub value: ChoiceValue,
    pub title: SharedString,
    pub line: SharedString,
    pub selected: bool,
}

impl ChoiceRow {
    fn new(value: ChoiceValue, title: &str, line: &str, selected: bool) -> Self {
        Self {
            value,
            title: title.to_string().into(),
            line: line.to_string().into(),
            selected,
        }
    }

    /// The row as an element.
    pub fn render(&self) -> AnyElement {
        v_flex()
            .gap_0p5()
            .child(Label::new(self.title.clone()).color(if self.selected {
                Color::Accent
            } else {
                Color::Default
            }))
            .child(
                Label::new(self.line.clone())
                    .size(LabelSize::Small)
                    .color(Color::Muted),
            )
            .into_any_element()
    }
}

/// The keymap rows: Emacs, Vim and VS Code, and a "None (current)" row only when the current
/// keymap is none.
pub fn keymap_choices(current: KeymapChoice) -> Vec<ChoiceRow> {
    let row = |choice, title, line| {
        ChoiceRow::new(ChoiceValue::Keymap(choice), title, line, current == choice)
    };
    let mut rows = vec![
        row(KeymapChoice::Emacs, "Emacs", EMACS_LINE),
        row(KeymapChoice::Vim, "Vim", "Modal editing with the Vim keys"),
        row(
            KeymapChoice::VsCode,
            "VS Code",
            "The familiar VS Code shortcuts",
        ),
    ];
    if current == KeymapChoice::None {
        rows.push(row(
            KeymapChoice::None,
            "None (current)",
            "No base keymap; only your own bindings",
        ));
    }
    rows
}

/// The prompt style rows: a modal dialog and the minibuffer.
pub fn prompt_style_choices() -> Vec<ChoiceRow> {
    let row = |choice, title, line| {
        ChoiceRow::new(ChoiceValue::PromptStyle(choice), title, line, false)
    };
    vec![
        row(
            PromptStyleChoice::Modal,
            "Modal dialog",
            "Prompts open in a box over the window",
        ),
        row(
            PromptStyleChoice::Minibuffer,
            "Minibuffer (the bottom strip)",
            PROMPT_LINE,
        ),
    ]
}

/// A small schematic of a prompt style: a centered box over a dimmed window, or a one-line strip
/// at the bottom. Theme colors only.
pub fn style_preview(style: PromptStyleChoice, cx: &App) -> AnyElement {
    let colors = cx.theme().colors();
    let window = v_flex()
        .relative()
        .w(px(160.))
        .h(px(100.))
        .rounded_sm()
        .border_1()
        .border_color(colors.border)
        .bg(colors.editor_background);
    match style {
        PromptStyleChoice::Modal => window
            .child(
                div()
                    .absolute()
                    .size_full()
                    .rounded_sm()
                    .bg(colors.element_disabled),
            )
            .child(
                div()
                    .absolute()
                    .top(px(25.))
                    .left(px(30.))
                    .w(px(100.))
                    .h(px(50.))
                    .rounded_sm()
                    .border_1()
                    .border_color(colors.border_focused)
                    .bg(colors.elevated_surface_background),
            )
            .into_any_element(),
        PromptStyleChoice::Minibuffer => window
            .child(
                div()
                    .absolute()
                    .bottom_0()
                    .left_0()
                    .w_full()
                    .h(px(14.))
                    .border_t_1()
                    .border_color(colors.border_focused)
                    .bg(colors.elevated_surface_background),
            )
            .into_any_element(),
    }
}

/// What a repository row says is wrong, or `None` when it is healthy.
pub fn problem_text(health: &RepositoryHealth) -> Option<String> {
    match health {
        RepositoryHealth::Ok => None,
        other => Some(other.to_string()),
    }
}

/// The row of a repository: its full path, the problem in the error color when it has one, and
/// the buttons.
pub fn repository_row(
    path: &Path,
    health: &RepositoryHealth,
    actions: impl IntoIterator<Item = AnyElement>,
) -> AnyElement {
    let mut text = v_flex()
        .flex_1()
        .child(Label::new(path.display().to_string()));
    if let Some(problem) = problem_text(health) {
        text = text.child(
            Label::new(problem)
                .size(LabelSize::Small)
                .color(Color::Error),
        );
    }
    h_flex()
        .w_full()
        .gap_2()
        .child(text)
        .children(actions)
        .into_any_element()
}

/// The settings value of a keymap choice.
pub fn keymap_to_content(choice: KeymapChoice) -> BaseKeymapContent {
    match choice {
        KeymapChoice::Emacs => BaseKeymapContent::Emacs,
        KeymapChoice::Vim => BaseKeymapContent::Vim,
        KeymapChoice::VsCode => BaseKeymapContent::VSCode,
        KeymapChoice::None => BaseKeymapContent::None,
    }
}

/// The keymap choice of a stored settings value; a retired value reads as Emacs.
pub fn keymap_from_content(content: BaseKeymapContent) -> KeymapChoice {
    match content {
        BaseKeymapContent::Vim => KeymapChoice::Vim,
        BaseKeymapContent::VSCode => KeymapChoice::VsCode,
        BaseKeymapContent::None => KeymapChoice::None,
        _ => KeymapChoice::Emacs,
    }
}

/// The settings value of a prompt style choice.
pub fn style_to_content(choice: PromptStyleChoice) -> MinibufferStyleContent {
    match choice {
        PromptStyleChoice::Modal => MinibufferStyleContent::Modal,
        PromptStyleChoice::Minibuffer => MinibufferStyleContent::Minibuffer,
    }
}

/// The prompt style choice of a stored settings value.
pub fn style_from_content(content: MinibufferStyleContent) -> PromptStyleChoice {
    match content {
        MinibufferStyleContent::Modal => PromptStyleChoice::Modal,
        MinibufferStyleContent::Minibuffer => PromptStyleChoice::Minibuffer,
    }
}
