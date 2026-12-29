use std::rc::Rc;
use std::sync::Arc;

use crate::{LocalSlot, Slot};

#[test]
fn slot_set_take_get_replace() {
    let slot = Slot::<str>::new();
    assert!(slot.get().is_none());
    assert!(slot.set(Arc::from("a")).is_none());
    assert_eq!(slot.get().as_deref(), Some("a"));
    assert_eq!(slot.set(Arc::from("b")).as_deref(), Some("a"));
    assert_eq!(slot.get().as_deref(), Some("b"));
    assert_eq!(slot.take().as_deref(), Some("b"));
    assert!(slot.get().is_none());
    assert!(slot.take().is_none());
}

#[test]
fn local_slot_set_take_get_replace() {
    let slot = LocalSlot::<str>::new();
    assert!(slot.get().is_none());
    assert!(slot.set(Rc::from("a")).is_none());
    assert_eq!(slot.get().as_deref(), Some("a"));
    assert_eq!(slot.set(Rc::from("b")).as_deref(), Some("a"));
    assert_eq!(slot.get().as_deref(), Some("b"));
    assert_eq!(slot.take().as_deref(), Some("b"));
    assert!(slot.get().is_none());
    assert!(slot.take().is_none());
}

#[test]
fn slot_holds_trait_objects() {
    let slot: Slot<dyn Fn() -> u32 + Send + Sync> = Slot::default();
    slot.set(Arc::new(|| 7));
    assert_eq!(slot.get().map(|f| f()), Some(7));

    let local: LocalSlot<dyn Fn() -> u32> = LocalSlot::default();
    local.set(Rc::new(|| 8));
    assert_eq!(local.get().map(|f| f()), Some(8));
}
