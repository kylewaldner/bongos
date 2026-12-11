use super::*;

fn add_box() -> SuggestOp {
    SuggestOp::AddBox {
        anchor: "a".into(),
        title: "Cache".into(),
        kind: Some("service".into()),
        edge_label: None,
        binding: None,
    }
}

#[test]
fn ops_round_trip_through_reply() {
    let proposals = vec![
        Proposal {
            op: add_box(),
            why: Some("it is missing".into()),
        },
        Proposal {
            op: SuggestOp::AddEdge {
                from: "a".into(),
                to: "b".into(),
                label: Some("calls".into()),
                style: None,
            },
            why: None,
        },
        Proposal {
            op: SuggestOp::SetKind {
                id: "a".into(),
                kind: "store".into(),
            },
            why: None,
        },
    ];
    let reply = SuggestReply { proposals };
    let text = serde_json::to_string(&reply).unwrap();
    assert!(text.contains("\"op\":\"add_box\""));
    assert!(text.contains("\"op\":\"add_edge\""));
    assert!(text.contains("\"op\":\"set_kind\""));
    assert_eq!(SuggestReply::from_json(&text).unwrap(), reply);
}

#[test]
fn unknown_op_fails() {
    let text = r#"{"proposals":[{"op":{"op":"delete_box","id":"a"}}]}"#;
    assert!(SuggestReply::from_json(text).is_err());
}

#[test]
fn non_schema_reply_fails() {
    assert!(SuggestReply::from_json("[]").is_err());
    assert!(SuggestReply::from_json(r#"{"items":[]}"#).is_err());
    assert!(SuggestReply::from_json("not json").is_err());
}

#[test]
fn proposals_are_truncated_to_three() {
    let one = Proposal {
        op: add_box(),
        why: None,
    };
    let reply = SuggestReply {
        proposals: vec![one; 5],
    };
    let text = serde_json::to_string(&reply).unwrap();
    assert_eq!(
        SuggestReply::from_json(&text).unwrap().proposals.len(),
        MAX_PROPOSALS
    );
}
