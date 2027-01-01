//! One module per keymap table, each a const table of rows and one test that runs it.

pub mod avy;
pub mod buffer_list;
pub mod buffers;
pub mod buffers_model;
pub mod builder;
pub mod chat;
pub mod diagram;
pub mod emacs;
pub mod graph;
pub mod inbox;
pub mod isearch;
pub mod kill_ring;
pub mod lanes;
pub mod lanes_view;
pub mod ledger;
pub mod linear;
pub mod mark;
pub mod markdown;
pub mod mcp;
pub mod meta_key;
pub mod meta_key_gaps;
pub mod minibuffer;
pub mod minibuffer_style;
pub mod navigation;
pub mod notes;
pub mod project_profile;
pub mod project_view;
pub mod prompts;
pub mod query_replace;
pub mod quick_search;
pub mod rectangle;
pub mod review;
pub mod runners;
pub mod scratch;
pub mod server;
pub mod shell_env;
pub mod slack;
pub mod supervision;
pub mod supervision_view;
pub mod symbol;
pub mod undo_tree;
pub mod window;
pub mod work;
pub mod workflow;

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;
    use std::path::Path;

    use crate::harness::census_entries;

    /// Every counted entry of `census.toml` has a table module of that name that checks its census
    /// count, and every table module has an entry. `<name>_moved` entries are not tables.
    #[test]
    fn every_census_entry_has_a_table_that_checks_its_count() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR"));
        let census = std::fs::read_to_string(root.join("census.toml")).unwrap();
        let entries = census_entries(&census);
        let tables = root.join("src/tables");
        let mut census_total = 0;
        let mut named = BTreeSet::new();
        for (name, count) in &entries {
            if name.ends_with("_moved") {
                continue;
            }
            census_total += count;
            let module = name.strip_suffix("_keymap_tests").unwrap_or(name);
            let source = std::fs::read_to_string(tables.join(format!("{module}.rs")))
                .unwrap_or_else(|_| panic!("{name}: no table src/tables/{module}.rs"));
            assert!(
                source.contains(&format!("check_census(cx, \"{name}\"")),
                "{name}: its table never calls check_census with this name"
            );
            named.insert(format!("{module}.rs"));
        }
        for file in std::fs::read_dir(&tables).unwrap() {
            let file = file.unwrap().file_name().to_string_lossy().into_owned();
            assert!(
                named.contains(&file),
                "{file}: a table with no census.toml entry"
            );
        }
        eprintln!("census total of asserted queries: {census_total}");
    }
}
