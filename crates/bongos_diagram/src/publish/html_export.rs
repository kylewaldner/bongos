//! The self-contained HTML page of a diagram, which `diagram: export` writes (while
//! `diagram.publish` is on) and which publishing uploads.
//!
//! [`build_html`] draws the page from the shared snapshot only ([`snapshot::snapshot_of`]): box
//! titles are the snapshot's labels, the notes badges count the snapshot's notes
//! ([`snapshot::decorations_for`]), and a sticky's card text, which is the canvas's and never the
//! snapshot's, is not drawn. The SVG writes its colors as variables of the two schemes the page
//! carries. When `diagram.publish_permalinks` is on and the diagram's code repository has a GitHub
//! `origin`, each binding links to its lines at the repository's `HEAD`, read by a [`RepoProbe`] off
//! the main thread; a probe that fails gives no links.
//!
//! Before anything is written, [`confirm`] shows the pre-publish summary in a read-only tab and asks
//! Cancel (first) or go on, every time. [`export_html`] then asks for the path
//! (`<task dir>/exports/<slug>.html` first), asks before replacing a file, and writes it at once
//! through the export's atomic write.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bongos_diagram_share::html::{HtmlDocument, render};
use bongos_diagram_share::permalink;
use bongos_diagram_share::snapshot::{ColorScheme, SharedSnapshot};
use bongos_diagram_share::summary::{self, SummaryMode};
use futures::future::BoxFuture;
use gpui::{App, AppContext as _, Context, Entity, SharedString, Task, Window};
use settings::Settings as _;
use ui::IconName;
use workspace::Workspace;

use crate::DiagramSettings;
use crate::actions::show_toast;
use crate::freeform::export::{
    ColorMode, ExportFormat, ExportScope, NOTHING_TO_EXPORT, ask_target, asset_icon, schemes,
    svg_of_with, write_reported,
};
use crate::paint::{CanvasColors, CanvasScene, Decorations};
use crate::publish::snapshot::{self, Refusal};
use crate::view::DiagramView;

/// The line the summary ends with when permalinks were asked for and none could be made.
pub const NO_PERMALINKS: &str = "Permalinks: none";

/// Where a diagram's code is, for permalinks: the url of the repository's `origin` and the commit
/// of its `HEAD`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RepoState {
    pub remote: String,
    pub commit: String,
}

/// Reads the [`RepoState`] of a repository.
pub trait RepoProbe: Send + Sync + 'static {
    /// The state of the repository at `repo`; `None` when it cannot be read.
    fn probe(&self, repo: &Path) -> BoxFuture<'static, Option<RepoState>>;
}

/// The real probe: `git -C <repo> remote get-url origin` and `git -C <repo> rev-parse HEAD`.
pub struct GitProbe;

impl RepoProbe for GitProbe {
    fn probe(&self, repo: &Path) -> BoxFuture<'static, Option<RepoState>> {
        let repo = repo.to_path_buf();
        Box::pin(async move {
            let remote = git(&repo, &["remote", "get-url", "origin"]).await?;
            let commit = git(&repo, &["rev-parse", "HEAD"]).await?;
            Some(RepoState { remote, commit })
        })
    }
}

/// The trimmed output of `git -C <repo> <args>`; `None` when it fails or says nothing.
async fn git(repo: &Path, args: &[&str]) -> Option<String> {
    let output = bongos_git::GitCommand::new("git", &bongos_git::EnvPolicy::PLAIN)
        .current_dir(repo)
        .args(args)
        .output()
        .await
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8(output.stdout).ok()?.trim().to_string();
    (!text.is_empty()).then_some(text)
}

/// The probe set in place of [`GitProbe`] (by tests, which start no process).
struct ProbeOverride(Arc<dyn RepoProbe>);

impl gpui::Global for ProbeOverride {}

/// The probe `diagram: export` uses: [`GitProbe`] unless another is set.
pub fn repo_probe(cx: &App) -> Arc<dyn RepoProbe> {
    match cx.try_global::<ProbeOverride>() {
        Some(set) => set.0.clone(),
        None => Arc::new(GitProbe),
    }
}

/// Sets the probe `diagram: export` uses in place of [`GitProbe`].
#[cfg(test)]
pub(crate) fn set_repo_probe(probe: Arc<dyn RepoProbe>, cx: &mut App) {
    cx.set_global(ProbeOverride(probe));
}

/// `snapshot` with each binding linked to its lines on GitHub at `repo`'s commit. The binding paths
/// are relative to `root`, the repository's folder; an absolute one outside it gets no link, as
/// does every binding when `repo`'s remote is not on GitHub.
pub fn with_permalinks(
    mut snapshot: SharedSnapshot,
    root: &Path,
    repo: &RepoState,
) -> SharedSnapshot {
    for share_box in &mut snapshot.boxes {
        let Some(binding) = share_box.binding.as_mut() else {
            continue;
        };
        let path = Path::new(&binding.path);
        let relative = if path.is_absolute() {
            path.strip_prefix(root)
                .ok()
                .map(|path| path.to_string_lossy().into_owned())
        } else {
            Some(binding.path.clone())
        };
        binding.url = relative.and_then(|relative| {
            permalink::github(
                &repo.remote,
                &repo.commit,
                &relative,
                binding.start_line,
                binding.end_line,
            )
        });
    }
    snapshot
}

/// A built page and what it was built from.
#[derive(Clone, Debug, PartialEq)]
pub struct BuiltHtml {
    pub html: String,
    pub snapshot: SharedSnapshot,
    /// Whether permalinks were asked for (`diagram.publish_permalinks`).
    pub permalinks_asked: bool,
}

impl BuiltHtml {
    /// The pre-publish summary of the page ([`summary::render`]), saying [`NO_PERMALINKS`] when
    /// permalinks were asked for and no binding got one.
    pub fn summary(&self, mode: &SummaryMode) -> String {
        summary_text(&self.snapshot, mode, self.permalinks_asked)
    }
}

/// See [`BuiltHtml::summary`].
pub fn summary_text(
    snapshot: &SharedSnapshot,
    mode: &SummaryMode,
    permalinks_asked: bool,
) -> String {
    let mut text = summary::render(snapshot, mode);
    let linked = snapshot
        .boxes
        .iter()
        .any(|share_box| share_box.binding.as_ref().is_some_and(|b| b.url.is_some()));
    if permalinks_asked && !linked {
        text.push('\n');
        text.push_str(NO_PERMALINKS);
    }
    text
}

/// The page of `snapshot` drawn over `scene`, the scene of the tab: each box titled by its label in
/// the snapshot (a box the scene leaves untitled, such as a sticky, stays untitled; one the
/// snapshot does not hold has no title), with the decorations of `tab` kept only as far as
/// [`snapshot::decorations_for`] keeps them. The page's title is the snapshot's, else `slug`.
/// `None` when the scene holds nothing.
#[allow(clippy::too_many_arguments)]
pub fn page_of(
    scene: &CanvasScene,
    snapshot: SharedSnapshot,
    tab: &Decorations,
    slug: &str,
    colors: &CanvasColors,
    font_family: &str,
    icons: &dyn Fn(IconName) -> Option<String>,
    schemes: [ColorScheme; 2],
) -> Option<String> {
    let decorations = snapshot::decorations_for(&snapshot, tab);
    let labels: HashMap<&str, &str> = snapshot
        .boxes
        .iter()
        .map(|share_box| (share_box.id.as_str(), share_box.label.as_str()))
        .collect();
    let arrows: HashMap<&str, &str> = snapshot
        .arrows
        .iter()
        .map(|arrow| (arrow.id.as_str(), arrow.label.as_str()))
        .collect();
    let scene = scene.retitled(
        |scene_box| {
            if scene_box.title.is_empty() {
                return None;
            }
            labels
                .get(scene_box.id.as_ref())
                .map(|label| SharedString::from(label.to_string()))
        },
        |edge| {
            arrows
                .get(edge.id.as_ref())
                .map(|label| SharedString::from(label.to_string()))
        },
    );
    let svg = svg_of_with(
        &scene,
        &decorations,
        &ExportScope::Whole,
        colors,
        font_family,
        icons,
        ColorMode::Variables,
    )?;
    let title = if snapshot.title.trim().is_empty() {
        slug.to_string()
    } else {
        snapshot.title.clone()
    };
    Some(render(&HtmlDocument {
        title,
        svg: svg.svg,
        schemes,
        snapshot,
    }))
}

/// Builds the page of the diagram of the tab `view`, the whole diagram: its snapshot (read off the
/// main thread; a human-only diagram's snapshot holds no notes), permalinks when they are asked for
/// and `probe` reads a GitHub repository, then the page ([`page_of`]).
pub fn build_html(
    view: &Entity<DiagramView>,
    probe: Arc<dyn RepoProbe>,
    cx: &mut App,
) -> Task<Result<BuiltHtml, String>> {
    let (slug, task_id, work, diagram, root) = view.read_with(cx, |view, cx| {
        (
            view.row().slug,
            view.row().task_id,
            view.work_store(cx),
            view.shown().cloned(),
            view.code_root(cx),
        )
    });
    let Some(diagram) = diagram else {
        return Task::ready(Err(NOTHING_TO_EXPORT.to_string()));
    };
    let task = work
        .and_then(|work| work.read(cx).snapshot())
        .and_then(|tree| tree.task_by_id(&task_id).cloned());
    let Some(task) = task else {
        return Task::ready(Err(format!("the task {task_id} is not loaded")));
    };
    let permalinks_asked = DiagramSettings::get_global(cx).publish_permalinks;
    let view = view.clone();
    cx.spawn(async move |cx| {
        let built = {
            let slug = slug.clone();
            cx.background_spawn(async move {
                match snapshot::snapshot_of(&task, &slug, &diagram) {
                    Ok(snapshot) => snapshot,
                    Err(Refusal::HumanOnly(snapshot)) => *snapshot,
                }
            })
        };
        let mut snapshot = built.await;
        if permalinks_asked && let Some(root) = root {
            let probed = probe.probe(&root);
            if let Some(repo) = cx.background_spawn(probed).await {
                snapshot = with_permalinks(snapshot, &root, &repo);
            }
        }
        cx.update(|cx| {
            let app: &App = cx;
            let colors = CanvasColors::from_theme(app);
            let font_family = theme::theme_settings(app)
                .buffer_font(app)
                .family
                .to_string();
            let icons = |icon: IconName| asset_icon(app, icon);
            let view = view.read(app);
            page_of(
                view.scene(),
                snapshot.clone(),
                view.decorations(),
                &slug,
                &colors,
                &font_family,
                &icons,
                schemes(app),
            )
            .map(|html| BuiltHtml {
                html,
                snapshot,
                permalinks_asked,
            })
            .ok_or_else(|| NOTHING_TO_EXPORT.to_string())
        })
    })
}

/// The title of the summary tab of the diagram `slug`.
pub fn summary_title(slug: &str) -> String {
    format!("publish summary: {slug}")
}

/// The rows of the confirmation pick for `mode`: Cancel first, then the action.
pub fn confirm_choices(mode: &SummaryMode) -> Vec<String> {
    let action = match mode {
        SummaryMode::Export => "Export",
        SummaryMode::Publish { .. } => "Publish",
    };
    vec!["Cancel".to_string(), action.to_string()]
}

/// Shows `summary` (see [`BuiltHtml::summary`]) in a read-only tab titled
/// `publish summary: <slug>`, then asks Cancel or go on (Cancel first). Every run asks; only the
/// second row runs `then`, and Cancel or Escape runs nothing.
pub fn confirm(
    workspace: &mut Workspace,
    slug: &str,
    mode: SummaryMode,
    summary: String,
    then: bongos_work::Then<()>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let choices = confirm_choices(&mode);
    let prompt = match mode {
        SummaryMode::Export => format!("Export {slug} as shown"),
        SummaryMode::Publish { .. } => format!("Publish {slug} as shown"),
    };
    // The tab that was active, shown again once the choice is made so the diagram's own commands
    // still find their diagram.
    let previous = workspace.active_item(cx);
    // The answer comes back through a channel, so a dismissed pick (Escape drops its continuation)
    // still shows the diagram tab again.
    let (sender, receiver) = futures::channel::oneshot::channel::<usize>();
    cx.spawn_in(window, async move |workspace, cx| {
        let index = receiver.await.ok();
        workspace
            .update_in(cx, |workspace, window, cx| {
                if let Some(previous) = &previous {
                    workspace.activate_item(previous.as_ref(), true, true, window, cx);
                }
                if index == Some(1) {
                    then((), workspace, window, cx);
                }
            })
            .ok();
    })
    .detach();
    bongos_work::open_read_only_text(
        workspace,
        summary_title(slug),
        summary,
        move |workspace, window, cx| {
            // Logged once the pick has focus, so a driver can wait for it before typing.
            let asked = format!("publish summary question open: {prompt}");
            bongos_work::pick(
                workspace,
                prompt,
                choices,
                0,
                Box::new(move |index, _workspace, _window, _cx| {
                    sender.send(index).ok();
                }),
                window,
                cx,
            );
            log::info!("{asked}");
        },
        window,
        cx,
    );
}

/// The HTML choice of `diagram: export` on the tab `view`: builds the page, shows its summary and
/// asks to go on ([`confirm`]), asks for the path, then writes the file.
pub fn export_html(
    _workspace: &mut Workspace,
    view: Entity<DiagramView>,
    probe: Arc<dyn RepoProbe>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let slug = view.read(cx).row().slug;
    let built = build_html(&view, probe, cx);
    cx.spawn_in(window, async move |workspace, cx| {
        let built = built.await;
        workspace
            .update_in(cx, |workspace, window, cx| match built {
                Err(error) => show_toast(workspace, format!("Could not export: {error}"), cx),
                Ok(built) => {
                    let summary = built.summary(&SummaryMode::Export);
                    confirm(
                        workspace,
                        &slug,
                        SummaryMode::Export,
                        summary,
                        Box::new(move |(), workspace, window, cx| {
                            ask_target(
                                workspace,
                                &view.clone(),
                                ExportFormat::Html,
                                Box::new(move |path: PathBuf, _workspace, _window, cx| {
                                    write_reported(
                                        &view,
                                        ExportFormat::Html,
                                        built.html,
                                        1,
                                        path,
                                        cx,
                                    )
                                }),
                                window,
                                cx,
                            )
                        }),
                        window,
                        cx,
                    );
                }
            })
            .ok();
    })
    .detach();
}

#[cfg(test)]
#[path = "html_export_tests.rs"]
mod tests;
