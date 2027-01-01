use std::path::{Path, PathBuf};

use crate::{AgentInput, Author, AuthorKind, PersonAtKeyboard};

#[test]
fn a_person_read_back_is_only_claimed() {
    let mut person = Author::person("Sam");
    person.run = Some("run-1".to_string());
    person.proposal = Some(("task-1".to_string(), 3));
    assert_eq!(person.kind(), AuthorKind::Person);

    let json = serde_json::to_string(&person).unwrap();
    assert!(json.contains(r#""kind":"person""#), "{json}");
    let back: Author = serde_json::from_str(&json).unwrap();
    assert_eq!(back.kind(), AuthorKind::PersonClaimed);
    assert_eq!(back.name, "Sam");
    assert_eq!(back.run.as_deref(), Some("run-1"));
    assert_eq!(back.proposal, Some(("task-1".to_string(), 3)));

    // A claimed person writes the same kind and stays claimed.
    let again: Author = serde_json::from_str(&serde_json::to_string(&back).unwrap()).unwrap();
    assert_eq!(again, back);
}

#[test]
fn hand_written_person_json_is_claimed() {
    let author: Author = serde_json::from_str(r#"{"kind":"person"}"#).unwrap();
    assert_eq!(author.kind(), AuthorKind::PersonClaimed);
    assert_eq!(author.name, "");
}

#[test]
fn other_kinds_round_trip() {
    for author in [
        Author::agent("planner"),
        Author::workflow("linear sync"),
        Author::healer("healer"),
        Author::unattributed("state store"),
    ] {
        let back: Author = serde_json::from_str(&serde_json::to_string(&author).unwrap()).unwrap();
        assert_eq!(back, author);
    }
}

#[test]
fn an_unknown_kind_is_refused() {
    assert!(serde_json::from_str::<Author>(r#"{"kind":"person-claimed"}"#).is_err());
}

#[test]
fn a_marker_built_inside_agent_input_is_refused_and_outside_is_not() {
    assert!(!AgentInput::active());
    assert!(!PersonAtKeyboard::on_this_thread().is_refused());
    {
        let _guard = AgentInput::scope();
        assert!(AgentInput::active());
        assert!(PersonAtKeyboard::on_this_thread().is_refused());
    }
    assert!(!AgentInput::active());
    assert!(!PersonAtKeyboard::on_this_thread().is_refused());
}

#[test]
fn the_test_markers_say_whether_they_are_refused() {
    let _guard = AgentInput::scope();
    assert!(!PersonAtKeyboard::for_test().is_refused());
    assert!(PersonAtKeyboard::for_test_refused().is_refused());
}

#[test]
fn agent_input_scopes_nest() {
    let outer = AgentInput::scope();
    let inner = AgentInput::scope();
    assert!(AgentInput::active());
    drop(inner);
    assert!(AgentInput::active());
    assert!(PersonAtKeyboard::on_this_thread().is_refused());
    drop(outer);
    assert!(!AgentInput::active());
}

#[test]
fn a_panic_inside_agent_input_ends_the_scope() {
    let result = std::panic::catch_unwind(|| {
        let _guard = AgentInput::scope();
        assert!(AgentInput::active());
        panic!("agent input failed");
    });
    assert!(result.is_err());
    assert!(!AgentInput::active());
    assert!(!PersonAtKeyboard::on_this_thread().is_refused());
}

#[test]
fn another_thread_does_not_see_the_agent_input_scope() {
    let _guard = AgentInput::scope();
    assert!(AgentInput::active());
    let (active, refused) = std::thread::spawn(|| {
        (
            AgentInput::active(),
            PersonAtKeyboard::on_this_thread().is_refused(),
        )
    })
    .join()
    .expect("the thread ran");
    assert!(!active);
    assert!(!refused);
    assert!(AgentInput::active());
}

/// Every file outside test code that names `PersonAtKeyboard` as a consumer (a parameter, field,
/// alias or other type holding a marker; see `marker_consumers` for the rule), with how many
/// times, relative to the workspace's `crates/` directory. A marker built while agent input runs
/// is refused; `Context::at_keyboard` and `Context::proven` author it as the attached agent, and
/// the other direct consumers listed here refuse a refused marker in later work. The list makes a
/// new consumer visible so it is checked too.
const MARKER_CONSUMERS: &[(&str, usize)] = &[
    ("bongos_approvals/src/change_pairing.rs", 1),
    ("bongos_approvals/src/grants.rs", 2),
    ("bongos_approvals/src/window.rs", 9),
    // `RealHandoffs` holds the person's marker for a handoff and its `new` parameter.
    ("bongos_authority/src/commands.rs", 2),
    ("bongos_authority/src/flip.rs", 1),
    ("bongos_authority/src/view.rs", 3),
    ("bongos_project_profile/src/confirmation.rs", 1),
    ("bongos_project_profile/src/install_review.rs", 1),
    ("bongos_project_profile_ui/src/install_view.rs", 1),
    ("bongos_project_repo/src/master.rs", 2),
    // One marker parameter, and an `Option` attestation that only carries a marker
    // `Context::at_keyboard` already vetted.
    ("bongos_project_repo/src/quick_edit.rs", 2),
    // The `Releaser::Window` marker field, the `release_from_window` parameter and
    // `window_release_refusal`, which refuses a refused marker.
    ("bongos_unattended/src/deferred_approvals.rs", 3),
    // Attestation plumbing: each carries only a marker `Context::at_keyboard` already vetted.
    ("bongos_work_engine/src/project_repos.rs", 1),
    ("bongos_work_engine/src/seam_types.rs", 1),
    ("bongos_work_engine/src/store.rs", 3),
    // `Context::at_keyboard`, which authors a refused marker as the attached agent, and the
    // attestation field it fills.
    ("bongos_work_model/src/commands.rs", 2),
    // `DeferredRelease`, a `fn` pointer type taking a marker, and one marker parameter.
    ("bongos_workflow/src/deferred_approval.rs", 2),
    // `approve_gate`, `cancel_gate` and `allow_unsandboxed` of the run view, each refusing a
    // refused marker.
    ("bongos_workflow_ui/src/run_view.rs", 3),
];

fn rust_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let name = entry.file_name();
        if path.is_dir() {
            if name != "tests" && name != "test" {
                rust_files(&path, out);
            }
        } else if path.extension().is_some_and(|extension| extension == "rs") {
            out.push(path);
        }
    }
}

fn is_test_file(relative: &str) -> bool {
    let name = relative.rsplit('/').next().unwrap_or(relative);
    name.contains("_tests") || name == "tests.rs" || name == "test_support.rs"
}

/// The source without comments (`//`, `/* */`, nested), with every string, raw string and char
/// literal emptied (to `""` and `' '`), and without inline `#[cfg(test)] mod ... { ... }` blocks.
/// The blocks are cut after the literals are emptied, so a brace in a literal does not count.
fn non_test_code(text: &str) -> String {
    let code = without_comments_and_literals(text);
    let mut kept = String::new();
    let mut rest = code.as_str();
    while let Some(start) = rest.find("#[cfg(test)]") {
        kept.push_str(&rest[..start]);
        let after = &rest[start + "#[cfg(test)]".len()..];
        let trimmed = after.trim_start();
        if !trimmed.starts_with("mod ") {
            kept.push_str("#[cfg(test)]");
            rest = after;
            continue;
        }
        let Some(open) = trimmed.find(['{', ';']) else {
            rest = "";
            break;
        };
        if trimmed.as_bytes()[open] == b';' {
            rest = &trimmed[open + 1..];
            continue;
        }
        let mut depth = 0usize;
        let mut end = trimmed.len();
        for (index, character) in trimmed[open..].char_indices() {
            match character {
                '{' => depth += 1,
                '}' => {
                    depth -= 1;
                    if depth == 0 {
                        end = open + index + 1;
                        break;
                    }
                }
                _ => {}
            }
        }
        rest = &trimmed[end..];
    }
    kept.push_str(rest);
    kept
}

fn is_identifier_character(character: char) -> bool {
    character.is_alphanumeric() || character == '_'
}

/// The source with comments removed and literals emptied; see `non_test_code`.
fn without_comments_and_literals(text: &str) -> String {
    let characters: Vec<char> = text.chars().collect();
    let at = |index: usize| characters.get(index).copied();
    let mut out = String::new();
    let mut index = 0;
    while index < characters.len() {
        let character = characters[index];
        let word_start = index == 0 || !is_identifier_character(characters[index - 1]);
        let raw_prefix = match (character, at(index + 1)) {
            ('r', Some('"' | '#')) if word_start => Some(1),
            ('b', Some('r')) if word_start && matches!(at(index + 2), Some('"' | '#')) => Some(2),
            _ => None,
        };
        if character == '/' && at(index + 1) == Some('/') {
            while index < characters.len() && characters[index] != '\n' {
                index += 1;
            }
        } else if character == '/' && at(index + 1) == Some('*') {
            let mut depth = 0usize;
            while index < characters.len() {
                if characters[index] == '/' && at(index + 1) == Some('*') {
                    depth += 1;
                    index += 2;
                } else if characters[index] == '*' && at(index + 1) == Some('/') {
                    depth -= 1;
                    index += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    index += 1;
                }
            }
            out.push(' ');
        } else if let Some(prefix) = raw_prefix {
            let mut cursor = index + prefix;
            let mut hashes = 0;
            while at(cursor) == Some('#') {
                hashes += 1;
                cursor += 1;
            }
            if at(cursor) != Some('"') {
                // `r#ident`, a raw identifier.
                out.push(character);
                index += 1;
                continue;
            }
            cursor += 1;
            loop {
                match at(cursor) {
                    None => break,
                    Some('"') if (1..=hashes).all(|n| at(cursor + n) == Some('#')) => {
                        cursor += 1 + hashes;
                        break;
                    }
                    Some(_) => cursor += 1,
                }
            }
            out.push_str("\"\"");
            index = cursor;
        } else if character == '"' {
            index += 1;
            while index < characters.len() && characters[index] != '"' {
                index += if characters[index] == '\\' { 2 } else { 1 };
            }
            index += 1;
            out.push_str("\"\"");
        } else if character == '\'' && (at(index + 1) == Some('\\') || at(index + 2) == Some('\''))
        {
            // A char literal; a lifetime (`'a`) has no closing quote two characters on.
            index += 1;
            while index < characters.len() && characters[index] != '\'' {
                index += if characters[index] == '\\' { 2 } else { 1 };
            }
            index += 1;
            out.push_str("' '");
        } else {
            out.push(character);
            index += 1;
        }
    }
    out
}

/// How many times `code` (already through `non_test_code`) names `PersonAtKeyboard` as a
/// consumer of a marker. Every whole-word occurrence counts, whatever type it sits in (a
/// parameter or field typed `PersonAtKeyboard`, `&`/`&mut`, `Option<..>`, `Box<..>`, `Vec<..>`,
/// a tuple, `impl Fn(PersonAtKeyboard)`, a `where F: Fn(PersonAtKeyboard)` bound, a closure
/// parameter, a fn pointer, a `type` alias, a `use ... PersonAtKeyboard as Other` rename),
/// except the occurrences that only make or name the type:
/// - inside a `use` item (a `use` at an item or statement start, not a `+ use<..>` capture),
///   unless followed by `as` (a rename hides the name from this count);
/// - followed by `::` (an associated function or constant, such as `on_this_thread`) or by `{`
///   (a struct literal);
/// - right after `struct`, `enum`, `impl` or `for` (the definition and its impl blocks);
/// - in a return type: walking back over identifiers, paths, `<`, `&` and lifetimes reaches `->`
///   (the walk stops at `where`, so a bound after the return type counts).
fn marker_consumers(code: &str) -> usize {
    const NAME: &str = "PersonAtKeyboard";
    let whole_word = |start: usize, end: usize| {
        !code[..start].ends_with(is_identifier_character)
            && !code[end..].starts_with(is_identifier_character)
    };
    let ends_with_word = |text: &str, word: &str| {
        text.strip_suffix(word)
            .is_some_and(|before| !before.ends_with(is_identifier_character))
    };
    // A `use` item starts an item or statement; `+ use<..>` (a precise capture) does not.
    let starts_item = |start: usize| {
        let preceding = code[..start].trim_end();
        if preceding.is_empty() || preceding.ends_with([';', '{', '}', ']']) {
            return true;
        }
        if ends_with_word(preceding, "pub") {
            return true;
        }
        preceding.strip_suffix(')').is_some_and(|inner| {
            inner
                .rfind('(')
                .is_some_and(|open| ends_with_word(inner[..open].trim_end(), "pub"))
        })
    };
    let mut use_items = Vec::new();
    for (start, _) in code.match_indices("use") {
        if whole_word(start, start + 3) && starts_item(start) {
            let end = code[start..]
                .find(';')
                .map_or(code.len(), |end| start + end);
            use_items.push(start..end);
        }
    }
    let mut count = 0;
    for (start, _) in code.match_indices(NAME) {
        let end = start + NAME.len();
        if !whole_word(start, end) {
            continue;
        }
        let following = code[end..].trim_start();
        if use_items.iter().any(|item| item.contains(&start)) {
            let renamed = following
                .strip_prefix("as")
                .is_some_and(|rest| rest.starts_with(char::is_whitespace));
            if renamed {
                count += 1;
            }
            continue;
        }
        if following.starts_with("::") || following.starts_with('{') {
            continue;
        }
        let preceding = code[..start].trim_end();
        let previous_word = preceding
            .rsplit(|character: char| !is_identifier_character(character))
            .next()
            .unwrap_or("");
        if matches!(previous_word, "struct" | "enum" | "impl" | "for") {
            continue;
        }
        // Walk back over the type, stopping at `where` (a bound, not the return type).
        let mut type_start = preceding;
        loop {
            let trimmed = type_start.trim_end_matches(|character: char| {
                character.is_whitespace() || matches!(character, ':' | '<' | '&' | '\'')
            });
            let word_start = trimmed.trim_end_matches(is_identifier_character).len();
            if word_start == trimmed.len() || &trimmed[word_start..] == "where" {
                type_start = trimmed;
                break;
            }
            type_start = &trimmed[..word_start];
        }
        if type_start.ends_with("->") {
            continue;
        }
        count += 1;
    }
    count
}

#[test]
fn the_marker_census_counts_every_consumer_shape() {
    let code = non_test_code(
        "use crate::PersonAtKeyboard;\n\
         use crate::{Other, PersonAtKeyboard as Marker};\n\
         pub struct PersonAtKeyboard { refused: bool }\n\
         impl PersonAtKeyboard { fn new() -> PersonAtKeyboard { PersonAtKeyboard { refused: false } } }\n\
         impl Clone for PersonAtKeyboard {}\n\
         fn made() -> Option<bongos_work_model::PersonAtKeyboard> { PersonAtKeyboard::on_this_thread() }\n\
         fn a(marker: PersonAtKeyboard) {}\n\
         pub fn b<T: Clone>(x: T, marker: &bongos_work_model::PersonAtKeyboard) {}\n\
         fn c(&self, marker: &mut PersonAtKeyboard, other: Option<PersonAtKeyboard>) {}\n\
         // fn d(marker: PersonAtKeyboard) {}\n\
         /* fn d(marker: PersonAtKeyboard) {} */\n\
         struct S { marker: PersonAtKeyboard, boxed: Box<PersonAtKeyboard>, all: Vec<PersonAtKeyboard> }\n\
         #[cfg(test)]\nmod tests { const C: char = '}'; const S: &str = \"}}\"; fn e(marker: PersonAtKeyboard) { if true {} } }\n\
         fn f(marker: PersonAtKeyboard) { let url = \"http://x\"; let n = \"PersonAtKeyboard\"; }\n\
         fn g<F: Fn() -> u8>(f: F, marker: (u8, PersonAtKeyboard)) {}\n\
         fn h(f: impl Fn() -> u8, marker: &PersonAtKeyboard) {}\n\
         fn i(f: impl FnOnce(PersonAtKeyboard)) {}\n\
         fn j<F>(f: F) where F: Fn(PersonAtKeyboard) {}\n\
         fn k() { let run = |m: PersonAtKeyboard| m; }\n\
         fn l(f: fn(PersonAtKeyboard) -> u8) {}\n\
         type Alias = Option<PersonAtKeyboard>;\n\
         fn m<'a>(marker: &'a PersonAtKeyboard) {}\n\
         fn not_counted(x: NotPersonAtKeyboard, y: PersonAtKeyboardish) {}\n\
         fn n() -> impl Future<Output = ()> + use<> { async {} }\n\
         fn o(m: PersonAtKeyboard) { x; }\n\
         pub(crate) use crate::PersonAtKeyboard;\n\
         fn p<T>() -> u8 where T: Into<PersonAtKeyboard> { 0 }",
    );
    assert_eq!(marker_consumers(&code), 19);
}

#[test]
fn comments_and_literals_are_removed_but_lifetimes_are_kept() {
    assert_eq!(
        without_comments_and_literals(
            "a(\"x // y\", '\"', '\\'', r#\"\"}\"#, b'{'); /* c /* d */ e */ fn f<'a>(x: &'a u8) {} // z"
        ),
        "a(\"\", ' ', ' ', \"\", b' ');   fn f<'a>(x: &'a u8) {} "
    );
}

#[test]
fn every_marker_consumer_is_in_the_census() {
    let crates = Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("the crates directory")
        .to_path_buf();
    let mut files = Vec::new();
    for crate_dir in std::fs::read_dir(&crates).expect("read crates").flatten() {
        rust_files(&crate_dir.path().join("src"), &mut files);
    }
    let mut found = Vec::new();
    for file in files {
        let relative = file
            .strip_prefix(&crates)
            .expect("under crates")
            .to_string_lossy()
            .replace('\\', "/");
        if is_test_file(&relative) {
            continue;
        }
        let Ok(text) = std::fs::read_to_string(&file) else {
            continue;
        };
        if !text.contains("PersonAtKeyboard") {
            continue;
        }
        let count = marker_consumers(&non_test_code(&text));
        if count > 0 {
            found.push((relative, count));
        }
    }
    found.sort();
    let mut listed: Vec<(String, usize)> = MARKER_CONSUMERS
        .iter()
        .map(|(file, count)| (file.to_string(), *count))
        .collect();
    listed.sort();
    let mut table = String::new();
    for (file, count) in &found {
        table.push_str(&format!("    (\"{file}\", {count}),\n"));
    }
    assert!(
        found == listed,
        "the files that name PersonAtKeyboard as a consumer changed. Check that each new consumer \
         refuses a refused marker (see `PersonAtKeyboard::is_refused`), then set \
         MARKER_CONSUMERS in crates/bongos_work_model/src/author_tests.rs to:\n{table}"
    );
}

mod agent_driven_windows {
    use gpui::{
        AnyWindowHandle, AppContext as _, Context, IntoElement, KeyDownEvent, Keystroke,
        MouseDownEvent, MouseMoveEvent, PlatformInput, Render, TestAppContext, Window,
    };

    use crate::{AgentDrivenWindows, AgentInput, PersonAtKeyboard};

    struct Blank;

    impl Render for Blank {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
            gpui::Empty
        }
    }

    fn open(cx: &mut TestAppContext) -> AnyWindowHandle {
        cx.add_window(|_, _| Blank).into()
    }

    fn mark(cx: &mut TestAppContext, window: AnyWindowHandle) {
        cx.update_window(window, |_, window, cx| AgentInput::mark(window, cx))
            .unwrap();
    }

    fn refused(cx: &mut TestAppContext, window: AnyWindowHandle) -> bool {
        cx.update_window(window, |_, window, cx| {
            PersonAtKeyboard::from_action(window, cx).is_refused()
        })
        .unwrap()
    }

    fn key_press(cx: &mut TestAppContext, window: AnyWindowHandle) {
        cx.simulate_platform_input(
            window,
            PlatformInput::KeyDown(KeyDownEvent {
                keystroke: Keystroke::parse("a").unwrap(),
                is_held: false,
                prefer_character_input: false,
            }),
        );
    }

    #[gpui::test]
    fn a_window_never_marked_is_not_agent_driven(cx: &mut TestAppContext) {
        let window = open(cx);
        assert!(!refused(cx, window));
        key_press(cx, window);
        assert!(!refused(cx, window));
    }

    #[gpui::test]
    fn a_mark_refuses_markers_until_the_platform_delivers_a_key_or_mouse_press(
        cx: &mut TestAppContext,
    ) {
        let window = open(cx);
        mark(cx, window);
        assert!(!AgentInput::active(), "the mark is not a scope");
        assert!(refused(cx, window));

        // A mouse move, and input dispatched directly, keep the mark.
        cx.simulate_platform_input(window, PlatformInput::MouseMove(MouseMoveEvent::default()));
        cx.dispatch_keystroke(window, Keystroke::parse("b").unwrap());
        assert!(refused(cx, window));

        key_press(cx, window);
        assert!(!refused(cx, window));

        // Marked again, a mouse press from the platform ends it as well.
        mark(cx, window);
        assert!(refused(cx, window));
        cx.simulate_platform_input(window, PlatformInput::MouseDown(MouseDownEvent::default()));
        assert!(!refused(cx, window));
    }

    #[gpui::test]
    fn a_mark_is_per_window(cx: &mut TestAppContext) {
        let marked = open(cx);
        let other = open(cx);
        mark(cx, marked);
        assert!(refused(cx, marked));
        assert!(!refused(cx, other));
    }

    #[gpui::test]
    fn a_closed_window_s_mark_is_dropped_at_the_next_mark(cx: &mut TestAppContext) {
        let closed = open(cx);
        let open_window = open(cx);
        mark(cx, closed);
        let closed_id = closed.window_id();
        cx.update_window(closed, |_, window, _| window.remove_window())
            .unwrap();
        cx.run_until_parked();
        assert!(cx.update(|cx| cx.global::<AgentDrivenWindows>().contains(closed_id)));

        mark(cx, open_window);
        cx.update(|cx| {
            let marks = cx.global::<AgentDrivenWindows>();
            assert!(!marks.contains(closed_id));
            assert!(marks.contains(open_window.window_id()));
        });
    }

    #[gpui::test]
    fn agent_input_refuses_in_a_window_that_is_not_marked(cx: &mut TestAppContext) {
        let window = open(cx);
        let refused_inside = {
            let _guard = AgentInput::scope();
            refused(cx, window)
        };
        assert!(refused_inside);
        assert!(!refused(cx, window));
    }
}
