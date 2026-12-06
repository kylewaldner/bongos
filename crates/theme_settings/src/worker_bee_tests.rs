//! Checks the bundled Worker Bee Dark theme: its exact token values, the contrast of its text
//! colors on its editor background, its names and license credit, and that it loads through the
//! bundled theme loader.

use std::borrow::Cow;
use std::path::Path;

use anyhow::Result;
use gpui::{AssetSource, Hsla, SharedString};
use serde_json::Value;
use theme::{Appearance, Theme, ThemeRegistry};

use crate::true_dark_tests::{contrast_ratio, relative_luminance};
use crate::{deserialize_user_theme, load_bundled_themes, refine_theme_family};

const WORKER_BEE_NAME: &str = "Worker Bee Dark";
const WORKER_BEE_PATH: &str = "themes/worker-bee/worker-bee.json";
const WORKER_BEE_JSON: &str = include_str!("../../../assets/themes/worker-bee/worker-bee.json");
const TRUE_DARK_JSON: &str = include_str!("../../../assets/themes/true-dark/true-dark.json");
const ONE_JSON: &str = include_str!("../../../assets/themes/one/one.json");
const LICENSES_MD: &str = include_str!("../../../assets/licenses.md");
const THEME_LICENSES: &str = include_str!("../../../assets/themes/LICENSES");

/// The editor background every text color is measured against.
const EDITOR_BACKGROUND: &str = "#1e1f22";

/// The opacity of a symbol overlay highlight.
const OVERLAY_ALPHA: f32 = 0.12;
/// The peak opacity scale of the jump flash.
const FLASH_PEAK: f32 = 0.4;

fn worker_bee_style() -> Value {
    let family: Value =
        serde_json::from_str(WORKER_BEE_JSON).expect("Worker Bee Dark is valid JSON");
    family["themes"][0]["style"].clone()
}

fn color(style: &Value, key: &str) -> String {
    style[key]
        .as_str()
        .unwrap_or_else(|| panic!("Worker Bee Dark has no color for {key}"))
        .to_string()
}

fn syntax_color(style: &Value, key: &str) -> String {
    style["syntax"][key]["color"]
        .as_str()
        .unwrap_or_else(|| panic!("Worker Bee Dark has no syntax color for {key}"))
        .to_string()
}

fn refined_worker_bee() -> Theme {
    let content =
        deserialize_user_theme(WORKER_BEE_JSON.as_bytes()).expect("Worker Bee Dark parses");
    refine_theme_family(content).themes.remove(0)
}

fn sorted_keys(value: &Value) -> Vec<String> {
    let mut keys = value
        .as_object()
        .expect("object")
        .keys()
        .cloned()
        .collect::<Vec<_>>();
    keys.sort();
    keys
}

#[test]
fn worker_bee_parses_refines_and_is_named_worker_bee_dark() {
    let content =
        deserialize_user_theme(WORKER_BEE_JSON.as_bytes()).expect("Worker Bee Dark parses");
    assert_eq!(content.name, WORKER_BEE_NAME);
    assert_eq!(content.author, "bongos");
    assert_eq!(content.themes.len(), 1);

    let family = refine_theme_family(content);
    assert_eq!(family.name.as_ref(), WORKER_BEE_NAME);
    assert_eq!(family.themes.len(), 1);
    let theme = &family.themes[0];
    assert_eq!(theme.name.as_ref(), WORKER_BEE_NAME);
    assert_eq!(theme.appearance(), Appearance::Dark);

    // The text cursor is the accent.
    assert_eq!(theme.players().local().cursor, theme.colors().text_accent);
    let style = worker_bee_style();
    assert_eq!(
        style["players"][0]["cursor"].as_str(),
        Some(color(&style, "text.accent").as_str())
    );
}

#[test]
fn worker_bee_keeps_true_dark_key_set() {
    let one: Value = serde_json::from_str(ONE_JSON).expect("One is valid JSON");
    let one_dark = one["themes"]
        .as_array()
        .expect("themes array")
        .iter()
        .find(|theme| theme["name"] == "One Dark")
        .expect("One Dark exists")["style"]
        .clone();
    let true_dark: Value = serde_json::from_str(TRUE_DARK_JSON).expect("True Dark is valid JSON");
    let true_dark = true_dark["themes"][0]["style"].clone();
    let style = worker_bee_style();

    assert_eq!(sorted_keys(&style), sorted_keys(&true_dark));
    let one_keys = sorted_keys(&one_dark);
    let extra = sorted_keys(&style)
        .into_iter()
        .filter(|key| !one_keys.contains(key))
        .collect::<Vec<_>>();
    assert_eq!(
        extra,
        [
            "editor.indent_guide",
            "editor.indent_guide_active",
            "pane_group.border"
        ]
    );
    assert!(style.get("accents").is_none(), "no accents");

    assert_eq!(
        sorted_keys(&style["syntax"]),
        sorted_keys(&one_dark["syntax"])
    );
    assert_eq!(
        style["syntax"].as_object().map(|syntax| syntax.len()),
        Some(45)
    );
    for (key, highlight) in style["syntax"].as_object().expect("syntax object") {
        let one_highlight = &one_dark["syntax"][key];
        assert_eq!(
            highlight["font_style"], one_highlight["font_style"],
            "{key}"
        );
        assert_eq!(
            highlight["font_weight"], one_highlight["font_weight"],
            "{key}"
        );
    }
    assert_eq!(style["players"].as_array().map(Vec::len), Some(8));

    for (key, value) in one_dark.as_object().expect("object") {
        assert_eq!(
            value.is_null(),
            style[key].is_null(),
            "{key} must be null exactly where One Dark is"
        );
    }
    for (key, value) in style.as_object().expect("object") {
        if let Some(value) = value.as_str() {
            assert!(
                value.len() == 9
                    && value.starts_with('#')
                    && value[1..]
                        .chars()
                        .all(|c| c.is_ascii_digit() || ('a'..='f').contains(&c)),
                "{key} is not lowercase 8-digit hex: {value}"
            );
        }
    }
}

#[test]
fn worker_bee_tokens_are_exact() {
    let style = worker_bee_style();
    let table: &[(&[&str], &str)] = &[
        (
            &[
                "background",
                "title_bar.background",
                "status_bar.background",
                "panel.background",
                "elevated_surface.background",
                "surface.background",
                "tab_bar.background",
                "tab.inactive_background",
            ],
            "#2b2d30ff",
        ),
        (
            &[
                "editor.background",
                "editor.gutter.background",
                "toolbar.background",
                "tab.active_background",
            ],
            "#1e1f22ff",
        ),
        (&["editor.active_line.background"], "#2b2d30bf"),
        (&["border"], "#393b40ff"),
        (&["border.variant"], "#2e3035ff"),
        (&["border.focused"], "#548af7ff"),
        (&["ghost_element.hover"], "#2e3036ff"),
        (&["ghost_element.selected", "element.selected"], "#2e436eff"),
        (&["text"], "#dfe1e5ff"),
        (&["text.muted"], "#9da0a8ff"),
        (&["text.placeholder"], "#6f737aff"),
        (&["text.accent"], "#548af7ff"),
        (&["icon.muted"], "#9da0a8ff"),
        (&["icon.accent"], "#548af7ff"),
        (&["editor.foreground"], "#bcbec4ff"),
        (&["editor.line_number"], "#4b5059ff"),
        (&["editor.active_line_number"], "#dfe1e5ff"),
        (&["success"], "#5fb865ff"),
        (&["warning"], "#f2c55cff"),
        (&["error"], "#db5c5cff"),
        (&["info"], "#548af7ff"),
        (&["success.background"], "#5fb86522"),
        (&["warning.background"], "#f2c55c22"),
        (&["error.background"], "#db5c5c22"),
        (&["info.background"], "#548af722"),
        (&["scrollbar.thumb.background"], "#9da0a840"),
        (&["scrollbar.track.border"], "#2e3035ff"),
    ];
    for (keys, value) in table {
        for key in *keys {
            assert_eq!(color(&style, key), *value, "{key}");
        }
    }

    let syntax = [
        ("keyword", "#cf8e6dff"),
        ("string", "#6aab73ff"),
        ("function", "#56a8f5ff"),
        ("type", "#bcbec4ff"),
        ("comment", "#7a7e85ff"),
        ("number", "#2aacb8ff"),
        ("property", "#c77dbbff"),
        ("punctuation", "#9da0a8ff"),
    ];
    for (key, value) in syntax {
        assert_eq!(syntax_color(&style, key), value, "syntax.{key}");
    }
}

#[test]
fn worker_bee_text_colors_read_on_the_editor_background() {
    let style = worker_bee_style();
    let mut foregrounds: Vec<(String, String)> = Vec::new();

    // Faint by design: the comment colors and predictive text.
    for (key, highlight) in style["syntax"].as_object().expect("syntax object") {
        if !["comment", "comment.doc", "predictive"].contains(&key.as_str()) {
            let value = highlight["color"].as_str().expect("syntax color");
            foregrounds.push((format!("syntax.{key}"), value.to_string()));
        }
    }

    // Black and the dims are faint by design.
    for name in ["red", "green", "yellow", "blue", "magenta", "cyan", "white"] {
        for prefix in ["", "bright_"] {
            let key = format!("terminal.ansi.{prefix}{name}");
            foregrounds.push((key.clone(), color(&style, &key)));
        }
    }
    for key in ["terminal.foreground", "terminal.bright_foreground"] {
        foregrounds.push((key.to_string(), color(&style, key)));
    }

    for (index, player) in style["players"]
        .as_array()
        .expect("players")
        .iter()
        .enumerate()
    {
        let cursor = player["cursor"].as_str().expect("player cursor");
        foregrounds.push((format!("players[{index}].cursor"), cursor.to_string()));
    }

    // Exempt as drawn: error, text.placeholder, editor.line_number, and the faint derived ones.
    for key in [
        "text",
        "text.muted",
        "text.accent",
        "icon",
        "icon.muted",
        "icon.accent",
        "editor.foreground",
        "editor.active_line_number",
        "editor.hover_line_number",
        "link_text.hover",
        "success",
        "warning",
        "info",
        "created",
        "modified",
        "conflict",
        "deleted",
        "renamed",
        "hint",
        "version_control.added",
        "version_control.modified",
        "version_control.deleted",
    ] {
        foregrounds.push((key.to_string(), color(&style, key)));
    }

    for (key, value) in &foregrounds {
        assert!(
            value.len() == 9 && value.ends_with("ff"),
            "{key} is drawn as text and must be opaque, got {value}"
        );
        let ratio = contrast_ratio(value, EDITOR_BACKGROUND);
        assert!(
            ratio >= 4.5,
            "{key} {value} has contrast {ratio:.2} on {EDITOR_BACKGROUND}, under 4.5"
        );
    }
}

struct WorkerBeeAsset;

impl AssetSource for WorkerBeeAsset {
    fn load(&self, path: &str) -> Result<Option<Cow<'static, [u8]>>> {
        Ok((path == WORKER_BEE_PATH).then_some(Cow::Borrowed(WORKER_BEE_JSON.as_bytes())))
    }

    fn list(&self, path: &str) -> Result<Vec<SharedString>> {
        Ok(if WORKER_BEE_PATH.starts_with(path) {
            vec![SharedString::from(WORKER_BEE_PATH)]
        } else {
            Vec::new()
        })
    }
}

#[test]
fn worker_bee_loads_through_the_bundled_loader() {
    let registry = ThemeRegistry::new(Box::new(WorkerBeeAsset));
    assert!(registry.get(WORKER_BEE_NAME).is_err());

    load_bundled_themes(&registry);

    // The loader skips a file it cannot read or parse, so finding the theme means no error.
    let theme = registry
        .get(WORKER_BEE_NAME)
        .expect("Worker Bee Dark is registered");
    assert_eq!(theme.name.as_ref(), WORKER_BEE_NAME);
    assert_eq!(theme.appearance(), Appearance::Dark);
    assert_eq!(theme.players().local().cursor, theme.colors().text_accent);
}

fn theme_files(dir: &Path, files: &mut Vec<std::path::PathBuf>) {
    let mut entries = std::fs::read_dir(dir)
        .expect("themes directory reads")
        .map(|entry| entry.expect("directory entry").path())
        .collect::<Vec<_>>();
    entries.sort();
    for path in entries {
        if path.is_dir() {
            theme_files(&path, files);
        } else if path
            .extension()
            .is_some_and(|extension| extension == "json")
        {
            files.push(path);
        }
    }
}

#[test]
fn bundled_theme_names_have_one_worker_bee_dark_and_no_intellij_or_darcula() {
    let mut files = Vec::new();
    theme_files(
        Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../../assets/themes")),
        &mut files,
    );
    assert!(!files.is_empty(), "the bundled themes are found");

    let mut worker_bee_themes = 0;
    for path in &files {
        let text = std::fs::read_to_string(path).expect("theme file reads");
        let family: Value = serde_json::from_str(&text)
            .unwrap_or_else(|error| panic!("{} is not valid JSON: {error}", path.display()));
        let mut names = vec![family["name"].as_str().expect("family name").to_string()];
        for theme in family["themes"].as_array().expect("themes array") {
            let name = theme["name"].as_str().expect("theme name");
            if name == WORKER_BEE_NAME {
                worker_bee_themes += 1;
            }
            names.push(name.to_string());
        }
        for name in names {
            let lower = name.to_lowercase();
            assert!(
                !lower.contains("intellij") && !lower.contains("darcula"),
                "{}: theme name {name}",
                path.display()
            );
        }
    }
    assert_eq!(worker_bee_themes, 1);
}

#[test]
fn worker_bee_is_credited_in_the_licenses() {
    assert!(
        THEME_LICENSES
            .lines()
            .any(|line| line == "## Worker Bee Dark"),
        "the theme licenses credit Worker Bee Dark"
    );
    assert!(
        LICENSES_MD.contains(THEME_LICENSES),
        "the licenses page carries the theme licenses verbatim"
    );
    for text in [THEME_LICENSES, LICENSES_MD] {
        for heading in text.lines().filter(|line| line.starts_with("## ")) {
            let lower = heading.to_lowercase();
            assert!(
                !lower.contains("intellij") && !lower.contains("darcula"),
                "heading {heading}"
            );
        }
    }
}

fn hex_of(color: Hsla) -> String {
    let rgb = color.to_rgb();
    let channel = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
    format!(
        "#{:02x}{:02x}{:02x}",
        channel(rgb.r),
        channel(rgb.g),
        channel(rgb.b)
    )
}

#[test]
fn worker_bee_strip_and_highlights_read() {
    let theme = refined_worker_bee();
    let colors = theme.colors();

    // The minibuffer strip: its line is the status bar background; the border separates the list
    // from the line, and the text reads on the line.
    let line = colors.status_bar_background;
    assert_ne!(colors.border, line, "the border differs from the line");
    let gap = (colors.text.l - line.l).abs();
    assert!(gap > 0.3, "text lightness gap on the line is {gap}");

    let background = colors.editor_background;
    let foreground = hex_of(colors.editor_foreground);

    // The jump flash at its peak.
    let mut flash = colors.search_active_match_background;
    flash.a *= FLASH_PEAK;
    let blended = background.blend(flash);
    assert_ne!(blended, background, "the flash shows");
    let ratio = contrast_ratio(&hex_of(blended), &foreground);
    assert!(ratio >= 4.5, "the flash has contrast {ratio:.2}");

    // Every symbol overlay accent.
    let accents = &theme.accents().0;
    assert!(!accents.is_empty(), "the theme has accents");
    for (index, accent) in accents.iter().enumerate() {
        let mut overlay = *accent;
        overlay.a = OVERLAY_ALPHA;
        let blended = background.blend(overlay);
        assert_ne!(blended, background, "accent {index} shows");
        let ratio = contrast_ratio(&hex_of(blended), &foreground);
        assert!(ratio >= 4.5, "accent {index} has contrast {ratio:.2}");
    }

    // The background the strip and contrast checks assume is the editor background.
    assert_eq!(hex_of(background), EDITOR_BACKGROUND);
    assert!(relative_luminance(EDITOR_BACKGROUND) < relative_luminance(&foreground));
}
