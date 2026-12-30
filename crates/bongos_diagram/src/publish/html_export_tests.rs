//! The HTML export: the page of a snapshot as text, permalinks and the summary as text, then the
//! whole export on a workspace driven by the test executor, with real files in a temporary
//! directory, a fake repository probe and no process started.

use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

use bongos_diagram_model::{
    CodeBinding, Diagram, Direction, Edge, Node, NodeMeta, NodeRole, NodeType, render,
};
use bongos_diagram_share::snapshot::{ShareBinding, ShareBox, SharedSnapshot};
use bongos_diagram_share::summary::SummaryMode;
use bongos_work::{WorkDirs, WorkSettings, WorkStore};
use bongos_work_model::commands::Context as WorkContext;
use bongos_work_model::{PersonAtKeyboard, layout};
use editor::Editor;
use fs::RealFs;
use futures::FutureExt as _;
use futures::future::BoxFuture;
use gpui::{
    AppContext as _, BorrowAppContext as _, Entity, Focusable as _, TestAppContext,
    VisualTestContext,
};
use project::Project;
use settings::{Settings as _, SettingsStore};
use tempfile::TempDir;
use workspace::{AppState, MinibufferRouting, MultiWorkspace, Workspace};

use super::{
    BuiltHtml, NO_PERMALINKS, RepoProbe, RepoState, build_html, confirm_choices, export_html,
    summary_text, summary_title, with_permalinks,
};
use crate::DiagramSettings;
use crate::freeform::export::{ExportFormat, format_choices};
use crate::store::artifacts::describe_with;
use crate::store::disk::canvas_path;
use crate::store::{ActiveDiagram, DiagramStore};
use crate::view::{DiagramView, ViewRow};

const SHARED: &str = "SENTINEL-SHARED-50aa";
const HIDDEN: &str = "SENTINEL-HIDDEN-71cd";
const STICKY: &str = "SENTINEL-STICKY-0e4b";
const NAME: &str = "SENTINEL-NAME-9f21";
/// The label of an arrow: it is on the canvas, so it is on the page and in the summary.
const EDGE: &str = "SENTINEL-EDGE-3c8d";
const PRIVATE: [&str; 3] = [HIDDEN, STICKY, NAME];
const NS: &str = "http://www.w3.org/2000/svg";
const COMMIT: &str = "0123456789abcdef0123456789abcdef01234567";
const LINK: &str =
    "https://github.com/o/r/blob/0123456789abcdef0123456789abcdef01234567/src/parse.rs#L10-L40";

#[test]
fn html_is_offered_only_while_publishing_is_on() {
    let labels = |publish| -> Vec<String> {
        format_choices(publish)
            .into_iter()
            .map(|(label, _)| label)
            .collect()
    };
    assert_eq!(labels(false), ["SVG", "PNG"]);
    assert_eq!(labels(true), ["SVG", "PNG", "HTML"]);
    assert_eq!(format_choices(true)[2].1, ExportFormat::Html);
    assert_eq!(ExportFormat::Html.extension(), "html");
}

#[test]
fn the_confirmation_lists_cancel_first() {
    assert_eq!(confirm_choices(&SummaryMode::Export), ["Cancel", "Export"]);
    assert_eq!(
        confirm_choices(&SummaryMode::Publish { update: None }),
        ["Cancel", "Publish"]
    );
    assert_eq!(summary_title("flow"), "publish summary: flow");
}

fn bound_snapshot(path: &str) -> SharedSnapshot {
    SharedSnapshot {
        title: "Flow".into(),
        boxes: vec![
            ShareBox {
                id: "a".into(),
                label: "Parse".into(),
                binding: Some(ShareBinding {
                    path: path.into(),
                    start_line: 10,
                    end_line: 40,
                    url: None,
                }),
                ..ShareBox::default()
            },
            ShareBox {
                id: "b".into(),
                label: "Check".into(),
                ..ShareBox::default()
            },
        ],
        ..SharedSnapshot::default()
    }
}

fn repo(remote: &str) -> RepoState {
    RepoState {
        remote: remote.into(),
        commit: COMMIT.into(),
    }
}

fn url_of(snapshot: &SharedSnapshot) -> Option<String> {
    snapshot.boxes[0].binding.as_ref()?.url.clone()
}

#[test]
fn permalinks_need_a_github_remote_and_a_path_in_the_repository() {
    let root = Path::new("/work/repo");
    let github = with_permalinks(
        bound_snapshot("src/parse.rs"),
        root,
        &repo("git@github.com:o/r.git"),
    );
    assert_eq!(url_of(&github).as_deref(), Some(LINK));
    let absolute = with_permalinks(
        bound_snapshot("/work/repo/src/parse.rs"),
        root,
        &repo("https://github.com/o/r"),
    );
    assert_eq!(url_of(&absolute).as_deref(), Some(LINK));
    let outside = with_permalinks(
        bound_snapshot("/elsewhere/parse.rs"),
        root,
        &repo("https://github.com/o/r"),
    );
    assert_eq!(url_of(&outside), None);
    let gitlab = with_permalinks(
        bound_snapshot("src/parse.rs"),
        root,
        &repo("git@gitlab.com:o/r.git"),
    );
    assert_eq!(url_of(&gitlab), None);
}

#[test]
fn the_summary_says_when_no_permalink_was_made() {
    let plain = bound_snapshot("src/parse.rs");
    let asked = summary_text(&plain, &SummaryMode::Export, true);
    assert!(asked.lines().any(|line| line == NO_PERMALINKS), "{asked}");
    let not_asked = summary_text(&plain, &SummaryMode::Export, false);
    assert!(!not_asked.contains(NO_PERMALINKS));
    let linked = with_permalinks(plain, Path::new("/r"), &repo("https://github.com/o/r"));
    let text = summary_text(&linked, &SummaryMode::Export, true);
    assert!(!text.contains(NO_PERMALINKS));
    assert!(text.contains("Bindings link to GitHub at commit 0123456"));
}

/// The checks the share crate's own page tests make: nothing loaded from outside, the policy, the
/// only urls the namespace and the permalinks, and a payload that parses back.
fn assert_self_contained(html: &str, links: &[&str]) -> SharedSnapshot {
    assert!(html.starts_with("<!DOCTYPE html>"));
    assert!(html.contains("<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'\">"));
    assert!(!html.contains("src="));
    assert!(!html.contains("@import"));
    assert!(!html.contains("<link"));
    assert!(!html.contains("<image"));
    for (at, _) in html.match_indices("url(") {
        assert!(html[at..].starts_with("url(#"), "an outside url at {at}");
    }
    let without_policy = html.replace("http-equiv", "");
    let allowed: usize = without_policy.matches(NS).count()
        + links
            .iter()
            .map(|link| without_policy.matches(link).count())
            .sum::<usize>();
    assert_eq!(without_policy.matches("http").count(), allowed);
    assert!(html.contains("@media (prefers-color-scheme: dark)"));
    assert!(
        html.contains("var(--bd-"),
        "the svg paints with the schemes"
    );
    let open = "<script type=\"application/json\" id=\"bongos-data\">";
    let start = html.find(open).expect("the payload") + open.len();
    let end = start + html[start..].find("</script>").unwrap();
    serde_json::from_str(&html[start..end]).expect("the payload parses")
}

fn leaked(text: &str) -> Vec<&'static str> {
    PRIVATE
        .into_iter()
        .filter(|sentinel| text.contains(sentinel))
        .collect()
}

// The export on a workspace.

fn text_box(id: &str, x: i64, text: &str) -> Node {
    let mut node = Node::new(id, NodeType::Text, x, 0, 160, 60);
    node.text = Some(text.to_string());
    node
}

fn file_box(id: &str, x: i64, file: &str, role: Option<NodeRole>) -> Node {
    let mut node = Node::new(id, NodeType::File, x, 200, 200, 120);
    node.file = Some(file.to_string());
    node.bongos = role.map(|role| NodeMeta {
        role: Some(role),
        ..NodeMeta::default()
    });
    node
}

/// A sketch with a bound box `a` (a shared note), a box `b` (a human-only note), a human-only
/// sticky and a file box on a human-only note whose name is a sentinel.
fn sketch() -> Diagram {
    let mut diagram = Diagram::new_freeform("Flow", Direction::Right);
    let mut parse = text_box("a", 0, "# Parse\nreads the input");
    parse.bongos = Some(NodeMeta {
        code: Some(CodeBinding {
            path: "src/parse.rs".into(),
            start_line: 10,
            end_line: 40,
            symbol: None,
            snippet: None,
            state: None,
            proposal: None,
            extra: Default::default(),
        }),
        ..NodeMeta::default()
    });
    let mut arrow = Edge::new("e1", "a", "b");
    arrow.label = Some(EDGE.to_string());
    diagram.edges = vec![arrow];
    diagram.nodes = vec![
        parse,
        text_box("b", 300, "# Check"),
        file_box(
            "sticky-1",
            0,
            "notes/flow/sticky-1.md",
            Some(NodeRole::Sticky),
        ),
        file_box("n1", 300, &format!("notes/flow/{NAME}.md"), None),
    ];
    diagram
}

fn write(path: &Path, text: &str) {
    std::fs::create_dir_all(path.parent().unwrap()).unwrap();
    std::fs::write(path, text).unwrap();
}

fn entry(path: &str, visibility: &str) -> String {
    format!(
        "\n[[artifact]]\npath = \"{path}\"\ndescription = \"\"\nvisibility = \"{visibility}\"\n"
    )
}

fn seed(root: &Path, canvas: &str) -> PathBuf {
    let toml = |id: &str, goal: &str| {
        format!(
            "schema = 1\nid = \"{id}\"\ngoal = \"{goal}\"\nkind = \"pr-ship\"\nstatus = \"open\"\n\
             created = 2020-01-01T10:00:00Z\n"
        )
    };
    let project = layout::project_dir(root, "invoicing");
    write(
        &layout::project_file(&project),
        "schema = 1\ntitle = \"Invoicing\"\nrepositories = [\"invoicing\"]\n",
    );
    write(&layout::task_file(&project), &toml("g1", "Invoicing"));
    let task = layout::child_dir(&project, "backfill");
    write(&layout::task_file(&task), &toml("l1", "Backfill"));
    write(&canvas_path(&task, "flow"), &render(&sketch()));
    write(
        &task.join("notes/flow/a.md"),
        &format!("# Parse\n\n## Why\n{SHARED}\n"),
    );
    write(
        &task.join("notes/flow/b.md"),
        &format!("# Check\n\n## Why\n{HIDDEN}\n"),
    );
    write(&task.join("notes/flow/sticky-1.md"), &format!("{STICKY}\n"));
    write(
        &task.join(format!("notes/flow/{NAME}.md")),
        &format!("{HIDDEN}\n"),
    );
    let manifest = [
        entry("diagrams/flow.canvas", canvas),
        entry("notes/flow/a.md", "shared"),
        entry("notes/flow/b.md", "human-only"),
        entry("notes/flow/sticky-1.md", "human-only"),
        entry(&format!("notes/flow/{NAME}.md"), "human-only"),
    ]
    .concat();
    write(
        &task.join("artifacts.toml"),
        &format!("schema = 1\n{manifest}"),
    );
    task
}

/// A probe that answers `state` without starting anything.
struct FakeProbe(Option<RepoState>);

impl RepoProbe for FakeProbe {
    fn probe(&self, _repo: &Path) -> BoxFuture<'static, Option<RepoState>> {
        futures::future::ready(self.0.clone()).boxed()
    }
}

fn probe(remote: Option<&str>) -> Arc<dyn RepoProbe> {
    Arc::new(FakeProbe(remote.map(repo)))
}

struct Open<'a> {
    workspace: Entity<Workspace>,
    view: Entity<DiagramView>,
    task: PathBuf,
    toasts: Rc<RefCell<Vec<String>>>,
    cx: &'a mut VisualTestContext,
}

fn set_diagram(publish: bool, permalinks: bool, cx: &mut VisualTestContext) {
    cx.update(|_, cx| {
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                let diagram = content.diagram.get_or_insert_default();
                diagram.publish = Some(publish);
                diagram.publish_permalinks = Some(permalinks);
            });
        });
    });
    cx.run_until_parked();
}

/// A window with the sketch `flow` of the task `l1` open and active, `diagram.publish` and
/// `diagram.publish_permalinks` on, and its code in `<temp>/repo`.
async fn open<'a>(cx: &'a mut TestAppContext, temp: &TempDir) -> Open<'a> {
    open_as(cx, temp, "shared").await
}

/// [`open`] with the canvas listed in the manifest as `canvas` (`shared` or `human-only`).
async fn open_as<'a>(cx: &'a mut TestAppContext, temp: &TempDir, canvas: &str) -> Open<'a> {
    let app_state = cx.update(|cx| {
        let app_state = AppState::test(cx);
        theme_settings::init(theme::LoadThemes::JustBase, cx);
        DiagramSettings::register(cx);
        WorkSettings::register(cx);
        editor::init(cx);
        cx.update_global::<SettingsStore, _>(|store, cx| {
            store.update_user_settings(cx, |content| {
                let diagram = content.diagram.get_or_insert_default();
                diagram.enabled = Some(true);
                diagram.freeform = Some(true);
                content.work.get_or_insert_default().enabled = Some(true);
                // The picks and the prompt stay modals, which Escape closes.
                content.minibuffer.get_or_insert_default().enabled_for = Some(Vec::new());
                content.project_repository.get_or_insert_default().enabled = Some(false);
            });
        });
        app_state
    });
    let root = std::fs::canonicalize(temp.path()).unwrap().join("work");
    let task = seed(&root, canvas);
    // The work store reads and writes on real threads; awaiting its writes parks until they land.
    cx.executor().allow_parking();
    let fs = Arc::new(RealFs::new(None, cx.executor()));
    let work = cx.new(|cx| WorkStore::new(fs, WorkDirs::for_test(root), cx));
    // Describing the diagram waits for the first load of the work store.
    cx.update(|cx| {
        describe_with(
            &work,
            WorkContext::at_keyboard(PersonAtKeyboard::for_test()),
            "l1",
            "flow",
            4,
            cx,
        )
    })
    .await
    .unwrap();
    let store = cx.update(|cx| {
        let store = DiagramStore::install(app_state.fs.clone(), cx);
        store.update(cx, |store, _| {
            store.set_state_dir(temp.path().join("state"))
        });
        store
    });
    let project = Project::test(app_state.fs.clone(), [], cx).await;
    let window = cx.add_window(|window, cx| MultiWorkspace::test_new(project.clone(), window, cx));
    let workspace = window
        .read_with(cx, |multi_workspace, _| multi_workspace.workspace().clone())
        .unwrap();
    let cx = VisualTestContext::from_window(window.into(), cx).into_mut();
    workspace.update_in(cx, |workspace, window, cx| {
        window.focus(&workspace.focus_handle(cx), cx);
    });
    cx.run_until_parked();
    let view = cx.update(|_, cx| {
        DiagramView::from_row(
            &ViewRow::new("l1", "flow"),
            Some(task.clone()),
            store.clone(),
            project.downgrade(),
            cx,
        )
        .unwrap()
    });
    let code = temp.path().join("repo");
    view.update(cx, |view, _| {
        view.set_work_store(Some(work));
        view.set_code_root(Some(code));
    });
    workspace.update_in(cx, |workspace, window, cx| {
        workspace.add_item_to_active_pane(Box::new(view.clone()), None, true, window, cx)
    });
    store.update(cx, |store, _| {
        store.set_active(Some(ActiveDiagram {
            task_id: "l1".to_string(),
            task_dir: task.clone(),
            slug: "flow".to_string(),
        }))
    });
    cx.run_until_parked();
    let toasts = Rc::new(RefCell::new(Vec::<String>::new()));
    cx.update(|_, cx| {
        let toasts = toasts.clone();
        cx.default_global::<MinibufferRouting>()
            .set_toast_hook(Some(Rc::new(move |toast, _, _| {
                toasts.borrow_mut().push(toast.message().to_string());
                false
            })));
    });
    set_diagram(true, true, cx);
    Open {
        workspace,
        view,
        task,
        toasts,
        cx,
    }
}

fn modal_open(open: &mut Open<'_>) -> bool {
    open.workspace.update_in(open.cx, |workspace, window, cx| {
        workspace.has_active_modal(window, cx)
    })
}

/// Presses the key bound to the action `name` (`menu::Cancel` is Escape, `menu::Confirm` is RET).
fn press(name: &str, cx: &mut VisualTestContext) {
    cx.update(|window, cx| {
        let action = cx.build_action(name, None).unwrap();
        window.dispatch_action(action, cx);
    });
    cx.run_until_parked();
}

/// The title, text and read-only state of the active tab when it is an editor.
fn summary_tab(open: &mut Open<'_>) -> Option<(String, String, bool)> {
    open.workspace.read_with(open.cx, |workspace, cx| {
        let editor = workspace.active_item_as::<Editor>(cx)?;
        let editor = editor.read(cx);
        Some((
            editor.buffer().read(cx).title(cx).to_string(),
            editor.text(cx),
            editor.read_only(cx),
        ))
    })
}

fn start(open: &mut Open<'_>, remote: Option<&str>) {
    let view = open.view.clone();
    open.workspace.update_in(open.cx, |workspace, window, cx| {
        export_html(workspace, view, probe(remote), window, cx)
    });
    open.cx.run_until_parked();
}

/// Runs the export through the summary's Export row and the path prompt's default.
fn export_through(open: &mut Open<'_>, remote: Option<&str>) {
    start(open, remote);
    assert!(modal_open(open), "the confirmation is open");
    press("menu::SelectNext", open.cx);
    press("menu::Confirm", open.cx);
    assert!(modal_open(open), "the path prompt is open");
    press("menu::Confirm", open.cx);
}

fn html_path(task: &Path) -> PathBuf {
    task.join("exports").join("flow.html")
}

#[gpui::test]
async fn export_shows_the_summary_then_writes_a_self_contained_page(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let mut open = open(cx, &temp).await;
    assert!(
        !open.task.join("exports").exists(),
        "first use: no exports/"
    );

    start(&mut open, Some("git@github.com:o/r.git"));
    let (title, text, read_only) = summary_tab(&mut open).expect("the summary tab");
    assert_eq!(title, "publish summary: flow");
    assert!(read_only);
    assert!(text.contains("Diagram: Flow"), "{text}");
    assert!(text.contains(SHARED), "{text}");
    assert!(text.contains(LINK), "{text}");
    assert!(leaked(&text).is_empty(), "{text}");
    assert!(text.contains(EDGE), "{text}");
    assert!(modal_open(&mut open), "the confirmation is open");
    press("menu::SelectNext", open.cx);
    press("menu::Confirm", open.cx);
    assert!(modal_open(&mut open), "the path prompt is open");
    press("menu::Confirm", open.cx);

    let path = html_path(&open.task);
    let html = std::fs::read_to_string(&path).expect("exports/flow.html is written");
    let payload = assert_self_contained(&html, &[LINK]);
    assert_eq!(payload.boxes.len(), 4);
    assert!(html.contains(SHARED));
    let open_tag = "<script type=\"application/json\" id=\"bongos-data\">";
    let data_at = html.find(open_tag).unwrap();
    let data_end = data_at + html[data_at..].find("</script>").unwrap();
    let drawn = format!("{}{}", &html[..data_at], &html[data_end..]);
    assert!(
        drawn.contains(EDGE),
        "the arrow's label is drawn on the page"
    );
    assert!(leaked(&html).is_empty(), "{:?}", leaked(&html));
    assert!(
        open.toasts
            .borrow()
            .iter()
            .any(|toast| toast.starts_with("Exported to")),
        "{:?}",
        open.toasts.borrow()
    );
    let names: Vec<_> = std::fs::read_dir(open.task.join("exports"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(names, vec![std::ffi::OsString::from("flow.html")]);

    // A second export to the same path asks before replacing it; Cancel keeps the first file.
    std::fs::write(&path, "first").unwrap();
    export_through(&mut open, Some("git@github.com:o/r.git"));
    assert!(modal_open(&mut open), "the replace pick is open");
    press("menu::Confirm", open.cx);
    assert!(!modal_open(&mut open));
    assert_eq!(std::fs::read_to_string(&path).unwrap(), "first");
    // Replace writes it.
    export_through(&mut open, Some("git@github.com:o/r.git"));
    press("menu::SelectNext", open.cx);
    press("menu::Confirm", open.cx);
    assert_eq!(std::fs::read_to_string(&path).unwrap(), html);
}

#[gpui::test]
async fn a_human_only_diagram_exports_no_notes_and_a_human_only_entry(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let mut open = open_as(cx, &temp, "human-only").await;
    export_through(&mut open, None);

    let html = std::fs::read_to_string(html_path(&open.task)).expect("exports/flow.html");
    assert_self_contained(&html, &[]);
    assert!(!html.contains(SHARED), "no note of a human-only diagram");
    assert!(leaked(&html).is_empty(), "{:?}", leaked(&html));
    let manifest = std::fs::read_to_string(open.task.join("artifacts.toml")).unwrap();
    assert!(
        manifest.contains(&entry("exports/flow.html", "human-only")[1..]),
        "{manifest}"
    );
}

#[gpui::test]
async fn cancel_or_escape_at_the_confirmation_writes_nothing(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let mut open = open(cx, &temp).await;

    start(&mut open, None);
    assert!(modal_open(&mut open));
    // Cancel is the first row.
    press("menu::Confirm", open.cx);
    assert!(!modal_open(&mut open));

    start(&mut open, None);
    assert!(modal_open(&mut open));
    press("menu::Cancel", open.cx);
    assert!(!modal_open(&mut open));

    // Every run asks again.
    start(&mut open, None);
    assert!(modal_open(&mut open), "the confirmation is asked again");
    press("menu::Cancel", open.cx);

    assert!(!open.task.join("exports").exists());
    assert!(
        open.toasts.borrow().is_empty(),
        "{:?}",
        open.toasts.borrow()
    );
}

#[gpui::test]
async fn permalinks_come_only_with_the_setting_and_a_github_remote(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let mut open = open(cx, &temp).await;
    let build = |open: &mut Open<'_>, remote: Option<&str>| {
        let view = open.view.clone();
        let probe = probe(remote);
        open.cx.update(|_, cx| build_html(&view, probe, cx))
    };
    let url = |built: &BuiltHtml| {
        built
            .snapshot
            .boxes
            .iter()
            .find(|share_box| share_box.id == "a")
            .and_then(|share_box| share_box.binding.as_ref()?.url.clone())
    };

    let linked = build(&mut open, Some("https://github.com/o/r.git"))
        .await
        .unwrap();
    assert_eq!(url(&linked).as_deref(), Some(LINK));
    assert!(linked.html.contains(LINK));
    assert_self_contained(&linked.html, &[LINK]);

    let gitlab = build(&mut open, Some("git@gitlab.com:o/r.git"))
        .await
        .unwrap();
    assert_eq!(url(&gitlab), None);
    assert!(gitlab.summary(&SummaryMode::Export).contains(NO_PERMALINKS));
    assert_self_contained(&gitlab.html, &[]);

    // The probe failed (no repository, a git error): no link, and the summary says so.
    let failed = build(&mut open, None).await.unwrap();
    assert_eq!(url(&failed), None);
    assert!(
        failed
            .summary(&SummaryMode::Export)
            .lines()
            .any(|line| line == NO_PERMALINKS)
    );

    set_diagram(true, false, open.cx);
    let off = build(&mut open, Some("https://github.com/o/r.git"))
        .await
        .unwrap();
    assert_eq!(url(&off), None);
    assert!(!off.html.contains("github.com"));
    assert!(!off.summary(&SummaryMode::Export).contains(NO_PERMALINKS));
}

#[gpui::test]
async fn a_failed_write_toasts_and_leaves_no_file(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let mut open = open(cx, &temp).await;
    // `exports` is a file, so the folder cannot be made.
    std::fs::write(open.task.join("exports"), "not a folder").unwrap();
    export_through(&mut open, None);
    assert!(
        open.toasts
            .borrow()
            .iter()
            .any(|toast| toast.starts_with("Could not export")),
        "{:?}",
        open.toasts.borrow()
    );
    assert!(open.task.join("exports").is_file());
    assert!(!html_path(&open.task).exists());
}

#[gpui::test]
async fn diagram_export_offers_html_only_while_publishing_is_on(cx: &mut TestAppContext) {
    let temp = TempDir::new().unwrap();
    let mut open = open(cx, &temp).await;
    // Picks the third row, or the last when there are only two.
    let export = |open: &mut Open<'_>| {
        open.workspace.update_in(open.cx, |workspace, window, cx| {
            crate::freeform::export::export(workspace, window, cx)
        });
        open.cx.run_until_parked();
        press("menu::SelectNext", open.cx);
        press("menu::SelectNext", open.cx);
        press("menu::Confirm", open.cx);
    };
    // No process is started: the export's own probe is a fake.
    open.cx
        .update(|_, cx| super::set_repo_probe(probe(Some("https://github.com/o/r")), cx));

    set_diagram(false, true, open.cx);
    export(&mut open);
    assert!(summary_tab(&mut open).is_none(), "no third row");
    assert!(modal_open(&mut open), "the path prompt");
    press("menu::Cancel", open.cx);

    set_diagram(true, true, open.cx);
    export(&mut open);
    let (title, text, _) = summary_tab(&mut open).expect("HTML is the third row");
    assert_eq!(title, "publish summary: flow");
    assert!(text.contains(LINK), "{text}");
    press("menu::Cancel", open.cx);
    assert!(!open.task.join("exports").exists());
}

const HOSTILE_PROBE_TEST: &str = "publish::html_export::tests::git_probe_reads_the_named_repository_despite_hostile_git_variables";

#[test]
fn git_probe_reads_the_named_repository_despite_hostile_git_variables() {
    if bongos_git::testing::in_hostile_child() {
        // The child: the hostile variables name the decoy, and the probe still reads the
        // repository it was given.
        let work = PathBuf::from(
            std::env::var_os(bongos_git::testing::WORK_VARIABLE).expect("work directory"),
        );
        let state = futures::executor::block_on(super::GitProbe.probe(&work)).expect("a state");
        assert_eq!(state.remote, "https://github.com/acme/work.git");
        let head = std::fs::read_to_string(work.join(".git/refs/heads/main")).expect("main ref");
        assert_eq!(
            state.commit,
            head.trim(),
            "the probe read another repository's commit"
        );
        return;
    }
    let decoy = bongos_test_support::git::TempRepo::new();
    decoy.write("decoy.txt", "decoy\n");
    decoy.commit_all("decoy commit");
    decoy.git(&[
        "remote",
        "add",
        "origin",
        "https://github.com/acme/decoy.git",
    ]);
    let work = bongos_test_support::git::TempRepo::new();
    work.write("work.txt", "work\n");
    work.commit_all("work commit");
    work.git(&[
        "remote",
        "add",
        "origin",
        "https://github.com/acme/work.git",
    ]);
    let output = bongos_git::testing::hostile_child(HOSTILE_PROBE_TEST, decoy.path(), work.path());
    assert!(
        bongos_git::testing::passed(&output),
        "the child run failed:\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
}
