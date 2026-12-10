//! Export to SVG and PNG: the SVG of a sketch, of a selection and of a review diagram, the PNG's
//! size, and what an export does about a path that is taken. No window: the SVG is asserted as text.

use bongos_diagram_model::{
    BindingState, Diagram, DiagramMeta, Edge, EdgeMeta, EdgeStyle, Kind, Node, NodeMeta, NodeRole,
    NodeType,
};
use gpui::{black, hsla, white};
use ui::IconName;

use super::{
    ColorMode, ExportFormat, ExportScope, Target, check_target, default_path, png_of, resolve_path,
    schemes_of, svg_of, svg_of_with, write_export,
};
use crate::paint::{CanvasColors, CanvasScene, Decoration, Decorations, css_color, scheme_vars};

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

fn translucent_colors() -> CanvasColors {
    CanvasColors {
        border: hsla(0.0, 0.0, 0.5, 0.5),
        sticky: hsla(0.12, 0.8, 0.3, 0.25),
        ..colors()
    }
}

/// Every box kind, a sticky, a group with a child and a collapsed group with a hidden child, every
/// arrow style and one without, with notes, a binding and a dimmed box.
fn everything() -> (Diagram, Decorations) {
    let kinds = [
        Kind::Class,
        Kind::Function,
        Kind::Step,
        Kind::Queue,
        Kind::External,
        Kind::Service,
        Kind::Db,
    ];
    let mut nodes: Vec<Node> = kinds
        .into_iter()
        .enumerate()
        .map(|(i, kind)| node(&format!("k{i}"), i as i64 * 220, Some(kind)))
        .collect();
    let mut sticky = node("sticky", 0, None);
    sticky.y = 300;
    sticky.bongos = Some(NodeMeta {
        role: Some(NodeRole::Sticky),
        ..NodeMeta::default()
    });
    nodes.push(sticky);
    let mut open = Node::new("open", NodeType::Group, 0, 500, 500, 240);
    open.text = Some("# Open group".to_string());
    let mut child = node("child", 20, None);
    child.y = 540;
    child.bongos = Some(NodeMeta {
        parent: Some("open".to_string()),
        ..NodeMeta::default()
    });
    let mut closed = Node::new("closed", NodeType::Group, 700, 500, 300, 200);
    closed.text = Some("# Closed group".to_string());
    closed.bongos = Some(NodeMeta {
        collapsed: Some(true),
        ..NodeMeta::default()
    });
    let mut hidden = node("hidden", 720, None);
    hidden.y = 540;
    hidden.bongos = Some(NodeMeta {
        parent: Some("closed".to_string()),
        ..NodeMeta::default()
    });
    nodes.extend([open, child, closed, hidden]);
    let diagram = Diagram {
        bongos: Some(DiagramMeta::default()),
        nodes,
        edges: vec![
            edge("e1", "k0", "k1", Some(EdgeStyle::Call), Some("one")),
            edge("e2", "k1", "k2", Some(EdgeStyle::Async), None),
            edge("e3", "k2", "k3", Some(EdgeStyle::Data), None),
            edge("e4", "k3", "k4", None, None),
            edge("e5", "k0", "hidden", Some(EdgeStyle::Call), None),
        ],
        ..Diagram::default()
    };
    let mut decorations = Decorations::new();
    decorations.insert(
        "k1".to_string(),
        Decoration {
            notes: 3,
            binding: Some(BindingState::Moved),
            dimmed: true,
            selected: true,
        },
    );
    decorations.insert(
        "k5".to_string(),
        Decoration {
            notes: 0,
            binding: Some(BindingState::Ok),
            dimmed: false,
            selected: false,
        },
    );
    (diagram, decorations)
}

fn everything_svg(mode: ColorMode, colors: &CanvasColors) -> String {
    let (diagram, decorations) = everything();
    svg_of_with(
        &CanvasScene::freeform(&diagram),
        &decorations,
        &ExportScope::Whole,
        colors,
        "Test Mono",
        &icons,
        mode,
    )
    .expect("something to export")
    .svg
}

#[test]
fn literal_mode_is_what_svg_of_writes() {
    let (diagram, decorations) = everything();
    let scene = CanvasScene::freeform(&diagram);
    let plain = svg_of(
        &scene,
        &decorations,
        &ExportScope::Whole,
        &colors(),
        "Test Mono",
        &icons,
    )
    .unwrap();
    assert_eq!(plain.svg, everything_svg(ColorMode::Literal, &colors()));
}

fn has_hex_color(svg: &str) -> bool {
    let bytes = svg.as_bytes();
    (0..bytes.len()).any(|i| {
        bytes[i] == b'#'
            && bytes.len() >= i + 7
            && bytes[i + 1..i + 7].iter().all(u8::is_ascii_hexdigit)
    })
}

#[test]
fn variable_svg_has_no_literal_color() {
    for palette in [colors(), translucent_colors()] {
        let svg = everything_svg(ColorMode::Variables, &palette);
        assert!(svg.contains("var(--bd-"), "colors are variables");
        assert!(!has_hex_color(&svg), "no #rrggbb");
        for forbidden in [
            "rgb(",
            "rgba(",
            "fill-opacity",
            "stroke-opacity",
            "fill=\"#",
            "stroke=\"#",
            "white",
            "black",
        ] {
            assert!(!svg.contains(forbidden), "{forbidden} in the variable SVG");
        }
        assert!(svg.contains("opacity:0.35"), "the dimmed box");
        assert!(svg.contains("color:var(--bd-icon)"), "the icons");
        assert!(svg.starts_with("<svg xmlns=\"http://www.w3.org/2000/svg\""));
    }
}

/// `svg` without the attributes that carry colors and opacity.
fn without_color_attributes(svg: &str) -> String {
    let mut out = svg.to_string();
    for name in [
        "fill",
        "stroke",
        "style",
        "fill-opacity",
        "stroke-opacity",
        "opacity",
    ] {
        let open = format!(" {name}=\"");
        while let Some(at) = out.find(&open) {
            let value = at + open.len();
            let end = value + out[value..].find('"').expect("a closed attribute");
            out.replace_range(at..=end, "");
        }
    }
    out
}

#[test]
fn variable_svg_has_the_literal_svgs_structure() {
    for palette in [colors(), translucent_colors()] {
        let literal = without_color_attributes(&everything_svg(ColorMode::Literal, &palette));
        let variables = without_color_attributes(&everything_svg(ColorMode::Variables, &palette));
        assert_eq!(literal, variables);
        for class in [
            "box",
            "edge",
            "arrowhead",
            "icon",
            "title",
            "title-bar",
            "badge",
            "binding",
            "caps",
            "header",
            "edge-label",
        ] {
            assert!(literal.contains(&format!("class=\"{class}\"")), "{class}");
        }
    }
}

#[test]
fn every_box_has_its_id() {
    let (diagram, _) = everything();
    for mode in [ColorMode::Literal, ColorMode::Variables] {
        let svg = everything_svg(mode, &colors());
        let boxes = svg.matches("<rect class=\"box\"").count();
        assert_eq!(boxes, svg.matches("<rect class=\"box\" data-id=\"").count());
        // Eleven boxes are shown: the hidden child of the collapsed group is not.
        assert_eq!(boxes, diagram.nodes.len() - 1);
        for id in ["k0", "sticky", "open", "child", "closed"] {
            assert!(
                svg.contains(&format!("<rect class=\"box\" data-id=\"{id}\"")),
                "{id}"
            );
        }
        assert!(!svg.contains("data-id=\"hidden\""));
    }
}

#[test]
fn css_colors_are_hex_rgba_or_clear() {
    assert_eq!(css_color(white()), "#ffffff");
    assert_eq!(
        css_color(hsla(0.0, 0.0, 1.0, 0.5)),
        "rgba(255, 255, 255, 0.5)"
    );
    assert_eq!(css_color(hsla(0.0, 0.0, 1.0, 0.0)), "rgba(0, 0, 0, 0)");
}

#[test]
fn a_scheme_defines_all_fourteen_variables() {
    for palette in [colors(), translucent_colors()] {
        let scheme = palette.to_scheme();
        let vars = scheme_vars(&scheme);
        assert_eq!(vars.len(), 14);
        let mut names: Vec<_> = vars.iter().map(|(name, _)| *name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), 14);
        for (name, value) in vars {
            assert!(name.starts_with("--bd-") && !name.contains('_'), "{name}");
            assert!(!value.is_empty(), "{name}");
        }
        assert_eq!(scheme.label_background, "#000000");
    }
    let scheme = translucent_colors().to_scheme();
    assert_eq!(scheme.border, "rgba(128, 128, 128, 0.5)");
    // Every variable the SVG uses is one of the scheme's.
    let svg = everything_svg(ColorMode::Variables, &colors());
    let known: Vec<_> = scheme_vars(&scheme).iter().map(|(name, _)| *name).collect();
    for used in svg.split("var(").skip(1) {
        let name = used.split(')').next().unwrap();
        assert!(known.contains(&name), "{name}");
    }
}

#[gpui::test]
fn schemes_come_from_the_named_themes_or_the_bundled_defaults(cx: &mut gpui::TestAppContext) {
    use std::cell::RefCell;
    use theme::ActiveTheme as _;
    let current = cx.update(|cx| {
        theme::init(theme::LoadThemes::JustBase, cx);
        let current = cx.theme().clone();
        assert_eq!(
            CanvasColors::from_theme(cx).to_scheme(),
            CanvasColors::from_theme_ref(&current).to_scheme()
        );
        current
    });
    let expected = CanvasColors::from_theme_ref(&current).to_scheme();

    let asked = RefCell::new(Vec::new());
    let lookup = |name: &str| {
        asked.borrow_mut().push(name.to_string());
        None
    };
    let dynamic = settings::ThemeSelection::Dynamic {
        mode: settings::ThemeAppearanceMode::System,
        light: settings::ThemeName("Mine Light".into()),
        dark: settings::ThemeName("Mine Dark".into()),
    };
    let both = schemes_of(Some(&dynamic), &lookup, &current);
    assert_eq!(
        both,
        [expected.clone(), expected.clone()],
        "nothing found: the current theme"
    );
    assert_eq!(
        *asked.borrow(),
        vec![
            "Mine Light".to_string(),
            settings::DEFAULT_LIGHT_THEME.to_string(),
            "Mine Dark".to_string(),
            settings::DEFAULT_DARK_THEME.to_string(),
        ]
    );

    asked.borrow_mut().clear();
    let one = settings::ThemeSelection::Static(settings::ThemeName("Only".into()));
    schemes_of(Some(&one), &lookup, &current);
    assert_eq!(
        *asked.borrow(),
        vec![
            settings::DEFAULT_LIGHT_THEME.to_string(),
            settings::DEFAULT_DARK_THEME.to_string(),
        ],
        "a single named theme falls back to the bundled defaults"
    );
    for scheme in &both {
        assert_eq!(
            scheme_vars(scheme)
                .iter()
                .filter(|(_, v)| v.is_empty())
                .count(),
            0
        );
    }
}
