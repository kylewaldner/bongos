//! Export of a diagram to SVG or PNG (and HTML while `diagram.publish` is on).
//!
//! `diagram: export` asks for SVG or PNG, for the whole diagram or the selection (when something is
//! selected), and for a path (`<task dir>/exports/<slug>.svg` or `.png` first; an existing file asks
//! before it is replaced). HTML, offered only while `diagram.publish` is on, is the whole diagram's
//! shareable page and goes through [`crate::publish::html_export`]. Review diagrams export too: the action works on whatever scene the tab
//! paints.
//!
//! [`svg_of`] writes the SVG from the same [`PaintPlan`] the canvas paints, at zoom 1 over the
//! bounds of what is exported, with the theme's [`CanvasColors`]: a box is one `rect`, an edge one
//! `path` per stretch carrying the dash array of its stroke, titles and labels are `text` in the
//! buffer font family, and icons are the asset SVGs inlined. [`png_of`] rasterizes that SVG with
//! `resvg` and the system fonts. Files go through `write_atomic`.

use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};

use bongos_diagram_model::layout::Point;
use bongos_diagram_model::{Diagram, Edge};
use bongos_work_model::files::write_atomic;
use gpui::{
    AnyElement, App, AppContext as _, Context, Div, Entity, Hsla, Pixels, Rgba, SharedString, Task,
    Window, px, size,
};
use settings::Settings as _;
use ui::IconName;
use workspace::Workspace;

use crate::DiagramSettings;
use crate::actions::{Export, NO_DIAGRAM_MESSAGE, show_toast};
use crate::freeform::outline_file::{VisibilityCheck, check_visibility};
use crate::freeform::select;
use crate::paint::{
    self, BORDER_WIDTH, CanvasColors, CanvasScene, DIMMED, Decorations, DrawCommand, EDGE_WIDTH,
    PaintPlan, ViewportTransform, dim,
};
use crate::store::artifacts::{DIAGRAM_AUTHOR, hide_draft};
use crate::view::DiagramView;
use bongos_diagram_share::snapshot::ColorScheme;
use theme::{ActiveTheme as _, Theme, ThemeRegistry};

/// The room around what is exported, in diagram units.
const MARGIN: f64 = 16.0;

/// The dash of an external box's border.
const BORDER_DASH: &str = "4 3";

/// The toast when there is nothing to export.
pub const NOTHING_TO_EXPORT: &str = "Nothing to export";

/// The largest PNG scale: a bigger one asks for a picture too large to hold.
const MAX_SCALE: u32 = 8;

/// What every freeform tab keeps for this part.
#[derive(Default)]
pub struct State;

/// Registers this part at start-up.
pub fn register(_cx: &mut App) {}

/// Adds this part's actions and listeners to the root `div` of a freeform tab. `diagram: export` is
/// the workspace's ([`handle`]), so there is nothing to add.
pub fn bind(root: Div, _cx: &Context<DiagramView>) -> Div {
    root
}

/// What this part adds to the paint of a freeform tab.
pub fn overlay(_view: &DiagramView, _cx: &Context<DiagramView>) -> Option<AnyElement> {
    None
}

/// The file format of an export.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ExportFormat {
    Svg,
    Png,
    /// The shareable page of the diagram ([`crate::publish::html_export`]); the text written is
    /// the page itself.
    Html,
}

impl ExportFormat {
    /// The extension of a file of this format.
    pub fn extension(self) -> &'static str {
        match self {
            Self::Svg => "svg",
            Self::Png => "png",
            Self::Html => "html",
        }
    }
}

/// The rows of the "Export as" pick: HTML only while `diagram.publish` is on.
pub fn format_choices(publish: bool) -> Vec<(String, ExportFormat)> {
    let mut choices = vec![
        ("SVG".to_string(), ExportFormat::Svg),
        ("PNG".to_string(), ExportFormat::Png),
    ];
    if publish {
        choices.push(("HTML".to_string(), ExportFormat::Html));
    }
    choices
}

/// What of a diagram is exported.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ExportScope {
    /// Every box and arrow.
    Whole,
    /// The selected boxes and the arrows between two of them.
    Selection {
        boxes: Vec<String>,
        edges: Vec<String>,
    },
}

impl ExportScope {
    /// The selection of the boxes `boxes` of `diagram`: those boxes and the arrows of `diagram`
    /// with both ends among them.
    pub fn selection(diagram: &Diagram, boxes: Vec<String>) -> Self {
        let edges = diagram
            .edges
            .iter()
            .filter(|edge: &&Edge| boxes.contains(&edge.from_node) && boxes.contains(&edge.to_node))
            .map(|edge| edge.id.clone())
            .collect();
        Self::Selection { boxes, edges }
    }
}

/// An SVG and its size in pixels, which is also the size of the diagram bounds plus the margin.
#[derive(Clone, Debug, PartialEq)]
pub struct SvgExport {
    pub svg: String,
    pub width: u32,
    pub height: u32,
}

/// How a path chosen for an export stands.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Target {
    /// Nothing is there: write.
    Free,
    /// A file is there: ask before replacing it.
    Replaces,
    /// A directory is there: refuse.
    Directory,
}

/// `<task dir>/exports/<slug>.<extension>`.
pub fn default_path(task_dir: &Path, slug: &str, format: ExportFormat) -> PathBuf {
    task_dir
        .join("exports")
        .join(format!("{slug}.{}", format.extension()))
}

/// The path typed `text`: relative to the task's directory unless absolute, with the extension of
/// `format` when it has none.
pub fn resolve_path(task_dir: &Path, text: &str, format: ExportFormat) -> PathBuf {
    let typed = Path::new(text.trim());
    let path = if typed.is_absolute() {
        typed.to_path_buf()
    } else {
        task_dir.join(typed)
    };
    if path.extension().is_none() {
        path.with_extension(format.extension())
    } else {
        path
    }
}

/// What is at `path`: decides whether the export asks before writing.
pub fn check_target(path: &Path) -> Target {
    match std::fs::metadata(path) {
        Ok(meta) if meta.is_dir() => Target::Directory,
        Ok(_) => Target::Replaces,
        Err(_) => Target::Free,
    }
}

/// The ids of the boxes and edges of `scene` that `scope` exports.
fn included<'a>(
    scene: &'a CanvasScene,
    scope: &ExportScope,
) -> (HashSet<&'a str>, HashSet<&'a str>) {
    let keep = |ids: &[String], id: &str| ids.iter().any(|kept| kept == id);
    match scope {
        ExportScope::Whole => (
            scene.boxes.iter().map(|b| b.id.as_ref()).collect(),
            scene.edges.iter().map(|e| e.id.as_ref()).collect(),
        ),
        ExportScope::Selection { boxes, edges } => (
            scene
                .boxes
                .iter()
                .map(|b| b.id.as_ref())
                .filter(|id| keep(boxes, id))
                .collect(),
            scene
                .edges
                .iter()
                .map(|e| e.id.as_ref())
                .filter(|id| keep(edges, id))
                .collect(),
        ),
    }
}

/// The id a command belongs to, and whether it is an edge's. Overlays (selection outlines, handles,
/// guides, the rubber band) belong to nothing and are not exported.
fn owner(command: &DrawCommand) -> Option<(&SharedString, bool)> {
    match command {
        DrawCommand::Edge { id, .. }
        | DrawCommand::Arrowhead { id, .. }
        | DrawCommand::EdgeLabel { id, .. } => Some((id, true)),
        DrawCommand::Box { id, .. }
        | DrawCommand::Icon { id, .. }
        | DrawCommand::Title { id, .. }
        | DrawCommand::TitleBar { id, .. }
        | DrawCommand::BoundBy { id, .. }
        | DrawCommand::NoteBadge { id, .. }
        | DrawCommand::NoteCount { id, .. }
        | DrawCommand::BindingMarker { id, .. } => Some((id, false)),
        DrawCommand::Selection { .. }
        | DrawCommand::SnapGuide { .. }
        | DrawCommand::RubberBand { .. }
        | DrawCommand::ResizeHandle { .. } => None,
    }
}

/// The SVG of what `scope` exports from `scene`, painted from the same plan the canvas paints at
/// zoom 1. `decorations` are the notes badges, binding markers and dimming of the tab (selection
/// outlines are left out), `colors` the theme's, `font_family` the buffer font and `icons` the
/// asset SVG of an icon. `None` when the scope holds nothing.
pub fn svg_of(
    scene: &CanvasScene,
    decorations: &Decorations,
    scope: &ExportScope,
    colors: &CanvasColors,
    font_family: &str,
    icons: &dyn Fn(IconName) -> Option<String>,
) -> Option<SvgExport> {
    svg_of_with(
        scene,
        decorations,
        scope,
        colors,
        font_family,
        icons,
        ColorMode::Literal,
    )
}

/// How the colors of an SVG are written.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ColorMode {
    /// `fill="#rrggbb" fill-opacity="a"`: the theme's colors, for a file that stands alone.
    Literal,
    /// `style="fill:var(--bd-<field>)"`: every color is a CSS variable of the shared diagram's
    /// scheme (see [`schemes`]), whose value carries the alpha, so there is no `*-opacity` and no
    /// literal color. A dimmed element keeps its variable and adds `opacity:0.35` to its style (the
    /// alpha of the variable multiplies with it, as in the literal mode). Icons paint with
    /// `currentColor`, set by `color:var(--bd-icon)` on their group.
    Variables,
}

/// [`svg_of`] with the colors written as `mode` says.
pub fn svg_of_with(
    scene: &CanvasScene,
    decorations: &Decorations,
    scope: &ExportScope,
    colors: &CanvasColors,
    font_family: &str,
    icons: &dyn Fn(IconName) -> Option<String>,
    mode: ColorMode,
) -> Option<SvgExport> {
    let (boxes, edges) = included(scene, scope);
    let mut bounds: Option<(f64, f64, f64, f64)> = None;
    let mut grow = |x0: f64, y0: f64, x1: f64, y1: f64| {
        bounds = Some(match bounds {
            None => (x0, y0, x1, y1),
            Some((a, b, c, d)) => (a.min(x0), b.min(y0), c.max(x1), d.max(y1)),
        });
    };
    for scene_box in scene.boxes.iter().filter(|b| boxes.contains(b.id.as_ref())) {
        let rect = scene_box.rect;
        grow(rect.x, rect.y, rect.right(), rect.bottom());
    }
    for edge in scene.edges.iter().filter(|e| edges.contains(e.id.as_ref())) {
        for point in &edge.points {
            grow(point.x, point.y, point.x, point.y);
        }
    }
    let (min_x, min_y, max_x, max_y) = bounds?;
    let width = ((max_x - min_x) + 2.0 * MARGIN).ceil().max(1.0) as u32;
    let height = ((max_y - min_y) + 2.0 * MARGIN).ceil().max(1.0) as u32;
    let transform = ViewportTransform::new(Point::new(min_x - MARGIN, min_y - MARGIN), 1.0);
    let mut decorations = decorations.clone();
    for decoration in decorations.values_mut() {
        decoration.selected = false;
    }
    let plan = paint::plan(
        scene,
        &transform,
        size(px(width as f32), px(height as f32)),
        &decorations,
    );
    let mut writer = Writer {
        out: String::new(),
        colors,
        font_family,
        icons,
        clips: 0,
        mode,
    };
    writer.out.push_str(&format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{width}\" height=\"{height}\" viewBox=\"0 0 {width} {height}\">\n"
    ));
    let background = writer.attr(
        "fill",
        paint(colors.label_background, "--bd-label-background", false),
    );
    writer.out.push_str(&format!(
        "<rect class=\"background\" width=\"{width}\" height=\"{height}\"{background}/>\n"
    ));
    writer.write_plan(&plan, &boxes, &edges);
    writer.out.push_str("</svg>\n");
    Some(SvgExport {
        svg: writer.out,
        width,
        height,
    })
}

/// The scheme of each appearance of the theme setting, `[light, dark]`, for a shared diagram. See
/// [`schemes_of`] for the choice of themes.
pub fn schemes(cx: &App) -> [ColorScheme; 2] {
    use gpui::ReadGlobal as _;
    use settings::SettingsStore;
    let selection = SettingsStore::global(cx)
        .merged_settings()
        .theme
        .theme
        .clone();
    let registry = ThemeRegistry::global(cx);
    let current = cx.theme().clone();
    schemes_of(
        selection.as_ref(),
        &|name| registry.get(name).ok(),
        &current,
    )
}

/// The `[light, dark]` schemes for `selection`. A dynamic setting names a light and a dark theme.
/// A setting that names one theme only (static), or none, or a theme the registry does not have,
/// falls back, for that appearance, to the bundled default light or dark theme; when that is
/// missing too, to `current`.
pub fn schemes_of(
    selection: Option<&settings::ThemeSelection>,
    lookup: &dyn Fn(&str) -> Option<std::sync::Arc<Theme>>,
    current: &std::sync::Arc<Theme>,
) -> [ColorScheme; 2] {
    let (named_light, named_dark) = match selection {
        Some(settings::ThemeSelection::Dynamic { light, dark, .. }) => {
            (Some(light.0.as_ref()), Some(dark.0.as_ref()))
        }
        _ => (None, None),
    };
    let pick = |named: Option<&str>, default: &str| {
        named
            .and_then(lookup)
            .or_else(|| lookup(default))
            .unwrap_or_else(|| current.clone())
    };
    let light = pick(named_light, settings::DEFAULT_LIGHT_THEME);
    let dark = pick(named_dark, settings::DEFAULT_DARK_THEME);
    [
        CanvasColors::from_theme_ref(&light).to_scheme(),
        CanvasColors::from_theme_ref(&dark).to_scheme(),
    ]
}

/// Renders `svg` to a PNG `scale` times its size, with the system fonts.
pub fn png_of(svg: &str, scale: u32) -> Result<Vec<u8>, String> {
    let scale = scale.clamp(1, MAX_SCALE);
    let mut options = usvg::Options::default();
    options.fontdb_mut().load_system_fonts();
    let tree = usvg::Tree::from_str(svg, &options).map_err(|error| error.to_string())?;
    let width = (tree.size().width() * scale as f32).ceil() as u32;
    let height = (tree.size().height() * scale as f32).ceil() as u32;
    let mut pixmap = resvg::tiny_skia::Pixmap::new(width, height)
        .ok_or_else(|| format!("a {width} by {height} picture is too large"))?;
    resvg::render(
        &tree,
        resvg::tiny_skia::Transform::from_scale(scale as f32, scale as f32),
        &mut pixmap.as_mut(),
    );
    pixmap.encode_png().map_err(|error| error.to_string())
}

/// Writes `svg` (or its PNG at `scale`) to `path`, atomically, making the folder first. For HTML,
/// `svg` is the page and is written as it is.
pub fn write_export(path: &Path, format: ExportFormat, svg: &str, scale: u32) -> io::Result<()> {
    let bytes = match format {
        ExportFormat::Svg | ExportFormat::Html => svg.as_bytes().to_vec(),
        ExportFormat::Png => png_of(svg, scale).map_err(io::Error::other)?,
    };
    if let Some(folder) = path.parent() {
        std::fs::create_dir_all(folder)?;
    }
    write_atomic(path, &bytes)
}

struct Writer<'a> {
    out: String,
    colors: &'a CanvasColors,
    font_family: &'a str,
    icons: &'a dyn Fn(IconName) -> Option<String>,
    clips: usize,
    mode: ColorMode,
}

/// A color of the paint plan with the scheme variable it comes from and whether it is dimmed (the
/// color is already dimmed; the variable mode needs the flag).
#[derive(Clone, Copy)]
struct Paint {
    color: Hsla,
    var: Option<&'static str>,
    dimmed: bool,
}

fn paint(color: Hsla, var: &'static str, dimmed: bool) -> Paint {
    Paint {
        color: dim(color, dimmed),
        var: Some(var),
        dimmed,
    }
}

/// Nothing painted.
fn clear() -> Paint {
    Paint {
        color: gpui::transparent_black(),
        var: None,
        dimmed: false,
    }
}

/// A number with at most two decimals.
fn num(value: f32) -> String {
    let text = format!("{value:.2}");
    text.trim_end_matches('0').trim_end_matches('.').to_string()
}

fn px_num(value: Pixels) -> String {
    num(f32::from(value))
}

/// `#rrggbb` and the opacity of `color`.
fn hex(color: Hsla) -> (String, f32) {
    let rgba = Rgba::from(color);
    let byte = |channel: f32| (channel.clamp(0.0, 1.0) * 255.0).round() as u8;
    (
        format!(
            "#{:02x}{:02x}{:02x}",
            byte(rgba.r),
            byte(rgba.g),
            byte(rgba.b)
        ),
        rgba.a,
    )
}

/// ` fill="#rrggbb" fill-opacity="a"` (or `stroke`), `none` for a clear color.
fn fill_attr(name: &str, color: Hsla) -> String {
    let (color, alpha) = hex(color);
    if alpha <= 0.0 {
        format!(" {name}=\"none\"")
    } else if alpha < 1.0 {
        format!(" {name}=\"{color}\" {name}-opacity=\"{}\"", num(alpha))
    } else {
        format!(" {name}=\"{color}\"")
    }
}

/// `text` for an XML attribute or element.
fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

impl Writer<'_> {
    /// The color attributes for one property: the literal ones, or a `style` in variable mode.
    fn attr(&self, name: &str, paint: Paint) -> String {
        match self.mode {
            ColorMode::Literal => fill_attr(name, paint.color),
            ColorMode::Variables => self.style(&[(name, paint)]),
        }
    }

    /// ` style="name:var(--bd-x);..."` of the properties with a variable, ` name="none"` for the
    /// clear ones; `opacity:0.35` when any is dimmed.
    fn style(&self, parts: &[(&str, Paint)]) -> String {
        let mut out = String::new();
        let mut declarations = Vec::new();
        let mut dimmed = false;
        for (name, paint) in parts {
            match paint.var {
                Some(var) => {
                    declarations.push(format!("{name}:var({var})"));
                    dimmed |= paint.dimmed;
                }
                None => out.push_str(&format!(" {name}=\"none\"")),
            }
        }
        if dimmed {
            declarations.push(format!("opacity:{}", num(DIMMED)));
        }
        if !declarations.is_empty() {
            out.push_str(&format!(" style=\"{}\"", declarations.join(";")));
        }
        out
    }

    fn write_plan(&mut self, plan: &PaintPlan, boxes: &HashSet<&str>, edges: &HashSet<&str>) {
        for command in &plan.commands {
            let Some((id, is_edge)) = owner(command) else {
                continue;
            };
            let kept = if is_edge { edges } else { boxes };
            if kept.contains(id.as_ref()) {
                self.write_command(command);
            }
        }
    }

    fn write_command(&mut self, command: &DrawCommand) {
        let colors = self.colors;
        match command {
            DrawCommand::Edge { id, stroke, runs } => {
                let dash = stroke.dash();
                for run in runs {
                    let mut d = String::new();
                    for (i, p) in run.iter().enumerate() {
                        d.push_str(&format!(
                            "{}{} {}",
                            if i == 0 { "M" } else { " L" },
                            px_num(p.x),
                            px_num(p.y)
                        ));
                    }
                    let dashes = if dash.is_empty() {
                        String::new()
                    } else {
                        let list: Vec<String> = dash.iter().map(|d| num(*d)).collect();
                        format!(" stroke-dasharray=\"{}\"", list.join(" "))
                    };
                    self.out.push_str(&format!(
                        "<path class=\"edge\" data-id=\"{}\" d=\"{d}\" fill=\"none\"{} stroke-width=\"{}\"{dashes}/>\n",
                        escape(id),
                        self.attr("stroke", paint(colors.edge, "--bd-edge", false)),
                        num(EDGE_WIDTH),
                    ));
                }
            }
            DrawCommand::Arrowhead { id, points } => {
                let list: Vec<String> = points
                    .iter()
                    .map(|p| format!("{},{}", px_num(p.x), px_num(p.y)))
                    .collect();
                self.out.push_str(&format!(
                    "<polygon class=\"arrowhead\" data-id=\"{}\" points=\"{}\"{}/>\n",
                    escape(id),
                    list.join(" "),
                    self.attr("fill", paint(colors.edge, "--bd-edge", false)),
                ));
            }
            DrawCommand::Box {
                id,
                bounds,
                corner_radius,
                header,
                dashed_border,
                end_caps,
                filled,
                dimmed,
                bordered,
                card,
                strip,
                cylinder,
                ..
            } => {
                let background = if *card {
                    paint(colors.sticky, "--bd-sticky", *dimmed)
                } else if *filled {
                    paint(colors.box_fill, "--bd-box-fill", *dimmed)
                } else {
                    clear()
                };
                let border = paint(colors.border, "--bd-border", *dimmed);
                // One `style` holds both properties in variable mode.
                let (fill_attrs, stroke_attrs) = match self.mode {
                    ColorMode::Literal => (
                        fill_attr("fill", background.color),
                        fill_attr("stroke", border.color),
                    ),
                    ColorMode::Variables if *bordered => (
                        self.style(&[("fill", background), ("stroke", border)]),
                        String::new(),
                    ),
                    ColorMode::Variables => (self.style(&[("fill", background)]), String::new()),
                };
                let stroke = if *bordered {
                    format!(
                        "{} stroke-width=\"{}\"{}",
                        stroke_attrs,
                        num(BORDER_WIDTH),
                        if *dashed_border {
                            format!(" stroke-dasharray=\"{BORDER_DASH}\"")
                        } else {
                            String::new()
                        }
                    )
                } else {
                    " stroke=\"none\"".to_string()
                };
                self.out.push_str(&format!(
                    "<rect class=\"box\" data-id=\"{}\" {} rx=\"{}\"{}{stroke}/>\n",
                    escape(id),
                    rect_attrs(*bounds),
                    px_num(*corner_radius),
                    fill_attrs,
                ));
                if let Some(strip) = strip {
                    self.rect(
                        *strip,
                        "strip",
                        paint(colors.header, "--bd-header", *dimmed),
                        None,
                    );
                }
                if let Some(depth) = cylinder {
                    self.caps(cylinder_caps(*bounds, *depth), border);
                }
                if let Some(header) = header {
                    self.rect(
                        *header,
                        "header",
                        paint(colors.header, "--bd-header", *dimmed),
                        None,
                    );
                }
                if let Some(depth) = end_caps {
                    self.caps(queue_caps(*bounds, *depth), border);
                }
            }
            DrawCommand::Icon {
                icon,
                bounds,
                dimmed,
                ..
            } => {
                let color = paint(colors.icon, "--bd-icon", *dimmed);
                if let Some(raw) = (self.icons)(*icon)
                    && let Some(inline) = inline_icon(&raw, *bounds, color, self.mode)
                {
                    self.out.push_str(&inline);
                }
            }
            DrawCommand::Title {
                id,
                text,
                font_size,
                origin,
                line_height,
                clip,
                dimmed,
                ..
            } => {
                let clip_id = self.clips;
                self.clips += 1;
                self.out.push_str(&format!(
                    "<clipPath id=\"clip{clip_id}\"><rect {}/></clipPath>\n",
                    rect_attrs(*clip)
                ));
                self.text(
                    "title",
                    Some(id),
                    text,
                    f32::from(origin.x),
                    baseline(
                        f32::from(origin.y) + f32::from(*line_height) / 2.0,
                        *font_size,
                    ),
                    *font_size,
                    "start",
                    paint(colors.text, "--bd-text", *dimmed),
                    Some(clip_id),
                );
            }
            DrawCommand::TitleBar { bounds, dimmed, .. } => {
                let radius = f32::from(bounds.size.height) / 2.0;
                self.rect(
                    *bounds,
                    "title-bar",
                    paint(colors.title_bar, "--bd-title-bar", *dimmed),
                    Some(radius),
                );
            }
            DrawCommand::BoundBy {
                id,
                text,
                font_size,
                origin,
                line_height,
                ..
            } => {
                self.text(
                    "bound-by",
                    Some(id),
                    text,
                    f32::from(origin.x),
                    baseline(
                        f32::from(origin.y) + f32::from(*line_height) / 2.0,
                        *font_size,
                    ),
                    *font_size,
                    "start",
                    paint(colors.title_bar, "--bd-title-bar", true),
                    None,
                );
            }
            DrawCommand::NoteBadge { bounds, .. } => {
                let radius = f32::from(bounds.size.height) / 2.0;
                self.rect(
                    *bounds,
                    "badge",
                    paint(colors.badge, "--bd-badge", false),
                    Some(radius),
                );
            }
            DrawCommand::NoteCount { id, text, bounds } => {
                let font_size = bounds.size.height * 0.7;
                if f32::from(font_size) >= 5.0 {
                    let middle = f32::from(bounds.origin.y) + f32::from(bounds.size.height) / 2.0;
                    self.text(
                        "note-count",
                        Some(id),
                        text,
                        f32::from(bounds.origin.x) + f32::from(bounds.size.width) / 2.0,
                        baseline(middle, font_size),
                        font_size,
                        "middle",
                        paint(colors.box_fill, "--bd-box-fill", false),
                        None,
                    );
                }
            }
            DrawCommand::BindingMarker { state, bounds, .. } => {
                self.rect(*bounds, "binding", binding_paint(colors, state), Some(1.0));
            }
            DrawCommand::EdgeLabel {
                id,
                text,
                font_size,
                center,
                bounds,
            } => {
                self.rect(
                    *bounds,
                    "edge-label-background",
                    paint(colors.label_background, "--bd-label-background", false),
                    Some(3.0),
                );
                self.text(
                    "edge-label",
                    Some(id),
                    text,
                    f32::from(center.x),
                    baseline(f32::from(center.y), *font_size),
                    *font_size,
                    "middle",
                    paint(colors.text, "--bd-text", false),
                    None,
                );
            }
            DrawCommand::Selection { .. }
            | DrawCommand::SnapGuide { .. }
            | DrawCommand::RubberBand { .. }
            | DrawCommand::ResizeHandle { .. } => {}
        }
    }

    fn rect(
        &mut self,
        bounds: gpui::Bounds<Pixels>,
        class: &str,
        color: Paint,
        radius: Option<f32>,
    ) {
        let radius = radius
            .map(|r| format!(" rx=\"{}\"", num(r)))
            .unwrap_or_default();
        self.out.push_str(&format!(
            "<rect class=\"{class}\" {}{radius}{}/>\n",
            rect_attrs(bounds),
            self.attr("fill", color),
        ));
    }

    fn caps(&mut self, d: String, color: Paint) {
        self.out.push_str(&format!(
            "<path class=\"caps\" d=\"{d}\" fill=\"none\"{} stroke-width=\"{}\"/>\n",
            self.attr("stroke", color),
            num(BORDER_WIDTH),
        ));
    }

    #[allow(clippy::too_many_arguments)]
    fn text(
        &mut self,
        class: &str,
        id: Option<&SharedString>,
        text: &str,
        x: f32,
        y: f32,
        font_size: Pixels,
        anchor: &str,
        color: Paint,
        clip: Option<usize>,
    ) {
        let id = id
            .map(|id| format!(" data-id=\"{}\"", escape(id)))
            .unwrap_or_default();
        let clip = clip
            .map(|clip| format!(" clip-path=\"url(#clip{clip})\""))
            .unwrap_or_default();
        self.out.push_str(&format!(
            "<text class=\"{class}\"{id} x=\"{}\" y=\"{}\" font-family=\"{}\" font-size=\"{}\" text-anchor=\"{anchor}\"{}{clip}>{}</text>\n",
            num(x),
            num(y),
            escape(self.font_family),
            px_num(font_size),
            self.attr("fill", color),
            escape(text),
        ));
    }
}

/// The baseline of a line of `font_size` whose middle is at `middle`.
fn baseline(middle: f32, font_size: Pixels) -> f32 {
    middle + f32::from(font_size) * 0.35
}

fn binding_paint(colors: &CanvasColors, state: &bongos_diagram_model::BindingState) -> Paint {
    use bongos_diagram_model::BindingState;
    match state {
        BindingState::Ok => paint(colors.binding_ok, "--bd-binding-ok", false),
        BindingState::Moved => paint(colors.binding_moved, "--bd-binding-moved", false),
        BindingState::Stale | BindingState::Other(_) => {
            paint(colors.binding_stale, "--bd-binding-stale", false)
        }
    }
}

fn rect_attrs(bounds: gpui::Bounds<Pixels>) -> String {
    format!(
        "x=\"{}\" y=\"{}\" width=\"{}\" height=\"{}\"",
        px_num(bounds.origin.x),
        px_num(bounds.origin.y),
        px_num(bounds.size.width),
        px_num(bounds.size.height),
    )
}

/// The two round ends of a queue, as the canvas paints them.
fn queue_caps(body: gpui::Bounds<Pixels>, depth: Pixels) -> String {
    let (x, y) = (f32::from(body.origin.x), f32::from(body.origin.y));
    let (w, h) = (f32::from(body.size.width), f32::from(body.size.height));
    let d = f32::from(depth);
    let (rx, ry) = (num(d), num(h / 2.0));
    let (left, right) = (num(x + d), num(x + w - d));
    let (top, bottom) = (num(y), num(y + h));
    format!(
        "M{left} {top} A{rx} {ry} 0 0 0 {left} {bottom} A{rx} {ry} 0 0 0 {left} {top} M{right} {top} A{rx} {ry} 0 0 1 {right} {bottom}"
    )
}

/// The two round ends of a database, as the canvas paints them.
fn cylinder_caps(body: gpui::Bounds<Pixels>, depth: Pixels) -> String {
    let (x, y) = (f32::from(body.origin.x), f32::from(body.origin.y));
    let (w, h) = (f32::from(body.size.width), f32::from(body.size.height));
    let d = f32::from(depth);
    let (rx, ry) = (num(w / 2.0), num(d));
    let (left, right) = (num(x), num(x + w));
    let (top, bottom) = (num(y + d), num(y + h - d));
    format!(
        "M{left} {top} A{rx} {ry} 0 0 1 {right} {top} A{rx} {ry} 0 0 1 {left} {top} M{left} {bottom} A{rx} {ry} 0 0 0 {right} {bottom}"
    )
}

/// The asset SVG `raw` placed at `bounds` in `color`: a nested `svg` holding its drawing, with the
/// black or white (or `currentColor`) the asset paints with replaced.
fn inline_icon(
    raw: &str,
    bounds: gpui::Bounds<Pixels>,
    color: Paint,
    mode: ColorMode,
) -> Option<String> {
    let open = raw.find("<svg")?;
    let open_end = open + raw[open..].find('>')? + 1;
    let close = raw.rfind("</svg>")?;
    if close < open_end {
        return None;
    }
    let tag = &raw[open..open_end];
    let view_box = tag
        .find("viewBox=\"")
        .and_then(|at| {
            let rest = &tag[at + "viewBox=\"".len()..];
            rest.find('"').map(|end| rest[..end].to_string())
        })
        .unwrap_or_else(|| "0 0 16 16".to_string());
    let (value, group) = match mode {
        ColorMode::Literal => {
            let (value, alpha) = hex(color.color);
            (value, format!(" opacity=\"{}\"", num(alpha)))
        }
        ColorMode::Variables => {
            let opacity = if color.dimmed {
                format!(";opacity:{}", num(DIMMED))
            } else {
                String::new()
            };
            (
                "currentColor".to_string(),
                format!(" style=\"color:var(--bd-icon){opacity}\""),
            )
        }
    };
    let mut inner = raw[open_end..close].to_string();
    for name in ["white", "black", "currentColor"] {
        inner = inner.replace(&format!("=\"{name}\""), &format!("=\"{value}\""));
    }
    Some(format!(
        "<g class=\"icon\"{group}><svg {} viewBox=\"{}\">{inner}</svg></g>\n",
        rect_attrs(bounds),
        escape(&view_box),
    ))
}

/// What `diagram: export` is asked: the workspace's action, run when the diagram feature allows it.
/// True when `action` is this part's.
pub fn handle(
    workspace: &mut Workspace,
    action: &dyn std::any::Any,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) -> bool {
    if !action.is::<Export>() {
        return false;
    }
    export(workspace, window, cx);
    true
}

/// `diagram: export`: asks for the format, the scope, the path, then writes the file.
pub fn export(workspace: &mut Workspace, window: &mut Window, cx: &mut Context<Workspace>) {
    let Some(view) = workspace.active_item_as::<DiagramView>(cx) else {
        show_toast(workspace, NO_DIAGRAM_MESSAGE.to_string(), cx);
        return;
    };
    let choices = format_choices(DiagramSettings::get_global(cx).publish);
    let labels = choices.iter().map(|(label, _)| label.clone()).collect();
    bongos_work::pick(
        workspace,
        "Export as",
        labels,
        0,
        Box::new(move |index, workspace, window, cx| {
            let format = choices
                .get(index)
                .map_or(ExportFormat::Svg, |(_, format)| *format);
            if format == ExportFormat::Html {
                // The whole diagram only: the page is the shared snapshot of all of it.
                let probe = crate::publish::html_export::repo_probe(cx);
                crate::publish::html_export::export_html(workspace, view, probe, window, cx);
                return;
            }
            let selected = view.read_with(cx, |view, _| select::node_ids(view));
            if selected.is_empty() {
                ask_path(workspace, view, format, ExportScope::Whole, window, cx);
                return;
            }
            bongos_work::pick(
                workspace,
                "Export",
                vec!["Whole diagram".to_string(), "Selection".to_string()],
                0,
                Box::new(move |index, workspace, window, cx| {
                    let scope = match (index, view.read(cx).shown()) {
                        (1, Some(diagram)) => ExportScope::selection(diagram, selected),
                        _ => ExportScope::Whole,
                    };
                    ask_path(workspace, view, format, scope, window, cx);
                }),
                window,
                cx,
            );
        }),
        window,
        cx,
    );
}

/// Asks for the path of the export, then asks before replacing a file.
fn ask_path(
    workspace: &mut Workspace,
    view: Entity<DiagramView>,
    format: ExportFormat,
    scope: ExportScope,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    ask_target(
        workspace,
        &view.clone(),
        format,
        Box::new(move |path, workspace, _window, cx| {
            write(workspace, view, format, scope, path, cx)
        }),
        window,
        cx,
    );
}

/// Asks for the path of an export of the tab `view` in `format` (`<task dir>/exports/<slug>.<ext>`
/// first), then asks before replacing a file and refuses a folder; `then` gets the path to write.
pub(crate) fn ask_target(
    workspace: &mut Workspace,
    view: &Entity<DiagramView>,
    format: ExportFormat,
    then: bongos_work::Then<PathBuf>,
    window: &mut Window,
    cx: &mut Context<Workspace>,
) {
    let (task_dir, slug) = view.read_with(cx, |view, _| (view.task_dir().clone(), view.row().slug));
    let initial = default_path(&task_dir, &slug, format);
    bongos_work::ask(
        workspace,
        "Export to",
        &initial.to_string_lossy(),
        false,
        Box::new(move |text, workspace, window, cx| {
            let path = resolve_path(&task_dir, &text, format);
            match check_target(&path) {
                Target::Free => then(path, workspace, window, cx),
                Target::Directory => {
                    show_toast(workspace, format!("{} is a folder", path.display()), cx)
                }
                Target::Replaces => bongos_work::pick(
                    workspace,
                    format!("{} exists", path.display()),
                    vec!["Cancel".to_string(), "Replace".to_string()],
                    0,
                    Box::new(move |index, workspace, window, cx| {
                        if index == 1 {
                            then(path, workspace, window, cx);
                        }
                    }),
                    window,
                    cx,
                ),
            }
        }),
        window,
        cx,
    );
}

/// Makes the SVG of the tab and writes it (or its PNG) to `path` in the background; a toast says
/// how it went.
fn write(
    workspace: &mut Workspace,
    view: Entity<DiagramView>,
    format: ExportFormat,
    scope: ExportScope,
    path: PathBuf,
    cx: &mut Context<Workspace>,
) {
    let colors = CanvasColors::from_theme(cx);
    let font_family = theme::theme_settings(cx).buffer_font(cx).family.to_string();
    let svg = {
        let view = view.read(cx);
        let app: &App = cx;
        let icons = |icon: IconName| asset_icon(app, icon);
        svg_of(
            view.scene(),
            view.decorations(),
            &scope,
            &colors,
            &font_family,
            &icons,
        )
    };
    let Some(export) = svg else {
        show_toast(workspace, NOTHING_TO_EXPORT.to_string(), cx);
        return;
    };
    let scale = DiagramSettings::get_global(cx).export_scale;
    write_reported(&view, format, export.svg, scale, path, cx);
}

/// The asset SVG of `icon`, inlined into an export.
pub(crate) fn asset_icon(app: &App, icon: IconName) -> Option<String> {
    let bytes = app.asset_source().load(&icon.path()).ok().flatten()?;
    String::from_utf8(bytes.into_owned()).ok()
}

/// [`export_to`], then a toast says how it went.
pub(crate) fn write_reported(
    view: &Entity<DiagramView>,
    format: ExportFormat,
    content: String,
    scale: u32,
    path: PathBuf,
    cx: &mut Context<Workspace>,
) {
    let target = path.clone();
    let written = export_to(view, format, content, scale, target, cx);
    cx.spawn(async move |workspace, cx| {
        let written = written.await;
        workspace
            .update(cx, |workspace, cx| match written {
                Ok(()) => show_toast(workspace, format!("Exported to {}", path.display()), cx),
                Err(error) => show_toast(workspace, format!("Could not export: {error}"), cx),
            })
            .ok();
    })
    .detach();
}

/// Writes `svg` (or its PNG at `scale`) to `path` in the background. An export inside the task's
/// folder of a human-only diagram is made human-only in the manifest first, so it is never shared
/// with agents even for a moment; when that cannot be done, nothing is written.
pub(crate) fn export_to(
    view: &Entity<DiagramView>,
    format: ExportFormat,
    svg: String,
    scale: u32,
    path: PathBuf,
    cx: &mut App,
) -> Task<Result<(), String>> {
    let (task_dir, slug, task_id, work) = view.read_with(cx, |view, cx| {
        (
            view.task_dir().clone(),
            view.row().slug,
            view.row().task_id,
            view.work_store(cx),
        )
    });
    let key = path
        .strip_prefix(&task_dir)
        .ok()
        .and_then(bongos_work_model::artifacts::artifact_key);
    let mut hide = None;
    if let Some(key) = key {
        match check_visibility(work.clone(), &task_id, &slug, &key, cx) {
            VisibilityCheck::Write => {}
            VisibilityCheck::Hide => {
                let ctx = bongos_work_model::commands::Context::new(
                    DIAGRAM_AUTHOR,
                    bongos_work_model::now(),
                );
                hide = work
                    .as_ref()
                    .and_then(|work| hide_draft(work, ctx, &task_id, &slug, &key, cx));
                if hide.is_none() {
                    return Task::ready(Err(
                        "the export could not be hidden from agents".to_string()
                    ));
                }
            }
            VisibilityCheck::Refuse(reason, _) => {
                return Task::ready(Err(format!("the export was not written: {reason}")));
            }
        }
    }
    cx.spawn(async move |cx| {
        if let Some(hide) = hide {
            hide.await
                .map_err(|error| format!("could not hide the export from agents: {error}"))?;
        }
        cx.background_spawn(async move { write_export(&path, format, &svg, scale) })
            .await
            .map_err(|error| error.to_string())
    })
}

#[cfg(test)]
#[path = "export_tests.rs"]
mod tests;
