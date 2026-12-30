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

#[test]
fn is_busy_while_the_guard_lives_and_free_after_drop() {
    let guards = BusyGuards::new();
    assert!(!guards.is_busy(&"a".to_string()));
    let guard = guards.try_acquire("a".to_string()).ok().expect("free key");
    assert!(guards.is_busy(&"a".to_string()));
    assert!(!guards.is_busy(&"b".to_string()));
    drop(guard);
    assert!(!guards.is_busy(&"a".to_string()));
}
