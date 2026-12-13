//! The snapshot of a diagram to publish or export: its boxes, bindings and notes in the shape of
//! `bongos_diagram_share::snapshot`. It is the only producer of the data a published page or an
//! HTML export holds, so the share rule is applied here and nowhere else.
//!
//! A note is in a snapshot only when the diagram is shared and the task's manifest resolves the
//! note as shared ([`shared_note`], the rule the agent api follows). A note reached through a
//! symbolic link, a note that cannot be read and every note of a task whose manifest cannot be read
//! are left out. Each note is read once per build, and only after the rule allowed it; nothing is
//! written. A human-only diagram, and every diagram of a task whose manifest cannot be read, is
//! refused for publishing ([`Refusal::HumanOnly`]), and the refusal holds its snapshot without
//! notes, which a local HTML export may still write. A box on a note file that is not shared is
//! labeled with its id, never its file name ([`share_label`]), and a note's header line is left
//! out of its text.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::fmt;
use std::path::Path;

use bongos_diagram_model::merge::unattached_notes;
use bongos_diagram_model::notes::{find_header, note_path};
use bongos_diagram_model::{Diagram, Node, NodeRole};
use bongos_diagram_share::snapshot::{
    NoteSection, ShareArrow, ShareBinding, ShareBox, ShareNote, SharedSnapshot,
};
use bongos_work_model::artifacts::{manifest_visibility, normalize};
use bongos_work_model::layout::{ARTIFACTS_FILE, NOTES_DIR, TASK_FILE};
use bongos_work_model::store::Task as WorkTask;
use bongos_work_model::{ArtifactsFile, Visibility};

use crate::notes;
use crate::paint::{Decoration, Decorations};
use crate::store::artifacts::{shared_note, task_default};
use crate::store::disk::canvas_key;

/// Why a diagram is not published.
#[derive(Clone, Debug, PartialEq)]
pub enum Refusal {
    /// The diagram is human-only. Holds its snapshot without any note, for a local HTML export.
    HumanOnly(Box<SharedSnapshot>),
}

impl fmt::Display for Refusal {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::HumanOnly(_) => write!(f, "This diagram is human-only, so it is not published"),
        }
    }
}

impl std::error::Error for Refusal {}

/// Which notes of the diagram `slug` the task's manifest shares.
#[derive(Clone, Debug)]
pub struct ShareRules {
    slug: String,
    /// `Err` when the manifest could not be read: then no note is shared.
    manifest: Result<Option<ArtifactsFile>, String>,
    default: Visibility,
}

impl ShareRules {
    pub fn new(
        slug: &str,
        manifest: Result<Option<ArtifactsFile>, String>,
        default: Visibility,
    ) -> Self {
        Self {
            slug: slug.to_string(),
            manifest,
            default,
        }
    }

    /// The rules of the diagram `slug` of `task`. A manifest with an error badge, or one on disk
    /// that never parsed, counts as unreadable, since its last good parse may be out of date.
    pub fn of_task(task: &WorkTask, slug: &str) -> Self {
        let badged = badged(task, ARTIFACTS_FILE);
        let unparsed = task.hashes.contains_key(ARTIFACTS_FILE) && task.artifacts.is_none();
        let manifest = if badged || unparsed {
            Err(format!("{ARTIFACTS_FILE} could not be read"))
        } else {
            Ok(task.artifacts.clone())
        };
        Self::new(slug, manifest, share_default(task))
    }

    /// The visibility of the diagram itself under these rules.
    pub(crate) fn diagram_visibility(&self) -> Visibility {
        match &self.manifest {
            Ok(manifest) => {
                manifest_visibility(manifest.as_ref(), &canvas_key(&self.slug), self.default)
            }
            Err(_) => Visibility::HumanOnly,
        }
    }

    /// Whether the manifest hides `path`: it lists the path as human-only, or it cannot be read.
    /// A path it does not list is not hidden by this (the caller decides what else counts).
    fn hides(&self, path: &str) -> bool {
        let Ok(manifest) = &self.manifest else {
            return true;
        };
        let key = normalize(path);
        manifest
            .iter()
            .flat_map(|manifest| manifest.artifacts.iter())
            .filter(|entry| normalize(&entry.path) == key)
            .any(|entry| entry.visibility.unwrap_or(self.default) == Visibility::HumanOnly)
    }

    /// Whether the manifest could be read. When it could not, neither the diagram nor any note is
    /// shared, since the canvas's own entry may be out of date too.
    pub fn readable(&self) -> bool {
        self.manifest.is_ok()
    }

    /// Whether the note `note` (its path relative to the task's directory) is shared.
    pub fn shares(&self, note: &str) -> bool {
        match &self.manifest {
            Ok(manifest) => shared_note(&self.slug, manifest.as_ref(), self.default, note),
            Err(_) => false,
        }
    }
}

/// Whether `task` has an error badge on its file `name`.
fn badged(task: &WorkTask, name: &str) -> bool {
    task.errors
        .iter()
        .any(|error| error.path.file_name() == Some(OsStr::new(name)))
}

/// The visibility a file the manifest does not list gets: the task's default for new files, but
/// human-only when its `task.toml` has an error badge, since the last good parse's default may be
/// out of date.
fn share_default(task: &WorkTask) -> Visibility {
    if badged(task, TASK_FILE) {
        Visibility::HumanOnly
    } else {
        task_default(task)
    }
}

/// The text of a note the share rule allowed, and the box it belongs to (`None`: the diagram's).
/// Only [`read_shared_notes`] makes one, so every note a snapshot holds passed the rule.
#[derive(Clone, Debug, PartialEq)]
pub struct NoteText {
    box_id: Option<String>,
    text: String,
}

/// The box of `diagram` that owns the note `path`: the one that names it, else the one whose id
/// is its file name, as [`notes::read_notes`] decides.
fn owner<'a>(diagram: &'a Diagram, slug: &str, path: &str) -> Option<&'a Node> {
    let named = |node: &&Node| {
        node.bongos
            .as_ref()
            .and_then(|meta| meta.note.as_deref())
            .is_some_and(|note| note == path)
    };
    diagram.nodes.iter().find(named).or_else(|| {
        diagram
            .nodes
            .iter()
            .find(|node| notes::valid_box_id(&node.id) && note_path(slug, &node.id) == path)
    })
}

/// The shared notes of `diagram`, the diagram of `rules` in the task in `task_dir`, in the order
/// of their boxes and then the diagram's own. A note is read only when `rules` share it and it is
/// reached through no symbolic link ([`notes::agent_note_file`]); each is read once, and one that
/// cannot be read is left out. Reads the disk; call it off the main thread. The caller checks
/// that the diagram is shared (see [`snapshot_of`]).
pub fn read_shared_notes(task_dir: &Path, diagram: &Diagram, rules: &ShareRules) -> Vec<NoteText> {
    let slug = rules.slug.as_str();
    let mut paths = BTreeSet::new();
    if let Ok(entries) = std::fs::read_dir(task_dir.join(NOTES_DIR).join(slug)) {
        for entry in entries.flatten() {
            if let Some(name) = entry.file_name().to_str() {
                paths.insert(format!("{NOTES_DIR}/{slug}/{name}"));
            }
        }
    }
    paths.extend(
        diagram
            .nodes
            .iter()
            .filter_map(|node| node.bongos.as_ref()?.note.clone()),
    );
    paths.extend(unattached_notes(diagram));

    let mut found: Vec<(usize, NoteText)> = Vec::new();
    for path in paths {
        if !rules.shares(&path) {
            continue;
        }
        let Some(file) = notes::agent_note_file(task_dir, &path) else {
            continue;
        };
        let Ok(text) = std::fs::read_to_string(&file) else {
            continue;
        };
        let owner = owner(diagram, slug, &path);
        let order = owner
            .and_then(|node| diagram.nodes.iter().position(|other| other.id == node.id))
            .unwrap_or(usize::MAX);
        found.push((
            order,
            NoteText {
                box_id: owner.map(|node| node.id.clone()),
                text,
            },
        ));
    }
    found.sort_by_key(|(order, _)| *order);
    found.into_iter().map(|(_, note)| note).collect()
}

/// The sections of a note's text, split at its `## ` headings outside code fences. The text before
/// the first heading is a section with an empty heading, left out when it is blank. A heading that
/// ends in `(agent)` marks an agent's section, and the marker is taken off the heading. The text
/// is kept as written, never rendered.
pub fn sections(text: &str) -> Vec<NoteSection> {
    fn finish(section: NoteSection, sections: &mut Vec<NoteSection>) {
        let body = section.body.trim_end().trim_start_matches(['\n', '\r']);
        if !section.heading.is_empty() || section.agent || !body.trim().is_empty() {
            sections.push(NoteSection {
                body: body.to_string(),
                ..section
            });
        }
    }
    let mut sections = Vec::new();
    let mut current = NoteSection::default();
    let mut fenced = false;
    for line in text.lines() {
        let trimmed = line.trim_start();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            fenced = !fenced;
        } else if !fenced && let Some(heading) = line.strip_prefix("## ") {
            let heading = heading.trim();
            let (heading, agent) = match heading.strip_suffix("(agent)") {
                Some(rest) => (rest.trim_end(), true),
                None => (heading, false),
            };
            let previous = std::mem::replace(
                &mut current,
                NoteSection {
                    heading: heading.to_string(),
                    body: String::new(),
                    agent,
                },
            );
            finish(previous, &mut sections);
            continue;
        }
        current.body.push_str(line);
        current.body.push('\n');
    }
    finish(current, &mut sections);
    sections
}

/// The text of a note without its header line ([`find_header`]: the line after the `# ` title
/// naming the diagram, the box and its bound code and hunks), which is bookkeeping for the editor
/// and not for a published page. A note without a header is kept as it is.
fn without_header(text: &str) -> String {
    let Some((span, _)) = find_header(text) else {
        return text.to_string();
    };
    let rest = &text[span.end..];
    let rest = rest
        .strip_prefix("\r\n")
        .or_else(|| rest.strip_prefix('\n'))
        .unwrap_or(rest);
    format!("{}{rest}", &text[..span.start])
}

/// Whether the path `file` of a file box may name a note: it has a `notes` folder anywhere in it
/// (the task's notes folder in any spelling, `./notes/x.md`, an absolute path or one through
/// `..`). A code folder that happens to be named `notes` is counted too, which only costs it its
/// label.
fn note_like(file: &str) -> bool {
    file.split(['/', '\\'])
        .any(|name| name.eq_ignore_ascii_case(NOTES_DIR))
}

/// The label of `node` in the snapshot: its title ([`notes::box_title`]). The title of a file box
/// is its file's path and that of a link box its url, and the name of a note file can say as much
/// as the note, so a box whose label is its file's path or its url gets its id as its label
/// instead when that path may name a note ([`note_like`]), the manifest lists it as human-only (or
/// cannot be read), or the box is a sticky, unless the diagram is `shared` and `rules` share the
/// note as written (the shared note's text is in the snapshot anyway). A file box on any other
/// file (code, a document outside the notes folder the manifest does not hide) keeps its path.
fn share_label(node: &Node, shared: bool, rules: &ShareRules) -> String {
    let label = notes::box_title(node);
    let Some(file) = node
        .file
        .as_deref()
        .or(node.url.as_deref())
        .filter(|file| *file == label)
    else {
        return label;
    };
    let sticky = node
        .bongos
        .as_ref()
        .is_some_and(|meta| meta.role == Some(NodeRole::Sticky));
    let private = sticky || note_like(file) || rules.hides(file);
    if !private || (shared && rules.shares(file)) {
        label
    } else {
        node.id.clone()
    }
}

/// The box of the snapshot for `node`: its label ([`share_label`]), the rest of a text box's text
/// as its text, and its code binding.
fn share_box(node: &Node, shared: bool, rules: &ShareRules) -> ShareBox {
    let text = node
        .text
        .as_deref()
        .and_then(|text| text.split_once('\n'))
        .map(|(_, rest)| rest.trim().to_string())
        .unwrap_or_default();
    ShareBox {
        id: node.id.clone(),
        label: share_label(node, shared, rules),
        text,
        binding: node
            .bongos
            .as_ref()
            .and_then(|meta| meta.code.as_ref())
            .map(|code| ShareBinding {
                path: code.path.clone(),
                start_line: code.start_line,
                end_line: code.end_line,
                url: None,
            }),
    }
}

/// The snapshot of `diagram` with `visibility`, holding `notes` (see [`read_shared_notes`]) without
/// their header lines. A human-only diagram holds no note whatever `notes` holds, and is refused
/// with that snapshot. `rules` decide which note file boxes keep their path as a label.
pub fn build(
    diagram: &Diagram,
    notes: Vec<NoteText>,
    visibility: Visibility,
    rules: &ShareRules,
) -> Result<SharedSnapshot, Refusal> {
    let shared = visibility == Visibility::Shared;
    let meta = diagram.bongos.as_ref();
    let mut snapshot = SharedSnapshot {
        title: meta.and_then(|meta| meta.title.clone()).unwrap_or_default(),
        kind: meta
            .and_then(|meta| meta.kind.as_ref())
            .map(|kind| kind.as_str().to_string())
            .unwrap_or_default(),
        direction: meta
            .and_then(|meta| meta.direction.as_ref())
            .map(|direction| direction.as_str().to_string())
            .unwrap_or_default(),
        boxes: diagram
            .nodes
            .iter()
            .map(|node| share_box(node, shared, rules))
            .collect(),
        notes: Vec::new(),
        arrows: diagram
            .edges
            .iter()
            .filter(|edge| !edge.label_text().is_empty())
            .map(|edge| ShareArrow {
                id: edge.id.clone(),
                label: edge.label_text().to_string(),
            })
            .collect(),
    };
    match visibility {
        Visibility::HumanOnly => Err(Refusal::HumanOnly(Box::new(snapshot))),
        Visibility::Shared => {
            snapshot.notes = notes
                .into_iter()
                .map(|note| ShareNote {
                    box_id: note.box_id,
                    sections: sections(&without_header(&note.text)),
                })
                .collect();
            Ok(snapshot)
        }
    }
}

/// The snapshot of the diagram `slug` of `task`, as it is now: [`build`] over the notes the
/// manifest shares, none at all for a human-only diagram, whose notes are not even read. A
/// manifest that cannot be read ([`ShareRules::of_task`]) makes the diagram human-only too: its
/// last good parse may still call a canvas shared that the owner has since hidden. Reads the disk;
/// call it off the main thread.
pub fn snapshot_of(
    task: &WorkTask,
    slug: &str,
    diagram: &Diagram,
) -> Result<SharedSnapshot, Refusal> {
    let rules = ShareRules::of_task(task, slug);
    let visibility = rules.diagram_visibility();
    let notes = match visibility {
        Visibility::Shared => read_shared_notes(&task.dir, diagram, &rules),
        Visibility::HumanOnly => Vec::new(),
    };
    build(diagram, notes, visibility, &rules)
}

/// The decorations an image of `snapshot` is drawn with: the notes badge of each box counts its
/// notes in the snapshot only, so a box whose notes are all human-only (a sticky card among them)
/// shows none. The binding markers and dimming of `tab`, the decorations of the open tab, are kept
/// for the boxes of the snapshot; nothing is selected.
pub fn decorations_for(snapshot: &SharedSnapshot, tab: &Decorations) -> Decorations {
    snapshot
        .boxes
        .iter()
        .map(|share_box| {
            let shown = tab.get(&share_box.id);
            let notes = snapshot
                .notes
                .iter()
                .filter(|note| note.box_id.as_deref() == Some(share_box.id.as_str()))
                .count() as u32;
            let decoration = Decoration {
                notes,
                binding: share_box
                    .binding
                    .as_ref()
                    .and(shown.and_then(|shown| shown.binding.clone())),
                dimmed: shown.is_some_and(|shown| shown.dimmed),
                selected: false,
            };
            (share_box.id.clone(), decoration)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;
    use std::path::Path;

    use bongos_diagram_model::{
        BindingState, CodeBinding, Diagram, DiagramMeta, Node, NodeMeta, NodeRole, NodeType,
    };
    use bongos_work_model::store::{FileError, Task as WorkTask};
    use bongos_work_model::{Artifact, ArtifactsFile, Extra, Visibility};
    use tempfile::TempDir;

    use super::*;
    use crate::store::artifacts::diagram_visibility;

    const SHARED: &str = "SENTINEL-SHARED-7f3a";
    const HIDDEN: &str = "SENTINEL-HIDDEN-41bc";
    const ORPHAN: &str = "SENTINEL-ORPHAN-9d02";
    const STICKY: &str = "SENTINEL-STICKY-c5e8";
    const SENTINELS: [&str; 4] = [SHARED, HIDDEN, ORPHAN, STICKY];

    fn text_box(id: &str, text: &str) -> Node {
        let mut node = Node::new(id, NodeType::Text, 0, 0, 100, 40);
        node.text = Some(text.to_string());
        node
    }

    fn diagram() -> Diagram {
        let mut parse = text_box("a", "Parse\nreads the input");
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
        let mut sticky = Node::new("sticky-1", NodeType::File, 200, 0, 200, 120);
        sticky.file = Some("notes/flow/sticky-1.md".into());
        sticky.bongos = Some(NodeMeta {
            role: Some(NodeRole::Sticky),
            ..NodeMeta::default()
        });
        Diagram {
            nodes: vec![parse, text_box("b", "Check"), sticky],
            bongos: Some(DiagramMeta {
                title: Some("Flow".into()),
                ..DiagramMeta::default()
            }),
            ..Diagram::default()
        }
    }

    fn entry(path: &str, visibility: Visibility) -> Artifact {
        Artifact {
            path: path.to_string(),
            description: String::new(),
            visibility: Some(visibility),
            extra: Extra::new(),
        }
    }

    /// A task in `dir` whose `task.toml` never parsed (new files are human-only) with `entries` as
    /// its manifest.
    fn task(dir: &Path, entries: Vec<Artifact>) -> WorkTask {
        WorkTask {
            slug: "task".into(),
            dir: dir.to_path_buf(),
            definition: None,
            pending: None,
            needs_conversion: false,
            done_hold: None,
            file: None,
            artifacts: Some(ArtifactsFile {
                artifacts: entries,
                ..ArtifactsFile::default()
            }),
            errors: Vec::new(),
            broken_edges: Vec::new(),
            files: BTreeMap::new(),
            hashes: BTreeMap::new(),
            children: Vec::new(),
        }
    }

    fn write_note(dir: &Path, name: &str, text: &str) {
        let notes = dir.join("notes/flow");
        std::fs::create_dir_all(&notes).unwrap();
        std::fs::write(notes.join(name), text).unwrap();
    }

    /// A shared diagram with a shared note on `a`, a human-only note on `b`, a human-only
    /// unattached note and a human-only sticky, each holding its own sentinel.
    fn mixed_task(dir: &Path) -> WorkTask {
        write_note(dir, "a.md", &format!("# Parse\n\n## Why\n{SHARED}\n"));
        write_note(dir, "b.md", &format!("# Check\n\n## Why\n{HIDDEN}\n"));
        write_note(dir, "orphan.md", &format!("# Gone\n\n{ORPHAN}\n"));
        write_note(dir, "sticky-1.md", &format!("{STICKY}\n"));
        task(
            dir,
            vec![
                entry(&canvas_key("flow"), Visibility::Shared),
                entry("notes/flow/a.md", Visibility::Shared),
                entry("notes/flow/b.md", Visibility::HumanOnly),
                entry("notes/flow/orphan.md", Visibility::HumanOnly),
                entry("notes/flow/sticky-1.md", Visibility::HumanOnly),
            ],
        )
    }

    /// Rules over a manifest that lists nothing, with shared as the default.
    fn open_rules() -> ShareRules {
        ShareRules::new("flow", Ok(None), Visibility::Shared)
    }

    fn leaked(text: &str) -> Vec<&'static str> {
        SENTINELS
            .into_iter()
            .filter(|sentinel| text.contains(sentinel))
            .collect()
    }

    #[test]
    fn only_shared_note_text_reaches_the_snapshot_and_its_decorations() {
        let temp = TempDir::new().unwrap();
        let task = mixed_task(temp.path());
        let snapshot = snapshot_of(&task, "flow", &diagram()).unwrap();
        let json = serde_json::to_string(&snapshot).unwrap();
        assert_eq!(leaked(&json), vec![SHARED]);
        assert_eq!(snapshot.notes.len(), 1);
        assert_eq!(snapshot.notes[0].box_id.as_deref(), Some("a"));

        let mut tab = Decorations::new();
        for id in ["a", "b", "sticky-1"] {
            tab.insert(
                id.to_string(),
                Decoration {
                    notes: 1,
                    binding: Some(BindingState::Ok),
                    dimmed: false,
                    selected: true,
                },
            );
        }
        let decorations = decorations_for(&snapshot, &tab);
        assert!(leaked(&format!("{decorations:?}")).is_empty());
        let notes_of = |id: &str| decorations.get(id).map(|decoration| decoration.notes);
        assert_eq!(notes_of("a"), Some(1));
        assert_eq!(notes_of("b"), Some(0));
        assert_eq!(notes_of("sticky-1"), Some(0));
        assert_eq!(
            decorations.get("a").and_then(|d| d.binding.clone()),
            Some(BindingState::Ok)
        );
        assert_eq!(decorations.get("b").and_then(|d| d.binding.clone()), None);
        assert!(decorations.values().all(|decoration| !decoration.selected));
    }

    #[test]
    fn a_human_only_diagram_is_refused_with_a_snapshot_without_notes() {
        let temp = TempDir::new().unwrap();
        let mut task = mixed_task(temp.path());
        if let Some(manifest) = task.artifacts.as_mut() {
            manifest.artifacts[0].visibility = Some(Visibility::HumanOnly);
        }
        let Err(Refusal::HumanOnly(snapshot)) = snapshot_of(&task, "flow", &diagram()) else {
            panic!("a human-only diagram was not refused");
        };
        assert!(snapshot.notes.is_empty());
        assert_eq!(snapshot.boxes.len(), 3);
        assert!(leaked(&serde_json::to_string(&snapshot).unwrap()).is_empty());
    }

    #[test]
    fn build_drops_notes_of_a_human_only_diagram() {
        let notes = vec![NoteText {
            box_id: Some("a".into()),
            text: format!("## Why\n{SHARED}\n"),
        }];
        let Err(Refusal::HumanOnly(snapshot)) =
            build(&diagram(), notes, Visibility::HumanOnly, &open_rules())
        else {
            panic!("a human-only diagram was not refused");
        };
        assert!(snapshot.notes.is_empty());
    }

    #[test]
    fn boxes_carry_their_label_text_and_binding() {
        let snapshot = build(&diagram(), Vec::new(), Visibility::Shared, &open_rules()).unwrap();
        assert_eq!(snapshot.title, "Flow");
        let parse = &snapshot.boxes[0];
        assert_eq!(
            (parse.id.as_str(), parse.label.as_str(), parse.text.as_str()),
            ("a", "Parse", "reads the input")
        );
        assert_eq!(
            parse.binding,
            Some(ShareBinding {
                path: "src/parse.rs".into(),
                start_line: 10,
                end_line: 40,
                url: None,
            })
        );
        assert_eq!(snapshot.boxes[1].binding, None);
    }

    #[test]
    fn notes_split_at_level_two_headings_and_mark_agent_sections() {
        let text = "# Title\nintro\n\n## Why\nbecause **bold**\n```\n## not a heading\n```\n## 2026-01-02 (agent)\nagent text\n";
        assert_eq!(
            sections(text),
            vec![
                NoteSection {
                    heading: String::new(),
                    body: "# Title\nintro".into(),
                    agent: false,
                },
                NoteSection {
                    heading: "Why".into(),
                    body: "because **bold**\n```\n## not a heading\n```".into(),
                    agent: false,
                },
                NoteSection {
                    heading: "2026-01-02".into(),
                    body: "agent text".into(),
                    agent: true,
                },
            ]
        );
    }

    #[test]
    fn no_notes_folder_gives_no_notes() {
        let temp = TempDir::new().unwrap();
        let task = task(
            temp.path(),
            vec![
                entry(&canvas_key("flow"), Visibility::Shared),
                entry("notes/flow/a.md", Visibility::Shared),
            ],
        );
        let snapshot = snapshot_of(&task, "flow", &diagram()).unwrap();
        assert!(snapshot.notes.is_empty());
    }

    #[test]
    fn an_unreadable_manifest_refuses_the_diagram_and_leaves_every_note_out() {
        let temp = TempDir::new().unwrap();
        let mut task = mixed_task(temp.path());
        task.errors.push(FileError {
            path: temp.path().join(ARTIFACTS_FILE),
            line: Some(3),
            reason: "expected a table".into(),
        });
        let Err(Refusal::HumanOnly(snapshot)) = snapshot_of(&task, "flow", &diagram()) else {
            panic!("a diagram of an unreadable manifest was not refused");
        };
        assert!(snapshot.notes.is_empty());
        assert!(leaked(&serde_json::to_string(&snapshot).unwrap()).is_empty());

        let rules = ShareRules::new("flow", Err("read failed".into()), Visibility::Shared);
        assert!(!rules.readable());
        assert!(read_shared_notes(temp.path(), &diagram(), &rules).is_empty());
    }

    #[test]
    fn a_stale_parse_saying_shared_with_an_error_badge_is_refused() {
        let temp = TempDir::new().unwrap();
        let mut task = mixed_task(temp.path());
        // The last good parse says the canvas is shared; the file on disk now fails to parse
        // (the owner's edit hiding it has a typo).
        assert_eq!(diagram_visibility(&task, "flow"), Visibility::Shared);
        task.errors.push(FileError {
            path: temp.path().join(ARTIFACTS_FILE),
            line: Some(1),
            reason: "invalid TOML".into(),
        });
        assert!(matches!(
            snapshot_of(&task, "flow", &diagram()),
            Err(Refusal::HumanOnly(_))
        ));
    }

    #[test]
    fn a_note_box_is_labeled_by_its_id_unless_its_note_is_shared() {
        const NAME: &str = "SENTINEL-NAME-e19d";
        let temp = TempDir::new().unwrap();
        let hidden = format!("notes/flow/{NAME}-plan.md");
        let sticky = format!("notes/flow/sticky-{NAME}.md");
        let mut task = task(
            temp.path(),
            vec![
                entry(&canvas_key("flow"), Visibility::Shared),
                entry(&hidden, Visibility::HumanOnly),
                entry(&sticky, Visibility::HumanOnly),
                entry("notes/flow/open.md", Visibility::Shared),
            ],
        );
        let file_box = |id: &str, file: &str, role: Option<NodeRole>| {
            let mut node = Node::new(id, NodeType::File, 0, 0, 100, 40);
            node.file = Some(file.to_string());
            node.bongos = role.map(|role| NodeMeta {
                role: Some(role),
                ..NodeMeta::default()
            });
            node
        };
        let diagram = Diagram {
            nodes: vec![
                file_box("n1", &hidden, None),
                file_box("n2", &format!("./{hidden}"), None),
                file_box("s1", &sticky, Some(NodeRole::Sticky)),
                file_box("n3", "notes/flow/open.md", None),
                file_box("c1", "src/main.rs", None),
            ],
            ..Diagram::default()
        };
        let snapshot = snapshot_of(&task, "flow", &diagram).unwrap();
        let json = serde_json::to_string(&snapshot).unwrap();
        assert!(!json.contains(NAME), "{json}");
        let decorations = decorations_for(&snapshot, &Decorations::new());
        assert!(!format!("{decorations:?}").contains(NAME));
        let labels: Vec<&str> = snapshot.boxes.iter().map(|b| b.label.as_str()).collect();
        assert_eq!(
            labels,
            vec!["n1", "n2", "s1", "notes/flow/open.md", "src/main.rs"]
        );

        if let Some(manifest) = task.artifacts.as_mut() {
            manifest.artifacts[0].visibility = Some(Visibility::HumanOnly);
        }
        let Err(Refusal::HumanOnly(refused)) = snapshot_of(&task, "flow", &diagram) else {
            panic!("a human-only diagram was not refused");
        };
        assert_eq!(refused.boxes[3].label, "n3");
        assert!(!serde_json::to_string(&refused).unwrap().contains(NAME));
    }

    #[test]
    fn a_link_to_a_note_and_a_hidden_artifact_are_labeled_by_their_id() {
        const NAME: &str = "SENTINEL-LINK-3a7c";
        let temp = TempDir::new().unwrap();
        let hidden = format!("docs/{NAME}.md");
        let task = task(
            temp.path(),
            vec![
                entry(&canvas_key("flow"), Visibility::Shared),
                entry(&hidden, Visibility::HumanOnly),
                entry("docs/open.md", Visibility::Shared),
            ],
        );
        let mut link = Node::new("l1", NodeType::Link, 0, 0, 100, 40);
        link.url = Some(format!("file:///work/Notes/flow/{NAME}.md"));
        let mut file = Node::new("f1", NodeType::File, 0, 0, 100, 40);
        file.file = Some(format!("./{hidden}"));
        let mut open = Node::new("f2", NodeType::File, 0, 0, 100, 40);
        open.file = Some("docs/open.md".into());
        let mut site = Node::new("l2", NodeType::Link, 0, 0, 100, 40);
        site.url = Some("https://example.com/docs".into());
        let diagram = Diagram {
            nodes: vec![link, file, open, site],
            ..Diagram::default()
        };
        let snapshot = snapshot_of(&task, "flow", &diagram).unwrap();
        let json = serde_json::to_string(&snapshot).unwrap();
        assert!(!json.contains(NAME), "{json}");
        let labels: Vec<&str> = snapshot.boxes.iter().map(|b| b.label.as_str()).collect();
        assert_eq!(
            labels,
            vec!["l1", "f1", "docs/open.md", "https://example.com/docs"]
        );
    }

    #[test]
    fn a_badged_task_file_makes_unlisted_files_human_only() {
        let temp = TempDir::new().unwrap();
        // Nothing lists the canvas; the last good parse of `task.toml` shared new files.
        let mut task = task(temp.path(), Vec::new());
        let file = bongos_work_model::parse_task(
            "schema = 1\nid = \"l1\"\ngoal = \"Backfill\"\nkind = \"pr-ship\"\nstatus = \"open\"\n\
             created = 2020-01-01T10:00:00Z\ndefault_visibility = \"shared\"\n",
        )
        .unwrap();
        assert_eq!(file.default_visibility, Visibility::Shared);
        task.file = Some(file);
        write_note(temp.path(), "a.md", &format!("## Why\n{SHARED}\n"));
        let snapshot = snapshot_of(&task, "flow", &diagram()).unwrap();
        assert_eq!(snapshot.notes.len(), 1);

        task.errors.push(FileError {
            path: temp.path().join(TASK_FILE),
            line: Some(2),
            reason: "invalid TOML".into(),
        });
        let Err(Refusal::HumanOnly(snapshot)) = snapshot_of(&task, "flow", &diagram()) else {
            panic!("a diagram of a badged task file was shared");
        };
        assert!(leaked(&serde_json::to_string(&snapshot).unwrap()).is_empty());
    }

    #[test]
    fn a_note_header_line_is_left_out_of_the_published_text() {
        let header = bongos_diagram_model::notes::NoteHeader {
            diagram: "diagrams/flow.canvas".into(),
            box_id: "a".into(),
            code: Some(("src/secret_path.rs".into(), 3, 9)),
            hunks: vec!["owner/repo#12 src/x.rs +1,2".into()],
        };
        let notes = vec![NoteText {
            box_id: Some("a".into()),
            text: format!(
                "# Parse\n{}\n\nintro\n\n## Why\n{SHARED}\n",
                header.render()
            ),
        }];
        let snapshot = build(&diagram(), notes, Visibility::Shared, &open_rules()).unwrap();
        let json = serde_json::to_string(&snapshot).unwrap();
        assert!(!json.contains("secret_path"), "{json}");
        assert!(!json.contains("owner/repo#12"), "{json}");
        let sections = &snapshot.notes[0].sections;
        assert_eq!(sections[0].body, "# Parse\n\nintro");
        assert_eq!(sections[1].body, SHARED);
        assert_eq!(without_header("no title\nbody\n"), "no title\nbody\n");
    }

    #[test]
    fn a_note_made_human_only_is_left_out_of_the_next_build() {
        let temp = TempDir::new().unwrap();
        let mut task = mixed_task(temp.path());
        assert_eq!(
            snapshot_of(&task, "flow", &diagram()).unwrap().notes.len(),
            1
        );
        if let Some(manifest) = task.artifacts.as_mut() {
            manifest.artifacts[1].visibility = Some(Visibility::HumanOnly);
        }
        let snapshot = snapshot_of(&task, "flow", &diagram()).unwrap();
        assert!(leaked(&serde_json::to_string(&snapshot).unwrap()).is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn a_note_reached_through_a_symbolic_link_is_left_out() {
        let temp = TempDir::new().unwrap();
        let task = mixed_task(temp.path());
        let outside = temp.path().join("outside.md");
        std::fs::write(&outside, format!("## Secret\n{HIDDEN}\n")).unwrap();
        let note = temp.path().join("notes/flow/a.md");
        std::fs::remove_file(&note).unwrap();
        std::os::unix::fs::symlink(&outside, &note).unwrap();
        let snapshot = snapshot_of(&task, "flow", &diagram()).unwrap();
        assert!(snapshot.notes.is_empty());
    }
}
