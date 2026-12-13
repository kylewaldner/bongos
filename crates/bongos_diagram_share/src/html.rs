//! The html part of a shared diagram: one self-contained file with its own
//! styles, script and data, and no reference to anything outside it.

use crate::snapshot::{ColorScheme, SharedSnapshot};

const VIEWER_JS: &str = include_str!("viewer.js");
const VIEWER_CSS: &str = include_str!("viewer.css");

/// What goes into the file.
#[derive(Clone, Debug, PartialEq)]
pub struct HtmlDocument {
    pub title: String,
    /// The diagram as an svg element, embedded as given.
    pub svg: String,
    /// The light scheme, then the dark one.
    pub schemes: [ColorScheme; 2],
    pub snapshot: SharedSnapshot,
}

fn escape_html(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            c => out.push(c),
        }
    }
    out
}

/// A value inside a style block; nothing that could end the block or the declaration.
fn css_value(value: &str) -> String {
    value
        .chars()
        .filter(|c| !matches!(c, '<' | '>' | '&' | ';' | '{' | '}' | '\\' | '"' | '\''))
        .collect()
}

fn scheme_declarations(scheme: &ColorScheme) -> String {
    let fields = [
        ("box-fill", &scheme.box_fill),
        ("header", &scheme.header),
        ("border", &scheme.border),
        ("edge", &scheme.edge),
        ("text", &scheme.text),
        ("title-bar", &scheme.title_bar),
        ("icon", &scheme.icon),
        ("badge", &scheme.badge),
        ("binding-ok", &scheme.binding_ok),
        ("binding-moved", &scheme.binding_moved),
        ("binding-stale", &scheme.binding_stale),
        ("selection", &scheme.selection),
        ("sticky", &scheme.sticky),
        ("label-background", &scheme.label_background),
    ];
    let mut out = String::new();
    for (name, value) in fields {
        out.push_str(&format!("--bd-{name}:{};", css_value(value)));
    }
    out
}

fn payload(snapshot: &SharedSnapshot) -> String {
    let json = serde_json::to_string(snapshot).unwrap_or_else(|_| "null".to_string());
    json.replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026")
}

/// Renders the document; the same input gives the same bytes.
pub fn render(document: &HtmlDocument) -> String {
    let title = escape_html(&document.title);
    let light = scheme_declarations(&document.schemes[0]);
    let dark = scheme_declarations(&document.schemes[1]);
    let data = payload(&document.snapshot);
    format!(
        "<!DOCTYPE html>\n\
<html lang=\"en\">\n\
<head>\n\
<meta charset=\"utf-8\">\n\
<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'\">\n\
<meta name=\"viewport\" content=\"width=device-width, initial-scale=1\">\n\
<title>{title}</title>\n\
<style>\n:root{{{light}}}\n@media (prefers-color-scheme: dark){{:root{{{dark}}}}}\n{css}</style>\n\
</head>\n\
<body>\n\
<div id=\"bd-stage\">\n{svg}\n</div>\n\
<aside id=\"bd-panel\" hidden>\n\
<button id=\"bd-close\" type=\"button\" aria-label=\"Close\">x</button>\n\
<h2 id=\"bd-title\"></h2>\n\
<div id=\"bd-content\"></div>\n\
</aside>\n\
<script type=\"application/json\" id=\"bongos-data\">{data}</script>\n\
<script>\n{js}</script>\n\
</body>\n\
</html>\n",
        css = VIEWER_CSS,
        svg = document.svg,
        js = VIEWER_JS,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snapshot::{NoteSection, ShareBinding, ShareBox, ShareNote};

    const NS: &str = "http://www.w3.org/2000/svg";
    const LINK: &str = "https://github.com/o/r/blob/sha/a.rs#L1-L2";

    fn document() -> HtmlDocument {
        let scheme = |c: &str| ColorScheme {
            box_fill: c.into(),
            header: c.into(),
            border: c.into(),
            edge: c.into(),
            text: c.into(),
            title_bar: c.into(),
            icon: c.into(),
            badge: c.into(),
            binding_ok: c.into(),
            binding_moved: c.into(),
            binding_stale: c.into(),
            selection: c.into(),
            sticky: c.into(),
            label_background: c.into(),
        };
        HtmlDocument {
            title: "A <b> & \"c\"".into(),
            svg: format!(
                "<svg xmlns=\"{NS}\" viewBox=\"0 0 10 10\"><rect class=\"box\" data-id=\"a\" fill=\"url(#g)\"/></svg>"
            ),
            schemes: [scheme("#111111"), scheme("#eeeeee")],
            snapshot: SharedSnapshot {
                title: "Flow".into(),
                boxes: vec![ShareBox {
                    id: "a".into(),
                    label: "A".into(),
                    text: "t".into(),
                    binding: Some(ShareBinding {
                        path: "a.rs".into(),
                        start_line: 1,
                        end_line: 2,
                        url: Some(LINK.into()),
                    }),
                }],
                notes: vec![ShareNote {
                    box_id: Some("a".into()),
                    sections: vec![
                        NoteSection {
                            heading: "Why".into(),
                            body: "x </script><b> & y".into(),
                            agent: true,
                        },
                        NoteSection {
                            heading: "Me".into(),
                            body: "hi".into(),
                            agent: false,
                        },
                    ],
                }],
                ..Default::default()
            },
        }
    }

    fn payload_of(html: &str) -> &str {
        let open = "<script type=\"application/json\" id=\"bongos-data\">";
        let start = html.find(open).unwrap() + open.len();
        let end = start + html[start..].find("</script>").unwrap();
        &html[start..end]
    }

    #[test]
    fn nothing_is_loaded_from_outside() {
        let html = render(&document());
        assert!(!html.contains("src="));
        assert!(!html.contains("@import"));
        assert!(!html.contains("<link"));
        assert!(!html.contains("<image"));
        for (i, _) in html.match_indices("url(") {
            assert!(html[i..].starts_with("url(#"), "bad url at {i}");
        }
    }

    #[test]
    fn only_the_namespace_and_the_permalink_are_urls() {
        let html = render(&document()).replace("http-equiv", "");
        let allowed = html.matches(NS).count() + html.matches(LINK).count();
        assert_eq!(html.matches("http").count(), allowed);
        assert_eq!(html.matches(NS).count(), 1);
        assert_eq!(html.matches(LINK).count(), 1);
    }

    #[test]
    fn the_policy_and_escaped_title_are_present() {
        let html = render(&document());
        assert!(html.contains("<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; style-src 'unsafe-inline'; script-src 'unsafe-inline'\">"));
        assert!(html.contains("<title>A &lt;b&gt; &amp; &quot;c&quot;</title>"));
    }

    #[test]
    fn a_closing_script_tag_in_a_note_stays_in_the_payload() {
        let html = render(&document());
        assert_eq!(html.matches("</script>").count(), 2);
        assert_eq!(html.matches("<script").count(), 2);
        assert!(!payload_of(&html).contains("</script>"));
        assert!(!payload_of(&html).contains('<'));
    }

    #[test]
    fn only_a_box_takes_pointer_events_so_what_is_drawn_over_it_does_not_swallow_clicks() {
        let html = render(&document());
        let none = html
            .find("#bd-stage svg * { pointer-events: none; }")
            .unwrap();
        let box_rule = html
            .find("#bd-stage svg rect.box[data-id] { pointer-events: all;")
            .unwrap();
        assert!(none < box_rule, "the box rule comes after the blanket one");
    }

    #[test]
    fn agent_sections_are_marked() {
        let html = render(&document());
        assert!(payload_of(&html).contains("\"agent\":true"));
        assert!(payload_of(&html).contains("\"agent\":false"));
        assert!(html.matches("agent-badge").count() >= 2);
    }

    #[test]
    fn both_schemes_are_present() {
        let html = render(&document());
        assert!(html.contains("@media (prefers-color-scheme: dark)"));
        assert!(html.contains(":root{--bd-box-fill:#111111;"));
        assert!(html.contains("{:root{--bd-box-fill:#eeeeee;"));
        assert_eq!(html.matches("--bd-label-background:").count(), 2);
    }

    #[test]
    fn the_payload_parses_back_to_the_snapshot() {
        let document = document();
        let html = render(&document);
        let parsed: SharedSnapshot = serde_json::from_str(payload_of(&html)).unwrap();
        assert_eq!(parsed, document.snapshot);
    }

    #[test]
    fn rendering_is_deterministic() {
        assert_eq!(render(&document()), render(&document()));
    }
}
