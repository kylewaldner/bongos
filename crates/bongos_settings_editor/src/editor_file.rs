//! One staged copy of each settings file per process. Views of the same file share it, so edits
//! staged from one place show in every other.

use std::collections::HashMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bongos_settings_model::Draft;
use fs::Fs;
use gpui::{App, AppContext as _, Context, Entity, Global, Task};

/// A settings file as loaded, with the edits staged against it.
pub struct EditorFile {
    pub path: PathBuf,
    pub draft: Draft,
    /// Whether the file's text has been read yet.
    pub loaded: bool,
}

impl EditorFile {
    /// The shared `EditorFile` of `path`, created empty on first use.
    pub fn shared(path: &Path, cx: &mut App) -> Entity<EditorFile> {
        if let Some(existing) = cx.default_global::<EditorFiles>().files.get(path).cloned() {
            return existing;
        }
        let file = cx.new(|_| EditorFile {
            path: path.to_path_buf(),
            draft: Draft::default(),
            loaded: false,
        });
        cx.global_mut::<EditorFiles>()
            .files
            .insert(path.to_path_buf(), file.clone());
        file
    }

    /// Reads the file and rebases the draft on its text. A file that does not exist is an empty
    /// one. Any other read error leaves the draft as it was.
    pub fn reload(&self, fs: Arc<dyn Fs>, cx: &mut Context<Self>) -> Task<()> {
        let path = self.path.clone();
        cx.spawn(async move |this, cx| {
            let text = match fs.load(&path).await {
                Ok(text) => text,
                Err(error) => match error.downcast_ref::<std::io::Error>() {
                    Some(error) if error.kind() == ErrorKind::NotFound => String::new(),
                    _ => {
                        log::error!("could not read {}: {error:#}", path.display());
                        return;
                    }
                },
            };
            this.update(cx, |file, cx| {
                if file.loaded {
                    file.draft.rebase(text);
                } else {
                    file.draft = Draft::new(text);
                    file.loaded = true;
                }
                cx.notify();
            })
            .ok();
        })
    }
}

/// Every `EditorFile` of the process, by path.
#[derive(Default)]
pub struct EditorFiles {
    files: HashMap<PathBuf, Entity<EditorFile>>,
}

impl Global for EditorFiles {}
