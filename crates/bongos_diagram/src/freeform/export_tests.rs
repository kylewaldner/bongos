//! Export to SVG and PNG: the SVG of a sketch, of a selection and of a review diagram, the PNG's
//! size, and what an export does about a path that is taken. No window: the SVG is asserted as text.

use bongos_diagram_model::{
    Diagram, DiagramMeta, Edge, EdgeMeta, EdgeStyle, Kind, Node, NodeMeta, NodeType,
};
use gpui::{black, hsla, white};
use ui::IconName;

use super::{
    ExportFormat, ExportScope, Target, check_target, default_path, png_of, resolve_path, svg_of,
    write_export,
};
use crate::paint::{CanvasColors, CanvasScene, Decorations};

fn colors() -> CanvasColors {
    let grey = hsla(0.0, 0.0, 0.5, 1.0);
    CanvasColors {
        box_fill: hsla(0.0, 0.0, 0.2, 1.0),
        header: hsla(0.0, 0.0, 0.3, 1.0),
        border: grey,
        edge: grey,
        text: white(),
        title_bar: grey,
        icon: white(),
        badge: hsla(0.6, 0.8, 0.6, 1.0),
        binding_ok: hsla(0.3, 0.8, 0.5, 1.0),
        binding_moved: hsla(0.1, 0.8, 0.5, 1.0),
        binding_stale: hsla(0.0, 0.8, 0.5, 1.0),
        selection: hsla(0.6, 0.8, 0.6, 1.0),
        sticky: hsla(0.12, 0.8, 0.3, 1.0),
        label_background: black(),
    }
}

const ICON: &str = r#"<svg width="16" height="16" viewBox="0 0 16 16" fill="none" xmlns="http://www.w3.org/2000/svg"><path d="M2 2H14V14H2Z" stroke="white" stroke-width="1.2"/></svg>"#;

fn icons(_: IconName) -> Option<String> {
    Some(ICON.to_string())
}

fn node(id: &str, x: i64, kind: Option<Kind>) -> Node {
    let mut node = Node::new(id, NodeType::Text, x, 0, 160, 60);
    node.text = Some(format!("# Box {id}"));
    node.bongos = kind.map(|kind| NodeMeta {
        kind: Some(kind),
        ..NodeMeta::default()
    });
    node
}

fn edge(id: &str, from: &str, to: &str, style: Option<EdgeStyle>, label: Option<&str>) -> Edge {
    let mut edge = Edge::new(id, from, to);
    edge.label = label.map(str::to_string);
    edge.bongos = style.map(|style| EdgeMeta {
        style: Some(style),
        ..EdgeMeta::default()
    });
    edge
}

/// Three boxes in a row, the middle one a function (it has an icon); an async arrow with a label
/// from the first to the second and a data arrow from the second to the third.
fn sketch() -> Diagram {
    Diagram {
        bongos: Some(DiagramMeta::default()),
        nodes: vec![
            node("a", 0, None),
            node("b", 300, Some(Kind::Function)),
            node("c", 600, None),
        ],
        edges: vec![
            edge("ab", "a", "b", Some(EdgeStyle::Async), Some("calls")),
            edge("bc", "b", "c", Some(EdgeStyle::Data), None),
        ],
        ..Diagram::default()
    }
}

fn export_of(scene: &CanvasScene, scope: &ExportScope) -> super::SvgExport {
    svg_of(
        scene,
        &Decorations::new(),
        scope,
        &colors(),
        "Test Mono",
        &icons,
    )
    .expect("something to export")
}

#[test]
fn export_svg_has_a_shape_per_box_a_path_per_arrow_and_every_text() {
    let scene = CanvasScene::freeform(&sketch());
    let svg = export_of(&scene, &ExportScope::Whole).svg;
    assert_eq!(svg.matches("<rect class=\"box\"").count(), 3);
    assert_eq!(svg.matches("<path class=\"edge\"").count(), 2);
    assert_eq!(
        svg.matches("stroke-dasharray=\"6 4\"").count(),
        1,
        "the async arrow"
    );
    assert_eq!(
        svg.matches("stroke-dasharray=\"1.5 3\"").count(),
        1,
        "the data arrow"
    );
    assert_eq!(svg.matches("<polygon class=\"arrowhead\"").count(), 2);
    for text in ["Box a", "Box b", "Box c", "calls"] {
        assert!(svg.contains(&format!(">{text}</text>")), "{text} is text");
    }
    assert!(svg.contains("font-family=\"Test Mono\""));
    assert_eq!(
        svg.matches("<g class=\"icon\"").count(),
        1,
        "the function's icon"
    );
    assert!(
        svg.contains("stroke=\"#ffffff\""),
        "the icon takes the theme's color"
    );
}

#[test]
fn export_selection_holds_only_the_selected_boxes_and_the_arrows_between_them() {
    let diagram = sketch();
    let scene = CanvasScene::freeform(&diagram);
    let scope = ExportScope::selection(&diagram, vec!["a".to_string(), "b".to_string()]);
    assert_eq!(
        scope,
        ExportScope::Selection {
            boxes: vec!["a".to_string(), "b".to_string()],
            edges: vec!["ab".to_string()],
        }
    );
    let whole = export_of(&scene, &ExportScope::Whole);
    let part = export_of(&scene, &scope);
    assert_eq!(part.svg.matches("<rect class=\"box\"").count(), 2);
    assert_eq!(part.svg.matches("<path class=\"edge\"").count(), 1);
    assert!(part.svg.contains(">calls</text>"));
    assert!(!part.svg.contains("Box c"));
    assert!(
        part.width < whole.width,
        "the bounds shrink to the selection"
    );

    let lone = ExportScope::selection(&diagram, vec!["a".to_string(), "c".to_string()]);
    let lone = export_of(&scene, &lone);
    assert_eq!(
        lone.svg.matches("<path class=\"edge\"").count(),
        0,
        "no arrow between a and c"
    );
    assert!(
        svg_of(
            &scene,
            &Decorations::new(),
            &ExportScope::selection(&diagram, Vec::new()),
            &colors(),
            "Test Mono",
            &icons
        )
        .is_none(),
        "an empty selection exports nothing"
    );
}

#[test]
fn export_png_is_the_bounds_times_the_scale() {
    let scene = CanvasScene::freeform(&sketch());
    let export = export_of(&scene, &ExportScope::Whole);
    for scale in [1, 2, 3] {
        let png = png_of(&export.svg, scale).expect("a PNG");
        let decoded = resvg::tiny_skia::Pixmap::decode_png(&png).expect("decodes");
        assert_eq!(decoded.width(), export.width * scale);
        assert_eq!(decoded.height(), export.height * scale);
    }
}

#[test]
fn export_path_asks_before_replacing_a_file() {
    let dir = tempfile::tempdir().unwrap();
    let task = dir.path();
    let default = default_path(task, "sketch", ExportFormat::Png);
    assert_eq!(default, task.join("exports").join("sketch.png"));
    assert_eq!(check_target(&default), Target::Free);

    let svg = export_of(&CanvasScene::freeform(&sketch()), &ExportScope::Whole).svg;
    let path = resolve_path(task, "exports/sketch", ExportFormat::Svg);
    assert_eq!(
        path,
        task.join("exports").join("sketch.svg"),
        "relative, with an extension"
    );
    assert_eq!(check_target(&path), Target::Free);
    write_export(&path, ExportFormat::Svg, &svg, 2).unwrap();
    assert_eq!(std::fs::read_to_string(&path).unwrap(), svg);
    assert_eq!(
        check_target(&path),
        Target::Replaces,
        "a file is there now: ask first"
    );
    assert_eq!(check_target(&task.join("exports")), Target::Directory);

    let absolute = task.join("elsewhere.png");
    assert_eq!(
        resolve_path(task, absolute.to_str().unwrap(), ExportFormat::Png),
        absolute
    );
    // Nothing but the file is left in the folder.
    let names: Vec<_> = std::fs::read_dir(task.join("exports"))
        .unwrap()
        .map(|entry| entry.unwrap().file_name())
        .collect();
    assert_eq!(names, vec![std::ffi::OsString::from("sketch.svg")]);
}

#[test]
fn export_works_on_a_review_diagram() {
    let diagram = Diagram {
        bongos: Some(DiagramMeta::default()),
        nodes: vec![
            node("a", 0, Some(Kind::Class)),
            node("b", 300, Some(Kind::Queue)),
            node("c", 600, Some(Kind::External)),
        ],
        edges: vec![edge("ab", "a", "b", Some(EdgeStyle::Async), None)],
        ..Diagram::default()
    };
    let scene = CanvasScene::new(&diagram);
    let svg = export_of(&scene, &ExportScope::Whole).svg;
    assert_eq!(svg.matches("<rect class=\"box\"").count(), 3);
    assert_eq!(svg.matches("<path class=\"edge\"").count(), 1);
    assert_eq!(
        svg.matches("stroke-dasharray=\"4 3\"").count(),
        1,
        "the external box's border"
    );
    assert_eq!(svg.matches("<g class=\"icon\"").count(), 3);
    assert!(svg.contains(">Box a</text>"));
    assert!(png_of(&svg, 2).is_ok());
}
