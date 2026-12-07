use std::path::PathBuf;

use serde::{Deserialize, Serialize};

/// The keymap the user picked on the first-run setup screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum KeymapChoice {
    Emacs,
    Vim,
    VsCode,
    None,
}

/// Where prompts appear: a modal dialog or the minibuffer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromptStyleChoice {
    Modal,
    Minibuffer,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PickedRepository {
    pub path: PathBuf,
}

/// Everything the first-run setup screen asks for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SetupAnswers {
    pub keymap: KeymapChoice,
    pub prompt_style: PromptStyleChoice,
    pub repositories: Vec<PickedRepository>,
}

impl SetupAnswers {
    pub fn defaults() -> Self {
        Self {
            keymap: KeymapChoice::Emacs,
            prompt_style: PromptStyleChoice::Modal,
            repositories: Vec::new(),
        }
    }
}
