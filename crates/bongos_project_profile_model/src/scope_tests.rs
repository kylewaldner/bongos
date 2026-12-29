use bongos_lanes_model::LaneId;

use crate::scope::{LanePattern, Target, VariableScope};

fn parse(text: &str) -> Result<VariableScope, crate::scope::ScopeError> {
    text.parse()
}

/// Whether the scope text parses and reaches `target`; a text that does not parse reaches nothing.
fn reaches(text: &str, target: Target<'_>) -> bool {
    parse(text).is_ok_and(|scope| scope.reaches(target))
}

#[test]
fn scope_parses_and_displays_back_the_same_text() {
    for (text, complete) in [
        ("all", true),
        ("kind:implement", true),
        ("lane:implement-{lane_index}", true),
        ("lane:implement-2", true),
        ("timer:nightly", true),
        ("kind:", false),
        ("lane:", false),
        ("timer:", false),
    ] {
        let scope = parse(text).unwrap_or_else(|error| panic!("{text}: {error}"));
        assert_eq!(scope.to_string(), text);
        assert_eq!(scope.is_complete(), complete, "{text}");
    }
    assert_eq!(parse("all"), Ok(VariableScope::All));
    assert_eq!(
        parse("kind:implement"),
        Ok(VariableScope::Kind("implement".into()))
    );
    assert_eq!(
        parse("lane:implement-1"),
        Ok(VariableScope::Lane(LanePattern::new("implement-1")))
    );
    assert_eq!(
        parse("timer:nightly"),
        Ok(VariableScope::Timer("nightly".into()))
    );
    assert_eq!(parse("kind:"), Ok(VariableScope::Kind(String::new())));
    for refused in ["bogus", "All", " all", "", "kind", "all "] {
        let error = parse(refused).unwrap_err();
        assert_eq!(error.text(), refused);
    }
}

#[test]
fn scope_against_a_kind_target() {
    let target = Target::Kind("implement");
    for (text, expected) in [
        ("all", true),
        ("kind:implement", true),
        ("lane:implement", true),
        ("lane:implement-3", true),
        ("lane:implement-0", true),
        ("lane:implement-007", true),
        ("lane:implement-{lane_index}", true),
        ("kind:", false),
        ("lane:", false),
        ("timer:", false),
        ("timer:nightly", false),
        ("kind:review", false),
        ("lane:review-1", false),
        ("bogus", false),
        ("All", false),
        (" all", false),
    ] {
        assert_eq!(reaches(text, target), expected, "{text}");
    }
}

#[test]
fn scope_against_a_lane_target() {
    let lane = LaneId::new("implement", 1);
    let target = Target::Lane(&lane);
    for (text, expected) in [
        ("all", true),
        ("kind:implement", true),
        ("lane:implement-1", true),
        ("lane:implement-{lane_index}", true),
        ("lane:implement", false),
        ("lane:implement-3", false),
        ("lane:implement-0", false),
        ("lane:implement-007", false),
        ("kind:", false),
        ("lane:", false),
        ("timer:", false),
        ("timer:nightly", false),
        ("kind:review", false),
        ("bogus", false),
        ("All", false),
        (" all", false),
    ] {
        assert_eq!(reaches(text, target), expected, "{text}");
    }
    // The index is the lane's own: a pattern is not the number 7 written with zeros.
    let seven = LaneId::new("implement", 7);
    assert!(reaches("lane:implement-7", Target::Lane(&seven)));
    assert!(!reaches("lane:implement-007", Target::Lane(&seven)));
}
