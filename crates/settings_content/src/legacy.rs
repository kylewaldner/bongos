//! Folding of replaced settings keys into the keys that replace them.
//!
//! The fold runs on each settings file's parsed content before the layers merge, so
//! precedence between files and profiles stays as it is for the new keys. It never
//! rewrites the file. Each fold can be removed once old files no longer carry the old key.

use crate::{SettingsContent, StatusBarSettingsContent, UserSettingsContent};

/// Moves replaced keys of one settings layer into the keys that replace them.
///
/// - `search.button` becomes `status_bar.project_search_button` when that key is not set in
///   the same content; `search.button` is then cleared.
pub fn fold_legacy_keys(content: &mut SettingsContent) {
    let old_button = content
        .editor
        .search
        .as_mut()
        .and_then(|search| search.button.take());
    if let Some(show) = old_button {
        let status_bar = content
            .status_bar
            .get_or_insert_with(StatusBarSettingsContent::default);
        if status_bar.project_search_button.is_none() {
            status_bar.project_search_button = Some(show);
        }
    }
}

/// Runs [`fold_legacy_keys`] on the root content of a user settings file and on every
/// release channel override, platform override and profile inside it.
pub fn fold_legacy_user_keys(content: &mut UserSettingsContent) {
    fold_legacy_keys(&mut content.content);
    let channels = &mut content.release_channel_overrides;
    let platforms = &mut content.platform_overrides;
    for layer in [
        &mut channels.dev,
        &mut channels.nightly,
        &mut channels.preview,
        &mut channels.stable,
        &mut platforms.macos,
        &mut platforms.linux,
        &mut platforms.windows,
    ] {
        if let Some(layer) = layer.as_deref_mut() {
            fold_legacy_keys(layer);
        }
    }
    for profile in content.profiles.values_mut() {
        fold_legacy_keys(&mut profile.settings);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{RootUserSettings, SearchSettingsContent};

    fn with_old_button(show: bool) -> SettingsContent {
        let mut content = SettingsContent::default();
        content.editor.search = Some(SearchSettingsContent {
            button: Some(show),
            ..Default::default()
        });
        content
    }

    fn project_search_button(content: &SettingsContent) -> Option<bool> {
        content
            .status_bar
            .as_ref()
            .and_then(|status_bar| status_bar.project_search_button)
    }

    fn old_button(content: &SettingsContent) -> Option<bool> {
        content
            .editor
            .search
            .as_ref()
            .and_then(|search| search.button)
    }

    #[test]
    fn fold_old_search_button_alone_sets_new_key() {
        let mut content = with_old_button(false);
        fold_legacy_keys(&mut content);
        assert_eq!(project_search_button(&content), Some(false));
        assert_eq!(old_button(&content), None);
    }

    #[test]
    fn fold_keeps_new_key_when_both_are_set() {
        let mut content = with_old_button(false);
        content.status_bar = Some(StatusBarSettingsContent {
            project_search_button: Some(true),
            ..Default::default()
        });
        fold_legacy_keys(&mut content);
        assert_eq!(project_search_button(&content), Some(true));
        assert_eq!(old_button(&content), None);

        let mut content = SettingsContent::default();
        fold_legacy_keys(&mut content);
        assert_eq!(content, SettingsContent::default());
    }

    #[test]
    fn fold_reaches_profiles_and_platform_overrides() {
        let (content, _) = UserSettingsContent::parse_json(
            r#"{
                "linux": { "search": { "button": false } },
                "profiles": {
                    "quiet": { "settings": { "search": { "button": false } } },
                    "both": {
                        "settings": {
                            "search": { "button": false },
                            "status_bar": { "project_search_button": true }
                        }
                    }
                }
            }"#,
        );
        let mut content = content.expect("the user settings parse");
        fold_legacy_user_keys(&mut content);

        let linux = content.platform_overrides.linux.as_deref().unwrap();
        assert_eq!(project_search_button(linux), Some(false));
        assert_eq!(old_button(linux), None);
        let quiet = &content.profiles["quiet"].settings;
        assert_eq!(project_search_button(quiet), Some(false));
        assert_eq!(old_button(quiet), None);
        let both = &content.profiles["both"].settings;
        assert_eq!(project_search_button(both), Some(true));
        assert_eq!(project_search_button(&content.content), None);
    }
}
