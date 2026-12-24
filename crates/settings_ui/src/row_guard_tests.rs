//! Guards for the settings rows: every row's key is read somewhere outside the settings crates,
//! and no key is listed on two pages by accident.

use crate::{SettingsPageItem, page_data, test::register_settings};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::path::Path;
use workspace::AppState;

/// Rows whose key is read by no code outside the `settings`, `settings_content`, `settings_json`
/// and `settings_ui` crates: `(json_path, reason)`.
const ROWS_WITHOUT_READER: &[(&str, &str)] = &[
    (
        "file_type_associations",
        "the row path is not the real field name: the setting is stored as `file_types`, and the row is marked unimplemented",
    ),
    (
        "git.disable_git",
        "only read inside settings_content, where `enable_status` and `enable_diff` fold it in",
    ),
    (
        "git.enable_diff",
        "only read inside settings_content, through the git settings helper that folds in `disable_git`",
    ),
    (
        "git.enable_status",
        "only read inside settings_content, through the git settings helper that folds in `disable_git`",
    ),
    (
        "languages.Plain Text",
        "a sub-page link that opens one language's page; its path is a language name, not a field",
    ),
    (
        "llm_providers",
        "a sub-page link to the LLM providers page, not a field; the agent panel that opened it is gone",
    ),
    (
        "project_repository.judgment_survives_unrelated",
        "no code outside settings_content reads the field yet; the row only edits it",
    ),
    (
        "session.trust_all_projects",
        "the row path is not the real field name: the setting is stored as `session.trust_all_worktrees`",
    ),
    (
        "settings_profiles",
        "the settings profile selector reads it through `configured_settings_profiles`, a different identifier",
    ),
];

/// Keys that legitimately appear on two pages: `(json_path, reason)`.
const KEYS_ON_TWO_PAGES: &[(&str, &str)] = &[(
    "languages.$(language).debuggers",
    "one setting shown on both the Editor page and the Languages & Tools page of the language settings",
)];

const SETTINGS_CRATES: &[&str] = &[
    "settings",
    "settings_content",
    "settings_json",
    "settings_ui",
];

/// `(page title, json_path)` of every row on every page, including the rows of dynamic items.
fn all_rows(cx: &mut gpui::TestAppContext) -> Vec<(&'static str, &'static str)> {
    cx.update(|cx| register_settings(cx));
    cx.update(|cx| AppState::set_global(AppState::test(cx), cx));
    cx.update(|cx| {
        let mut rows = Vec::new();
        for page in page_data::settings_data(cx) {
            let title = page.title;
            for item in page.items.into_vec() {
                match item {
                    SettingsPageItem::SettingItem(item) => {
                        rows.extend(item.field.json_path().map(|path| (title, path)));
                    }
                    SettingsPageItem::SubPageLink(link) => {
                        rows.extend(link.json_path.map(|path| (title, path)));
                    }
                    SettingsPageItem::DynamicItem(dynamic) => {
                        rows.extend(dynamic.discriminant.field.json_path().map(|p| (title, p)));
                        for field in dynamic.fields.iter().flatten() {
                            rows.extend(field.field.json_path().map(|path| (title, path)));
                        }
                    }
                    SettingsPageItem::SectionHeader(_) | SettingsPageItem::ActionLink(_) => {}
                }
            }
        }
        rows
    })
}

/// The field name of a path: the last segment, cut at the first `$`. `None` when nothing is left.
fn field_name(json_path: &str) -> Option<&str> {
    let segment = json_path.rsplit('.').next()?;
    let name = segment.split('$').next()?;
    (!name.is_empty()).then_some(name)
}

fn collect_identifiers(dir: &Path, words: &mut HashSet<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        let name = name.to_string_lossy();
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if kind.is_dir() {
            if name != "target" && !name.starts_with('.') {
                collect_identifiers(&path, words);
            }
        } else if kind.is_file()
            && name.ends_with(".rs")
            && let Ok(text) = std::fs::read_to_string(&path)
        {
            for word in text.split(|c: char| !(c.is_alphanumeric() || c == '_')) {
                if !word.is_empty() && !words.contains(word) {
                    words.insert(word.to_string());
                }
            }
        }
    }
}

/// Every identifier in the `.rs` files of `crates/` outside the settings crates.
fn identifiers_outside_settings_crates() -> HashSet<String> {
    let crates_dir = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("crates directory");
    let mut words = HashSet::new();
    let mut crate_dirs: Vec<_> = std::fs::read_dir(crates_dir)
        .expect("read crates directory")
        .flatten()
        .filter(|entry| entry.path().is_dir())
        .filter(|entry| !SETTINGS_CRATES.contains(&entry.file_name().to_string_lossy().as_ref()))
        .map(|entry| entry.path())
        .collect();
    crate_dirs.sort();
    for dir in crate_dirs {
        collect_identifiers(&dir, &mut words);
    }
    words
}

fn assert_reasons_present(list: &[(&str, &str)], name: &str) {
    for (path, reason) in list {
        assert!(
            !reason.trim().is_empty(),
            "{name}: the entry for `{path}` has an empty reason"
        );
    }
}

#[gpui::test]
async fn every_row_has_a_reader_outside_the_settings_crates(cx: &mut gpui::TestAppContext) {
    assert_reasons_present(ROWS_WITHOUT_READER, "ROWS_WITHOUT_READER");
    let rows = all_rows(cx);
    let words = identifiers_outside_settings_crates();
    let has_reader = |path: &str| field_name(path).is_none_or(|name| words.contains(name));

    let unread: BTreeSet<&str> = rows
        .iter()
        .map(|(_, path)| *path)
        .filter(|path| !has_reader(path))
        .collect();
    let allowed: BTreeSet<&str> = ROWS_WITHOUT_READER.iter().map(|(path, _)| *path).collect();

    let missing: Vec<_> = unread.difference(&allowed).collect();
    assert!(
        missing.is_empty(),
        "settings rows whose key nothing outside the settings crates reads (add the reader, \
         remove the row, or list it in ROWS_WITHOUT_READER with a reason): {missing:?}"
    );
    for path in &allowed {
        assert!(
            rows.iter().any(|(_, row)| row == path),
            "ROWS_WITHOUT_READER lists `{path}`, which matches no row; remove the entry"
        );
        assert!(
            unread.contains(path),
            "ROWS_WITHOUT_READER lists `{path}`, which now has a reader; remove the entry"
        );
    }
}

#[gpui::test]
async fn no_key_is_on_two_pages(cx: &mut gpui::TestAppContext) {
    assert_reasons_present(KEYS_ON_TWO_PAGES, "KEYS_ON_TWO_PAGES");
    let mut pages_of: BTreeMap<&str, BTreeSet<&str>> = BTreeMap::new();
    for (page, path) in all_rows(cx) {
        pages_of.entry(path).or_default().insert(page);
    }
    let duplicated: BTreeMap<&str, &BTreeSet<&str>> = pages_of
        .iter()
        .filter(|(_, pages)| pages.len() > 1)
        .map(|(path, pages)| (*path, pages))
        .collect();

    let unlisted: Vec<_> = duplicated
        .iter()
        .filter(|(path, _)| !KEYS_ON_TWO_PAGES.iter().any(|(listed, _)| listed == *path))
        .collect();
    assert!(
        unlisted.is_empty(),
        "settings keys on more than one page (keep one row, or list the key in \
         KEYS_ON_TWO_PAGES with a reason): {unlisted:?}"
    );
    for (path, _) in KEYS_ON_TWO_PAGES {
        assert!(
            pages_of.contains_key(path),
            "KEYS_ON_TWO_PAGES lists `{path}`, which matches no row; remove the entry"
        );
        assert!(
            duplicated.contains_key(path),
            "KEYS_ON_TWO_PAGES lists `{path}`, which is on only one page; remove the entry"
        );
    }
}
