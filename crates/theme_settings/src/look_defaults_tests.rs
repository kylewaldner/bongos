//! Checks that True Dark and The Inner Light are the default dark and light themes, in the
//! default settings, in the initial user settings file and in `set_mode`, and that One Light and
//! One Dark can still be chosen by name. It also checks the default UI font (Inter, 14) and
//! buffer font (JetBrains Mono, 15) in the default settings and the initial user settings.

use std::borrow::Cow;

use anyhow::Result;
use gpui::{AssetSource, SharedString};
use settings::{SettingsContent, ThemeAppearanceMode, ThemeName};
use theme::{Appearance, ThemeRegistry};

use crate::{ThemeSelection, load_bundled_themes, set_mode};

const DEFAULT_SETTINGS: &str = include_str!("../../../assets/settings/default.json");
const INITIAL_USER_SETTINGS: &str =
    include_str!("../../../assets/settings/initial_user_settings.json");

const TRUE_DARK: &str = "True Dark";
const INNER_LIGHT: &str = "The Inner Light";

const THEME_FILES: [(&str, &str); 4] = [
    (
        "themes/one/one.json",
        include_str!("../../../assets/themes/one/one.json"),
    ),
    (
        "themes/true-dark/true-dark.json",
        include_str!("../../../assets/themes/true-dark/true-dark.json"),
    ),
    (
        "themes/inner-light/inner-light.json",
        include_str!("../../../assets/themes/inner-light/inner-light.json"),
    ),
    (
        "themes/worker-bee/worker-bee.json",
        include_str!("../../../assets/themes/worker-bee/worker-bee.json"),
    ),
];

fn theme_selection(settings_text: &str) -> ThemeSelection {
    let content = settings::parse_json_with_comments::<SettingsContent>(settings_text)
        .expect("settings parse");
    content.theme.theme.expect("settings select a theme").into()
}

#[test]
fn default_settings_select_true_dark_and_the_inner_light() {
    let selection = theme_selection(DEFAULT_SETTINGS);
    assert_eq!(selection.name(Appearance::Dark).0.as_ref(), TRUE_DARK);
    assert_eq!(selection.name(Appearance::Light).0.as_ref(), INNER_LIGHT);
}

#[test]
fn default_mode_is_system() {
    let selection = theme_selection(DEFAULT_SETTINGS);
    assert_eq!(selection.mode(), Some(ThemeAppearanceMode::System));
    assert_eq!(ThemeAppearanceMode::default(), ThemeAppearanceMode::System);
}

#[test]
fn builtin_default_selection_matches_the_default_settings_file() {
    let builtin: ThemeSelection = settings::ThemeSelection::default().into();
    assert_eq!(builtin, theme_selection(DEFAULT_SETTINGS));
    assert_eq!(crate::default_theme(Appearance::Dark), TRUE_DARK);
    assert_eq!(crate::default_theme(Appearance::Light), INNER_LIGHT);
}

#[test]
fn initial_user_settings_select_the_same_themes_as_the_default_settings() {
    let initial = theme_selection(INITIAL_USER_SETTINGS);
    assert_eq!(initial, theme_selection(DEFAULT_SETTINGS));
    assert_eq!(initial.name(Appearance::Dark).0.as_ref(), TRUE_DARK);
    assert_eq!(initial.name(Appearance::Light).0.as_ref(), INNER_LIGHT);
}

#[test]
fn set_mode_on_empty_settings_writes_the_new_defaults() {
    let mut content = SettingsContent::default();
    set_mode(&mut content, ThemeAppearanceMode::System);
    match content.theme.theme.expect("set_mode writes a theme") {
        settings::ThemeSelection::Dynamic { mode, light, dark } => {
            assert_eq!(mode, ThemeAppearanceMode::System);
            assert_eq!(light.0.as_ref(), INNER_LIGHT);
            assert_eq!(dark.0.as_ref(), TRUE_DARK);
        }
        other => panic!("expected a dynamic selection, got {other:?}"),
    }
}

#[test]
fn a_user_setting_can_still_select_one_light_and_one_dark() {
    let selection: ThemeSelection = settings::ThemeSelection::Dynamic {
        mode: ThemeAppearanceMode::System,
        light: ThemeName("One Light".into()),
        dark: ThemeName("One Dark".into()),
    }
    .into();
    assert_eq!(selection.name(Appearance::Light).0.as_ref(), "One Light");
    assert_eq!(selection.name(Appearance::Dark).0.as_ref(), "One Dark");

    let registry = ThemeRegistry::new(Box::new(BundledThemes));
    load_bundled_themes(&registry);
    for (name, appearance) in [
        ("One Light", Appearance::Light),
        ("One Dark", Appearance::Dark),
        (INNER_LIGHT, Appearance::Light),
        (TRUE_DARK, Appearance::Dark),
        ("Worker Bee Dark", Appearance::Dark),
    ] {
        let theme = registry
            .get(name)
            .unwrap_or_else(|_| panic!("{name} is registered"));
        assert_eq!(theme.appearance(), appearance, "{name}");
    }
}

#[test]
fn worker_bee_dark_does_not_change_the_defaults() {
    let registry = ThemeRegistry::new(Box::new(BundledThemes));
    load_bundled_themes(&registry);
    let worker_bee = registry
        .get("Worker Bee Dark")
        .expect("Worker Bee Dark is registered");
    assert_eq!(worker_bee.appearance(), Appearance::Dark);

    let selection = theme_selection(DEFAULT_SETTINGS);
    assert_eq!(selection.name(Appearance::Dark).0.as_ref(), TRUE_DARK);
    assert_eq!(selection.name(Appearance::Light).0.as_ref(), INNER_LIGHT);

    let initial = theme_selection(INITIAL_USER_SETTINGS);
    assert_eq!(initial.name(Appearance::Dark).0.as_ref(), TRUE_DARK);
    assert_eq!(initial.name(Appearance::Light).0.as_ref(), INNER_LIGHT);

    assert_eq!(crate::default_theme(Appearance::Dark), TRUE_DARK);
    assert_eq!(crate::default_theme(Appearance::Light), INNER_LIGHT);

    let mut content = SettingsContent::default();
    set_mode(&mut content, ThemeAppearanceMode::System);
    match content.theme.theme.expect("set_mode writes a theme") {
        settings::ThemeSelection::Dynamic { mode, light, dark } => {
            assert_eq!(mode, ThemeAppearanceMode::System);
            assert_eq!(light.0.as_ref(), INNER_LIGHT);
            assert_eq!(dark.0.as_ref(), TRUE_DARK);
        }
        other => panic!("expected a dynamic selection, got {other:?}"),
    }
}

fn parse(settings_text: &str) -> SettingsContent {
    settings::parse_json_with_comments::<SettingsContent>(settings_text).expect("settings parse")
}

#[test]
fn default_ui_font_is_inter_at_14() {
    let content = parse(DEFAULT_SETTINGS);
    assert_eq!(
        content
            .theme
            .ui_font_family
            .expect("ui font family")
            .0
            .as_ref(),
        "Inter"
    );
    assert_eq!(content.theme.ui_font_size.expect("ui font size").0, 14.0);
}

#[test]
fn default_buffer_font_is_jetbrains_mono_at_15() {
    let content = parse(DEFAULT_SETTINGS);
    assert_eq!(
        content
            .theme
            .buffer_font_family
            .expect("buffer font family")
            .0
            .as_ref(),
        "JetBrains Mono"
    );
    assert_eq!(
        content.theme.buffer_font_size.expect("buffer font size").0,
        15.0
    );
}

#[test]
fn initial_user_settings_ui_font_size_matches_the_default_settings() {
    let initial = parse(INITIAL_USER_SETTINGS);
    let default = parse(DEFAULT_SETTINGS);
    assert_eq!(initial.theme.ui_font_size, default.theme.ui_font_size);
    assert_eq!(initial.theme.ui_font_size.expect("ui font size").0, 14.0);
}

struct BundledThemes;

impl AssetSource for BundledThemes {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(THEME_FILES
            .iter()
            .find(|(file, _)| *file == path)
            .map(|(_, json)| Cow::Borrowed(json.as_bytes())))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        Ok(THEME_FILES
            .iter()
            .filter(|(file, _)| file.starts_with(path))
            .map(|(file, _)| SharedString::from(*file))
            .collect())
    }
}
