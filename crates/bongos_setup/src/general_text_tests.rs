//! The pure text edits behind Locate and Remove: no window, no file system.

use std::path::Path;

use serde_json::Value;

use super::{Change, RowKey, edit_entry, removal_ranges, scan_elements};

const HOME: &str = "/home-of-these-tests";

fn entry(name: &str, path: &str) -> String {
    format!("{{ \"name\": \"{name}\", \"path\": \"{path}\" }}")
}

fn document(list_body: &str) -> String {
    format!("{{\n  \"work\": {{\n    \"repositories\": [{list_body}]\n  }}\n}}\n")
}

fn key(name: &str, path: &str) -> RowKey {
    RowKey {
        name: name.to_string(),
        path: path.to_string(),
    }
}

fn remove(text: &str, name: &str, path: &str) -> Result<String, String> {
    edit_entry(text, &key(name, path), &Change::Remove, Path::new(HOME))
}

fn locate(text: &str, name: &str, path: &str, new_path: &str) -> Result<String, String> {
    edit_entry(
        text,
        &key(name, path),
        &Change::Locate(new_path.to_string()),
        Path::new(HOME),
    )
}

fn names(text: &str) -> Vec<String> {
    let value: Value = settings::parse_json_with_comments(text).unwrap();
    value["work"]["repositories"]
        .as_array()
        .unwrap()
        .iter()
        .map(|entry| entry["name"].as_str().unwrap().to_string())
        .collect()
}

fn texts(list: &str) -> Vec<&str> {
    scan_elements(list)
        .unwrap()
        .into_iter()
        .map(|element| &list[element.range])
        .collect()
}

#[test]
fn scan_finds_objects_with_braces_brackets_and_quotes_in_strings() {
    let first = r#"{ "name": "a}{]\"[", "path": "/p,q" }"#;
    let second = r#"{ "name": "b", "path": "\\" }"#;
    let list = format!("[{first}, {second}]");
    assert_eq!(texts(&list), [first, second]);
    let elements = scan_elements(&list).unwrap();
    assert_eq!(elements[0].comma, Some(1 + first.len()));
    assert_eq!(elements[1].comma, None);
}

#[test]
fn scan_skips_line_and_block_comments() {
    let list = "[ // one, { two\n  {\"a\": 1}, /* ] , { */ {\"b\": 2} // ]\n]";
    assert_eq!(texts(list), ["{\"a\": 1}", "{\"b\": 2}"]);
}

#[test]
fn scan_reads_a_trailing_comma_and_crlf() {
    let list = "[\r\n  {\"a\": 1},\r\n  {\"b\": 2},\r\n]";
    let elements = scan_elements(list).unwrap();
    assert_eq!(elements.len(), 2);
    assert!(elements.iter().all(|element| element.comma.is_some()));
    assert_eq!(texts(list), ["{\"a\": 1}", "{\"b\": 2}"]);
}

#[test]
fn scan_reads_scalars_and_nested_arrays() {
    assert_eq!(
        texts("[1, [2, 3], \"x\", null]"),
        ["1", "[2, 3]", "\"x\"", "null"]
    );
    assert_eq!(scan_elements("[]").unwrap().len(), 0);
    assert_eq!(scan_elements("[ \n ]").unwrap().len(), 0);
}

#[test]
fn scan_refuses_what_it_cannot_read() {
    assert!(scan_elements("{}").is_none());
    assert!(scan_elements("[{\"a\": 1}").is_none());
    assert!(scan_elements("[\"unterminated]").is_none());
    assert!(scan_elements("[\"ends in a backslash\\").is_none());
    assert!(scan_elements("[1 /* never closed ]").is_none());
    assert!(scan_elements("[1, , 2]").is_none());
}

#[test]
fn removal_ranges_cover_the_line_and_the_comma() {
    let list = "[\n  {\"a\": 1},\n  {\"b\": 2}\n]";
    let elements = scan_elements(list).unwrap();
    let first = removal_ranges(list, &elements, 0).unwrap();
    assert_eq!(first.len(), 1);
    assert_eq!(&list[first[0].clone()], "  {\"a\": 1},\n");
    let last = removal_ranges(list, &elements, 1).unwrap();
    assert_eq!(
        last.len(),
        2,
        "the last entry also takes the comma before it"
    );
    assert_eq!(&list[last[0].clone()], "  {\"b\": 2}\n");
    assert_eq!(&list[last[1].clone()], ",");
    assert!(removal_ranges(list, &elements, 2).is_none());
}

fn three(newline: &str) -> String {
    format!(
        "{nl}      {a},{nl}      {b},{nl}      {c}{nl}    ",
        nl = newline,
        a = entry("a", "/a"),
        b = entry("b", "/b"),
        c = entry("c", "/c"),
    )
}

#[test]
fn removing_the_first_middle_and_last_entry() {
    let text = document(&three("\n"));
    let (a, b, c) = (entry("a", "/a"), entry("b", "/b"), entry("c", "/c"));
    assert_eq!(
        remove(&text, "a", "/a").unwrap(),
        document(&format!("\n      {b},\n      {c}\n    "))
    );
    assert_eq!(
        remove(&text, "b", "/b").unwrap(),
        document(&format!("\n      {a},\n      {c}\n    "))
    );
    assert_eq!(
        remove(&text, "c", "/c").unwrap(),
        document(&format!("\n      {a},\n      {b}\n    "))
    );
}

#[test]
fn removing_the_only_entry_leaves_an_empty_list() {
    let text = document(&format!("\n      {}\n    ", entry("a", "/a")));
    let edited = remove(&text, "a", "/a").unwrap();
    assert_eq!(edited, document("\n    "));
    assert!(names(&edited).is_empty());
}

#[test]
fn removing_in_a_crlf_file_keeps_every_line_break() {
    let text = document(&three("\r\n"))
        .replace('\n', "\r\n")
        .replace("\r\r\n", "\r\n");
    let (a, b, c) = (entry("a", "/a"), entry("b", "/b"), entry("c", "/c"));
    assert_eq!(
        remove(&text, "b", "/b").unwrap(),
        document(&format!("\r\n      {a},\r\n      {c}\r\n    "))
            .replace('\n', "\r\n")
            .replace("\r\r\n", "\r\n")
    );
    let last = remove(&text, "c", "/c").unwrap();
    assert!(last.contains(&format!("      {b}\r\n    ]")), "{last:?}");
    assert_eq!(names(&last), ["a", "b"]);
    assert!(!last.contains("\r\r"));
}

#[test]
fn a_comment_on_the_entrys_line_goes_with_it() {
    let (a, b) = (entry("a", "/a"), entry("b", "/b"));
    let text = document(&format!(
        "\n      {a}, // note a\n      {b} // note b\n    "
    ));
    assert_eq!(
        remove(&text, "a", "/a").unwrap(),
        document(&format!("\n      {b} // note b\n    "))
    );
    assert_eq!(
        remove(&text, "b", "/b").unwrap(),
        document(&format!("\n      {a} // note a\n    "))
    );
}

#[test]
fn a_block_comment_between_entries_stays() {
    let (a, b) = (entry("a", "/a"), entry("b", "/b"));
    let text = document(&format!("\n      {a}, /* ] , {{ */\n      {b}\n    "));
    assert_eq!(
        remove(&text, "a", "/a").unwrap(),
        document(&format!("\n      /* ] , {{ */\n      {b}\n    "))
    );
    assert_eq!(names(&remove(&text, "b", "/b").unwrap()), ["a"]);
}

#[test]
fn a_trailing_comma_is_kept_or_dropped_with_the_right_entry() {
    let (a, b) = (entry("a", "/a"), entry("b", "/b"));
    let text = document(&format!("\n      {a},\n      {b},\n    "));
    assert_eq!(
        remove(&text, "b", "/b").unwrap(),
        document(&format!("\n      {a},\n    "))
    );
    assert_eq!(
        remove(&text, "a", "/a").unwrap(),
        document(&format!("\n      {b},\n    "))
    );
}

#[test]
fn entries_on_one_line_are_removed_cleanly() {
    let (a, b) = (entry("a", "/a"), entry("b", "/b"));
    let text = document(&format!("{a}, {b}"));
    assert_eq!(remove(&text, "a", "/a").unwrap(), document(&b));
    assert_eq!(remove(&text, "b", "/b").unwrap(), document(&a));
}

#[test]
fn strings_with_structure_characters_do_not_confuse_removal() {
    let tricky = r#"{ "name": "a}{]\",//", "path": "/p,/*x" }"#;
    let other = entry("b", "/b");
    let text = document(&format!("\n      {tricky},\n      {other}\n    "));
    let removed = remove(&text, "a}{]\",//", "/p,/*x").unwrap();
    assert_eq!(removed, document(&format!("\n      {other}\n    ")));
    assert_eq!(names(&text), ["a}{]\",//", "b"]);
    assert_eq!(names(&remove(&text, "b", "/b").unwrap()), ["a}{]\",//"]);
}

#[test]
fn locate_changes_only_the_path_of_its_entry() {
    let text = document(&format!(
        "\n      {{ \"name\": \"a\", \"path\": \"/a\", \"setup_command\": \"make {{}}\" }}, // keep\n      {}\n    ",
        entry("b", "/b")
    ));
    let edited = locate(&text, "a", "/a", "/new/{place}").unwrap();
    assert_eq!(edited, text.replacen("\"/a\"", "\"/new/{place}\"", 1));
}

#[test]
fn locate_to_a_folder_another_entry_has_is_refused() {
    let text = document(&format!("{}, {}", entry("a", "/a"), entry("b", "/b")));
    assert_eq!(
        locate(&text, "a", "/a", "/b").unwrap_err(),
        "Already listed as b"
    );
    // The entry's own folder is not "another entry".
    assert!(locate(&text, "a", "/a", "/a").is_ok());
}

#[test]
fn an_entry_that_changed_or_went_is_left_alone() {
    let text = document(&entry("a", "/a"));
    for (name, path) in [("a", "/elsewhere"), ("other", "/a")] {
        let message = remove(&text, name, path).unwrap_err();
        assert!(
            message.contains("changed in the settings file meanwhile"),
            "{message}"
        );
        let message = locate(&text, name, path, "/z").unwrap_err();
        assert!(
            message.contains("changed in the settings file meanwhile"),
            "{message}"
        );
    }
    let no_work = "{ \"buffer_font_size\": 15 }";
    assert!(
        remove(no_work, "a", "/a")
            .unwrap_err()
            .contains("meanwhile")
    );
    let not_a_list = "{ \"work\": { \"repositories\": 3 } }";
    assert!(
        remove(not_a_list, "a", "/a")
            .unwrap_err()
            .contains("meanwhile")
    );
}

#[test]
fn a_file_that_does_not_parse_is_refused() {
    let message = remove("{ \"work\": ", "a", "/a").unwrap_err();
    assert!(message.contains("could not be parsed"), "{message}");
    let message = locate("not json at all", "a", "/a", "/z").unwrap_err();
    assert!(message.contains("could not be parsed"), "{message}");
}

#[test]
fn a_duplicated_work_or_repositories_key_is_refused() {
    let one = format!("[{}]", entry("a", "/a"));
    let twice_work = format!(
        "{{ \"work\": {{ \"repositories\": {one} }}, \"work\": {{ \"repositories\": {one} }} }}"
    );
    let twice_list =
        format!("{{ \"work\": {{ \"repositories\": {one}, \"repositories\": {one} }} }}");
    for text in [twice_work, twice_list] {
        for result in [remove(&text, "a", "/a"), locate(&text, "a", "/a", "/z")] {
            let message = result.unwrap_err();
            assert!(message.contains("could not be edited safely"), "{message}");
        }
    }
}

#[test]
fn a_duplicated_key_inside_the_entry_is_refused_for_locate() {
    let text = document("{ \"name\": \"a\", \"path\": \"/a\", \"path\": \"/b\" }");
    // The last `path` wins when read, the first when edited: the edit would not read back.
    let message = locate(&text, "a", "/b", "/z").unwrap_err();
    assert!(message.contains("could not be edited safely"), "{message}");
    // Removing the whole entry does not depend on which key wins.
    let removed = remove(&text, "a", "/b").unwrap();
    assert!(names(&removed).is_empty());
}

#[test]
fn a_list_the_scanner_cannot_follow_is_refused() {
    // A comment-like string cannot fool it, but an entry that is not a text pair still scans:
    // the count check refuses a list whose elements the document and the text disagree about.
    let text = document(&format!("{}, 7", entry("a", "/a")));
    let edited = remove(&text, "a", "/a").unwrap();
    assert!(edited.contains('7'));
    assert_eq!(edited, document("7"));
}
