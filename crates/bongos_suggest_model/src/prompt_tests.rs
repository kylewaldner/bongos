use bongos_diagram_model::{DiagramKind, DiagramMeta, Direction, Edge, NodeType};

use super::*;
use crate::types::CandidateRef;

fn text_node(id: &str, title: &str, x: i64) -> bongos_diagram_model::Node {
    let mut node = bongos_diagram_model::Node::new(id, NodeType::Text, x, 0, 160, 60);
    node.text = Some(title.to_string());
    node
}

fn freeform(title: &str, boxes: &[(&str, &str)]) -> Diagram {
    let mut diagram = Diagram::new_freeform(title, Direction::Right);
    for (index, (id, box_title)) in boxes.iter().enumerate() {
        diagram
            .nodes
            .push(text_node(id, box_title, index as i64 * 200));
    }
    diagram
}

fn review(boxes: &[(&str, &str)]) -> Diagram {
    let mut diagram = freeform("Review", boxes);
    diagram.bongos = Some(DiagramMeta {
        title: Some("Review".into()),
        kind: Some(DiagramKind::Review),
        ..DiagramMeta::default()
    });
    diagram
}

fn input<'a>(diagram: &'a Diagram, notes: &'a [OutlineNote]) -> PromptInput<'a> {
    PromptInput {
        diagram,
        canvas_path: "diagrams/flow.canvas",
        visibility: Visibility::Shared,
        notes,
        context: None,
        candidates: None,
        anchor: None,
    }
}

fn prompt_of(input: &PromptInput) -> String {
    build_request(input, None)
        .expect("a shared diagram gives a request")
        .prompt
}

fn context() -> ProjectContext {
    ProjectContext {
        task_goal: Some("Cache the parser".into()),
        plan_headings: vec!["Design".into()],
        module_names: vec!["parser".into()],
        diagram_titles: vec!["Old flow".into()],
    }
}

fn candidates(origin: CandidateOrigin, titles: &[&str]) -> Candidates {
    Candidates {
        origin,
        items: titles
            .iter()
            .map(|title| CandidateRef {
                title: title.to_string(),
                binding: Some(CodeBinding {
                    path: "src/lib.rs".into(),
                    start_line: 3,
                    end_line: 9,
                    symbol: Some(title.to_string()),
                    snippet: Some(vec!["SECRET CODE TEXT".into()]),
                    state: None,
                    proposal: None,
                    extra: Default::default(),
                }),
                label: Some("calls".into()),
            })
            .collect(),
    }
}

#[test]
fn prompt_never_contains_a_note_not_passed_in() {
    let diagram = freeform("Flow", &[("a", "Parser"), ("b", "Lexer")]);
    // The diagram has two notes; the caller drops the human-only one and passes the other.
    let all_notes = [
        OutlineNote {
            anchor: "a".into(),
            text: "shared note text".into(),
        },
        OutlineNote {
            anchor: "b".into(),
            text: "hidden note text".into(),
        },
    ];
    let shared = &all_notes[..1];
    let with_both = prompt_of(&input(&diagram, &all_notes));
    assert!(with_both.contains("hidden note text"));

    let prompt = prompt_of(&input(&diagram, shared));
    assert!(prompt.contains("shared note text"));
    assert!(!prompt.contains("hidden note text"));

    let none: [OutlineNote; 0] = [];
    let prompt = prompt_of(&input(&diagram, &none));
    assert!(!prompt.contains("shared note text"));
    assert!(!prompt.contains("hidden note text"));
}

#[test]
fn human_only_diagram_gives_no_request() {
    let diagram = freeform("Flow", &[("a", "Parser")]);
    let ctx = context();
    let mut turn = input(&diagram, &[]);
    turn.visibility = Visibility::HumanOnly;
    turn.context = Some(&ctx);
    assert_eq!(build_request(&turn, None), None);
}

#[test]
fn prefix_bytes_match_across_two_diagrams() {
    let first = freeform("Flow", &[("a", "Parser")]);
    let second = review(&[("x", "Server"), ("y", "Db")]);
    let ctx = context();
    let cands = candidates(CandidateOrigin::CallHierarchy, &["handle"]);
    let one = prompt_of(&input(&first, &[]));
    let mut other = input(&second, &[]);
    other.context = Some(&ctx);
    other.candidates = Some(&cands);
    other.anchor = Some("x");
    let two = prompt_of(&other);
    assert!(one.starts_with(PROMPT_PREFIX));
    assert!(two.starts_with(PROMPT_PREFIX));
    assert_eq!(
        one.as_bytes()[..PROMPT_PREFIX.len()],
        two.as_bytes()[..PROMPT_PREFIX.len()]
    );
    assert_ne!(one, two);
}

#[test]
fn empty_diagram_without_context_is_tier_zero_and_anchor_free() {
    let diagram = Diagram::new_freeform("Empty", Direction::Right);
    let prompt = prompt_of(&input(&diagram, &[]));
    let expected = format!(
        "{PROMPT_PREFIX}\n{}\nNo box is selected.\n",
        outline::render(&diagram, "diagrams/flow.canvas", &[])
    );
    assert_eq!(prompt, expected);
    assert!(!prompt.contains("# Project"));
    assert!(!prompt.contains("# Candidates"));
}

#[test]
fn nothing_selected_gives_an_anchor_free_request() {
    let diagram = freeform("Flow", &[("a", "Parser")]);
    let mut turn = input(&diagram, &[]);
    assert!(prompt_of(&turn).ends_with("No box is selected.\n"));
    turn.anchor = Some("missing");
    assert!(prompt_of(&turn).ends_with("No box is selected.\n"));
    turn.anchor = Some("a");
    assert!(prompt_of(&turn).ends_with("Selected box: a\n"));
}

#[test]
fn context_is_tier_one_in_order_before_the_outline() {
    let diagram = freeform("Flow", &[("a", "Parser")]);
    let ctx = context();
    let mut turn = input(&diagram, &[]);
    turn.context = Some(&ctx);
    let prompt = prompt_of(&turn);
    let project = prompt.find("# Project").expect("tier 1 present");
    let outline = prompt.find("# Outline").expect("tier 0 present");
    assert!(project < outline);
    assert!(prompt.contains("- Task goal: Cache the parser\n"));
    assert!(prompt.contains("- Modules: parser\n"));

    let empty = ProjectContext::default();
    turn.context = Some(&empty);
    assert!(!prompt_of(&turn).contains("# Project"));
}

#[test]
fn review_candidates_are_tier_two_without_code_text() {
    let diagram = review(&[("a", "Server")]);
    let ctx = context();
    let cands = candidates(CandidateOrigin::CallHierarchy, &["handle"]);
    let mut turn = input(&diagram, &[]);
    turn.context = Some(&ctx);
    turn.candidates = Some(&cands);
    let prompt = prompt_of(&turn);
    let project = prompt.find("# Project").unwrap();
    let tier_two = prompt.find("# Candidates").unwrap();
    let outline = prompt.find("# Outline").unwrap();
    assert!(project < tier_two && tier_two < outline);
    assert!(prompt.contains("- \"handle\" (src/lib.rs:3-9 handle), arrow \"calls\"\n"));
    assert!(!prompt.contains("SECRET CODE TEXT"));
    assert!(!prompt.contains(MODEL_ONLY_LIMIT));
}

#[test]
fn no_candidates_is_tier_zero_and_one_only() {
    let diagram = review(&[("a", "Server")]);
    let ctx = context();
    let mut turn = input(&diagram, &[]);
    turn.context = Some(&ctx);
    let prompt = prompt_of(&turn);
    assert!(prompt.contains("# Project"));
    assert!(!prompt.contains("# Candidates"));
}

#[test]
fn review_turn_without_candidates_states_the_box_limit() {
    let diagram = review(&[("a", "Server"), ("b", "Db")]);
    let prompt = prompt_of(&input(&diagram, &[]));
    assert!(prompt.contains(MODEL_ONLY_LIMIT));
    let limit = prompt.find(MODEL_ONLY_LIMIT).unwrap();
    assert!(limit < prompt.find("# Outline").unwrap());

    let freeform = freeform("Flow", &[("a", "Parser")]);
    assert!(!prompt_of(&input(&freeform, &[])).contains(MODEL_ONLY_LIMIT));
}

#[test]
fn freeform_diagram_ignores_candidates() {
    let diagram = freeform("Flow", &[("a", "Parser")]);
    let cands = candidates(CandidateOrigin::References, &["handle"]);
    let mut turn = input(&diagram, &[]);
    turn.candidates = Some(&cands);
    assert!(!prompt_of(&turn).contains("# Candidates"));
}

#[test]
fn model_only_review_turn_states_the_limit() {
    let diagram = review(&[("a", "Server"), ("b", "Db")]);
    let cands = candidates(CandidateOrigin::ModelOnly, &[]);
    let mut turn = input(&diagram, &[]);
    turn.candidates = Some(&cands);
    let prompt = prompt_of(&turn);
    assert!(prompt.contains(MODEL_ONLY_LIMIT));
    assert!(!PROMPT_PREFIX.contains(MODEL_ONLY_LIMIT));
}

#[test]
fn outline_does_not_carry_edges_beyond_the_diagram() {
    let mut diagram = freeform("Flow", &[("a", "Parser"), ("b", "Lexer")]);
    diagram.edges.push(Edge::new("e1", "a", "b"));
    let prompt = prompt_of(&input(&diagram, &[]));
    assert!(prompt.contains("- e1: a -> b (solid)\n"));
}

#[test]
fn parse_reply_reads_the_schema_and_keeps_three() {
    let op = r#"{"op": {"op": "set_kind", "id": "a", "kind": "db"}}"#;
    let text = format!(r#"{{"proposals": [{op}, {op}, {op}, {op}]}}"#);
    let reply = parse_reply(&text).unwrap();
    assert_eq!(reply.proposals.len(), 3);
    let fenced = format!("```json\n{text}\n```");
    assert_eq!(parse_reply(&fenced).unwrap().proposals.len(), 3);
    let bare_fence = format!("```\n{text}\n```");
    assert_eq!(parse_reply(&bare_fence).unwrap().proposals.len(), 3);
    assert!(
        parse_reply(r#"{"proposals": []}"#)
            .unwrap()
            .proposals
            .is_empty()
    );
}

#[test]
fn malformed_reply_is_an_error_not_a_panic() {
    for text in [
        "",
        "   ",
        "not json",
        "{",
        "[]",
        "null",
        r#"{"proposals": 3}"#,
        r#"{"proposals": [{"op": {"op": "teleport"}}]}"#,
        r#"{"proposals": [], "extra": 1}"#,
        r#"Here you go: {"proposals": []}"#,
        "```python\n{\"proposals\": []}\n```",
        "```",
        "``````",
        "```json```",
        "\u{0}\u{ffff}",
    ] {
        assert!(parse_reply(text).is_err(), "{text:?} should be an error");
    }
}
