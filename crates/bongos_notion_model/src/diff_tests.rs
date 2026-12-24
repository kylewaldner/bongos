use std::collections::{HashMap, HashSet};

use serde_json::json;

use crate::align::{self, BaseBlock};
use crate::api::NewBlock;
use crate::diff::{self, BlockRef, Labeled, Op, Plan};
use crate::id::BlockId;
use crate::parse::{self, LocalBlock};
use crate::render::{self, RenderedBlock};
use crate::snapshot::{Snapshot, SnapshotBlock};
use crate::types::{Block, BlockKind};

fn id(n: u32) -> BlockId {
    format!("{n:032x}").parse().unwrap()
}

fn number(id: &BlockId) -> u32 {
    u32::from_str_radix(id.as_str(), 16).unwrap()
}

/// Notion blocks for `markdown` as a push would have created them, numbered from `next` in
/// document order (a parent before its children).
fn notion_blocks(markdown: &str, next: &mut u32) -> Vec<Block> {
    let blocks = parse::to_new_blocks(&parse::document(markdown).blocks).unwrap();
    to_blocks(&blocks, next)
}

fn to_blocks(blocks: &[NewBlock], next: &mut u32) -> Vec<Block> {
    blocks
        .iter()
        .map(|new| {
            let mut raw = new.to_json();
            raw["id"] = json!(id(*next).as_str());
            raw["has_children"] = json!(!new.children.is_empty());
            *next += 1;
            let mut block = Block::from_json(&raw).unwrap();
            block.children = to_blocks(&new.children, next);
            block
        })
        .collect()
}

fn child_page(n: u32, title: &str) -> Block {
    Block::from_json(&json!({
        "id": id(n).as_str(),
        "type": "child_page",
        "child_page": { "title": title },
    }))
    .unwrap()
}

/// A pulled page: its snapshot (one entry per rendered block, as a pull records it) and the
/// markdown the pull wrote.
struct Pulled {
    blocks: Vec<Block>,
    snapshot: Snapshot,
    markdown: String,
}

fn pull(blocks: Vec<Block>) -> Pulled {
    fn record(snapshot: &mut Snapshot, parent: Option<&BlockId>, block: &RenderedBlock) {
        snapshot.blocks.push(SnapshotBlock {
            id: block.id.to_string(),
            parent: parent.map(BlockId::to_string).unwrap_or_default(),
            kind: block.kind.as_type_str().to_string(),
            markdown: block.markdown.clone(),
            hash: String::new(),
            lossy: block.lossy,
            opaque: block.placeholder,
            extra: toml::Table::new(),
        });
        for child in &block.children {
            record(snapshot, Some(&block.id), child);
        }
    }
    let rendered = render::render_blocks(&blocks);
    let mut snapshot = Snapshot::new("https://www.notion.so/p", "p");
    for block in &rendered {
        record(&mut snapshot, None, block);
    }
    Pulled {
        markdown: render::block_markdown(&blocks),
        blocks,
        snapshot,
    }
}

fn pulled(markdown: &str) -> Pulled {
    pull(notion_blocks(markdown, &mut 1))
}

fn local(markdown: &str) -> Vec<LocalBlock> {
    parse::document(markdown).blocks
}

fn plan_with(pulled: &Pulled, markdown: &str) -> Plan {
    let base = BaseBlock::tree(&pulled.snapshot);
    let local = local(markdown);
    let alignment = align::match_blocks(&base, &local);
    diff::plan(
        None,
        &base,
        &local,
        &alignment,
        &diff::lossy_ids(&pulled.snapshot),
    )
    .unwrap()
}

fn block_ref(block: &BlockRef) -> String {
    match block {
        BlockRef::Page => "page".into(),
        BlockRef::Id(id) => number(id).to_string(),
        BlockRef::Created { op, path } => format!("op{op}{path:?}"),
    }
}

/// Each op as `update 3`, `delete 2` or `append <parent> after <block or none> x<count>`.
fn shape(plan: &Plan) -> Vec<String> {
    plan.ops
        .iter()
        .map(|op| match op {
            Op::SetTitle(title) => format!("title {title}"),
            Op::Update(id, _) => format!("update {}", number(id)),
            Op::Delete(id) => format!("delete {}", number(id)),
            Op::Append {
                parent,
                after,
                blocks,
            } => format!(
                "append {} after {} x{}",
                block_ref(parent),
                after.as_ref().map_or("none".into(), block_ref),
                blocks.len()
            ),
        })
        .collect()
}

fn text(rich_text: &[crate::types::RichText]) -> String {
    rich_text.iter().map(|item| &*item.text).collect()
}

fn assert_empty(plan: &Plan) {
    assert!(plan.is_empty(), "{:?}", shape(plan));
    assert!(plan.notes.is_empty(), "{:?}", plan.notes);
    assert!(plan.kept.is_empty());
    assert!(plan.lossy.is_empty());
    assert!(plan.recreated.is_empty());
}

/// A tree of plain texts, for comparing a page with a markdown file.
#[derive(Clone, Debug, PartialEq)]
struct Node {
    text: String,
    children: Vec<Node>,
}

fn local_tree(blocks: &[LocalBlock]) -> Vec<Node> {
    blocks
        .iter()
        .map(|block| Node {
            text: text(&block.rich_text),
            children: local_tree(&block.children),
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum Key {
    Page,
    Existing(String),
    Created(usize, Vec<usize>),
}

/// Runs the ops against a model of the page, panicking on any op Notion would refuse: a parent,
/// `after` or target that does not exist, or an `after` that is not a child of the parent.
struct Model {
    children: HashMap<Key, Vec<Key>>,
    text: HashMap<Key, String>,
}

impl Model {
    fn new(blocks: &[Block]) -> Model {
        let mut model = Model {
            children: HashMap::new(),
            text: HashMap::new(),
        };
        model.text.insert(Key::Page, String::new());
        model.add_existing(Key::Page, blocks);
        model
    }

    fn add_existing(&mut self, parent: Key, blocks: &[Block]) {
        let mut keys = Vec::new();
        for block in blocks {
            let key = Key::Existing(block.id.to_string());
            self.text.insert(key.clone(), text(&block.rich_text));
            self.add_existing(key.clone(), &block.children);
            keys.push(key);
        }
        self.children.insert(parent, keys);
    }

    fn key(&self, block: &BlockRef) -> Key {
        let key = match block {
            BlockRef::Page => Key::Page,
            BlockRef::Id(id) => Key::Existing(id.to_string()),
            BlockRef::Created { op, path } => Key::Created(*op, path.clone()),
        };
        assert!(self.text.contains_key(&key), "{key:?} does not exist");
        key
    }

    fn create(&mut self, op: usize, path: Vec<usize>, block: &NewBlock) -> Key {
        let key = Key::Created(op, path.clone());
        self.text.insert(key.clone(), text(&block.rich_text));
        let mut keys = Vec::new();
        for (index, child) in block.children.iter().enumerate() {
            let mut child_path = path.clone();
            child_path.push(index);
            keys.push(self.create(op, child_path, child));
        }
        self.children.insert(key.clone(), keys);
        key
    }

    fn remove(&mut self, key: &Key) {
        for child in self.children.remove(key).unwrap_or_default() {
            self.remove(&child);
        }
        self.text.remove(key);
        for siblings in self.children.values_mut() {
            siblings.retain(|sibling| sibling != key);
        }
    }

    fn run(&mut self, plan: &Plan) {
        for (index, op) in plan.ops.iter().enumerate() {
            match op {
                Op::SetTitle(_) => {}
                Op::Update(id, block) => {
                    let key = self.key(&BlockRef::Id(id.clone()));
                    assert!(block.children.is_empty());
                    self.text.insert(key, text(&block.rich_text));
                }
                Op::Delete(id) => {
                    let key = self.key(&BlockRef::Id(id.clone()));
                    self.remove(&key);
                }
                Op::Append {
                    parent,
                    after,
                    blocks,
                } => {
                    assert!(blocks.len() <= diff::MAX_BLOCKS_PER_APPEND);
                    let parent = self.key(parent);
                    let siblings = self.children.get(&parent).cloned().unwrap_or_default();
                    let position = match after {
                        Some(after) => {
                            let after = self.key(after);
                            siblings
                                .iter()
                                .position(|sibling| *sibling == after)
                                .expect("`after` is a child of the parent")
                                + 1
                        }
                        None => siblings.len(),
                    };
                    let keys: Vec<Key> = blocks
                        .iter()
                        .enumerate()
                        .map(|(i, block)| self.create(index, vec![i], block))
                        .collect();
                    self.children
                        .entry(parent)
                        .or_default()
                        .splice(position..position, keys);
                }
            }
        }
    }

    fn tree(&self, key: &Key) -> Vec<Node> {
        self.children
            .get(key)
            .into_iter()
            .flatten()
            .map(|child| Node {
                text: self.text[child].clone(),
                children: self.tree(child),
            })
            .collect()
    }
}

/// Runs the plan on the pulled page and checks the result says what the markdown says.
fn assert_runs_to(pulled: &Pulled, plan: &Plan, markdown: &str) {
    let mut model = Model::new(&pulled.blocks);
    model.run(plan);
    assert_eq!(model.tree(&Key::Page), local_tree(&local(markdown)));
}

#[test]
fn no_edits_give_an_empty_plan() {
    let pulled = pulled(
        "## Heading\n\nA paragraph with **bold** and `code`.\n\n- one\n  - nested\n- two\n\n\
         | a | b |\n| --- | --- |\n| 1 | 2 |\n\n```rust\nfn main() {}\n```\n\n> quoted\n\n---\n",
    );
    let markdown = pulled.markdown.clone();
    assert_empty(&plan_with(&pulled, &markdown));
}

#[test]
fn reformatting_and_respelling_give_an_empty_plan() {
    let pulled = pulled("Some *italic* text\n\n- item\n\n1. two\n\nPlain words here\n");
    assert_empty(&plan_with(
        &pulled,
        "Some   _italic_\ntext\n\n\n* item\n\n2. two\n\nPlain   words here   \n",
    ));
}

#[test]
fn one_edited_paragraph_is_one_update_with_its_id() {
    let pulled = pulled("First paragraph here.\n\nSecond paragraph stays mostly.\n\nThird one.\n");
    let markdown =
        "First paragraph here.\n\nSecond paragraph stays mostly the same.\n\nThird one.\n";
    let plan = plan_with(&pulled, markdown);
    assert_eq!(shape(&plan), vec!["update 2"]);
    let Op::Update(_, block) = &plan.ops[0] else {
        unreachable!()
    };
    assert_eq!(
        text(&block.rich_text),
        "Second paragraph stays mostly the same."
    );
    assert!(plan.lossy.is_empty());
    assert_runs_to(&pulled, &plan, markdown);
}

#[test]
fn an_insert_between_two_blocks_appends_after_the_first() {
    let pulled = pulled("Alpha block.\n\nOmega block.\n");
    let markdown = "Alpha block.\n\nNew one.\n\nAnother new.\n\nOmega block.\n";
    let plan = plan_with(&pulled, markdown);
    assert_eq!(shape(&plan), vec!["append page after 1 x2"]);
    assert_runs_to(&pulled, &plan, markdown);
}

#[test]
fn an_insert_at_the_top_recreates_the_first_block() {
    let pulled = pulled("One here.\n\nTwo here.\n");
    let markdown = "Zero here.\n\nOne here.\n\nTwo here.\n";
    let plan = plan_with(&pulled, markdown);
    assert_eq!(shape(&plan), vec!["append page after 1 x2", "delete 1"]);
    assert_eq!(plan.recreated.len(), 1);
    assert_eq!(plan.recreated[0].id, id(1));
    assert_runs_to(&pulled, &plan, markdown);
}

#[test]
fn a_table_gaining_a_column_or_a_kind_change_is_delete_and_append() {
    let pulled = pulled("Intro words.\n\n| a | b |\n| --- | --- |\n| 1 | 2 |\n\nA plain line.\n");
    let markdown =
        "Intro words.\n\n| a | b | c |\n| --- | --- | --- |\n| 1 | 2 | 3 |\n\n## A plain line.\n";
    let plan = plan_with(&pulled, markdown);
    // Table 2 (rows 3 and 4), paragraph 5.
    assert_eq!(
        shape(&plan),
        vec!["delete 2", "delete 5", "append page after 1 x2"]
    );
    let Op::Append { blocks, .. } = &plan.ops[2] else {
        unreachable!()
    };
    assert_eq!(blocks[0].kind, BlockKind::Table);
    assert_eq!(blocks[0].table_width, Some(3));
    assert_eq!(blocks[0].children.len(), 2);
    assert_eq!(blocks[1].kind, BlockKind::Heading2);
    assert!(!plan.ops.iter().any(|op| matches!(op, Op::Update(..))));
    assert_runs_to(&pulled, &plan, markdown);
}

#[test]
fn an_edited_table_is_recreated() {
    let pulled = pulled("Intro words.\n\n| a | b |\n| --- | --- |\n| 1 | 2 |\n");
    let markdown = "Intro words.\n\n| a | b |\n| --- | --- |\n| 1 | 9 |\n";
    let plan = plan_with(&pulled, markdown);
    assert_eq!(shape(&plan), vec!["delete 2", "append page after 1 x1"]);
    assert_eq!(plan.recreated[0].id, id(2));
}

#[test]
fn a_move_is_delete_then_append_and_loses_comments() {
    let pulled = pulled("One here.\n\nTwo here.\n\nThree here.\n");
    let markdown = "Two here.\n\nThree here.\n\nOne here.\n";
    let plan = plan_with(&pulled, markdown);
    assert_eq!(shape(&plan), vec!["delete 1", "append page after 3 x1"]);
    assert_eq!(
        plan.recreated,
        vec![Labeled {
            id: id(1),
            label: "One here.".into()
        }]
    );
    assert_runs_to(&pulled, &plan, markdown);
}

#[test]
fn placeholders_are_never_in_an_op() {
    let mut next = 1;
    let mut blocks = notion_blocks("Intro words.\n\nMiddle words.\n\nEnd words.\n", &mut next);
    blocks.insert(1, child_page(9, "Roadmap"));
    let pulled = pull(blocks);
    let link = pulled.snapshot.blocks[1].markdown.clone();

    // Removed locally: kept, no op.
    let plan = plan_with(&pulled, "Intro words.\n\nMiddle words.\n\nEnd words.\n");
    assert!(plan.is_empty(), "{:?}", shape(&plan));
    assert_eq!(
        plan.kept,
        vec![Labeled {
            id: id(9),
            label: "child page: Roadmap".into()
        }]
    );

    // Its label edited locally: a note, no op.
    let edited = link.replace("Roadmap", "Road map");
    let plan = plan_with(
        &pulled,
        &format!("Intro words.\n\n{edited}\n\nMiddle words.\n\nEnd words.\n"),
    );
    assert!(plan.is_empty(), "{:?}", shape(&plan));
    assert_eq!(plan.notes.len(), 1);
    assert!(plan.notes[0].starts_with("child page: Roadmap: "));

    // Moved locally: a note, no op.
    let plan = plan_with(
        &pulled,
        &format!("Intro words.\n\nMiddle words.\n\nEnd words.\n\n{link}\n"),
    );
    assert!(plan.is_empty(), "{:?}", shape(&plan));
    assert_eq!(plan.notes.len(), 1);
    assert!(plan.notes[0].contains("moved locally"));
    assert!(plan.kept.is_empty());
}

#[test]
fn an_insert_before_a_placeholder_goes_after_it() {
    let mut blocks = vec![child_page(9, "Roadmap")];
    blocks.extend(notion_blocks("End words.\n", &mut 1));
    let pulled = pull(blocks);
    let link = pulled.snapshot.blocks[0].markdown.clone();
    let plan = plan_with(&pulled, &format!("New first.\n\n{link}\n\nEnd words.\n"));
    assert_eq!(shape(&plan), vec!["append page after 9 x1"]);
    assert_eq!(plan.notes.len(), 1);
}

#[test]
fn two_hundred_fifty_added_blocks_are_three_chunks() {
    let markdown: String = (0..250)
        .map(|i| format!("Paragraph number {i}.\n\n"))
        .collect();
    let pulled = pulled("");
    let plan = plan_with(&pulled, &markdown);
    assert_eq!(
        shape(&plan),
        vec![
            "append page after none x100",
            "append page after op0[99] x100",
            "append page after op1[99] x50",
        ]
    );
    assert_runs_to(&pulled, &plan, &markdown);
}

#[test]
fn nesting_deeper_than_two_levels_is_appended_afterward() {
    let markdown = "- a\n  - b\n    - c\n      - d\n        - e\n  - f\n";
    let pulled = pulled("");
    let plan = plan_with(&pulled, markdown);
    assert_eq!(
        shape(&plan),
        vec![
            "append page after none x1",
            "append op0[0, 0, 0] after none x1",
        ]
    );
    let Op::Append { blocks, .. } = &plan.ops[0] else {
        unreachable!()
    };
    assert!(blocks[0].children[0].children[0].children.is_empty());
    assert_eq!(blocks[0].children.len(), 2);
    let Op::Append { blocks, .. } = &plan.ops[1] else {
        unreachable!()
    };
    assert_eq!(text(&blocks[0].rich_text), "d");
    assert_eq!(text(&blocks[0].children[0].rich_text), "e");
    assert_runs_to(&pulled, &plan, markdown);
}

#[test]
fn a_table_of_more_than_a_hundred_rows_appends_the_rest() {
    let rows: String = (0..150).map(|i| format!("| {i} |\n")).collect();
    // 151 row blocks: the header row is one of them.
    let markdown = format!("| n |\n| --- |\n{rows}");
    let plan = plan_with(&pulled(""), &markdown);
    assert_eq!(
        shape(&plan),
        vec![
            "append page after none x1",
            "append op0[0] after op0[0, 99] x51",
        ]
    );
}

#[test]
fn a_lossy_target_is_listed() {
    let mut next = 1;
    let mut blocks = notion_blocks("Colored words here.\n\nPlain words here.\n", &mut next);
    blocks[0].rich_text[0].annotations.color = "red".into();
    blocks[0].raw["paragraph"]["rich_text"][0]["annotations"]["color"] = json!("red");
    let pulled = pull(blocks);
    assert_eq!(diff::lossy_ids(&pulled.snapshot), HashSet::from([id(1)]));

    // Untouched: nothing.
    let markdown = pulled.markdown.clone();
    assert_empty(&plan_with(&pulled, &markdown));

    let plan = plan_with(&pulled, "Colored words here now.\n\nPlain words here.\n");
    assert_eq!(shape(&plan), vec!["update 1"]);
    assert_eq!(
        plan.lossy,
        vec![Labeled {
            id: id(1),
            label: "Colored words here.".into()
        }]
    );
}

#[test]
fn duplicate_equal_paragraphs_give_no_spurious_update() {
    let pulled = pulled("Repeat me.\n\nRepeat me.\n\nEnd.\n");
    let markdown = "Repeat me.\n\nRepeat me.\n\nRepeat me.\n\nEnd.\n";
    let plan = plan_with(&pulled, markdown);
    assert_eq!(shape(&plan), vec!["append page after 2 x1"]);
    assert_runs_to(&pulled, &plan, markdown);
}

#[test]
fn an_empty_page_or_an_empty_file_adds_or_removes_everything() {
    let markdown = "First.\n\n- item\n  - child\n";
    let plan = plan_with(&pulled(""), markdown);
    assert_eq!(shape(&plan), vec!["append page after none x2"]);

    let mut blocks = notion_blocks("First.\n\nSecond.\n", &mut 1);
    blocks.push(child_page(9, "Roadmap"));
    let pulled = pull(blocks);
    let plan = plan_with(&pulled, "");
    assert_eq!(shape(&plan), vec!["delete 1", "delete 2"]);
    assert_eq!(plan.kept.len(), 1);
    assert_eq!(plan.kept[0].id, id(9));
}

#[test]
fn ops_run_in_document_order_with_valid_afters() {
    let pulled = pulled(
        "Alpha.\n\n- item one\n  - child a\n\nBeta paragraph words here.\n\nGamma.\n\nDelta.\n",
    );
    let markdown = "New top.\n\nAlpha.\n\n- item one\n  - child a\n  - child b\n\n\
                    Beta paragraph words changed here.\n\nDelta.\n\nGamma.\n\nTail.\n";
    let mut plan = plan_with(&pulled, markdown);
    assert_eq!(
        shape(&plan),
        vec![
            "append page after 1 x2",
            "delete 1",
            "append 2 after 3 x1",
            "update 4",
            "delete 5",
            "append page after 6 x2",
        ]
    );
    assert_runs_to(&pulled, &plan, markdown);

    plan.ops.insert(0, Op::SetTitle("Renamed".into()));
    let base = BaseBlock::tree(&pulled.snapshot);
    let local = local(markdown);
    let titled = diff::plan(
        Some("Renamed"),
        &base,
        &local,
        &align::match_blocks(&base, &local),
        &HashSet::new(),
    )
    .unwrap();
    assert_eq!(titled.ops, plan.ops);
}

#[test]
fn a_snapshot_tree_matches_the_rendered_blocks() {
    let pulled = pulled("Intro.\n\n- one\n  - two\n    - three\n\n| a |\n| --- |\n| 1 |\n");
    let rendered: Vec<BaseBlock> = render::render_blocks(&pulled.blocks)
        .iter()
        .map(BaseBlock::from_rendered)
        .collect();
    assert_eq!(BaseBlock::tree(&pulled.snapshot), rendered);
}
