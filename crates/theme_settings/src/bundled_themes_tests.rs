//! Checks the set of bundled themes, the default theme names, and the fallback for a
//! configured theme name that is no longer bundled.

use std::borrow::Cow;
use std::path::Path;

use anyhow::Result;
use gpui::{AssetSource, SharedString, TestAppContext};
use theme::{Appearance, DEFAULT_DARK_THEME, GlobalTheme, LoadThemes, ThemeFamily, ThemeRegistry};

use crate::{
    REMOVED_THEME_NAMES, deserialize_user_theme, is_removed_theme_name, load_bundled_themes,
    refine_theme_family, resolve_theme,
};

const BUNDLED_FILES: [(&str, &str); 3] = [
    (
        "themes/inner-light/inner-light.json",
        include_str!("../../../assets/themes/inner-light/inner-light.json"),
    ),
    (
        "themes/true-dark/true-dark.json",
        include_str!("../../../assets/themes/true-dark/true-dark.json"),
    ),
    (
        "themes/worker-bee/worker-bee.json",
        include_str!("../../../assets/themes/worker-bee/worker-bee.json"),
    ),
];

/// Serves the three bundled theme files.
struct BundledThemes;

impl AssetSource for BundledThemes {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok(BUNDLED_FILES
            .iter()
            .find(|(file, _)| *file == path)
            .map(|(_, json)| Cow::Borrowed(json.as_bytes())))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        Ok(BUNDLED_FILES
            .iter()
            .filter(|(file, _)| file.starts_with(path))
            .map(|(file, _)| SharedString::from(*file))
            .collect())
    }
}

fn bundled_registry() -> ThemeRegistry {
    let registry = ThemeRegistry::new(Box::new(BundledThemes));
    load_bundled_themes(&registry);
    registry
}

#[test]
fn the_bundled_themes_are_exactly_the_three_bongos_themes() {
    let registry = bundled_registry();
    let mut names: Vec<String> = registry
        .list_names()
        .into_iter()
        .map(|name| name.to_string())
        .collect();
    names.sort();
    assert_eq!(names, ["The Inner Light", "True Dark", "Worker Bee Dark"]);

    // The theme files on disk are the same three, so a fourth file cannot ship unnoticed.
    let themes_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../assets/themes");
    let mut files = Vec::new();
    for entry in std::fs::read_dir(&themes_dir).expect("assets/themes is readable") {
        let path = entry.expect("directory entry").path();
        if path.is_dir() {
            for file in std::fs::read_dir(&path).expect("theme directory is readable") {
                let file = file.expect("directory entry").path();
                if file
                    .extension()
                    .is_some_and(|extension| extension == "json")
                {
                    files.push(format!(
                        "themes/{}/{}",
                        path.file_name().unwrap().to_string_lossy(),
                        file.file_name().unwrap().to_string_lossy()
                    ));
                }
            }
        }
    }
    files.sort();
    let mut expected: Vec<String> = BUNDLED_FILES
        .iter()
        .map(|(file, _)| file.to_string())
        .collect();
    expected.sort();
    assert_eq!(files, expected);
}

#[test]
fn the_default_dark_theme_names_agree() {
    assert_eq!(DEFAULT_DARK_THEME, ::settings::DEFAULT_DARK_THEME);
    assert_eq!(DEFAULT_DARK_THEME, "True Dark");
}

#[test]
fn a_removed_theme_name_falls_back_to_the_default_without_an_error() {
    let registry = bundled_registry();
    assert!(!REMOVED_THEME_NAMES.is_empty());
    for name in REMOVED_THEME_NAMES {
        assert!(is_removed_theme_name(name));
        assert!(
            registry.get(name).is_err(),
            "{name} should no longer be bundled"
        );
        for (appearance, default) in [
            (Appearance::Dark, "True Dark"),
            (Appearance::Light, "The Inner Light"),
        ] {
            let (theme, error) = resolve_theme(&registry, name, appearance);
            assert_eq!(theme.name, default, "fallback for {name}");
            assert!(error.is_none(), "{name} must not be logged as an error");
        }
    }
}

#[test]
fn an_unknown_theme_name_falls_back_and_is_reported() {
    let registry = bundled_registry();
    assert!(!is_removed_theme_name("Never Bundled"));
    let (theme, error) = resolve_theme(&registry, "Never Bundled", Appearance::Dark);
    assert_eq!(theme.name, "True Dark");
    assert_eq!(
        error.expect("an unknown name is reported").0,
        "Never Bundled"
    );
}

#[test]
fn a_bundled_theme_resolves_to_itself() {
    let registry = bundled_registry();
    let (theme, error) = resolve_theme(&registry, "Worker Bee Dark", Appearance::Light);
    assert_eq!(theme.name, "Worker Bee Dark");
    assert!(error.is_none());
}

fn user_family() -> ThemeFamily {
    let json = BUNDLED_FILES[1].1.replace("True Dark", "My User Theme");
    refine_theme_family(deserialize_user_theme(json.as_bytes()).expect("valid theme"))
}

#[test]
fn a_user_theme_family_inserted_at_run_time_is_listed() {
    let registry = bundled_registry();
    registry.insert_theme_families([user_family()]);
    let names = registry.list_names();
    assert!(names.iter().any(|name| name == "My User Theme"));
    assert_eq!(names.len(), 4);
}

#[gpui::test]
fn just_base_yields_a_theme_named_true_dark(cx: &mut TestAppContext) {
    cx.update(|cx| {
        theme::init(LoadThemes::JustBase, cx);
        assert_eq!(GlobalTheme::theme(cx).name, "True Dark");
        assert!(
            ThemeRegistry::global(cx)
                .list_names()
                .iter()
                .any(|name| name == "True Dark")
        );
    });
}
