use crate::BusyGuards;

#[test]
fn a_held_key_is_refused_with_the_key_and_freed_on_drop() {
    let guards = BusyGuards::new();
    let first = guards.try_acquire("a".to_string()).ok().expect("free key");
    assert!(guards.try_acquire("a".to_string()).err() == Some("a".to_string()));
    assert!(guards.try_acquire("b".to_string()).is_ok());
    drop(first);
    assert!(guards.try_acquire("a".to_string()).is_ok());
}
