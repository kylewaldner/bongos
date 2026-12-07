use futures::executor::block_on;

use super::*;
use crate::api::fetch_tree;
use crate::types::{BlockKind, RichText};

fn paragraph(text: &str) -> NewBlock {
    let mut block = NewBlock::new(BlockKind::Paragraph);
    block.rich_text = vec![RichText::plain(text)];
    block
}

fn text(block: &Block) -> String {
    block.rich_text.iter().map(|t| t.text.clone()).collect()
}

fn seeded(count: usize) -> (FakeNotion, PageId) {
    let fake = FakeNotion::new();
    let page = fake.add_page("Notes");
    let blocks = (0..count).map(|i| paragraph(&i.to_string())).collect();
    fake.add_blocks(&BlockId::from(&page), blocks);
    (fake, page)
}

#[test]
fn children_come_back_in_pages_of_a_hundred() {
    let (fake, page) = seeded(250);
    let id = BlockId::from(&page);
    let mut sizes = Vec::new();
    let mut cursor = None;
    loop {
        let result = block_on(fake.children(&id, cursor)).unwrap();
        sizes.push(result.blocks.len());
        cursor = result.next_cursor;
        if cursor.is_none() {
            break;
        }
    }
    assert_eq!(sizes, [100, 100, 50]);
}

#[test]
fn fetch_tree_joins_pages_in_order() {
    let (fake, page) = seeded(250);
    let tree = block_on(fetch_tree(&fake, &page)).unwrap();
    assert_eq!(tree.page.title, "Notes");
    let texts: Vec<String> = tree.blocks.iter().map(text).collect();
    let expected: Vec<String> = (0..250).map(|i| i.to_string()).collect();
    assert_eq!(texts, expected);
}

#[test]
fn fetch_tree_recurses_into_nested_children() {
    let fake = FakeNotion::new();
    let page = fake.add_page("Nested");
    let mut outer = NewBlock::new(BlockKind::BulletedListItem);
    outer.rich_text = vec![RichText::plain("outer")];
    let mut inner = NewBlock::new(BlockKind::BulletedListItem);
    inner.rich_text = vec![RichText::plain("inner")];
    inner.children = vec![paragraph("deep")];
    outer.children = vec![inner];
    fake.add_blocks(&BlockId::from(&page), vec![outer]);
    let tree = block_on(fetch_tree(&fake, &page)).unwrap();
    let inner = &tree.blocks[0].children[0];
    assert_eq!(text(inner), "inner");
    assert_eq!(text(&inner.children[0]), "deep");
}

#[test]
fn append_after_places_blocks_right_after_the_sibling() {
    let (fake, page) = seeded(3);
    let id = BlockId::from(&page);
    let first = fake.child_ids(&id)[0].clone();
    let created = block_on(fake.append(&id, Some(&first), vec![paragraph("new")])).unwrap();
    assert_eq!(created[0].id.as_str().len(), 32);
    let tree = block_on(fetch_tree(&fake, &page)).unwrap();
    let texts: Vec<String> = tree.blocks.iter().map(text).collect();
    assert_eq!(texts, ["0", "new", "1", "2"]);
    block_on(fake.append(&id, None, vec![paragraph("end")])).unwrap();
    let last = block_on(fake.children(&id, None)).unwrap().blocks;
    assert_eq!(text(last.last().unwrap()), "end");
}

#[test]
fn an_unshared_page_answers_not_shared() {
    let (fake, page) = seeded(1);
    let id = BlockId::from(&page);
    let block = fake.child_ids(&id)[0].clone();
    fake.unshare(&page);
    assert_eq!(block_on(fake.page(&page)).unwrap_err(), ApiError::NotShared);
    assert_eq!(
        block_on(fake.children(&id, None)).unwrap_err(),
        ApiError::NotShared
    );
    assert_eq!(
        block_on(fake.delete(&block)).unwrap_err(),
        ApiError::NotShared
    );
    assert!(block_on(fake.search_pages("notes")).unwrap().is_empty());
}

#[test]
fn an_injected_rate_limit_fails_exactly_one_call() {
    let (fake, page) = seeded(1);
    let error = ApiError::RateLimited {
        retry_after: Some(2),
    };
    fake.fail_next(error.clone());
    assert_eq!(block_on(fake.page(&page)).unwrap_err(), error);
    assert!(block_on(fake.page(&page)).is_ok());
    fake.fail_next_n(2, ApiError::Conflict);
    assert!(block_on(fake.me()).is_err());
    assert!(block_on(fake.me()).is_err());
    assert_eq!(block_on(fake.me()).unwrap(), "Fake Workspace");
}

#[test]
fn the_log_records_operations_and_ids() {
    let (fake, page) = seeded(0);
    block_on(fake.me()).unwrap();
    block_on(fake.page(&page)).unwrap();
    block_on(fake.children(&BlockId::from(&page), None)).unwrap();
    assert_eq!(
        fake.calls(),
        [
            Call {
                op: "me",
                ids: vec![]
            },
            Call {
                op: "page",
                ids: vec![page.to_string()]
            },
            Call {
                op: "children",
                ids: vec![page.to_string()]
            },
        ]
    );
}

#[test]
fn delete_removes_a_block() {
    let (fake, page) = seeded(3);
    let id = BlockId::from(&page);
    let middle = fake.child_ids(&id)[1].clone();
    block_on(fake.delete(&middle)).unwrap();
    let tree = block_on(fetch_tree(&fake, &page)).unwrap();
    let texts: Vec<String> = tree.blocks.iter().map(text).collect();
    assert_eq!(texts, ["0", "2"]);
}

#[test]
fn update_and_set_title_take_effect() {
    let (fake, page) = seeded(1);
    let block = fake.child_ids(&BlockId::from(&page))[0].clone();
    block_on(fake.update(&block, paragraph("changed"))).unwrap();
    block_on(fake.set_title(&page, "Renamed")).unwrap();
    let tree = block_on(fetch_tree(&fake, &page)).unwrap();
    assert_eq!(tree.page.title, "Renamed");
    assert_eq!(text(&tree.blocks[0]), "changed");
}

#[test]
fn create_page_then_page_and_children_work() {
    let (fake, parent) = seeded(0);
    let created = block_on(fake.create_page(&parent, "Child", vec![paragraph("hi")])).unwrap();
    assert_eq!(block_on(fake.page(&created.id)).unwrap().title, "Child");
    let children = block_on(fake.children(&BlockId::from(&created.id), None)).unwrap();
    assert_eq!(text(&children.blocks[0]), "hi");
}

#[test]
fn search_finds_by_title_ignoring_case() {
    let fake = FakeNotion::new();
    fake.add_page("Meeting Notes");
    fake.add_page("Shopping");
    let found = block_on(fake.search_pages("notes")).unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].title, "Meeting Notes");
}
