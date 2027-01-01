use crate::{HoldScope, Link, LinkState, TokenFact};
use bongos_core::time::Timestamp;

fn at(s: i64) -> Timestamp {
    Timestamp::from_unix_seconds(s)
}

fn link(token: TokenFact, hold: Option<(Option<i64>, HoldScope)>) -> Link {
    let mut link = Link { token, hold: None };
    if let Some((until, scope)) = hold {
        link.hold(until.map(at), scope);
    }
    link
}

#[test]
fn state_follows_its_precedence() {
    let held = Some((Some(10), HoldScope::All));
    assert_eq!(link(TokenFact::Absent, held).state(), LinkState::NoToken);
    assert_eq!(link(TokenFact::Rejected, held).state(), LinkState::Rejected);
    assert_eq!(
        link(TokenFact::Present, held).state(),
        LinkState::RateLimited {
            until: Some(at(10))
        }
    );
    assert_eq!(link(TokenFact::Present, None).state(), LinkState::Ready);
    assert_eq!(Link::default().state(), LinkState::NoToken);
}

#[test]
fn clearing_the_token_keeps_the_hold() {
    let mut l = link(TokenFact::Rejected, Some((Some(10), HoldScope::All)));
    l.clear_token();
    assert_eq!(l.token, TokenFact::Absent);
    assert!(l.hold.is_some());
}

#[test]
fn accepting_a_token_clears_rejection_and_hold() {
    let mut l = link(TokenFact::Rejected, Some((None, HoldScope::All)));
    l.accept_token();
    assert_eq!(l.state(), LinkState::Ready);
    assert!(l.hold.is_none());
}

#[test]
fn allows_by_hold_scope_and_time() {
    let auto = link(TokenFact::Present, Some((Some(10), HoldScope::Automatic)));
    assert!(!auto.allows(at(9), true));
    assert!(auto.allows(at(9), false));
    assert!(auto.allows(at(10), true));
    assert!(auto.allows(at(11), true));

    let all = link(TokenFact::Present, Some((Some(10), HoldScope::All)));
    assert!(!all.allows(at(9), true));
    assert!(!all.allows(at(9), false));
    assert!(all.allows(at(10), false));
    assert!(all.allows(at(11), false));

    let open = link(TokenFact::Present, Some((None, HoldScope::All)));
    assert!(!open.allows(at(1_000_000), false));
}

#[test]
fn rejected_blocks_and_no_token_allows() {
    assert!(!link(TokenFact::Rejected, None).allows(at(0), false));
    assert!(!link(TokenFact::Rejected, None).allows(at(0), true));
    assert!(Link::default().allows(at(0), true));
    assert!(Link::default().allows(at(0), false));
    assert!(Link::default().allows(at(0), false));
}
