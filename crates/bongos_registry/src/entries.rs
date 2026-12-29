use std::sync::Arc;

/// One entry of a registry: its optional name and its pointer (`Arc<T>` or `Rc<T>`).
struct Entry<P> {
    name: Option<Arc<str>>,
    value: P,
}

/// The ordered entries shared by [`crate::Registry`] and [`crate::LocalRegistry`], with the seal.
pub(crate) struct Entries<P> {
    entries: Vec<Entry<P>>,
    sealed: Option<&'static str>,
}

impl<P: Clone> Entries<P> {
    pub(crate) fn new() -> Self {
        Self {
            entries: Vec::new(),
            sealed: None,
        }
    }

    fn position(&self, name: &str) -> Option<usize> {
        self.entries
            .iter()
            .position(|entry| entry.name.as_deref() == Some(name))
    }

    /// Returns the message to report when the registry is sealed, naming the entry and the sealer.
    pub(crate) fn sealed_message(&self, name: Option<&str>) -> Option<String> {
        self.sealed.map(|what| {
            format!(
                "bongos_registry: cannot register {} after the registry was sealed by {what}",
                name.unwrap_or("<unnamed>")
            )
        })
    }

    pub(crate) fn insert(&mut self, name: Arc<str>, value: P) -> Option<P> {
        match self.position(&name) {
            Some(index) => Some(std::mem::replace(&mut self.entries[index].value, value)),
            None => {
                self.entries.push(Entry {
                    name: Some(name),
                    value,
                });
                None
            }
        }
    }

    pub(crate) fn insert_before(&mut self, before: &str, name: Arc<str>, value: P) {
        if let Some(index) = self.position(&name) {
            self.entries.remove(index);
        }
        let entry = Entry {
            name: Some(name),
            value,
        };
        match self.position(before) {
            Some(index) => self.entries.insert(index, entry),
            None => self.entries.push(entry),
        }
    }

    pub(crate) fn push(&mut self, value: P) {
        self.entries.push(Entry { name: None, value });
    }

    pub(crate) fn remove(&mut self, name: &str) -> Option<P> {
        let index = self.position(name)?;
        Some(self.entries.remove(index).value)
    }

    pub(crate) fn get(&self, name: &str) -> Option<P> {
        let index = self.position(name)?;
        Some(self.entries[index].value.clone())
    }

    pub(crate) fn names(&self) -> Vec<Arc<str>> {
        self.entries
            .iter()
            .filter_map(|entry| entry.name.clone())
            .collect()
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(crate) fn seal(&mut self, what: &'static str) {
        self.sealed.get_or_insert(what);
    }

    pub(crate) fn values(&self) -> impl Iterator<Item = P> + '_ {
        self.entries.iter().map(|entry| entry.value.clone())
    }
}

/// Reports an insert into a sealed registry: a panic in debug builds, an error log in release
/// builds. Called with no lock or borrow held.
pub(crate) fn report_sealed(message: String) {
    if cfg!(debug_assertions) {
        panic!("{message}");
    } else {
        log::error!("{message}");
    }
}
