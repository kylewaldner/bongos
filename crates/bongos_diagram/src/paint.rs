//! Painting a diagram on the canvas, in two halves. [`CanvasScene`] is a loaded diagram made
//! ready to paint: each box's rectangle, shape and title, each edge's step path, and a
//! [`GridIndex`] over both. [`plan`] turns a scene, a [`ViewportTransform`], the canvas size and
//! the [`Decorations`] into a [`PaintPlan`]: the draw commands of the boxes and edge segments that
//! intersect the viewport, each once, in viewport coordinates. [`submit`] paints a plan in a
//! window with the theme's colors. Planning touches no window, so it is tested without pixels.
//!
//! Each kind of box has its own shape and icon: a class is a rectangle with a header band, a
//! function a rounded rectangle, a step a pill, a queue a cylinder lying on its side, and an
//! external box has a dashed border. Edges are solid for calls, dashed for asynchronous calls and
//! dotted for data, with arrowheads. Below [`TITLE_MIN_ZOOM`] a title is a bar, not text. The
//! boxes inside a collapsed group, and the edges to them, are not in the scene.

use std::collections::HashMap;

use bongos_diagram_model::nav;

use bongos_diagram_model::layout::{Point, Rect, step_path};
use bongos_diagram_model::{BindingState, Diagram, Direction, EdgeStyle, Kind, Node, NodeType};
use gpui::{
    App, BorderStyle, Bounds, ContentMask, Corners, Hsla, PathBuilder, Pixels, ShapedLine,
    SharedString, TextAlign, TextRun, TransformationMatrix, Window, fill, point, px, quad, size,
    transparent_black,
};
use theme::ActiveTheme as _;
use ui::IconName;
use util::ResultExt as _;

use crate::grid_index::{GridIndex, SegmentRef, intersects, segment_bounds};
use crate::text_cache::{TextCache, ZoomBucket, bucket_zoom, zoom_bucket};

/// Below this zoom titles are painted as bars and boxes have no icon.
pub const TITLE_MIN_ZOOM: f64 = 0.5;
/// The size of a title at zoom 1, in pixels.
const TITLE_FONT_SIZE: f64 = 13.0;
/// The room between a box's border and what is inside it, in diagram units.
const PADDING: f64 = 8.0;
const ICON_SIZE: f64 = 14.0;
const ICON_GAP: f64 = 4.0;
/// The height of a class's header band.
const HEADER_HEIGHT: f64 = 22.0;
const CORNER_RADIUS: f64 = 8.0;
const SMALL_RADIUS: f64 = 2.0;
/// How far the round end of a queue reaches into it.
const CAP_DEPTH: f64 = 8.0;
const BADGE_SIZE: f64 = 14.0;
const BADGE_INSET: f64 = 4.0;
const MARKER_WIDTH: f64 = 4.0;
const ARROW_LENGTH: f64 = 10.0;
const ARROW_HALF_WIDTH: f64 = 4.0;
const EDGE_WIDTH: f32 = 1.5;
const BORDER_WIDTH: f32 = 1.0;
/// The opacity of a dimmed box.
const DIMMED: f32 = 0.35;
/// The width a title bar gives each character of its title, in diagram units.
const BAR_CHAR_WIDTH: f64 = 7.0;
/// How far the outline of a selected box is outside it, in pixels, and how wide it is.
const SELECTION_GAP: f32 = 3.0;
const SELECTION_WIDTH: f32 = 2.0;
/// The size of the count on a note badge, as a part of the badge's height, and the smallest size
/// in pixels it is written at.
const NOTE_COUNT_FONT_RATIO: f32 = 0.7;
const NOTE_COUNT_MIN_FONT: f32 = 5.0;

/// Which part of the diagram the viewport shows: `pan` is the diagram point at the viewport's
/// top-left corner and `zoom` the pixels per diagram unit.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ViewportTransform {
    pub pan: Point,
    pub zoom: f64,
}

impl Default for ViewportTransform {
    fn default() -> Self {
        Self {
            pan: Point::new(0.0, 0.0),
            zoom: 1.0,
        }
    }
}

impl ViewportTransform {
    pub fn new(pan: Point, zoom: f64) -> Self {
        Self { pan, zoom }
    }

    /// Where the diagram point `p` is in the viewport.
    pub fn to_screen(&self, p: Point) -> gpui::Point<Pixels> {
        point(
            px(((p.x - self.pan.x) * self.zoom) as f32),
            px(((p.y - self.pan.y) * self.zoom) as f32),
        )
    }

    /// Where the diagram rectangle `rect` is in the viewport.
    pub fn rect_to_screen(&self, rect: &Rect) -> Bounds<Pixels> {
        Bounds::new(
            self.to_screen(Point::new(rect.x, rect.y)),
            size(
                px((rect.width * self.zoom) as f32),
                px((rect.height * self.zoom) as f32),
            ),
        )
    }

    /// The part of the diagram a viewport of `size` shows.
    pub fn visible(&self, size: gpui::Size<Pixels>) -> Rect {
        Rect {
            x: self.pan.x,
            y: self.pan.y,
            width: f64::from(size.width) / self.zoom,
            height: f64::from(size.height) / self.zoom,
        }
    }

    /// A length of `length` diagram units, in pixels.
    fn scale(&self, length: f64) -> Pixels {
        px((length * self.zoom) as f32)
    }
}

/// The shape of a box.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Shape {
    /// A rectangle with a header band.
    Class,
    /// A rounded rectangle.
    Function,
    /// A pill.
    Step,
    /// A cylinder lying on its side.
    Queue,
    /// A rectangle with a dashed border.
    External,
    /// A box of no kind, or of a kind this version does not know.
    Plain,
    /// A frame around other boxes.
    Group,
}

impl Shape {
    /// The shape of `node`.
    pub fn of(node: &Node) -> Self {
        if node.node_type == NodeType::Group {
            return Self::Group;
        }
        match node.bongos.as_ref().and_then(|meta| meta.kind.as_ref()) {
            Some(Kind::Class) => Self::Class,
            Some(Kind::Function) => Self::Function,
            Some(Kind::Step) => Self::Step,
            Some(Kind::Queue) => Self::Queue,
            Some(Kind::External) => Self::External,
            Some(Kind::Service | Kind::Db) => Self::Plain,
            Some(Kind::Other(_)) | None => Self::Plain,
        }
    }

    /// The icon painted beside the title.
    pub fn icon(self) -> Option<IconName> {
        match self {
            Self::Class => Some(IconName::Box),
            Self::Function => Some(IconName::Code),
            Self::Step => Some(IconName::PlayOutlined),
            Self::Queue => Some(IconName::ListTodo),
            Self::External => Some(IconName::ArrowUpRight),
            Self::Plain | Self::Group => None,
        }
    }

    /// Whether the title sits at the top of the box, not in its middle.
    fn title_on_top(self) -> bool {
        matches!(self, Self::Class | Self::Group)
    }
}

/// How an edge is stroked.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EdgeStroke {
    /// A call, and any style this version does not know.
    Solid,
    /// An asynchronous call or message.
    Dashed,
    /// A flow of data.
    Dotted,
}

impl EdgeStroke {
    pub fn of(style: Option<&EdgeStyle>) -> Self {
        match style {
            Some(EdgeStyle::Async) => Self::Dashed,
            Some(EdgeStyle::Data) => Self::Dotted,
            Some(EdgeStyle::Call) | Some(EdgeStyle::Other(_)) | None => Self::Solid,
        }
    }

    /// The dash pattern in pixels: dash, gap, dash, gap. Empty for a solid line.
    pub fn dash(self) -> &'static [f32] {
        match self {
            Self::Solid => &[],
            Self::Dashed => &[6.0, 4.0],
            Self::Dotted => &[1.5, 3.0],
        }
    }
}

/// What other parts of diagrams mark on a box.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Decoration {
    /// How many notes the box has: a badge with the count in its top-right corner when above 0.
    pub notes: u32,
    /// The state of the box's code binding: a marker along its left side.
    pub binding: Option<BindingState>,
    /// The box is painted faded.
    pub dimmed: bool,
    /// The box is selected: an outline around it.
    pub selected: bool,
}

/// The decorations of the boxes, by box id. Boxes not in it have none.
pub type Decorations = HashMap<String, Decoration>;

/// A box of a scene.
#[derive(Clone, Debug, PartialEq)]
pub struct SceneBox {
    pub id: SharedString,
    pub rect: Rect,
    pub shape: Shape,
    pub title: SharedString,
}

/// An edge of a scene: its step path in diagram coordinates.
#[derive(Clone, Debug, PartialEq)]
pub struct SceneEdge {
    pub id: SharedString,
    pub stroke: EdgeStroke,
    pub points: Vec<Point>,
    pub arrow_start: bool,
    pub arrow_end: bool,
}

/// A diagram made ready to paint; see the module documentation.
#[derive(Clone, Debug, Default)]
pub struct CanvasScene {
    /// The boxes, groups first so they lie under what they hold.
    pub boxes: Vec<SceneBox>,
    pub edges: Vec<SceneEdge>,
    index: GridIndex,
}

impl CanvasScene {
    pub fn new(diagram: &Diagram) -> Self {
        let direction = diagram
            .bongos
            .as_ref()
            .and_then(|meta| meta.direction.clone())
            .unwrap_or(Direction::Right);
        let visible: std::collections::HashSet<String> =
            nav::reading_order(diagram).into_iter().collect();
        let mut boxes: Vec<SceneBox> = diagram
            .nodes
            .iter()
            .filter(|node| visible.contains(&node.id))
            .map(|node| SceneBox {
                id: node.id.clone().into(),
                rect: Rect {
                    x: node.x(),
                    y: node.y(),
                    width: node.width(),
                    height: node.height(),
                },
                shape: Shape::of(node),
                title: node.title().into(),
            })
            .collect();
        boxes.sort_by_key(|scene_box| scene_box.shape != Shape::Group);
        let rects: HashMap<&str, Rect> = boxes
            .iter()
            .map(|scene_box| (scene_box.id.as_ref(), scene_box.rect))
            .collect();
        let edges: Vec<SceneEdge> = diagram
            .edges
            .iter()
            .filter_map(|edge| {
                let from = *rects.get(edge.from_node.as_str())?;
                let to = *rects.get(edge.to_node.as_str())?;
                let vertical = matches!(direction, Direction::Down);
                let start = side_point(from, edge.from_side.as_deref(), to.center(), vertical);
                let end = side_point(to, edge.to_side.as_deref(), from.center(), vertical);
                Some(SceneEdge {
                    id: edge.id.clone().into(),
                    stroke: EdgeStroke::of(
                        edge.bongos.as_ref().and_then(|meta| meta.style.as_ref()),
                    ),
                    points: step_path(&[start, end], &direction),
                    arrow_start: edge.from_end.as_deref() == Some("arrow"),
                    arrow_end: edge.to_end.as_deref() != Some("none"),
                })
            })
            .collect();
        let mut index = GridIndex::default();
        for (i, scene_box) in boxes.iter().enumerate() {
            index.insert_box(i, scene_box.rect);
        }
        for (i, edge) in edges.iter().enumerate() {
            for (segment, pair) in edge.points.windows(2).enumerate() {
                index.insert_segment(SegmentRef { edge: i, segment }, pair[0], pair[1]);
            }
        }
        Self {
            boxes,
            edges,
            index,
        }
    }

    pub fn index(&self) -> &GridIndex {
        &self.index
    }
}

/// The middle of the side of `rect` named `side`, or, with no side named, of the side facing
/// `toward` along the direction of the layout.
fn side_point(rect: Rect, side: Option<&str>, toward: Point, vertical: bool) -> Point {
    let c = rect.center();
    match side {
        Some("top") => Point::new(c.x, rect.y),
        Some("bottom") => Point::new(c.x, rect.bottom()),
        Some("left") => Point::new(rect.x, c.y),
        Some("right") => Point::new(rect.right(), c.y),
        _ if vertical => Point::new(
            c.x,
            if toward.y >= c.y {
                rect.bottom()
            } else {
                rect.y
            },
        ),
        _ => Point::new(
            if toward.x >= c.x {
                rect.right()
            } else {
                rect.x
            },
            c.y,
        ),
    }
}

/// One thing to paint, in viewport coordinates.
#[derive(Clone, Debug, PartialEq)]
pub enum DrawCommand {
    /// The visible stretches of an edge, each a polyline.
    Edge {
        id: SharedString,
        stroke: EdgeStroke,
        runs: Vec<Vec<gpui::Point<Pixels>>>,
    },
    /// A filled triangle at an end of an edge: the tip, then the two corners of its base.
    Arrowhead {
        id: SharedString,
        points: [gpui::Point<Pixels>; 3],
    },
    /// A box's body.
    Box {
        id: SharedString,
        shape: Shape,
        bounds: Bounds<Pixels>,
        corner_radius: Pixels,
        /// The band across the top of a class.
        header: Option<Bounds<Pixels>>,
        dashed_border: bool,
        /// How far each round end of a queue reaches in.
        end_caps: Option<Pixels>,
        filled: bool,
        dimmed: bool,
    },
    Icon {
        id: SharedString,
        icon: IconName,
        bounds: Bounds<Pixels>,
        dimmed: bool,
    },
    /// A title as text; `origin` is the top-left of its line and `clip` the room it may use.
    Title {
        id: SharedString,
        text: SharedString,
        bucket: ZoomBucket,
        font_size: Pixels,
        origin: gpui::Point<Pixels>,
        line_height: Pixels,
        clip: Bounds<Pixels>,
        dimmed: bool,
    },
    /// A title as a bar, below [`TITLE_MIN_ZOOM`].
    TitleBar {
        id: SharedString,
        bounds: Bounds<Pixels>,
        dimmed: bool,
    },
    NoteBadge {
        id: SharedString,
        bounds: Bounds<Pixels>,
    },
    /// The number of notes written on a [`DrawCommand::NoteBadge`]: `9+` above nine.
    NoteCount {
        id: SharedString,
        text: SharedString,
        bounds: Bounds<Pixels>,
    },
    BindingMarker {
        id: SharedString,
        state: BindingState,
        bounds: Bounds<Pixels>,
    },
    /// The outline of a selected box, a little outside it.
    Selection {
        id: SharedString,
        bounds: Bounds<Pixels>,
        corner_radius: Pixels,
    },
}

/// What a frame paints, with counts of the work done to find it.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PaintPlan {
    pub commands: Vec<DrawCommand>,
    /// Boxes the grid index offered and that were tested against the viewport.
    pub boxes_visited: usize,
    pub boxes_painted: usize,
    /// Edge segments the grid index offered.
    pub segments_visited: usize,
    pub segments_painted: usize,
}

/// The plan of a frame: the boxes and edge segments of `scene` that intersect the viewport of
/// `viewport` size at `transform`, each once; edges first, then each box with its icon, title and
/// decorations.
pub fn plan(
    scene: &CanvasScene,
    transform: &ViewportTransform,
    viewport: gpui::Size<Pixels>,
    decorations: &Decorations,
) -> PaintPlan {
    let mut plan = PaintPlan::default();
    if !(transform.zoom.is_finite() && transform.zoom > 0.0) {
        return plan;
    }
    let view = transform.visible(viewport);
    plan_edges(scene, transform, &view, &mut plan);
    let candidates = scene.index.boxes_in(&view);
    plan.boxes_visited = candidates.len();
    for i in candidates {
        let scene_box = &scene.boxes[i];
        if !intersects(&scene_box.rect, &view) {
            continue;
        }
        plan.boxes_painted += 1;
        let decoration = decorations.get(scene_box.id.as_ref());
        plan_box(scene_box, transform, decoration, &mut plan.commands);
    }
    plan
}

fn plan_edges(
    scene: &CanvasScene,
    transform: &ViewportTransform,
    view: &Rect,
    plan: &mut PaintPlan,
) {
    let candidates = scene.index.segments_in(view);
    plan.segments_visited = candidates.len();
    // Candidates come sorted by edge, then segment, so each edge's visible stretches are runs of
    // consecutive segments.
    let mut current: Option<(usize, Vec<Vec<usize>>)> = None;
    let mut finished: Vec<(usize, Vec<Vec<usize>>)> = Vec::new();
    for SegmentRef { edge, segment } in candidates {
        let points = &scene.edges[edge].points;
        if !intersects(&segment_bounds(points[segment], points[segment + 1]), view) {
            continue;
        }
        plan.segments_painted += 1;
        match &mut current {
            Some((current_edge, runs)) if *current_edge == edge => {
                let run = runs.last_mut().expect("a run per edge");
                if run.last() == Some(&(segment - 1)) {
                    run.push(segment);
                } else {
                    runs.push(vec![segment]);
                }
            }
            _ => {
                finished.extend(current.take());
                current = Some((edge, vec![vec![segment]]));
            }
        }
    }
    finished.extend(current);
    for (edge_index, runs) in finished {
        let edge = &scene.edges[edge_index];
        let last_segment = edge.points.len() - 2;
        let screen_runs = runs
            .iter()
            .map(|run| {
                let first = run[0];
                let last = run[run.len() - 1];
                edge.points[first..=last + 1]
                    .iter()
                    .map(|p| transform.to_screen(*p))
                    .collect()
            })
            .collect();
        plan.commands.push(DrawCommand::Edge {
            id: edge.id.clone(),
            stroke: edge.stroke,
            runs: screen_runs,
        });
        let painted = |segment: usize| runs.iter().any(|run| run.contains(&segment));
        if edge.arrow_end && painted(last_segment) {
            let n = edge.points.len();
            plan.commands.push(arrowhead(
                &edge.id,
                edge.points[n - 1],
                edge.points[n - 2],
                transform,
            ));
        }
        if edge.arrow_start && painted(0) {
            plan.commands.push(arrowhead(
                &edge.id,
                edge.points[0],
                edge.points[1],
                transform,
            ));
        }
    }
}

/// The arrowhead with its tip at `tip`, pointing away from `from`.
fn arrowhead(
    id: &SharedString,
    tip: Point,
    from: Point,
    transform: &ViewportTransform,
) -> DrawCommand {
    let (dx, dy) = (tip.x - from.x, tip.y - from.y);
    let length = (dx * dx + dy * dy).sqrt().max(f64::EPSILON);
    let (ux, uy) = (dx / length, dy / length);
    let base = Point::new(tip.x - ux * ARROW_LENGTH, tip.y - uy * ARROW_LENGTH);
    let (nx, ny) = (-uy * ARROW_HALF_WIDTH, ux * ARROW_HALF_WIDTH);
    DrawCommand::Arrowhead {
        id: id.clone(),
        points: [
            transform.to_screen(tip),
            transform.to_screen(Point::new(base.x + nx, base.y + ny)),
            transform.to_screen(Point::new(base.x - nx, base.y - ny)),
        ],
    }
}

fn plan_box(
    scene_box: &SceneBox,
    transform: &ViewportTransform,
    decoration: Option<&Decoration>,
    commands: &mut Vec<DrawCommand>,
) {
    let rect = scene_box.rect;
    let id = &scene_box.id;
    let bounds = transform.rect_to_screen(&rect);
    let shape = scene_box.shape;
    let dimmed = decoration.is_some_and(|decoration| decoration.dimmed);
    let header_height = HEADER_HEIGHT.min(rect.height * 0.5);
    let corner_radius = match shape {
        Shape::Class | Shape::Queue => px(0.0),
        Shape::Function | Shape::Group => transform.scale(CORNER_RADIUS),
        Shape::Step => transform.scale(rect.height.min(rect.width) / 2.0),
        Shape::External | Shape::Plain => transform.scale(SMALL_RADIUS),
    };
    commands.push(DrawCommand::Box {
        id: id.clone(),
        shape,
        bounds,
        corner_radius,
        header: (shape == Shape::Class).then(|| {
            transform.rect_to_screen(&Rect {
                height: header_height,
                ..rect
            })
        }),
        dashed_border: shape == Shape::External,
        end_caps: (shape == Shape::Queue).then(|| transform.scale(CAP_DEPTH.min(rect.width / 4.0))),
        filled: shape != Shape::Group,
        dimmed,
    });

    let center_y = if shape.title_on_top() {
        rect.y + header_height / 2.0
    } else {
        rect.y + rect.height / 2.0
    };
    let mut text_x = rect.x + PADDING;
    if transform.zoom >= TITLE_MIN_ZOOM
        && let Some(icon) = shape.icon()
    {
        commands.push(DrawCommand::Icon {
            id: id.clone(),
            icon,
            bounds: transform.rect_to_screen(&Rect {
                x: text_x,
                y: center_y - ICON_SIZE / 2.0,
                width: ICON_SIZE,
                height: ICON_SIZE,
            }),
            dimmed,
        });
        text_x += ICON_SIZE + ICON_GAP;
    }
    let room = (rect.right() - PADDING - text_x).max(0.0);
    if !scene_box.title.is_empty() && room > 0.0 {
        if transform.zoom >= TITLE_MIN_ZOOM {
            let bucket = zoom_bucket(transform.zoom);
            let font_size = TITLE_FONT_SIZE * bucket_zoom(bucket);
            let line_height = font_size * 1.3;
            let origin = transform.to_screen(Point::new(text_x, center_y));
            let line_height = px(line_height as f32);
            commands.push(DrawCommand::Title {
                id: id.clone(),
                text: scene_box.title.clone(),
                bucket,
                font_size: px(font_size as f32),
                origin: point(origin.x, origin.y - line_height / 2.0),
                line_height,
                clip: transform.rect_to_screen(&Rect {
                    x: text_x,
                    y: rect.y,
                    width: room,
                    height: rect.height,
                }),
                dimmed,
            });
        } else {
            let bar_height = (rect.height * 0.2).min(HEADER_HEIGHT * 0.4);
            let width = (scene_box.title.chars().count() as f64 * BAR_CHAR_WIDTH).min(room);
            commands.push(DrawCommand::TitleBar {
                id: id.clone(),
                bounds: transform.rect_to_screen(&Rect {
                    x: text_x,
                    y: center_y - bar_height / 2.0,
                    width,
                    height: bar_height,
                }),
                dimmed,
            });
        }
    }

    let Some(decoration) = decoration else {
        return;
    };
    if let Some(state) = &decoration.binding {
        commands.push(DrawCommand::BindingMarker {
            id: id.clone(),
            state: state.clone(),
            bounds: transform.rect_to_screen(&Rect {
                width: MARKER_WIDTH.min(rect.width),
                ..rect
            }),
        });
    }
    if decoration.selected {
        commands.push(DrawCommand::Selection {
            id: id.clone(),
            bounds: Bounds::new(
                point(
                    bounds.origin.x - px(SELECTION_GAP),
                    bounds.origin.y - px(SELECTION_GAP),
                ),
                size(
                    bounds.size.width + px(2.0 * SELECTION_GAP),
                    bounds.size.height + px(2.0 * SELECTION_GAP),
                ),
            ),
            corner_radius: corner_radius + px(SELECTION_GAP),
        });
    }
    if decoration.notes > 0 {
        let bounds = transform.rect_to_screen(&Rect {
            x: rect.right() - BADGE_INSET - BADGE_SIZE,
            y: rect.y + BADGE_INSET,
            width: BADGE_SIZE,
            height: BADGE_SIZE,
        });
        commands.push(DrawCommand::NoteBadge {
            id: id.clone(),
            bounds,
        });
        commands.push(DrawCommand::NoteCount {
            id: id.clone(),
            text: note_count_text(decoration.notes).into(),
            bounds,
        });
    }
}

/// The count on a note badge: the number, or `9+` above nine.
pub fn note_count_text(count: u32) -> String {
    if count > 9 {
        "9+".to_string()
    } else {
        count.to_string()
    }
}

/// The theme colors the canvas paints with.
#[derive(Clone, Copy, Debug)]
pub struct CanvasColors {
    pub box_fill: Hsla,
    pub header: Hsla,
    pub border: Hsla,
    pub edge: Hsla,
    pub text: Hsla,
    pub title_bar: Hsla,
    pub icon: Hsla,
    pub badge: Hsla,
    pub binding_ok: Hsla,
    pub binding_moved: Hsla,
    pub binding_stale: Hsla,
    pub selection: Hsla,
}

impl CanvasColors {
    pub fn from_theme(cx: &App) -> Self {
        let theme = cx.theme();
        let colors = theme.colors();
        let status = theme.status();
        Self {
            box_fill: colors.elevated_surface_background,
            header: colors.element_background,
            border: colors.border,
            edge: colors.text_muted,
            text: colors.text,
            title_bar: colors.text_muted,
            icon: colors.icon_muted,
            badge: colors.text_accent,
            binding_ok: status.success,
            binding_moved: status.warning,
            binding_stale: status.error,
            selection: colors.text_accent,
        }
    }

    fn binding(&self, state: &BindingState) -> Hsla {
        match state {
            BindingState::Ok => self.binding_ok,
            BindingState::Moved => self.binding_moved,
            BindingState::Stale | BindingState::Other(_) => self.binding_stale,
        }
    }
}

fn dim(color: Hsla, dimmed: bool) -> Hsla {
    if dimmed { color.opacity(DIMMED) } else { color }
}

/// Paints `plan` in the canvas at `bounds`, shaping titles through `cache`.
pub fn submit(
    plan: &PaintPlan,
    bounds: Bounds<Pixels>,
    cache: &mut TextCache<ShapedLine>,
    window: &mut Window,
    cx: &mut App,
) {
    let colors = CanvasColors::from_theme(cx);
    let origin = bounds.origin;
    let shift = |p: gpui::Point<Pixels>| p + origin;
    let shift_bounds = |b: Bounds<Pixels>| Bounds::new(b.origin + origin, b.size);
    let font = window.text_style().font();
    window.with_content_mask(Some(ContentMask { bounds }), |window| {
        for command in &plan.commands {
            match command {
                DrawCommand::Edge { stroke, runs, .. } => {
                    let dash: Vec<Pixels> = stroke.dash().iter().map(|d| px(*d)).collect();
                    for run in runs {
                        let mut builder = PathBuilder::stroke(px(EDGE_WIDTH));
                        // An empty dash array would divide by zero in the tessellator.
                        if !dash.is_empty() {
                            builder = builder.dash_array(&dash);
                        }
                        builder.move_to(shift(run[0]));
                        for p in &run[1..] {
                            builder.line_to(shift(*p));
                        }
                        if let Some(path) = builder.build().log_err() {
                            window.paint_path(path, colors.edge);
                        }
                    }
                }
                DrawCommand::Arrowhead { points, .. } => {
                    let mut builder = PathBuilder::fill();
                    builder.add_polygon(&points.map(shift), true);
                    if let Some(path) = builder.build().log_err() {
                        window.paint_path(path, colors.edge);
                    }
                }
                DrawCommand::Box {
                    bounds,
                    corner_radius,
                    header,
                    dashed_border,
                    end_caps,
                    filled,
                    dimmed,
                    ..
                } => {
                    let body = shift_bounds(*bounds);
                    let background = if *filled {
                        dim(colors.box_fill, *dimmed)
                    } else {
                        transparent_black()
                    };
                    let border_style = if *dashed_border {
                        BorderStyle::Dashed
                    } else {
                        BorderStyle::Solid
                    };
                    window.paint_quad(quad(
                        body,
                        *corner_radius,
                        background,
                        px(BORDER_WIDTH),
                        dim(colors.border, *dimmed),
                        border_style,
                    ));
                    if let Some(header) = header {
                        window.paint_quad(fill(shift_bounds(*header), dim(colors.header, *dimmed)));
                    }
                    if let Some(depth) = end_caps {
                        paint_end_caps(body, *depth, dim(colors.border, *dimmed), window);
                    }
                }
                DrawCommand::Icon {
                    icon,
                    bounds,
                    dimmed,
                    ..
                } => {
                    window
                        .paint_svg(
                            shift_bounds(*bounds),
                            icon.path().as_ref().to_string().into(),
                            None,
                            TransformationMatrix::unit(),
                            dim(colors.icon, *dimmed),
                            cx,
                        )
                        .log_err();
                }
                DrawCommand::Title {
                    id,
                    text,
                    bucket,
                    font_size,
                    origin: line_origin,
                    line_height,
                    clip,
                    dimmed,
                } => {
                    let color = dim(colors.text, *dimmed);
                    let line = cache.get_or_shape(id, *bucket, *dimmed, text, || {
                        let run = TextRun {
                            len: text.len(),
                            font: font.clone(),
                            color,
                            background_color: None,
                            underline: None,
                            strikethrough: None,
                        };
                        window
                            .text_system()
                            .shape_line(text.clone(), *font_size, &[run], None)
                    });
                    let mask = ContentMask {
                        bounds: shift_bounds(*clip),
                    };
                    window.with_content_mask(Some(mask), |window| {
                        line.paint(
                            shift(*line_origin),
                            *line_height,
                            TextAlign::Left,
                            None,
                            window,
                            cx,
                        )
                        .log_err();
                    });
                }
                DrawCommand::TitleBar { bounds, dimmed, .. } => {
                    let radius = bounds.size.height / 2.0;
                    window.paint_quad(
                        fill(shift_bounds(*bounds), dim(colors.title_bar, *dimmed))
                            .corner_radii(radius),
                    );
                }
                DrawCommand::NoteBadge { bounds, .. } => {
                    let radius = bounds.size.height / 2.0;
                    window
                        .paint_quad(fill(shift_bounds(*bounds), colors.badge).corner_radii(radius));
                }
                DrawCommand::NoteCount { text, bounds, .. } => {
                    let font_size = bounds.size.height * NOTE_COUNT_FONT_RATIO;
                    if font_size >= px(NOTE_COUNT_MIN_FONT) {
                        let run = TextRun {
                            len: text.len(),
                            font: font.clone(),
                            color: colors.box_fill,
                            background_color: None,
                            underline: None,
                            strikethrough: None,
                        };
                        let line =
                            window
                                .text_system()
                                .shape_line(text.clone(), font_size, &[run], None);
                        let at = point(
                            shift_bounds(*bounds).origin.x + (bounds.size.width - line.width) / 2.0,
                            shift_bounds(*bounds).origin.y,
                        );
                        line.paint(at, bounds.size.height, TextAlign::Left, None, window, cx)
                            .log_err();
                    }
                }
                DrawCommand::Selection {
                    bounds,
                    corner_radius,
                    ..
                } => {
                    window.paint_quad(quad(
                        shift_bounds(*bounds),
                        *corner_radius,
                        transparent_black(),
                        px(SELECTION_WIDTH),
                        colors.selection,
                        BorderStyle::Solid,
                    ));
                }
                DrawCommand::BindingMarker { state, bounds, .. } => {
                    window.paint_quad(
                        fill(shift_bounds(*bounds), colors.binding(state)).corner_radii(Corners {
                            top_left: px(1.0),
                            top_right: px(0.0),
                            bottom_right: px(0.0),
                            bottom_left: px(1.0),
                        }),
                    );
                }
            }
        }
    });
}

/// The two round ends of a queue: a full ellipse at the left end and the visible half of one at
/// the right, each reaching `depth` into the body.
fn paint_end_caps(body: Bounds<Pixels>, depth: Pixels, color: Hsla, window: &mut Window) {
    let radii = point(depth, body.size.height / 2.0);
    let top = body.origin.y;
    let bottom = body.origin.y + body.size.height;
    let left = body.origin.x + depth;
    let right = body.origin.x + body.size.width - depth;
    let mut builder = PathBuilder::stroke(px(BORDER_WIDTH));
    builder.move_to(point(left, top));
    builder.arc_to(radii, px(0.0), false, false, point(left, bottom));
    builder.arc_to(radii, px(0.0), false, false, point(left, top));
    builder.move_to(point(right, top));
    builder.arc_to(radii, px(0.0), false, true, point(right, bottom));
    if let Some(path) = builder.build().log_err() {
        window.paint_path(path, color);
    }
}

#[cfg(test)]
#[path = "paint_tests.rs"]
mod tests;
