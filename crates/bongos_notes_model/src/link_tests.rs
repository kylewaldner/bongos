use crate::{LinkKind, NoteLink, infer_kind};

#[test]
fn infer_kind_reads_notion_and_generic_urls() {
    assert_eq!(
        infer_kind("https://www.notion.so/Spec-abc123"),
        Some(LinkKind::Page)
    );
    assert_eq!(
        infer_kind("https://www.notion.so/abc?v=def&pvs=4"),
        Some(LinkKind::Database)
    );
    assert_eq!(
        infer_kind("https://team.notion.site/Spec-abc"),
        Some(LinkKind::Page)
    );
    assert_eq!(
        infer_kind("https://example.com/a?v=1"),
        Some(LinkKind::Link)
    );
    assert_eq!(infer_kind("not a url"), None);
    assert_eq!(infer_kind("ftp://example.com/file"), None);
}

#[test]
fn a_link_file_without_kind_reads_as_inferred_and_round_trips() {
    // As written by `artifact: link`: no `kind`, no `added`, and a key this crate does not know.
    let text = "schema = 1\nurl = \"https://www.notion.so/db?v=1\"\ntitle = \"Tasks\"\nfuture = \"keep\"\n";
    let link = NoteLink::parse(text).expect("parse");
    assert_eq!(link.kind, None);
    assert_eq!(link.resolved_kind(), LinkKind::Database);
    let again = NoteLink::parse(&link.to_toml_string().expect("serialize")).expect("reparse");
    assert_eq!(again, link);
    assert_eq!(
        again.extra.get("future").and_then(|value| value.as_str()),
        Some("keep")
    );
    let with_kind = NoteLink::parse(
        "url = \"https://example.com\"\ntitle = \"x\"\nkind = \"page\"\nadded = \"2026-11-03T10:00:00Z\"\n",
    )
    .expect("parse");
    assert_eq!(with_kind.resolved_kind(), LinkKind::Page);
}
