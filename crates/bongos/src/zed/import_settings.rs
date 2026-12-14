//! The check an import of settings, keymap or theme files makes on each source file before it
//! copies it: the same loaders the app uses decide whether the text is acceptable.

use bongos_settings_import::{ImportKind, SourceValidator};
use gpui::App;
use settings::{KeymapFile, KeymapFileLoadResult};

/// Validates source files with the loaders of the running app.
#[cfg_attr(not(test), allow(dead_code))]
pub(crate) struct AppValidator<'a> {
    cx: &'a App,
}

impl<'a> AppValidator<'a> {
    #[cfg_attr(not(test), allow(dead_code))]
    pub(crate) fn new(cx: &'a App) -> Self {
        Self { cx }
    }
}

impl SourceValidator for AppValidator<'_> {
    fn check(&self, kind: ImportKind, text: &str) -> Result<(), String> {
        match kind {
            ImportKind::Settings => settings::validate_user_settings_text(text).map_err(|problem| {
                match problem.line {
                    Some(line) => format!("line {line}: {}", problem.message),
                    None => problem.message,
                }
            }),
            ImportKind::Keymap => match KeymapFile::load(text, self.cx) {
                KeymapFileLoadResult::Success { .. } => Ok(()),
                KeymapFileLoadResult::SomeFailedToLoad { error_message, .. } => {
                    Err(error_message.to_string())
                }
                KeymapFileLoadResult::JsonParseFailure { error } => Err(error.to_string()),
            },
            ImportKind::Theme => theme_settings::deserialize_user_theme(text.as_bytes())
                .map(|_| ())
                .map_err(|error| error.to_string()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::zed::tests::init_keymap_test;
    use gpui::TestAppContext;

    fn check(kind: ImportKind, text: &str, cx: &mut TestAppContext) -> Result<(), String> {
        cx.update(|cx| AppValidator::new(cx).check(kind, text))
    }

    #[gpui::test]
    async fn a_good_keymap_passes(cx: &mut TestAppContext) {
        init_keymap_test(cx);
        let text = r#"[{"context": "Workspace", "bindings": {"ctrl-c z z": "menu::Cancel"}}]"#;
        assert_eq!(check(ImportKind::Keymap, text, cx), Ok(()));
    }

    #[gpui::test]
    async fn a_keymap_with_an_unknown_action_is_refused_by_name(cx: &mut TestAppContext) {
        init_keymap_test(cx);
        let text = r#"[{"bindings": {"ctrl-c z z": "nonexistent::NoSuchAction"}}]"#;
        let message = check(ImportKind::Keymap, text, cx).unwrap_err();
        assert!(message.contains("nonexistent::NoSuchAction"), "{message}");
    }

    #[gpui::test]
    async fn a_keymap_with_a_syntax_error_is_refused(cx: &mut TestAppContext) {
        init_keymap_test(cx);
        let text = r#"[{"bindings": {"ctrl-c z z": "menu::Cancel""#;
        let message = check(ImportKind::Keymap, text, cx).unwrap_err();
        assert!(!message.is_empty());
    }

    #[gpui::test]
    async fn a_theme_family_passes(cx: &mut TestAppContext) {
        let text = r##"{
            "name": "Imported",
            "author": "Someone",
            "themes": [
                {
                    "name": "Imported Dark",
                    "appearance": "dark",
                    "style": {"background": "#101010ff"}
                }
            ]
        }"##;
        assert_eq!(check(ImportKind::Theme, text, cx), Ok(()));
    }

    #[gpui::test]
    async fn a_misspelled_settings_key_is_refused_with_its_line(cx: &mut TestAppContext) {
        let text = "{\n  \"ui_font_sise\": 16\n}\n";
        let message = check(ImportKind::Settings, text, cx).unwrap_err();
        assert!(message.starts_with("line 2: "), "{message}");
        assert!(message.contains("ui_font_sise"), "{message}");
    }
}
