use std::rc::Rc;
use std::sync::{Arc, Weak, mpsc};
use std::thread;
use std::time::Duration;

use crate::{LocalRegistry, Registry};

fn texts(snapshot: &[Arc<str>]) -> Vec<String> {
    snapshot.iter().map(|entry| entry.to_string()).collect()
}

fn local_texts(snapshot: &[Rc<str>]) -> Vec<String> {
    snapshot.iter().map(|entry| entry.to_string()).collect()
}

fn names(names: Vec<Arc<str>>) -> Vec<String> {
    names.iter().map(|name| name.to_string()).collect()
}

#[test]
fn replace_keeps_position() {
    let registry = Registry::<str>::new();
    assert!(registry.insert("a", Arc::from("a1")).is_none());
    assert!(registry.insert("b", Arc::from("b1")).is_none());
    assert!(registry.insert("c", Arc::from("c1")).is_none());
    let old = registry.insert("b", Arc::from("b2"));
    assert_eq!(old.as_deref(), Some("b1"));
    assert_eq!(texts(&registry.snapshot()), ["a1", "b2", "c1"]);
    assert_eq!(names(registry.names()), ["a", "b", "c"]);
    assert_eq!(registry.get("b").as_deref(), Some("b2"));
    assert_eq!(registry.len(), 3);
}

#[test]
fn local_replace_keeps_position() {
    let registry = LocalRegistry::<str>::new();
    assert!(registry.insert("a", Rc::from("a1")).is_none());
    assert!(registry.insert("b", Rc::from("b1")).is_none());
    assert!(registry.insert("c", Rc::from("c1")).is_none());
    let old = registry.insert("b", Rc::from("b2"));
    assert_eq!(old.as_deref(), Some("b1"));
    assert_eq!(local_texts(&registry.snapshot()), ["a1", "b2", "c1"]);
    assert_eq!(names(registry.names()), ["a", "b", "c"]);
    assert_eq!(registry.get("b").as_deref(), Some("b2"));
}

#[test]
fn insert_before_present_target() {
    let registry = Registry::<str>::new();
    registry.insert("a", Arc::from("a"));
    registry.insert("c", Arc::from("c"));
    registry.insert_before("c", "b", Arc::from("b"));
    assert_eq!(texts(&registry.snapshot()), ["a", "b", "c"]);
    assert_eq!(names(registry.names()), ["a", "b", "c"]);

    let local = LocalRegistry::<str>::new();
    local.insert("a", Rc::from("a"));
    local.insert("c", Rc::from("c"));
    local.insert_before("c", "b", Rc::from("b"));
    assert_eq!(local_texts(&local.snapshot()), ["a", "b", "c"]);
}

#[test]
fn insert_before_absent_target_appends() {
    let registry = Registry::<str>::new();
    registry.insert("a", Arc::from("a"));
    registry.insert_before("missing", "b", Arc::from("b"));
    assert_eq!(texts(&registry.snapshot()), ["a", "b"]);

    let local = LocalRegistry::<str>::new();
    local.insert("a", Rc::from("a"));
    local.insert_before("missing", "b", Rc::from("b"));
    assert_eq!(local_texts(&local.snapshot()), ["a", "b"]);
}

#[test]
fn insert_before_moves_an_existing_name() {
    let registry = Registry::<str>::new();
    registry.insert("a", Arc::from("a"));
    registry.insert("b", Arc::from("b1"));
    registry.insert_before("a", "b", Arc::from("b2"));
    assert_eq!(texts(&registry.snapshot()), ["b2", "a"]);
    assert_eq!(registry.len(), 2);
}

#[test]
fn push_keeps_duplicates() {
    let registry = Registry::<str>::new();
    let entry: Arc<str> = Arc::from("same");
    registry.push(entry.clone());
    registry.insert("named", Arc::from("named"));
    registry.push(entry);
    assert_eq!(texts(&registry.snapshot()), ["same", "named", "same"]);
    assert_eq!(names(registry.names()), ["named"]);
    assert_eq!(registry.len(), 3);

    let local = LocalRegistry::<str>::new();
    let entry: Rc<str> = Rc::from("same");
    local.push(entry.clone());
    local.push(entry);
    assert_eq!(local_texts(&local.snapshot()), ["same", "same"]);
    assert!(local.names().is_empty());
}

#[test]
fn remove_then_snapshot() {
    let registry = Registry::<str>::new();
    registry.insert("a", Arc::from("a"));
    registry.insert("b", Arc::from("b"));
    assert_eq!(registry.remove("a").as_deref(), Some("a"));
    assert!(registry.remove("a").is_none());
    assert!(registry.get("a").is_none());
    assert_eq!(texts(&registry.snapshot()), ["b"]);
    assert_eq!(registry.remove("b").as_deref(), Some("b"));
    assert!(registry.is_empty());
    assert!(registry.snapshot().is_empty());

    let local = LocalRegistry::<str>::new();
    local.insert("a", Rc::from("a"));
    assert_eq!(local.remove("a").as_deref(), Some("a"));
    assert!(local.is_empty());
}

#[test]
fn earlier_snapshot_is_unchanged() {
    let registry = Registry::<str>::new();
    registry.insert("a", Arc::from("a1"));
    let before = registry.snapshot();
    registry.insert("a", Arc::from("a2"));
    registry.insert("b", Arc::from("b"));
    registry.push(Arc::from("c"));
    assert_eq!(texts(&before), ["a1"]);
    assert_eq!(texts(&registry.snapshot()), ["a2", "b", "c"]);

    let local = LocalRegistry::<str>::new();
    local.insert("a", Rc::from("a1"));
    let before = local.snapshot();
    local.remove("a");
    assert_eq!(local_texts(&before), ["a1"]);
    assert!(local.snapshot().is_empty());
}

#[test]
fn seal_returns_the_snapshot() {
    let registry = Registry::<str>::new();
    registry.insert("a", Arc::from("a"));
    assert_eq!(texts(&registry.seal("startup")), ["a"]);
    assert_eq!(registry.remove("a").as_deref(), Some("a"));
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "cannot register late after the registry was sealed by startup")]
fn sealed_insert_panics_in_debug() {
    let registry = Registry::<str>::new();
    registry.seal("startup");
    registry.insert("late", Arc::from("late"));
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "cannot register late after the registry was sealed by startup")]
fn sealed_insert_before_panics_in_debug() {
    let registry = Registry::<str>::new();
    registry.seal("startup");
    registry.insert_before("a", "late", Arc::from("late"));
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "cannot register <unnamed> after the registry was sealed by startup")]
fn sealed_push_panics_in_debug() {
    let registry = Registry::<str>::new();
    registry.seal("startup");
    registry.push(Arc::from("late"));
}

#[cfg(debug_assertions)]
#[test]
#[should_panic(expected = "cannot register late after the registry was sealed by startup")]
fn local_sealed_insert_panics_in_debug() {
    let registry = LocalRegistry::<str>::new();
    registry.seal("startup");
    registry.insert("late", Rc::from("late"));
}

#[cfg(not(debug_assertions))]
#[test]
fn sealed_insert_is_ignored_in_release() {
    let registry = Registry::<str>::new();
    registry.insert("a", Arc::from("a"));
    registry.seal("startup");
    assert!(registry.insert("a", Arc::from("a2")).is_none());
    registry.insert_before("a", "b", Arc::from("b"));
    registry.push(Arc::from("c"));
    assert_eq!(texts(&registry.snapshot()), ["a"]);

    let local = LocalRegistry::<str>::new();
    local.seal("startup");
    local.insert("late", Rc::from("late"));
    local.push(Rc::from("c"));
    assert!(local.is_empty());
}

type Hook = dyn Fn() + Send + Sync;

#[test]
fn hook_registering_during_iteration_does_not_deadlock() {
    let (done, finished) = mpsc::channel();
    thread::spawn(move || {
        let registry: Arc<Registry<Hook>> = Arc::new(Registry::new());
        let weak: Weak<Registry<Hook>> = Arc::downgrade(&registry);
        registry.insert(
            "registers",
            Arc::new(move || {
                if let Some(registry) = weak.upgrade() {
                    registry.insert("late", Arc::new(|| {}));
                    registry.push(Arc::new(|| {}));
                    registry.remove("missing");
                    assert!(registry.get("late").is_some());
                }
            }),
        );
        let snapshot = registry.snapshot();
        for hook in snapshot.iter() {
            hook();
        }
        done.send((snapshot.len(), registry.len())).ok();
    });
    let lengths = finished
        .recv_timeout(Duration::from_secs(30))
        .expect("the hook deadlocked or panicked");
    assert_eq!(lengths, (1, 3));
}

#[test]
fn local_hook_registering_during_iteration_does_not_panic() {
    let registry: Rc<LocalRegistry<dyn Fn()>> = Rc::new(LocalRegistry::new());
    let weak = Rc::downgrade(&registry);
    registry.insert(
        "registers",
        Rc::new(move || {
            if let Some(registry) = weak.upgrade() {
                registry.insert("late", Rc::new(|| {}));
            }
        }),
    );
    let snapshot = registry.snapshot();
    for hook in snapshot.iter() {
        hook();
    }
    assert_eq!(snapshot.len(), 1);
    assert_eq!(registry.len(), 2);
}

#[test]
fn concurrent_inserts_keep_every_entry() {
    const THREADS: usize = 8;
    const PER_THREAD: usize = 100;
    let registry: Arc<Registry<str>> = Arc::new(Registry::new());
    let handles: Vec<_> = (0..THREADS)
        .map(|thread_index| {
            let registry = registry.clone();
            thread::spawn(move || {
                for entry_index in 0..PER_THREAD {
                    let name = format!("{thread_index}-{entry_index}");
                    registry.insert(name.as_str(), Arc::from(name.as_str()));
                    registry.snapshot();
                }
            })
        })
        .collect();
    for handle in handles {
        handle.join().expect("an inserting thread panicked");
    }
    assert_eq!(registry.len(), THREADS * PER_THREAD);
    assert_eq!(registry.snapshot().len(), THREADS * PER_THREAD);
    for thread_index in 0..THREADS {
        for entry_index in 0..PER_THREAD {
            let name = format!("{thread_index}-{entry_index}");
            assert_eq!(registry.get(&name).as_deref(), Some(name.as_str()));
        }
    }
}

#[test]
fn registry_is_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<Registry<Hook>>();
    assert_send_sync::<crate::Slot<Hook>>();
}
