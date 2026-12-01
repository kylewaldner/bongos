use crate::mentions::{MatchKind, MentionTarget, find};

const ID: &str = "1a2b3c4d-5e6f-7a8b-9c0d-1e2f3a4b5c6d";

fn target() -> MentionTarget {
    MentionTarget::new(
        ID,
        Some("Strip picker / step 1"),
        Some("strip-picker/step-1"),
        Some("Pick a strip"),
    )
}

#[test]
fn display_path_matches_with_span() {
    let text = "uses `MinibufferParts` from Strip picker / step 1";
    let found = find(text, &[target()]);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].matched, MatchKind::DisplayPath);
    assert_eq!(found[0].target, ID);
    assert_eq!(&text[found[0].span.clone()], "Strip picker / step 1");
}

#[test]
fn slug_path_matches() {
    let text = "see strip-picker/step-1.";
    let found = find(text, &[target()]);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].matched, MatchKind::SlugPath);
    assert_eq!(&text[found[0].span.clone()], "strip-picker/step-1");
}

#[test]
fn id_prefix_and_full_id() {
    let text = "see 1a2b3c4d and also 1a2b3c4d-5e6f-7a8b-9c0d-1e2f3a4b5c6d";
    let found = find(text, &[target()]);
    assert_eq!(found.len(), 2);
    assert_eq!(found[0].matched, MatchKind::IdPrefix);
    assert_eq!(&text[found[0].span.clone()], "1a2b3c4d");
    assert_eq!(found[1].matched, MatchKind::Id);
    assert_eq!(&text[found[1].span.clone()], ID);
}

#[test]
fn seven_char_prefix_does_not_match() {
    assert!(find("see 1a2b3c4 here", &[target()]).is_empty());
}

#[test]
fn goal_needs_three_words() {
    let two = MentionTarget::new("zz", None, None, Some("Pick strip"));
    assert!(find("please pick strip now", &[two]).is_empty());
    let three = MentionTarget::new("zz", None, None, Some("Pick a strip"));
    let text = "please pick  a strip now";
    let found = find(text, &[three]);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].matched, MatchKind::Goal);
    assert_eq!(&text[found[0].span.clone()], "pick  a strip");
}

#[test]
fn case_and_spacing_around_slash() {
    for text in [
        "strip picker/ step 1",
        "STRIP Picker  /  Step 1",
        "strip picker /step 1",
    ] {
        let found = find(text, &[target()]);
        assert_eq!(found.len(), 1, "{text}");
        assert_eq!(found[0].span, 0..text.len(), "{text}");
    }
}

#[test]
fn word_boundaries() {
    assert!(find("restrip picker / step 1x", &[target()]).is_empty());
    assert!(find("restrip picker / step 1", &[target()]).is_empty());
    assert!(find("strip picker / step 1x", &[target()]).is_empty());
}

#[test]
fn single_segment_path_is_ignored() {
    let one = MentionTarget::new("zz", Some("Strip picker"), Some("strip-picker"), None);
    assert!(find("strip picker strip-picker", &[one]).is_empty());
}

#[test]
fn separate_places_give_separate_mentions() {
    let found = find("strip-picker/step-1 and strip-picker/step-1", &[target()]);
    assert_eq!(found.len(), 2);
    assert!(found[0].span.start < found[1].span.start);
}

#[test]
fn non_ascii_text_does_not_panic() {
    let text = "İstanbul ΣΑΣ é — Strip picker / step 1 ß 日本語 1a2b3c4d";
    let found = find(text, &[target()]);
    assert_eq!(found.len(), 2);
    assert_eq!(&text[found[0].span.clone()], "Strip picker / step 1");
    assert_eq!(&text[found[1].span.clone()], "1a2b3c4d");
    let odd = MentionTarget::new("İİİİİİİİ", Some("É / ß"), None, Some("Σ a b"));
    let _ = find("É/ß İİİİİİİİ σ a b ", &[odd]);
    let _ = find("", &[target()]);
}
