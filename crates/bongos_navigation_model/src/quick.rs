//! The state of a quick project search: the text, the modes and the patterns that every way of
//! setting a mode (key, click, command, prefix argument, history) edits through [`QuickQuery::set`]
//! and [`QuickQuery::toggle`], so the same state gives the same results.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct QuickQuery {
    pub text: String,
    pub regex: bool,
    /// `false` is smart case: sensitive when the text has an uppercase letter. There is no
    /// insensitive state.
    pub case_sensitive: bool,
    pub whole_word: bool,
    /// Comma-separated globs, as typed.
    pub include: String,
    /// Comma-separated globs, as typed.
    pub exclude: String,
    /// A directory the whole search stays in, as a project path.
    pub dir: Option<String>,
    pub open_buffers: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mode {
    Regex,
    CaseSensitive,
    WholeWord,
    Include(String),
    Exclude(String),
}

/// How the prompt is drawn: the bottom strip shows the state in the prompt, the modal dialog has
/// a fixed title and shows the state in its controls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromptStyle {
    Minibuffer,
    Modal,
}

impl QuickQuery {
    /// The default state.
    pub fn plain() -> Self {
        Self::default()
    }

    /// Switches a mode on. Setting twice is the same as once; a pattern replaces the old one.
    pub fn set(&mut self, mode: Mode) {
        match mode {
            Mode::Regex => self.regex = true,
            Mode::CaseSensitive => self.case_sensitive = true,
            Mode::WholeWord => self.whole_word = true,
            Mode::Include(pattern) => self.include = pattern,
            Mode::Exclude(pattern) => self.exclude = pattern,
        }
    }

    /// Flips a mode. A pattern is cleared when it is already that pattern, else replaced.
    pub fn toggle(&mut self, mode: Mode) {
        match mode {
            Mode::Regex => self.regex = !self.regex,
            Mode::CaseSensitive => self.case_sensitive = !self.case_sensitive,
            Mode::WholeWord => self.whole_word = !self.whole_word,
            Mode::Include(pattern) => toggle_pattern(&mut self.include, pattern),
            Mode::Exclude(pattern) => toggle_pattern(&mut self.exclude, pattern),
        }
    }

    /// The modes a prefix argument opens with: 4 regex, 16 case sensitive, 64 or more both,
    /// anything else none.
    pub fn from_prefix(value: i32) -> Vec<Mode> {
        match value {
            4 => vec![Mode::Regex],
            16 => vec![Mode::CaseSensitive],
            64.. => vec![Mode::Regex, Mode::CaseSensitive],
            _ => Vec::new(),
        }
    }

    /// Whether the search is case sensitive: on when set, else when the text has an uppercase
    /// letter.
    pub fn case_for_search(&self) -> bool {
        self.case_sensitive || self.text.chars().any(char::is_uppercase)
    }

    /// The prompt. Minibuffer style shows only the marks and patterns that are set, such as
    /// `Project search [.*][Aa][w][buf] in: src include: *.kt exclude: **/*Test.kt: `; modal
    /// style is always `Project search: `.
    pub fn prompt(&self, style: PromptStyle) -> String {
        if style == PromptStyle::Modal {
            return "Project search: ".to_string();
        }
        let mut prompt = String::from("Project search");
        let marks = [
            (self.regex, "[.*]"),
            (self.case_sensitive, "[Aa]"),
            (self.whole_word, "[w]"),
            (self.open_buffers, "[buf]"),
        ];
        if marks.iter().any(|(on, _)| *on) {
            prompt.push(' ');
            for (_, mark) in marks.iter().filter(|(on, _)| *on) {
                prompt.push_str(mark);
            }
        }
        if let Some(dir) = self.dir.as_deref().filter(|dir| !dir.is_empty()) {
            prompt.push_str(" in: ");
            prompt.push_str(dir);
        }
        if !self.include.is_empty() {
            prompt.push_str(" include: ");
            prompt.push_str(&self.include);
        }
        if !self.exclude.is_empty() {
            prompt.push_str(" exclude: ");
            prompt.push_str(&self.exclude);
        }
        prompt.push_str(": ");
        prompt
    }
}

fn toggle_pattern(current: &mut String, pattern: String) {
    if *current == pattern {
        current.clear();
    } else {
        *current = pattern;
    }
}

/// The include globs. Directories and globs narrow together (`src/main *.kt` is the Kotlin files
/// under `src/main`), and the base directory narrows every one of them. A glob with a `/` is
/// already a path pattern: it is not joined under a directory (only under the base).
pub fn dir_globs(base: Option<&str>, dirs: &[&str], globs: &[&str]) -> Vec<String> {
    let base = base
        .map(|dir| dir.trim_end_matches('/'))
        .filter(|dir| !dir.is_empty());
    let join = |dir: &str| match base {
        Some(base) => format!("{base}/{}", dir.trim_end_matches('/')),
        None => dir.trim_end_matches('/').to_string(),
    };
    let mut dirs: Vec<String> = dirs.iter().map(|dir| join(dir)).collect();
    if dirs.is_empty()
        && let Some(base) = base
    {
        dirs.push(base.to_string());
    }
    let (paths, names): (Vec<&str>, Vec<&str>) =
        globs.iter().copied().partition(|glob| glob.contains('/'));
    let mut include: Vec<String> = paths
        .into_iter()
        .map(|glob| match base {
            Some(base) => format!("{base}/{glob}"),
            None => glob.to_string(),
        })
        .collect();
    match (dirs.is_empty(), names.is_empty()) {
        (true, _) => include.extend(names.into_iter().map(str::to_string)),
        (false, true) if include.is_empty() => {
            include.extend(dirs.into_iter().map(|dir| format!("{dir}/**")))
        }
        (false, true) => {}
        (false, false) => include.extend(
            dirs.iter()
                .flat_map(|dir| names.iter().map(move |glob| format!("{dir}/{glob}"))),
        ),
    }
    include
}

#[cfg(test)]
#[path = "quick_tests.rs"]
mod tests;
