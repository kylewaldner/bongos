use futures::executor::block_on;
use serde_json::json;

use crate::api::{
    ApiError, ChildrenPage, MAX_TREE_BLOCKS, NewBlock, fetch_tree, fetch_tree_capped,
};
use crate::fake::FakeNotion;
use crate::id::BlockId;
use crate::types::{BlockKind, RichText};

fn error(status: u16, code: &str, message: &str) -> Vec<u8> {
    json!({"object": "error", "status": status, "code": code, "message": message})
        .to_string()
        .into_bytes()
}

fn from_code(status: u16, code: &str) -> ApiError {
    ApiError::from_error_json(status, &error(status, code, "the message"), None)
}

#[test]
fn each_notion_error_code_maps_to_its_error() {
    assert_eq!(from_code(401, "unauthorized"), ApiError::Unauthorized);
    assert_eq!(from_code(404, "object_not_found"), ApiError::NotShared);
    assert_eq!(from_code(403, "restricted_resource"), ApiError::NotShared);
    for code in [
        "validation_error",
        "invalid_json",
        "invalid_request_url",
        "invalid_request",
    ] {
        assert_eq!(
            from_code(400, code),
            ApiError::Validation("the message".into()),
            "{code}"
        );
    }
    assert_eq!(from_code(409, "conflict_error"), ApiError::Conflict);
    assert_eq!(
        from_code(500, "internal_server_error"),
        ApiError::Server("the message".into())
    );
    assert_eq!(
        from_code(503, "service_unavailable"),
        ApiError::Server("the message".into())
    );
    assert_eq!(
        from_code(504, "gateway_timeout"),
        ApiError::Server("the message".into())
    );
}

#[test]
fn rate_limit_carries_retry_after() {
    let body = error(429, "rate_limited", "slow down");
    assert_eq!(
        ApiError::from_error_json(429, &body, Some(7)),
        ApiError::RateLimited {
            retry_after: Some(7)
        }
    );
    assert_eq!(
        ApiError::from_error_json(429, &body, None),
        ApiError::RateLimited { retry_after: None }
    );
}

#[test]
fn the_code_wins_over_the_status() {
    assert_eq!(
        from_code(500, "validation_error"),
        ApiError::Validation("the message".into())
    );
}

#[test]
fn an_unparseable_body_falls_back_on_the_status() {
    let cases = [
        (401, ApiError::Unauthorized),
        (403, ApiError::NotShared),
        (404, ApiError::NotShared),
        (400, ApiError::Validation("HTTP 400".into())),
        (409, ApiError::Conflict),
        (
            429,
            ApiError::RateLimited {
                retry_after: Some(3),
            },
        ),
        (502, ApiError::Server("HTTP 502".into())),
        (418, ApiError::Server("HTTP 418".into())),
    ];
    for (status, expected) in cases {
        assert_eq!(
            ApiError::from_error_json(status, b"<html>bad gateway</html>", Some(3)),
            expected,
            "{status}"
        );
        assert_eq!(
            ApiError::from_error_json(status, b"", Some(3)),
            expected,
            "{status} empty"
        );
    }
}

#[test]
fn an_unknown_code_falls_back_on_the_status_and_keeps_the_message() {
    assert_eq!(
        ApiError::from_error_json(400, &error(400, "brand_new_code", "details"), None),
        ApiError::Validation("details".into())
    );
}

#[test]
fn definite_rejections_are_the_client_errors() {
    for rejected in [
        ApiError::Validation(String::new()),
        ApiError::NotShared,
        ApiError::NotFound,
        ApiError::Unauthorized,
        ApiError::Conflict,
    ] {
        assert!(rejected.is_definite_rejection(), "{rejected:?}");
    }
    for uncertain in [
        ApiError::RateLimited { retry_after: None },
        ApiError::Server(String::new()),
        ApiError::Network(String::new()),
        ApiError::TooLarge,
    ] {
        assert!(!uncertain.is_definite_rejection(), "{uncertain:?}");
    }
}

#[test]
fn errors_read_as_sentences() {
    assert_eq!(
        ApiError::RateLimited {
            retry_after: Some(2)
        }
        .to_string(),
        "Notion is rate limiting requests; retry in 2 s"
    );
    assert_eq!(
        ApiError::RateLimited { retry_after: None }.to_string(),
        "Notion is rate limiting requests"
    );
}

#[test]
fn new_blocks_have_notions_request_shape() {
    let mut todo = NewBlock::new(BlockKind::ToDo);
    todo.rich_text = vec![RichText::plain("ship")];
    todo.checked = Some(true);
    let mut item = NewBlock::new(BlockKind::BulletedListItem);
    item.rich_text = vec![RichText::plain("parent")];
    item.children = vec![todo];
    let json = item.to_json();
    assert_eq!(json["object"], "block");
    assert_eq!(json["type"], "bulleted_list_item");
    let body = &json["bulleted_list_item"];
    assert_eq!(body["rich_text"][0]["text"]["content"], "parent");
    let child = &body["children"][0];
    assert_eq!(child["type"], "to_do");
    assert_eq!(child["to_do"]["checked"], true);
    assert_eq!(child["to_do"]["rich_text"][0]["text"]["content"], "ship");
    assert!(child["to_do"].get("children").is_none());

    let mut code = NewBlock::new(BlockKind::Code);
    code.rich_text = vec![RichText::plain("x")];
    assert_eq!(code.to_json()["code"]["language"], "plain text");
    code.language = Some("kotlin".into());
    assert_eq!(code.to_json()["code"]["language"], "kotlin");

    assert_eq!(
        NewBlock::new(BlockKind::Divider).to_json(),
        json!({"object": "block", "type": "divider", "divider": {}})
    );
}

#[test]
fn image_and_table_request_shapes() {
    let mut image = NewBlock::new(BlockKind::Image);
    image.url = Some("https://example.com/a.png".into());
    image.caption = vec![RichText::plain("cap")];
    let image = image.to_json();
    assert_eq!(image["image"]["type"], "external");
    assert_eq!(
        image["image"]["external"]["url"],
        "https://example.com/a.png"
    );
    assert_eq!(image["image"]["caption"][0]["text"]["content"], "cap");

    let mut row = NewBlock::new(BlockKind::TableRow);
    row.cells = vec![vec![RichText::plain("a")], vec![RichText::plain("b")]];
    let mut table = NewBlock::new(BlockKind::Table);
    table.table_width = Some(2);
    table.has_column_header = true;
    table.children = vec![row];
    let table = table.to_json();
    assert_eq!(table["table"]["table_width"], 2);
    assert_eq!(table["table"]["has_column_header"], true);
    assert_eq!(table["table"]["children"][0]["type"], "table_row");
    assert_eq!(
        table["table"]["children"][0]["table_row"]["cells"][1][0]["text"]["content"],
        "b"
    );
}

#[test]
fn children_pages_read_the_cursor() {
    let blocks: serde_json::Value =
        serde_json::from_str(include_str!("../test-fixtures/blocks.json")).unwrap();
    let first = blocks[0].clone();
    let more = ChildrenPage::from_json(
        &json!({"results": [first], "has_more": true, "next_cursor": "abc"}),
    )
    .unwrap();
    assert_eq!(more.blocks.len(), 1);
    assert_eq!(more.next_cursor.as_deref(), Some("abc"));
    assert!(more.has_more());

    let last =
        ChildrenPage::from_json(&json!({"results": [], "has_more": false, "next_cursor": null}))
            .unwrap();
    assert!(!last.has_more());
    assert!(ChildrenPage::from_json(&json!({})).is_err());
}

fn seeded(count: usize) -> (FakeNotion, crate::id::PageId) {
    let fake = FakeNotion::new();
    let page = fake.add_page("Big");
    let blocks = (0..count)
        .map(|_| NewBlock::new(BlockKind::Paragraph))
        .collect();
    fake.add_blocks(&BlockId::from(&page), blocks);
    (fake, page)
}

#[test]
fn a_tree_over_the_cap_is_too_large_and_stops_reading() {
    let (fake, page) = seeded(250);
    let result = block_on(fetch_tree_capped(&fake, &page, 150));
    assert_eq!(result, Err(ApiError::TooLarge));
    // The page, then two pages of children: the count passed the cap on the second.
    assert_eq!(fake.calls().len(), 3);

    let (fake, page) = seeded(200);
    let tree = block_on(fetch_tree_capped(&fake, &page, 200)).unwrap();
    assert_eq!(tree.blocks.len(), 200);
}

#[test]
fn the_cap_counts_nested_blocks() {
    let fake = FakeNotion::new();
    let page = fake.add_page("Nested");
    let mut parent = NewBlock::new(BlockKind::BulletedListItem);
    parent.children = (0..10)
        .map(|_| NewBlock::new(BlockKind::Paragraph))
        .collect();
    fake.add_blocks(&BlockId::from(&page), vec![parent]);
    assert!(block_on(fetch_tree_capped(&fake, &page, 11)).is_ok());
    assert_eq!(
        block_on(fetch_tree_capped(&fake, &page, 10)),
        Err(ApiError::TooLarge)
    );
}

#[test]
fn a_page_over_ten_thousand_blocks_is_too_large() {
    assert_eq!(MAX_TREE_BLOCKS, 10_000);
    let (fake, page) = seeded(MAX_TREE_BLOCKS + 1);
    assert_eq!(block_on(fetch_tree(&fake, &page)), Err(ApiError::TooLarge));
    // The page, then 101 pages of children; the last one passed the cap.
    assert_eq!(fake.calls().len(), 102);
}
