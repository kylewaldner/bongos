//! The minimap (`diagram: toggle minimap`): a small overview of the whole diagram in a corner of
//! the canvas, painted from the same grid index as the canvas, with the part the canvas shows
//! outlined. It is off until it is toggled on; whether it shows is kept in the diagram's entry of
//! the view state file (see [`crate::view_state`]) so it is back when the tab opens again. A click
//! on the minimap moves the canvas so that point is in the middle of it.

use bongos_diagram_model::layout::{Point, Rect};
use gpui::{
    App, Bounds, Context, Hsla, IntoElement, MouseButton, MouseDownEvent, Pixels, Size, div, fill,
    point, prelude::*, px, size,
};
use theme::ActiveTheme as _;

use crate::paint::{CanvasScene, ViewportTransform};
use crate::view::{DiagramView, clamp_zoom, scene_bounds};
use crate::view_state;

/// The size of the minimap, in pixels.
pub const WIDTH: f32 = 180.0;
pub const HEIGHT: f32 = 120.0;
/// The room between the minimap's edge and the diagram in it, and between the minimap and the
/// canvas's corner, in pixels.
pub const PADDING: f32 = 6.0;
pub const MARGIN: f32 = 8.0;

/// The actions of the minimap, by name.
pub const MINIMAP_ACTIONS: &[&str] = &["diagram::ToggleMinimap"];

/// How the diagram is drawn small: the one scale for both axes, and where the diagram's bounds
/// start in the minimap.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MinimapLayout {
    bounds: Rect,
    scale: f64,
    /// Where the top-left corner of the bounds is, in pixels from the minimap's.
    offset: (f64, f64),
}

impl MinimapLayout {
    /// The layout of `bounds` (the diagram's) fitted in a minimap of `size`, centered. `None`
    /// when there is nothing to show.
    pub fn new(bounds: Option<Rect>, size: Size<Pixels>) -> Option<Self> {
        let bounds = bounds?;
        let room_x = f64::from(size.width) - 2.0 * f64::from(PADDING);
        let room_y = f64::from(size.height) - 2.0 * f64::from(PADDING);
        if !(room_x > 0.0 && room_y > 0.0 && bounds.width.is_finite() && bounds.height.is_finite())
        {
            return None;
        }
        let scale = (room_x / bounds.width.max(1.0)).min(room_y / bounds.height.max(1.0));
        let offset = (
            (f64::from(size.width) - bounds.width * scale) / 2.0,
            (f64::from(size.height) - bounds.height * scale) / 2.0,
        );
        Some(Self {
            bounds,
            scale,
            offset,
        })
    }

    /// The diagram's bounds the layout shows.
    pub fn bounds(&self) -> Rect {
        self.bounds
    }

    /// Where the diagram point `p` is in the minimap.
    pub fn to_minimap(&self, p: Point) -> gpui::Point<Pixels> {
        point(
            px(((p.x - self.bounds.x) * self.scale + self.offset.0) as f32),
            px(((p.y - self.bounds.y) * self.scale + self.offset.1) as f32),
        )
    }

    /// Where the diagram rectangle `rect` is in the minimap.
    pub fn rect_to_minimap(&self, rect: &Rect) -> Bounds<Pixels> {
        Bounds::new(
            self.to_minimap(Point::new(rect.x, rect.y)),
            size(
                px((rect.width * self.scale) as f32),
                px((rect.height * self.scale) as f32),
            ),
        )
    }

    /// The diagram point at `at`, a point of the minimap in pixels from its top-left corner.
    pub fn to_diagram(&self, at: gpui::Point<Pixels>) -> Point {
        Point::new(
            self.bounds.x + (f64::from(at.x) - self.offset.0) / self.scale,
            self.bounds.y + (f64::from(at.y) - self.offset.1) / self.scale,
        )
    }
}

/// What a frame of the minimap paints, in pixels from its top-left corner.
#[derive(Clone, Debug, PartialEq)]
pub struct MinimapPlan {
    pub boxes: Vec<Bounds<Pixels>>,
    /// The part of the diagram the canvas shows.
    pub viewport: Bounds<Pixels>,
}

/// The plan of the minimap of `scene` in a minimap of `size`, for the canvas at `transform` of
/// `canvas` size. The boxes come from the scene's grid index.
pub fn plan(
    scene: &CanvasScene,
    transform: &ViewportTransform,
    canvas: Size<Pixels>,
    size: Size<Pixels>,
) -> Option<MinimapPlan> {
    let layout = MinimapLayout::new(scene_bounds(scene), size)?;
    let boxes = scene
        .index()
        .boxes_in(&layout.bounds())
        .into_iter()
        .filter_map(|index| scene.boxes.get(index))
        .map(|scene_box| layout.rect_to_minimap(&scene_box.rect))
        .collect();
    Some(MinimapPlan {
        boxes,
        viewport: layout.rect_to_minimap(&transform.visible(canvas)),
    })
}

/// `transform` moved so the diagram point under `at` (a point of the minimap, from its top-left
/// corner) is in the middle of a canvas of `canvas` size; the zoom stays.
pub fn pan_to(
    transform: &ViewportTransform,
    layout: &MinimapLayout,
    at: gpui::Point<Pixels>,
    canvas: Size<Pixels>,
) -> ViewportTransform {
    let target = layout.to_diagram(at);
    let zoom = clamp_zoom(transform.zoom);
    ViewportTransform::new(
        Point::new(
            target.x - f64::from(canvas.width) / (2.0 * zoom),
            target.y - f64::from(canvas.height) / (2.0 * zoom),
        ),
        zoom,
    )
}

/// The colors the minimap paints with, from the theme.
#[derive(Clone, Copy)]
struct Colors {
    background: Hsla,
    border: Hsla,
    boxes: Hsla,
    viewport: Hsla,
}

impl Colors {
    fn from_theme(cx: &App) -> Self {
        let colors = cx.theme().colors();
        Self {
            background: colors.elevated_surface_background,
            border: colors.border,
            boxes: colors.text_muted,
            viewport: colors.text_accent,
        }
    }
}

impl DiagramView {
    /// Whether the minimap shows.
    pub fn minimap_shown(&self) -> bool {
        self.minimap
    }

    /// `diagram: toggle minimap`: shows or hides the minimap and keeps that for the next time the
    /// tab opens.
    pub fn toggle_minimap(&mut self, cx: &mut Context<Self>) {
        self.set_minimap_shown(!self.minimap, cx);
    }

    pub fn set_minimap_shown(&mut self, shown: bool, cx: &mut Context<Self>) {
        if self.minimap == shown {
            return;
        }
        self.minimap = shown;
        let path = self.state_file(cx);
        let slug = self.row().slug;
        cx.background_spawn(async move {
            if let Err(error) = view_state::write_minimap(&path, &slug, shown) {
                log::warn!("could not write the view state {}: {error}", path.display());
            }
        })
        .detach();
        cx.notify();
    }

    /// Where the minimap was last painted, in window coordinates.
    pub fn minimap_bounds(&self) -> Bounds<Pixels> {
        self.minimap_bounds.get()
    }

    /// A click at `position` (in the window) on the minimap moves the canvas to that point.
    /// False when the minimap does not show or the click is outside it.
    pub fn minimap_click(&mut self, position: gpui::Point<Pixels>, cx: &mut Context<Self>) -> bool {
        let bounds = self.minimap_bounds.get();
        if !self.minimap || !bounds.contains(&position) {
            return false;
        }
        let Some(layout) = MinimapLayout::new(scene_bounds(self.scene()), bounds.size) else {
            return false;
        };
        let transform = pan_to(
            &self.transform(),
            &layout,
            position - bounds.origin,
            self.viewport.get().size,
        );
        self.set_transform(transform, cx);
        true
    }

    /// The minimap in the bottom-right corner of the canvas; `None` while it is hidden.
    pub(crate) fn render_minimap(&self, cx: &Context<Self>) -> Option<impl IntoElement + use<>> {
        if !self.minimap {
            return None;
        }
        let colors = Colors::from_theme(cx);
        let scene = self.scene.clone();
        let transform = self.transform();
        let canvas_size = self.viewport.get().size;
        let painted = self.minimap_bounds.clone();
        Some(
            div()
                .absolute()
                .right(px(MARGIN))
                .bottom(px(MARGIN))
                .w(px(WIDTH))
                .h(px(HEIGHT))
                .border_1()
                .border_color(colors.border)
                .bg(colors.background)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, event: &MouseDownEvent, window, cx| {
                        window.prevent_default();
                        this.minimap_click(event.position, cx);
                        cx.stop_propagation();
                    }),
                )
                .child(
                    gpui::canvas(
                        |_, _, _| {},
                        move |bounds, (), window, _| {
                            painted.set(bounds);
                            let Some(plan) = plan(&scene, &transform, canvas_size, bounds.size)
                            else {
                                return;
                            };
                            let shift = |rect: Bounds<Pixels>| {
                                Bounds::new(rect.origin + bounds.origin, rect.size)
                            };
                            for rect in &plan.boxes {
                                window.paint_quad(fill(shift(*rect), colors.boxes.opacity(0.6)));
                            }
                            window.paint_quad(gpui::outline(
                                shift(plan.viewport),
                                colors.viewport,
                                gpui::BorderStyle::Solid,
                            ));
                        },
                    )
                    .size_full(),
                ),
        )
    }
}

/// Registers this part of diagrams.
pub fn register(_cx: &mut App) {}

#[cfg(test)]
#[path = "minimap_tests.rs"]
mod tests;
