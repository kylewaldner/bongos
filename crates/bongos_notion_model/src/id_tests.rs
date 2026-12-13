use crate::id::{BlockId, IdError, PageId, parse_block, parse_page};

const HEX: &str = "1a2b3c4d5e6f4a7b8c9d0e1f2a3b4c5d";
const DASHED: &str = "1a2b3c4d-5e6f-4a7b-8c9d-0e1f2a3b4c5d";

fn page(input: &str) -> Result<String, IdError> {
    parse_page(input).map(|id| id.to_string())
}

#[test]
fn bare_ids_parse_dashed_undashed_and_uppercase() {
    assert_eq!(page(HEX).unwrap(), HEX);
    assert_eq!(page(DASHED).unwrap(), HEX);
    assert_eq!(page(&HEX.to_uppercase()).unwrap(), HEX);
    assert_eq!(page(&DASHED.to_uppercase()).unwrap(), HEX);
    assert_eq!(page(&format!("  {HEX}\n")).unwrap(), HEX);
}

#[test]
fn urls_with_a_title_slug_parse() {
    for url in [
        format!("https://www.notion.so/Design-notes-{HEX}"),
        format!("https://notion.so/Design-notes-{HEX}"),
        format!("http://notion.so/{HEX}"),
        format!("https://notion.so/{DASHED}"),
        format!("https://www.notion.so/my-workspace/Design-notes-{HEX}"),
        format!("https://team.notion.site/Design-notes-{HEX}"),
        format!("https://team.notion.site/{HEX}?pvs=4#section"),
        format!("https://WWW.Notion.so/Design-{}", HEX.to_uppercase()),
    ] {
        assert_eq!(page(&url).as_deref(), Ok(HEX), "{url}");
    }
}

#[test]
fn a_database_view_link_is_rejected_as_a_database() {
    let url = format!("https://www.notion.so/team/{HEX}?v=00000000000040008000000000000001");
    assert_eq!(parse_page(&url), Err(IdError::Database));
}

#[test]
fn a_page_opened_from_a_database_view_is_the_page_param() {
    let other = "ffffffffffff4fff8fffffffffffffff";
    let url = format!(
        "https://www.notion.so/team/{HEX}?v=00000000000040008000000000000001&p={other}&pm=s"
    );
    assert_eq!(page(&url).as_deref(), Ok(other));
}

#[test]
fn garbage_and_wrong_hosts_are_distinct_errors() {
    assert_eq!(parse_page(""), Err(IdError::Empty));
    assert_eq!(parse_page("   "), Err(IdError::Empty));
    assert_eq!(parse_page("hello"), Err(IdError::WrongLength(5)));
    assert_eq!(parse_page(&HEX[..31]), Err(IdError::WrongLength(31)));
    assert_eq!(
        parse_page(&format!("{HEX}0")),
        Err(IdError::WrongLength(33))
    );
    assert_eq!(parse_page(&"g".repeat(32)), Err(IdError::NotHex));
    assert_eq!(parse_page("https://"), Err(IdError::Url));
    assert_eq!(parse_page("ftp://notion.so/x"), Err(IdError::Url));
    assert_eq!(
        parse_page(&format!("https://example.com/Design-{HEX}")),
        Err(IdError::WrongHost("example.com".into()))
    );
    assert_eq!(
        parse_page(&format!("https://notion.so.evil.com/{HEX}")),
        Err(IdError::WrongHost("notion.so.evil.com".into()))
    );
    assert_eq!(
        parse_page(&format!("https://notion.site/{HEX}")),
        Err(IdError::WrongHost("notion.site".into()))
    );
    assert_eq!(parse_page("https://www.notion.so/"), Err(IdError::NoId));
    assert_eq!(
        parse_page("https://www.notion.so/Design"),
        Err(IdError::NoId)
    );
    assert_eq!(
        parse_page(&format!("https://www.notion.so/Design{HEX}0")),
        Err(IdError::NoId)
    );
}

#[test]
fn dashed_form_and_conversions() {
    let id: PageId = HEX.parse().unwrap();
    assert_eq!(id.dashed(), DASHED);
    assert_eq!(id.url(), format!("https://www.notion.so/{HEX}"));
    let block: BlockId = id.clone().into();
    assert_eq!(block.as_str(), HEX);
    assert_eq!(PageId::from(block), id);
    assert_eq!(
        parse_block(&format!("https://www.notion.so/Design-{HEX}"))
            .unwrap()
            .to_string(),
        HEX
    );
}

#[test]
fn serde_uses_the_string_form() {
    let id: PageId = DASHED.parse().unwrap();
    assert_eq!(serde_json::to_string(&id).unwrap(), format!("\"{HEX}\""));
    let back: PageId = serde_json::from_str(&format!("\"{DASHED}\"")).unwrap();
    assert_eq!(back, id);
    assert!(serde_json::from_str::<BlockId>("\"nope\"").is_err());
}

#[test]
fn ids_order_and_hash_by_value() {
    let a: BlockId = "00000000000000000000000000000001".parse().unwrap();
    let b: BlockId = "00000000000000000000000000000002".parse().unwrap();
    assert!(a < b);
    let set: std::collections::HashSet<BlockId> = [a.clone(), a, b].into_iter().collect();
    assert_eq!(set.len(), 2);
}
