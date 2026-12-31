//! A value one thread publishes whole and others read without waiting on each other's work: a
//! reader takes the current `Arc` and reads it at leisure, so it sees either the old value or the
//! new one, never a mix of the two.

use std::sync::{Arc, PoisonError, RwLock};

/// A whole value, swapped by [`Published::publish`] and read by [`Published::load`].
pub(crate) struct Published<T> {
    current: RwLock<Arc<T>>,
}

impl<T> Published<T> {
    pub(crate) fn new(initial: T) -> Self {
        Self {
            current: RwLock::new(Arc::new(initial)),
        }
    }

    /// Replaces the value whole; readers holding the old one keep it.
    pub(crate) fn publish(&self, value: T) {
        let value = Arc::new(value);
        *self
            .current
            .write()
            .unwrap_or_else(PoisonError::into_inner) = value;
    }

    /// The value last published (or the initial one).
    pub(crate) fn load(&self) -> Arc<T> {
        self.current
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone()
    }
}

impl<T: Default> Default for Published<T> {
    fn default() -> Self {
        Self::new(T::default())
    }
}

#[cfg(test)]
mod tests {
    use super::Published;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};

    #[test]
    fn load_before_any_publish_is_the_default() {
        let published: Published<(u32, String)> = Published::default();
        assert_eq!(*published.load(), (0, String::new()));
    }

    #[test]
    fn load_after_publish_is_the_published_value_and_old_loads_keep_theirs() {
        let published = Published::new(1u32);
        let old = published.load();
        published.publish(2);
        assert_eq!(*old, 1);
        assert_eq!(*published.load(), 2);
    }

    #[test]
    fn a_reader_racing_a_publisher_sees_whole_values_only() {
        #[derive(Default)]
        struct Generation {
            a: u64,
            b: u64,
            c: String,
        }
        const ROUNDS: u64 = 20_000;
        let published = Arc::new(Published::<Generation>::default());
        let stop = Arc::new(AtomicBool::new(false));
        let readers: Vec<_> = (0..4)
            .map(|_| {
                let (published, stop) = (published.clone(), stop.clone());
                std::thread::spawn(move || {
                    let mut last = 0;
                    loop {
                        let done = stop.load(Ordering::Acquire);
                        let seen = published.load();
                        assert_eq!(seen.b, seen.a * 2);
                        if seen.a > 0 {
                            assert_eq!(seen.c, seen.a.to_string());
                        } else {
                            assert!(seen.c.is_empty(), "the default before any publish");
                        }
                        assert!(seen.a >= last, "generations go forward");
                        last = seen.a;
                        if done {
                            return last;
                        }
                    }
                })
            })
            .collect();
        for n in 1..=ROUNDS {
            published.publish(Generation {
                a: n,
                b: n * 2,
                c: n.to_string(),
            });
        }
        stop.store(true, Ordering::Release);
        for reader in readers {
            assert_eq!(reader.join().unwrap(), ROUNDS);
        }
    }
}
