//! The state of a diagram tab as `diagram: dump state` writes it down, a child of [`super`] so it
//! reaches the tab's state: the view, every box (where it is on screen, its binding and its
//! notes), the search going on, the suggestion ghosts and the minimap.

use gpui::{App, Window};
use serde_json::{Value, json};

use super::DiagramView;

impl DiagramView {
    /// Whether the keys go to the tab or to something in it.
    pub fn has_keyboard(&self, window: &Window, cx: &App) -> bool {
        self.focus_handle.contains_focused(window, cx)
    }

    /// The state of the tab as JSON. Positions are in window pixels, as last painted.
    pub fn dump_json(&self) -> Value {
        let viewport = self.viewport.get();
        let transform = self.transform();
        let diagram = self.shown.as_ref().or(self.diagram.as_ref());
        let boxes: Vec<Value> = diagram
            .map(|diagram| {
                diagram
                    .nodes
                    .iter()
                    .map(|node| {
                        let meta = node.bongos.as_ref();
                        let live = self.live_bindings().get(&node.id);
                        let rect = self
                            .scene
                            .boxes
                            .iter()
                            .find(|scene_box| scene_box.id.as_ref() == node.id)
                            .map(|scene_box| scene_box.rect);
                        let screen = rect.map(|rect| {
                            let at = transform.to_screen(bongos_diagram_model::layout::Point::new(
                                rect.x + rect.width / 2.0,
                                rect.y + rect.height / 2.0,
                            ));
                            let at = viewport.origin + at;
                            json!({ "x": f64::from(at.x), "y": f64::from(at.y) })
                        });
                        json!({
                            "id": node.id,
                            "title": node.title(),
                            "x": rect.map(|rect| rect.x),
                            "y": rect.map(|rect| rect.y),
                            "width": rect.map(|rect| rect.width),
                            "height": rect.map(|rect| rect.height),
                            "visible": rect.is_some(),
                            "screen": screen,
                            "parent": meta.and_then(|meta| meta.parent.clone()),
                            "collapsed": meta.is_some_and(|meta| meta.is_collapsed()),
                            "pinned": meta.is_some_and(|meta| meta.is_pinned()),
                            "path": meta.and_then(|meta| meta.code.as_ref()).map(|code| code.path.clone()),
                            "start_line": meta.and_then(|meta| meta.code.as_ref()).map(|code| code.start_line),
                            "end_line": meta.and_then(|meta| meta.code.as_ref()).map(|code| code.end_line),
                            "stored_state": meta.and_then(|meta| meta.code.as_ref()).map(|code| format!("{:?}", code.state()).to_lowercase()),
                            "live": live.map(|live| format!("{:?}", live.resolution.state()).to_lowercase()),
                            "moved_to": live.and_then(|live| match live.resolution {
                                bongos_diagram_model::resolve::Resolution::Moved { start_line, end_line } => Some(json!([start_line, end_line])),
                                _ => None,
                            }),
                            "note": meta.and_then(|meta| meta.note.clone()),
                            "notes": self.notes.count(&node.id),
                            "selected": self.selected.as_deref() == Some(node.id.as_str()),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let unattached: Vec<&str> = self
            .notes
            .unattached
            .iter()
            .map(|row| row.path.as_str())
            .collect();
        json!({
            "slug": self.row.slug,
            "zoom": transform.zoom,
            "pan": { "x": transform.pan.x, "y": transform.pan.y },
            "viewport": {
                "x": f64::from(viewport.origin.x),
                "y": f64::from(viewport.origin.y),
                "width": f64::from(viewport.size.width),
                "height": f64::from(viewport.size.height),
            },
            "boxes": self.scene.boxes.len(),
            "all_boxes": boxes.len(),
            "edges": self.scene.edges.len(),
            "box_list": boxes,
            "selected": self.selected,
            "load_error": self.load_error,
            "error": self.error,
            "notice": self.notice,
            "click_mode": self.click_mode.map(crate::review_clicks::mode_name),
            "notes_open": self.notes_open,
            "notes_total": self.notes.total(),
            "unattached": unattached,
            "focus_strip": self.focus_strip,
            "mode": format!("{:?}", self.mode).to_lowercase(),
            "freeform": {
                "file": diagram.is_some_and(|diagram| diagram.is_freeform()),
                "unwritten": self.freeform.commit.unwritten(),
            },
            "moved_boxes": self.live_bindings().moved().len(),
            "search": self.search.as_ref().map(|search| json!({
                "string": search.string(),
                "regexp": search.is_regexp(),
                "failing": search.is_failing(),
                "prompt": search.prompt(),
                "current_box": search.current_box(),
            })),
            "ghosts": self.ghosts.dump_json(),
            "minimap": {
                "shown": self.minimap,
                "painted_width": f64::from(self.minimap_bounds.get().size.width),
                "painted_height": f64::from(self.minimap_bounds.get().size.height),
            },
        })
    }
}

/// `diagram: dump state` in a debug build also writes the dump to `<logs>/diagram-state.json`.
pub fn write_file(dump: &Value, _cx: &App) -> std::io::Result<()> {
    if !cfg!(debug_assertions) {
        return Ok(());
    }
    let path = paths::logs_dir().join("diagram-state.json");
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    std::fs::write(
        &path,
        serde_json::to_string_pretty(dump).unwrap_or_default(),
    )
}
