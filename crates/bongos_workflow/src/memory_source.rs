//! A [`DefinitionSource`] over an in-memory file set.

use std::io;

use bongos_definitions_check_model::DefinitionFiles;
use bongos_workflow_model::DefinitionSource;

/// The files of a [`DefinitionFiles`], read through its read counter.
pub struct MemorySource<'a> {
    files: &'a DefinitionFiles,
}

impl<'a> MemorySource<'a> {
    pub fn new(files: &'a DefinitionFiles) -> Self {
        Self { files }
    }
}

impl DefinitionSource for MemorySource<'_> {
    fn read(&self, path: &str) -> io::Result<Vec<u8>> {
        self.files
            .read(path)
            .map(<[u8]>::to_vec)
            .ok_or_else(|| io::Error::from(io::ErrorKind::NotFound))
    }

    fn list(&self, dir: &str) -> io::Result<Vec<String>> {
        let prefix = if dir.is_empty() {
            String::new()
        } else {
            format!("{}/", dir.trim_end_matches('/'))
        };
        Ok(self
            .files
            .paths()
            .into_iter()
            .filter_map(|path| path.strip_prefix(prefix.as_str()))
            .map(str::to_string)
            .collect())
    }
}
