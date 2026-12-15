//! The summary part of a shared diagram.

use crate::snapshot::SharedSnapshot;

/// What the summary is shown for.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SummaryMode {
    /// The diagram is written to a file.
    Export,
    /// The diagram is sent to Claude; `update` is the artifact to replace.
    Publish { update: Option<String> },
}

/// The plain text a user reads before anything leaves the machine. It holds
/// every string of the snapshot.
pub fn render(snapshot: &SharedSnapshot, mode: &SummaryMode) -> String {
    let mut lines: Vec<String> = Vec::new();
    lines.push(format!("Diagram: {}", snapshot.title));
    lines.push(format!("Kind: {}", snapshot.kind));
    lines.push(format!("Direction: {}", snapshot.direction));

    let bindings = snapshot
        .boxes
        .iter()
        .filter(|b| b.binding.is_some())
        .count();
    let sections: usize = snapshot.notes.iter().map(|n| n.sections.len()).sum();
    let agent_sections = snapshot
        .notes
        .iter()
        .flat_map(|n| &n.sections)
        .filter(|s| s.agent)
        .count();
    lines.push(format!("Boxes: {}", snapshot.boxes.len()));
    lines.push(format!("Bindings: {bindings}"));
    lines.push(format!(
        "Notes: {} ({sections} sections, {agent_sections} by an agent)",
        snapshot.notes.len()
    ));

    if let Some(commit) = permalink_commit(snapshot) {
        lines.push(match commit {
            Some(commit) => format!("Bindings link to GitHub at commit {commit}"),
            None => "Bindings link to GitHub".to_string(),
        });
    }

    if !snapshot.arrows.is_empty() {
        lines.push(String::new());
        lines.push("Arrow labels".to_string());
        for arrow in &snapshot.arrows {
            lines.push(format!("- {}: {}", arrow.id, arrow.label));
        }
    }

    if !snapshot.boxes.is_empty() {
        lines.push(String::new());
        lines.push("Boxes".to_string());
        for b in &snapshot.boxes {
            lines.push(format!("- {}: {}", b.id, b.label));
            if !b.text.is_empty() {
                lines.push(format!("  text: {}", b.text));
            }
            if let Some(binding) = &b.binding {
                let range = if binding.start_line == binding.end_line {
                    format!("{}:{}", binding.path, binding.start_line)
                } else {
                    format!(
                        "{}:{}-{}",
                        binding.path, binding.start_line, binding.end_line
                    )
                };
                match &binding.url {
                    Some(url) => lines.push(format!("  binding: {range} {url}")),
                    None => lines.push(format!("  binding: {range}")),
                }
            }
        }
    }

    if sections > 0 {
        lines.push(String::new());
        lines.push("Notes".to_string());
        for note in &snapshot.notes {
            let target = note.box_id.as_deref().unwrap_or("diagram");
            for section in &note.sections {
                let marker = if section.agent { " (agent)" } else { "" };
                lines.push(format!("- {target}: {}{marker}", section.heading));
                for line in section.body.lines() {
                    lines.push(format!("  {line}"));
                }
            }
        }
    }

    if let SummaryMode::Publish { update } = mode {
        lines.push(String::new());
        lines.push(
            "This will be sent to Claude and published as an artifact. Artifacts are private until you share them from Claude."
                .to_string(),
        );
        if let Some(url) = update {
            lines.push(format!("Update existing artifact {url}"));
        }
    }

    lines.join("\n")
}

/// `None` when no binding has a link; otherwise the short commit of the first
/// GitHub link, which is itself `None` when no link can be read.
fn permalink_commit(snapshot: &SharedSnapshot) -> Option<Option<String>> {
    let mut urls = snapshot
        .boxes
        .iter()
        .filter_map(|b| b.binding.as_ref()?.url.as_deref())
        .peekable();
    urls.peek()?;
    Some(urls.find_map(short_commit))
}

fn short_commit(url: &str) -> Option<String> {
    let rest = url.strip_prefix("https://github.com/")?;
    let (_, after) = rest.split_once("/blob/")?;
    let commit = after.split('/').next()?;
    if commit.is_empty() {
        return None;
    }
    Some(commit.chars().take(7).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snapshot::{NoteSection, ShareArrow, ShareBinding, ShareBox, ShareNote};

    fn binding(path: &str, start: u32, end: u32, url: Option<&str>) -> Option<ShareBinding> {
        Some(ShareBinding {
            path: path.into(),
            start_line: start,
            end_line: end,
            url: url.map(Into::into),
        })
    }

    fn boxed(id: &str, label: &str, text: &str, b: Option<ShareBinding>) -> ShareBox {
        ShareBox {
            id: id.into(),
            label: label.into(),
            text: text.into(),
            binding: b,
        }
    }

    fn section(heading: &str, body: &str, agent: bool) -> NoteSection {
        NoteSection {
            heading: heading.into(),
            body: body.into(),
            agent,
        }
    }

    fn snapshot(url: Option<&str>) -> SharedSnapshot {
        SharedSnapshot {
            title: "Request flow".into(),
            kind: "flow".into(),
            direction: "down".into(),
            boxes: vec![
                boxed(
                    "b1",
                    "Parse",
                    "reads the input",
                    binding("src/parse.rs", 10, 40, url),
                ),
                boxed(
                    "b2",
                    "Check",
                    "validates",
                    binding("src/check.rs", 7, 7, None),
                ),
                boxed("b3", "Run", "executes the plan", None),
                boxed("b4", "Reply", "", None),
            ],
            notes: vec![
                ShareNote {
                    box_id: None,
                    sections: vec![section("Overview", "line one\nline two", false)],
                },
                ShareNote {
                    box_id: Some("b2".into()),
                    sections: vec![
                        section("Why", "because", false),
                        section("Risk", "agent wrote this", true),
                    ],
                },
            ],
            arrows: vec![ShareArrow {
                id: "e1".into(),
                label: "on success".into(),
            }],
        }
    }

    const URL: &str = "https://github.com/o/r/blob/0123456789abcdef/src/parse.rs#L10-L40";

    #[test]
    fn four_box_snapshot_lists_everything_with_counts() {
        let text = render(&snapshot(None), &SummaryMode::Export);
        for expected in [
            "Diagram: Request flow",
            "Boxes: 4",
            "Bindings: 2",
            "Notes: 2 (3 sections, 1 by an agent)",
            "- b1: Parse",
            "text: reads the input",
            "- b4: Reply",
            "src/parse.rs:10-40",
            "src/check.rs:7",
            "- diagram: Overview",
            "  line one",
            "  line two",
            "- b2: Why",
            "  because",
            "- e1: on success",
            "- b2: Risk (agent)",
            "  agent wrote this",
        ] {
            assert!(text.contains(expected), "missing {expected:?} in\n{text}");
        }
        assert!(!text.contains("src/check.rs:7-7"));
        assert!(!text.contains("- diagram: Overview (agent)"));
    }

    #[test]
    fn every_payload_string_appears() {
        for url in [None, Some(URL), Some("not a url")] {
            let snap = snapshot(url);
            let text = render(&snap, &SummaryMode::Export);
            let mut strings = Vec::new();
            collect(&serde_json::to_value(&snap).unwrap(), &mut strings);
            assert!(strings.len() > 10);
            for s in strings {
                if s.contains('\n') {
                    for line in s.lines() {
                        assert!(text.contains(line), "missing {line:?} in\n{text}");
                    }
                } else {
                    assert!(text.contains(&s), "missing {s:?} in\n{text}");
                }
            }
        }
    }

    fn collect(value: &serde_json::Value, out: &mut Vec<String>) {
        match value {
            serde_json::Value::String(s) => out.push(s.clone()),
            serde_json::Value::Array(items) => items.iter().for_each(|v| collect(v, out)),
            serde_json::Value::Object(map) => map.values().for_each(|v| collect(v, out)),
            _ => {}
        }
    }

    #[test]
    fn publish_adds_the_claude_line_and_update_adds_the_url() {
        let snap = snapshot(None);
        let claude = "This will be sent to Claude and published as an artifact. Artifacts are private until you share them from Claude.";
        let export = render(&snap, &SummaryMode::Export);
        assert!(!export.contains("Claude"));
        assert!(!export.contains("Update existing artifact"));

        let publish = render(&snap, &SummaryMode::Publish { update: None });
        assert!(publish.lines().any(|l| l == claude));
        assert!(!publish.contains("Update existing artifact"));

        let update = render(
            &snap,
            &SummaryMode::Publish {
                update: Some("https://claude.example/a/1".into()),
            },
        );
        assert!(update.lines().any(|l| l == claude));
        assert!(
            update
                .lines()
                .any(|l| l == "Update existing artifact https://claude.example/a/1")
        );
    }

    #[test]
    fn the_permalink_line_appears_only_with_a_binding_url() {
        let without = render(&snapshot(None), &SummaryMode::Export);
        assert!(!without.contains("link to GitHub"));

        let with = render(&snapshot(Some(URL)), &SummaryMode::Export);
        assert!(
            with.lines()
                .any(|l| l == "Bindings link to GitHub at commit 0123456")
        );

        let unparsed = render(&snapshot(Some("not a url")), &SummaryMode::Export);
        assert!(unparsed.lines().any(|l| l == "Bindings link to GitHub"));
        assert!(!unparsed.contains("at commit"));
    }
}
