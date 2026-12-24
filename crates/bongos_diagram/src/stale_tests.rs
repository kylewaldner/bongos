//! Live stale detection and rebinding: the pure steps on strings, and the diagram tab on real files
//! in a temporary directory, with a fake file system's events standing in for the watcher and the
//! test executor's clock driving the debounce.

use std::collections::HashMap;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use bongos_diagram_model::notes::{NoteHeader, new_note};
use bongos_diagram_model::resolve::Resolution;
use bongos_diagram_model::{
    BindingState, CodeBinding, Diagram, HunkBinding, Node, NodeMeta, NodeType, parse, render,
};
use bongos_review_model::PrKey;
use fs::{FakeFs, PathEventKind};
use gpui::{AppContext as _, BorrowAppContext as _, Entity, TestAppContext, VisualTestContext};
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;

use super::*;
use crate::store::DiagramStore;
use crate::store::disk::{canvas_key, canvas_path};
use crate::view::{DiagramView, ViewRow};

const DEBOUNCE_MS: u64 = 300;

const LIB: &str = concat!(
    "// the parser\n",
    "fn parse(input: &str) -> u32 {\n",
    "    input.len() as u32\n",
    "}\n",
    "\n",
    "fn save() {\n",
    "}\n",
);

/// `LIB` with two lines added on top, so both functions move down by two.
const LIB_SHIFTED: &str = concat!(
    "// one\n",
    "// two\n",
    "// the parser\n",
    "fn parse(input: &str) -> u32 {\n",
    "    input.len() as u32\n",
    "}\n",
    "\n",
    "fn save() {\n",
    "}\n",
);

/// `LIB` without `parse`.
const LIB_WITHOUT_PARSE: &str = "// the parser\n\nfn save() {\n}\n";

fn code(path: &str, start: u32, end: u32, symbol: &str, snippet: &[&str]) -> CodeBinding {
    CodeBinding {
        path: path.to_string(),
        start_line: start,
        end_line: end,
        symbol: Some(symbol.to_string()),
        snippet: Some(snippet.iter().map(|line| line.to_string()).collect()),
        state: None,
        proposal: None,
        extra: Default::default(),
    }
}

fn bound(id: &str, code: CodeBinding) -> Node {
    let mut node = Node::new(id, NodeType::Text, 0, 0, 160, 60);
    node.text = Some(format!("# {id}"));
    node.bongos = Some(NodeMeta {
        code: Some(code),
        ..NodeMeta::default()
    });
    node
}

fn parse_code() -> CodeBinding {
    code(
        "src/lib.rs",
        2,
        4,
        "parse",
        &[
            "fn parse(input: &str) -> u32 {",
            "    input.len() as u32",
            "}",
        ],
    )
}

fn save_code() -> CodeBinding {
    code("src/lib.rs", 6, 7, "save", &["fn save() {", "}"])
}

fn other_code() -> CodeBinding {
    code("src/other.rs", 1, 1, "other", &["fn other() {}"])
}

/// The diagram `flow`: `parse` and `save` bound to `src/lib.rs`, `other` to `src/other.rs`.
fn flow() -> Diagram {
    Diagram {
        nodes: vec![
            bound("parse", parse_code()),
            bound("save", save_code()),
            bound("other", other_code()),
        ],
        ..Diagram::default()
    }
}

// The pure steps.

fn read_from(files: HashMap<PathBuf, io::Result<String>>) -> impl Fn(&Path) -> io::Result<String> {
    let files: HashMap<PathBuf, Result<String, io::ErrorKind>> = files
        .into_iter()
        .map(|(path, read)| (path, read.map_err(|error| error.kind())))
        .collect();
    move |path: &Path| match files.get(path) {
        Some(Ok(text)) => Ok(text.clone()),
        Some(Err(kind)) => Err(io::Error::new(*kind, "denied")),
        None => Err(io::Error::new(io::ErrorKind::NotFound, "no such file")),
    }
}

#[test]
fn resolving_judges_each_box_on_its_own_file() {
    let root = Path::new("/code");
    let read = read_from(HashMap::from([
        (root.join("src/lib.rs"), Ok(LIB_SHIFTED.to_string())),
        (
            root.join("src/other.rs"),
            Err(io::Error::from(io::ErrorKind::PermissionDenied)),
        ),
    ]));
    let live = resolve_diagram(&flow(), Some(root), &HashMap::new(), &read);
    assert_eq!(
        live.get("parse").unwrap().resolution,
        Resolution::Moved {
            start_line: 4,
            end_line: 6
        }
    );
    assert_eq!(live.state("save"), Some(BindingState::Moved));
    let Resolution::Stale { reason } = &live.get("other").unwrap().resolution else {
        panic!("other is stale");
    };
    assert!(reason.contains("could not be read"), "{reason}");
    assert_eq!(live.moved().len(), 2);

    // A missing file is stale; without a code root nothing is judged.
    let live = resolve_diagram(
        &flow(),
        Some(root),
        &HashMap::new(),
        &read_from(HashMap::new()),
    );
    assert_eq!(
        live.get("other").unwrap().resolution,
        Resolution::Stale {
            reason: "file not found".to_string()
        }
    );
    assert!(resolve_diagram(&flow(), None, &HashMap::new(), &read).is_empty());
}

#[test]
fn a_path_leaving_the_code_root_is_stale_and_never_read() {
    let mut diagram = flow();
    diagram.nodes[0] = bound("parse", code("../secret.rs", 1, 1, "x", &["x"]));
    let live = resolve_diagram(
        &diagram,
        Some(Path::new("/code")),
        &HashMap::new(),
        &|path| {
            assert!(!path.ends_with("secret.rs"));
            Ok(LIB.to_string())
        },
    );
    assert_eq!(live.state("parse"), Some(BindingState::Stale));
}

#[test]
fn hunks_are_stale_when_the_head_moved_and_never_relocated() {
    let pr = serde_json::json!({ "owner": "acme", "repo": "shop", "number": 7 });
    let mut node = Node::new("hunks", NodeType::Text, 0, 0, 10, 10);
    node.bongos = Some(NodeMeta {
        hunks: Some(HunkBinding {
            pr: pr.clone(),
            head: "aaaaaaaa1".to_string(),
            hunks: None,
            extra: Default::default(),
        }),
        ..NodeMeta::default()
    });
    let diagram = Diagram {
        nodes: vec![node],
        ..Diagram::default()
    };
    let key: PrKey = serde_json::from_value(pr).unwrap();
    let read = read_from(HashMap::new());
    // An unknown head judges nothing.
    assert!(resolve_diagram(&diagram, None, &HashMap::new(), &read).is_empty());
    let same = HashMap::from([(key.clone(), "aaaaaaaa1".to_string())]);
    assert_eq!(
        resolve_diagram(&diagram, None, &same, &read).state("hunks"),
        Some(BindingState::Ok)
    );
    let moved = HashMap::from([(key, "bbbbbbbb2".to_string())]);
    let live = resolve_diagram(&diagram, None, &moved, &read);
    assert_eq!(live.state("hunks"), Some(BindingState::Stale));
    assert!(live.moved().is_empty());
}

#[test]
fn a_rebound_binding_takes_the_lines_there_as_its_snippet() {
    let new = rebound(Some(&parse_code()), "src/lib.rs", 4, 6, LIB_SHIFTED).unwrap();
    assert_eq!((new.start_line, new.end_line), (4, 6));
    assert_eq!(new.snippet, parse_code().snippet);
    assert_eq!(new.symbol.as_deref(), Some("parse"));
    assert_eq!(
        bongos_diagram_model::resolve::resolve(&new, LIB_SHIFTED),
        Resolution::Ok
    );
    // Another file drops the symbol; lines outside the file are refused.
    let elsewhere = rebound(Some(&parse_code()), "src/main.rs", 1, 2, LIB).unwrap();
    assert_eq!(elsewhere.symbol, None);
    assert_eq!(rebound(Some(&parse_code()), "src/lib.rs", 7, 9, LIB), None);
    assert_eq!(rebound(None, "src/lib.rs", 0, 1, LIB), None);
}

#[test]
fn the_header_rewrite_keeps_every_other_byte() {
    let header = NoteHeader {
        diagram: canvas_key("flow"),
        box_id: "parse".to_string(),
        code: Some(("src/lib.rs".to_string(), 2, 4)),
        hunks: Vec::new(),
    };
    let note = format!(
        "{}\r\nThe body · stays.\r\n",
        new_note("Parse", &header).trim_end()
    );
    let new = rebound(Some(&parse_code()), "src/lib.rs", 4, 6, LIB_SHIFTED).unwrap();
    let text = header_for_code(&note, "parse", &new).unwrap();
    assert_eq!(text, note.replace("src/lib.rs:2-4", "src/lib.rs:4-6"));
    // Nothing to do when the header says it already, or the header is another box's.
    assert_eq!(header_for_code(&text, "parse", &new), None);
    assert_eq!(header_for_code(&note, "save", &new), None);
}

#[test]
fn the_report_lists_the_moved_and_stale_boxes() {
    let read = read_from(HashMap::from([(
        PathBuf::from("/code/src/lib.rs"),
        Ok(LIB_WITHOUT_PARSE.to_string()),
    )]));
    let live = resolve_diagram(&flow(), Some(Path::new("/code")), &HashMap::new(), &read);
    let report = stale_report(&flow(), &live);
    assert!(report.contains("Stale: parse (src/lib.rs: "), "{report}");
    assert!(
        report.contains("Moved: save (src/lib.rs, now lines 3-4)"),
        "{report}"
    );
    assert!(
        report.contains("Stale: other (src/other.rs: file not found)"),
        "{report}"
    );
    assert_eq!(
        stale_report(&flow(), &LiveBindings::default()),
        "No box is stale or moved"
    );
}

// The diagram tab.

fn init(cx: &mut TestAppContext) {
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        DiagramSettings::register(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                let diagram = content.diagram.get_or_insert_default();
                diagram.enabled = Some(true);
                diagram.rebind_debounce_ms = Some(DEBOUNCE_MS as u32);
            });
        });
    });
}

fn write(path: &Path, text: impl AsRef<[u8]>) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

/// A task with the diagram `flow()` and a note on `parse`, and a code root with `LIB`.
struct Seeded {
    _temp: TempDir,
    task: PathBuf,
    code: PathBuf,
    state: PathBuf,
}

const NOTE_BODY: &str = "Why parse counts bytes.\n\n## 2000-02-29\nKeep it.\n";

fn note_text(start: u32, end: u32) -> String {
    let header = NoteHeader {
        diagram: canvas_key("flow"),
        box_id: "parse".to_string(),
        code: Some(("src/lib.rs".to_string(), start, end)),
        hunks: Vec::new(),
    };
    format!("{}{NOTE_BODY}", new_note("parse", &header))
}

fn seed() -> Seeded {
    let temp = TempDir::new().unwrap();
    let root = std::fs::canonicalize(temp.path()).unwrap();
    let (task, code, state) = (root.join("task"), root.join("code"), root.join("state"));
    write(&canvas_path(&task, "flow"), render(&flow()));
    write(&task.join("notes/flow/parse.md"), note_text(2, 4));
    write(&code.join("src/lib.rs"), LIB);
    write(&code.join("src/other.rs"), "fn other() {}\n");
    Seeded {
        _temp: temp,
        task,
        code,
        state,
    }
}

struct Tab {
    view: Entity<DiagramView>,
    store: Entity<DiagramStore>,
    fs: Arc<FakeFs>,
}

fn open_tab<'a>(cx: &'a mut TestAppContext, seeded: &Seeded) -> (Tab, &'a mut VisualTestContext) {
    let fs = FakeFs::new(cx.executor());
    let store = cx.new({
        let (fs, state) = (fs.clone(), seeded.state.clone());
        |_| {
            let mut store = DiagramStore::new(fs);
            store.set_state_dir(state);
            store
        }
    });
    let (view, vcx) = cx.add_window_view({
        let (store, task, code) = (store.clone(), seeded.task.clone(), seeded.code.clone());
        move |_, cx| {
            let mut view = DiagramView::new(
                ViewRow::new("l1", "flow"),
                task,
                store,
                gpui::WeakEntity::new_invalid(),
                cx,
            );
            view.set_code_root(Some(code));
            view
        }
    });
    vcx.run_until_parked();
    (Tab { view, store, fs }, vcx)
}

fn state_of(tab: &Tab, cx: &mut VisualTestContext, id: &str) -> Option<Resolution> {
    tab.view.read_with(cx, |view, _| {
        view.live_bindings()
            .get(id)
            .map(|live| live.resolution.clone())
    })
}

fn marker(tab: &Tab, cx: &mut VisualTestContext, id: &str) -> Option<BindingState> {
    tab.view.read_with(cx, |view, _| {
        view.decorations()
            .get(id)
            .and_then(|decoration| decoration.binding.clone())
    })
}

/// Saves `text` to the bound file `relative` and lets the watcher see it.
fn save_file(tab: &Tab, seeded: &Seeded, relative: &str, text: &str, cx: &mut VisualTestContext) {
    let path = seeded.code.join(relative);
    write(&path, text);
    tab.fs.emit_fs_event(path, Some(PathEventKind::Changed));
    cx.run_until_parked();
}

fn wait(cx: &mut VisualTestContext, millis: u64) {
    cx.executor().advance_clock(Duration::from_millis(millis));
    cx.run_until_parked();
}

fn moved(start_line: u32, end_line: u32) -> Option<Resolution> {
    Some(Resolution::Moved {
        start_line,
        end_line,
    })
}

fn on_disk(seeded: &Seeded) -> Diagram {
    let text = std::fs::read_to_string(canvas_path(&seeded.task, "flow")).unwrap();
    parse("flow", &text).unwrap()
}

fn code_of(diagram: &Diagram, id: &str) -> CodeBinding {
    diagram
        .nodes
        .iter()
        .find(|node| node.id == id)
        .and_then(|node| node.bongos.as_ref()?.code.clone())
        .unwrap()
}

fn note(seeded: &Seeded) -> String {
    std::fs::read_to_string(seeded.task.join("notes/flow/parse.md")).unwrap()
}

#[gpui::test]
async fn saving_an_edit_that_shifts_a_bound_range_marks_the_box_moved_after_the_debounce(
    cx: &mut TestAppContext,
) {
    init(cx);
    let seeded = seed();
    let (tab, cx) = open_tab(cx, &seeded);
    assert_eq!(state_of(&tab, cx, "parse"), Some(Resolution::Ok));
    assert_eq!(marker(&tab, cx, "parse"), None);
    let passes = tab.view.read_with(cx, |view, _| view.resolve_passes());

    save_file(&tab, &seeded, "src/lib.rs", LIB_SHIFTED, cx);
    wait(cx, DEBOUNCE_MS - 1);
    assert_eq!(state_of(&tab, cx, "parse"), Some(Resolution::Ok));
    // A second save inside the debounce starts it over; the two make one pass.
    save_file(&tab, &seeded, "src/lib.rs", LIB_SHIFTED, cx);
    wait(cx, DEBOUNCE_MS - 1);
    assert_eq!(state_of(&tab, cx, "parse"), Some(Resolution::Ok));
    wait(cx, 1);
    assert_eq!(state_of(&tab, cx, "parse"), moved(4, 6));
    assert_eq!(state_of(&tab, cx, "save"), moved(8, 9));
    assert_eq!(marker(&tab, cx, "parse"), Some(BindingState::Moved));
    assert_eq!(
        tab.view.read_with(cx, |view, _| view.resolve_passes()),
        passes + 1
    );
    // Resolving wrote nothing.
    assert_eq!(
        std::fs::read_to_string(canvas_path(&seeded.task, "flow")).unwrap(),
        render(&flow())
    );
    assert_eq!(note(&seeded), note_text(2, 4));
}

#[gpui::test]
async fn deleting_the_symbol_marks_the_box_stale(cx: &mut TestAppContext) {
    init(cx);
    let seeded = seed();
    let (tab, cx) = open_tab(cx, &seeded);
    save_file(&tab, &seeded, "src/lib.rs", LIB_WITHOUT_PARSE, cx);
    wait(cx, DEBOUNCE_MS);
    let Some(Resolution::Stale { reason }) = state_of(&tab, cx, "parse") else {
        panic!("parse is stale");
    };
    assert!(reason.contains("not found"), "{reason}");
    assert_eq!(marker(&tab, cx, "parse"), Some(BindingState::Stale));
    // A stale box is not rebound from its proposal.
    tab.view.update(cx, |view, cx| {
        view.select_box(Some("parse".to_string()), false, cx)
    });
    tab.view
        .update(cx, |view, cx| view.rebind_selected(cx))
        .await;
    let error = tab
        .view
        .read_with(cx, |view, _| view.error().map(str::to_string));
    assert!(error.unwrap().contains("parse is stale"));
    assert_eq!(
        std::fs::read_to_string(canvas_path(&seeded.task, "flow")).unwrap(),
        render(&flow())
    );
}

#[gpui::test]
async fn edits_made_while_the_diagram_was_closed_are_found_on_open(cx: &mut TestAppContext) {
    init(cx);
    let seeded = seed();
    write(&seeded.code.join("src/lib.rs"), LIB_SHIFTED);
    std::fs::remove_file(seeded.code.join("src/other.rs")).unwrap();
    let (tab, cx) = open_tab(cx, &seeded);
    assert_eq!(state_of(&tab, cx, "parse"), moved(4, 6));
    assert_eq!(
        state_of(&tab, cx, "other"),
        Some(Resolution::Stale {
            reason: "file not found".to_string()
        })
    );
    let report = tab.view.read_with(cx, |view, _| view.stale_report());
    assert!(report.contains("Moved: parse"), "{report}");
    assert!(report.contains("Stale: other"), "{report}");
}

#[gpui::test]
async fn a_file_that_cannot_be_read_stales_only_its_own_box(cx: &mut TestAppContext) {
    init(cx);
    let seeded = seed();
    let (tab, cx) = open_tab(cx, &seeded);
    let path = seeded.code.join("src/other.rs");
    write(&path, [0xff, 0xfe, 0x00]);
    tab.fs.emit_fs_event(path, Some(PathEventKind::Changed));
    cx.run_until_parked();
    wait(cx, DEBOUNCE_MS);
    let Some(Resolution::Stale { reason }) = state_of(&tab, cx, "other") else {
        panic!("other is stale");
    };
    assert!(reason.contains("could not be read"), "{reason}");
    assert_eq!(state_of(&tab, cx, "parse"), Some(Resolution::Ok));
    assert_eq!(state_of(&tab, cx, "save"), Some(Resolution::Ok));
    assert_eq!(marker(&tab, cx, "parse"), None);
}

#[gpui::test]
async fn a_save_during_a_pass_makes_exactly_one_more_pass(cx: &mut TestAppContext) {
    init(cx);
    let seeded = seed();
    let (tab, cx) = open_tab(cx, &seeded);
    let first = tab.view.read_with(cx, |view, _| view.resolve_passes());
    // The file is saved after the next pass read it and before that pass ends.
    let lib = seeded.code.join("src/lib.rs");
    let next = first + 1;
    tab.view.update(cx, |view, _| {
        view.set_after_read(Some(Arc::new(move |pass| {
            if pass == next {
                std::fs::write(&lib, LIB_SHIFTED).unwrap();
            }
        })))
    });
    tab.view.update(cx, |view, cx| {
        view.recheck(cx);
        // Asked for again, twice, while it runs.
        view.recheck(cx);
        view.recheck(cx);
    });
    cx.run_until_parked();
    assert_eq!(
        tab.view.read_with(cx, |view, _| view.resolve_passes()),
        first + 2
    );
    assert_eq!(state_of(&tab, cx, "parse"), moved(4, 6));
}

#[gpui::test]
async fn b_accepts_the_proposal_and_the_note_keeps_its_text_with_the_new_header(
    cx: &mut TestAppContext,
) {
    init(cx);
    // The canvas write takes the process-wide write lock, which a test running beside this one in
    // the same process may hold.
    cx.executor().allow_parking();
    let seeded = seed();
    let (tab, cx) = open_tab(cx, &seeded);
    save_file(&tab, &seeded, "src/lib.rs", LIB_SHIFTED, cx);
    wait(cx, DEBOUNCE_MS);
    tab.view.update(cx, |view, cx| {
        view.select_box(Some("parse".to_string()), false, cx)
    });
    tab.view
        .update(cx, |view, cx| view.rebind_selected(cx))
        .await;
    cx.run_until_parked();

    assert_eq!(
        tab.view
            .read_with(cx, |view, _| view.error().map(str::to_string)),
        None
    );
    let diagram = on_disk(&seeded);
    let parse_now = code_of(&diagram, "parse");
    assert_eq!((parse_now.start_line, parse_now.end_line), (4, 6));
    assert_eq!(parse_now.snippet, parse_code().snippet);
    // Only the selected box was rebound.
    assert_eq!(code_of(&diagram, "save"), save_code());
    assert_eq!(note(&seeded), note_text(4, 6));
    assert!(note(&seeded).ends_with(NOTE_BODY));
    assert_eq!(state_of(&tab, cx, "parse"), Some(Resolution::Ok));
    assert_eq!(state_of(&tab, cx, "save"), moved(8, 9));
}

#[gpui::test]
async fn c_u_b_rebinds_every_moved_box_in_one_write(cx: &mut TestAppContext) {
    init(cx);
    // The canvas write takes the process-wide write lock, which a test running beside this one in
    // the same process may hold.
    cx.executor().allow_parking();
    let seeded = seed();
    let (tab, cx) = open_tab(cx, &seeded);
    let writes = Arc::new(AtomicUsize::new(0));
    tab.store.update(cx, |store, _| {
        let writes = writes.clone();
        store.set_before_compare(Some(Arc::new(move |_| {
            writes.fetch_add(1, Ordering::SeqCst);
            Ok(())
        })))
    });
    save_file(&tab, &seeded, "src/lib.rs", LIB_SHIFTED, cx);
    wait(cx, DEBOUNCE_MS);
    tab.view
        .update(cx, |view, cx| view.rebind_all_moved(cx))
        .await;
    cx.run_until_parked();

    assert_eq!(writes.load(Ordering::SeqCst), 1);
    let diagram = on_disk(&seeded);
    let parse_now = code_of(&diagram, "parse");
    let save_now = code_of(&diagram, "save");
    assert_eq!((parse_now.start_line, parse_now.end_line), (4, 6));
    assert_eq!((save_now.start_line, save_now.end_line), (8, 9));
    assert_eq!(code_of(&diagram, "other"), other_code());
    assert_eq!(note(&seeded), note_text(4, 6));
    assert_eq!(state_of(&tab, cx, "parse"), Some(Resolution::Ok));
    assert_eq!(state_of(&tab, cx, "save"), Some(Resolution::Ok));
    assert_eq!(marker(&tab, cx, "save"), None);
}

#[gpui::test]
async fn rebinding_to_an_editor_selection_takes_its_lines(cx: &mut TestAppContext) {
    init(cx);
    // The canvas write takes the process-wide write lock, which a test running beside this one in
    // the same process may hold.
    cx.executor().allow_parking();
    let seeded = seed();
    let (tab, cx) = open_tab(cx, &seeded);
    tab.view.update(cx, |view, cx| {
        view.select_box(Some("other".to_string()), false, cx)
    });
    tab.view
        .update(cx, |view, cx| {
            view.rebind_selected_to("src/lib.rs".to_string(), 6, 7, cx)
        })
        .await;
    cx.run_until_parked();
    let other_now = code_of(&on_disk(&seeded), "other");
    assert_eq!(
        (
            other_now.path.as_str(),
            other_now.start_line,
            other_now.end_line
        ),
        ("src/lib.rs", 6, 7)
    );
    assert_eq!(other_now.snippet, save_code().snippet);
    assert_eq!(state_of(&tab, cx, "other"), Some(Resolution::Ok));
}

#[gpui::test]
async fn a_note_header_left_behind_by_a_rebind_is_put_right_on_open(cx: &mut TestAppContext) {
    init(cx);
    let seeded = seed();
    // The canvas was rebound to 4-6 and the process stopped before the note's header was.
    let mut diagram = flow();
    diagram.nodes[0] = bound(
        "parse",
        rebound(Some(&parse_code()), "src/lib.rs", 4, 6, LIB_SHIFTED).unwrap(),
    );
    write(&canvas_path(&seeded.task, "flow"), render(&diagram));
    write(&seeded.code.join("src/lib.rs"), LIB_SHIFTED);
    let (tab, cx) = open_tab(cx, &seeded);
    assert_eq!(note(&seeded), note_text(4, 6));
    assert_eq!(state_of(&tab, cx, "parse"), Some(Resolution::Ok));
}

#[gpui::test]
async fn a_file_changed_after_the_pass_makes_the_rebind_refuse(cx: &mut TestAppContext) {
    init(cx);
    cx.executor().allow_parking();
    let seeded = seed();
    let (tab, cx) = open_tab(cx, &seeded);
    save_file(&tab, &seeded, "src/lib.rs", LIB_SHIFTED, cx);
    wait(cx, DEBOUNCE_MS);
    assert_eq!(state_of(&tab, cx, "parse"), moved(4, 6));
    // The file changes again, with no event: the last pass still proposes lines 4-6.
    let shifted_more = format!("// zero\n{LIB_SHIFTED}");
    write(&seeded.code.join("src/lib.rs"), shifted_more);
    tab.view.update(cx, |view, cx| {
        view.select_box(Some("parse".to_string()), false, cx)
    });
    tab.view
        .update(cx, |view, cx| view.rebind_selected(cx))
        .await;
    cx.run_until_parked();
    let error = tab
        .view
        .read_with(cx, |view, _| view.error().map(str::to_string));
    assert!(error.unwrap().contains("moved again, try again"));
    assert_eq!(
        std::fs::read_to_string(canvas_path(&seeded.task, "flow")).unwrap(),
        render(&flow())
    );
    assert_eq!(note(&seeded), note_text(2, 4));
}

#[gpui::test]
async fn a_rebind_while_another_runs_says_so(cx: &mut TestAppContext) {
    init(cx);
    cx.executor().allow_parking();
    let seeded = seed();
    let (tab, cx) = open_tab(cx, &seeded);
    tab.view.update(cx, |view, cx| {
        view.select_box(Some("other".to_string()), false, cx)
    });
    let first = tab.view.update(cx, |view, cx| {
        view.rebind_selected_to("src/lib.rs".to_string(), 6, 7, cx)
    });
    let second = tab.view.update(cx, |view, cx| {
        view.rebind_selected_to("src/lib.rs".to_string(), 1, 2, cx)
    });
    second.await;
    let error = tab
        .view
        .read_with(cx, |view, _| view.error().map(str::to_string));
    assert!(error.unwrap().contains("already running"));
    first.await;
    cx.run_until_parked();
    assert_eq!(code_of(&on_disk(&seeded), "other").start_line, 6);
}

// The code editor's selection, through the workspace action.

fn init_workspace(cx: &mut TestAppContext) {
    init(cx);
    cx.update(|cx| {
        language::language_settings::AllLanguageSettings::register(cx);
        editor::init(cx);
        project::project_settings::ProjectSettings::register(cx);
        project::WorktreeSettings::register(cx);
        workspace::WorkspaceSettings::register(cx);
    });
}

/// A workspace with the diagram tab on `flow` and the editor on `src/lib.rs` in front.
async fn open_with_editor<'a>(
    cx: &'a mut TestAppContext,
    seeded: &Seeded,
) -> (
    Tab,
    Entity<Workspace>,
    Entity<Editor>,
    &'a mut VisualTestContext,
) {
    init_workspace(cx);
    let fs = FakeFs::new(cx.executor());
    fs.insert_tree(
        &seeded.code,
        serde_json::json!({ "src": { "lib.rs": LIB } }),
    )
    .await;
    let store = cx.update(|cx| DiagramStore::install(fs.clone(), cx));
    store.update(cx, |store, _| store.set_state_dir(seeded.state.clone()));
    let project = project::Project::test(fs.clone(), [seeded.code.as_path()], cx).await;
    let window = cx.add_window(|window, cx| Workspace::test_new(project, window, cx));
    let workspace = window.root(cx).unwrap();
    let cx = VisualTestContext::from_window(*window, cx).into_mut();
    let view = cx.new({
        let (store, task, code) = (store.clone(), seeded.task.clone(), seeded.code.clone());
        move |cx| {
            let mut view = DiagramView::new(
                ViewRow::new("l1", "flow"),
                task,
                store,
                gpui::WeakEntity::new_invalid(),
                cx,
            );
            view.set_code_root(Some(code));
            view
        }
    });
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.add_item_to_active_pane(Box::new(view.clone()), None, true, window, cx)
    });
    cx.run_until_parked();
    let opened = workspace.update_in(cx, |workspace, window, cx| {
        workspace.open_abs_path(
            seeded.code.join("src/lib.rs"),
            workspace::OpenOptions::default(),
            window,
            cx,
        )
    });
    let editor = opened.await.unwrap().downcast::<Editor>().unwrap();
    cx.run_until_parked();
    (Tab { view, store, fs }, workspace, editor, cx)
}

fn select(editor: &Entity<Editor>, from: (u32, u32), to: (u32, u32), cx: &mut VisualTestContext) {
    editor.update_in(cx, |editor, window, cx| {
        editor.change_selections(
            editor::SelectionEffects::default(),
            window,
            cx,
            |selections| {
                selections
                    .select_ranges([text::Point::new(from.0, from.1)..text::Point::new(to.0, to.1)])
            },
        );
    });
}

async fn rebind_other_to_selection(
    from: (u32, u32),
    to: (u32, u32),
    cx: &mut TestAppContext,
) -> CodeBinding {
    let seeded = seed();
    let (tab, workspace, editor, cx) = open_with_editor(cx, &seeded).await;
    cx.executor().allow_parking();
    tab.view.update(cx, |view, cx| {
        view.select_box(Some("other".to_string()), false, cx)
    });
    select(&editor, from, to, cx);
    workspace.update_in(cx, |workspace, window, cx| {
        assert!(workspace.active_item_as::<Editor>(cx).is_some());
        rebind(workspace, false, window, cx)
    });
    cx.run_until_parked();
    assert_eq!(
        tab.view
            .read_with(cx, |view, _| view.error().map(str::to_string)),
        None
    );
    code_of(&on_disk(&seeded), "other")
}

#[gpui::test]
async fn b_in_an_editor_binds_the_selected_lines_of_the_file_under_the_root(
    cx: &mut TestAppContext,
) {
    let other = rebind_other_to_selection((5, 0), (6, 1), cx).await;
    assert_eq!(
        (other.path.as_str(), other.start_line, other.end_line),
        ("src/lib.rs", 6, 7)
    );
    assert_eq!(other.snippet, save_code().snippet);
}

#[gpui::test]
async fn a_selection_ending_at_column_zero_leaves_that_line_out(cx: &mut TestAppContext) {
    let other = rebind_other_to_selection((1, 0), (4, 0), cx).await;
    assert_eq!(
        (other.path.as_str(), other.start_line, other.end_line),
        ("src/lib.rs", 2, 4)
    );
    assert_eq!(other.snippet, parse_code().snippet);
}
