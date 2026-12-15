//! One staged copy of each settings file per process. Views of the same file share it, so edits
//! staged from one place show in every other. It also writes the file (Save and Apply) and
//! follows what changes the file outside the editor.

use std::collections::HashMap;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use bongos_settings_model::{Draft, SettingPath, Staged};
use fs::Fs;
use gpui::{App, AppContext as _, Context, Entity, Global, Subscription, Task};
use serde_json::Value;
use settings::{SettingsStore, WriteMode, WriteOutcome};

/// What the editor does with a change it did not make.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct OutsideChange {
    /// The text the settings file holds now.
    pub text: String,
}

/// A settings file as loaded, with the edits staged against it.
pub struct EditorFile {
    pub path: PathBuf,
    pub draft: Draft,
    /// Whether the file's text has been read yet.
    pub loaded: bool,
    /// The text of the last write of this editor, which the file may still deliver late.
    pub(crate) last_written: Option<String>,
    /// How many texts of the user file the store had delivered when this file last looked.
    seen_generation: u64,
    /// Set while the file changed outside the editor and staged edits wait for a choice.
    pub(crate) outside: Option<OutsideChange>,
    /// Whether the staged edits were kept over an outside change (the header says how many
    /// settings Save will change).
    pub(crate) kept_mine: bool,
    /// Why the last write failed, if it did.
    pub(crate) write_error: Option<String>,
    /// What the last Apply did, for the header.
    pub(crate) note: Option<String>,
    busy: bool,
    /// Labels of the restart settings written under the hold, which a later Apply that only
    /// loads still has to name.
    held_restart: Vec<String>,
    _store_changed: Subscription,
}

impl EditorFile {
    /// The shared `EditorFile` of `path`, created empty on first use.
    pub fn shared(path: &Path, cx: &mut App) -> Entity<EditorFile> {
        if let Some(existing) = cx.default_global::<EditorFiles>().files.get(path).cloned() {
            return existing;
        }
        let file = cx.new(|cx| EditorFile {
            path: path.to_path_buf(),
            draft: Draft::default(),
            loaded: false,
            last_written: None,
            seen_generation: 0,
            outside: None,
            kept_mine: false,
            write_error: None,
            note: None,
            busy: false,
            held_restart: Vec::new(),
            _store_changed: cx.observe_global::<SettingsStore>(|file: &mut EditorFile, cx| {
                file.store_changed(cx)
            }),
        });
        cx.global_mut::<EditorFiles>()
            .files
            .insert(path.to_path_buf(), file.clone());
        file
    }

    /// Reads the file once. The settings file of the process is taken from what the store has
    /// observed; any other file, or a store that watches nothing, is read from `fs`. Later
    /// changes come through [`Self::store_changed`] alone. A file that does not exist is an empty
    /// one. Any other read error leaves the file unloaded.
    pub fn reload(&mut self, fs: Arc<dyn Fs>, cx: &mut Context<Self>) -> Task<()> {
        if self.loaded {
            return Task::ready(());
        }
        if self.path.as_path() == paths::settings_file().as_path() {
            let observed = cx
                .try_global::<SettingsStore>()
                .and_then(|store| store.observed_user_text())
                .map(|(text, generation)| (text.to_string(), generation));
            if let Some((text, generation)) = observed {
                self.adopt_first_text(text, generation, cx);
                return Task::ready(());
            }
        }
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
                if !file.loaded {
                    file.adopt_first_text(text, 0, cx);
                }
            })
            .ok();
        })
    }

    fn adopt_first_text(&mut self, text: String, generation: u64, cx: &mut Context<Self>) {
        self.draft = Draft::new(text);
        self.loaded = true;
        self.seen_generation = generation;
        cx.notify();
    }

    /// Whether the file's text does not parse, with what is wrong. Such a file is never written.
    pub fn read_only_problem(&self) -> Option<String> {
        let base = &self.draft.base;
        if base.trim().is_empty() {
            return None;
        }
        serde_json_lenient::from_str::<Value>(base)
            .err()
            .map(|error| format!("The settings file does not parse: {error}"))
    }

    /// Whether a write is in flight.
    pub fn is_busy(&self) -> bool {
        self.busy
    }

    /// Logs what the header says now, so a run without a screen reader can see it.
    fn log_header(&self, cx: &App) {
        let model = crate::header::HeaderModel::of(self, cx);
        let mut lines = model.status;
        lines.extend(model.outside_notice);
        lines.extend(model.error);
        log::info!("settings editor: header: {}", lines.join(" | "));
    }

    /// Looks at the text the store last observed in the settings file.
    fn store_changed(&mut self, cx: &mut Context<Self>) {
        if !self.loaded || self.path.as_path() != paths::settings_file().as_path() {
            cx.notify();
            return;
        }
        if cx
            .try_global::<SettingsStore>()
            .is_some_and(|store| store.held_user_text().is_none())
        {
            self.held_restart.clear();
        }
        let observed = cx
            .try_global::<SettingsStore>()
            .and_then(|store| store.observed_user_text())
            .map(|(text, generation)| (text.to_string(), generation));
        if let Some((text, generation)) = observed
            && generation != self.seen_generation
        {
            self.seen_generation = generation;
            self.see_text(text);
            if self.outside.is_some() {
                self.log_header(cx);
            }
        }
        cx.notify();
    }

    /// A text the file holds that the editor did not write.
    fn see_text(&mut self, text: String) {
        if self.last_written.as_deref() == Some(text.as_str()) {
            // The echo of our own write, seen once.
            self.last_written = None;
            return;
        }
        if text == self.draft.base {
            self.outside = None;
            return;
        }
        if self.draft.staged.is_empty() {
            self.draft.base = text;
            self.outside = None;
            self.kept_mine = false;
        } else {
            self.outside = Some(OutsideChange { text });
        }
    }

    /// The outside change, taken: staged edits are dropped and the file's text is the base.
    /// Does nothing while a write is in flight, which would overwrite the base.
    pub fn reload_outside(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        if let Some(change) = self.outside.take() {
            self.draft.staged.clear();
            self.draft.base = change.text;
            self.kept_mine = false;
            self.write_error = None;
            cx.notify();
        }
    }

    /// The outside change, kept under the staged edits. Returns how many settings Save would
    /// change now. Does nothing while a write is in flight.
    pub fn keep_mine(&mut self, cx: &mut Context<Self>) -> usize {
        if self.busy {
            return self.draft.staged.len();
        }
        let Some(change) = self.outside.take() else {
            return self.draft.staged.len();
        };
        let count = self.draft.rebase(change.text);
        self.kept_mine = true;
        self.write_error = None;
        cx.notify();
        count
    }

    /// Drops every staged edit. Does nothing while a write is in flight.
    pub fn revert(&mut self, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        self.draft.staged.clear();
        self.kept_mine = false;
        self.write_error = None;
        self.note = None;
        if let Some(change) = self.outside.take() {
            self.draft.base = change.text;
        }
        cx.notify();
    }

    /// Writes the staged edits to the file and leaves the store as it is.
    pub fn save(
        &mut self,
        fs: Arc<dyn Fs>,
        restart: Vec<(SettingPath, String)>,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        self.write(fs, WriteMode::Hold, restart, cx)
    }

    /// Writes the staged edits to the file and loads it, or only loads it when nothing is
    /// staged. `restart` lists the settings that take effect after a restart, with their labels.
    pub fn apply(
        &mut self,
        fs: Arc<dyn Fs>,
        restart: Vec<(SettingPath, String)>,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        if !self.draft.staged.is_empty() {
            return self.write(fs, WriteMode::Load, restart, cx);
        }
        if self.busy || self.read_only_problem().is_some() {
            return Task::ready(());
        }
        let held_labels = self.held_restart.clone();
        let rx = cx.global::<SettingsStore>().apply_user_file(fs);
        cx.spawn(async move |this, cx| {
            let result = rx.await;
            this.update(cx, |file, cx| {
                match result {
                    Ok(Ok(())) => {
                        file.write_error = None;
                        file.held_restart.clear();
                        file.note = Some(if held_labels.is_empty() {
                            APPLIED.to_string()
                        } else {
                            restart_note(&held_labels)
                        });
                    }
                    Ok(Err(error)) => file.write_error = Some(format!("{error:#}")),
                    Err(_) => file.write_error = Some("the settings were not applied".into()),
                }
                file.log_header(cx);
                cx.notify();
            })
            .ok();
        })
    }

    fn write(
        &mut self,
        fs: Arc<dyn Fs>,
        mode: WriteMode,
        restart: Vec<(SettingPath, String)>,
        cx: &mut Context<Self>,
    ) -> Task<()> {
        if self.busy
            || !self.loaded
            || self.draft.staged.is_empty()
            || self.read_only_problem().is_some()
            || self.path.as_path() != paths::settings_file().as_path()
        {
            return Task::ready(());
        }
        let rendered = match self.draft.render() {
            Ok(rendered) => rendered,
            Err(error) => {
                self.write_error = Some(error.to_string());
                cx.notify();
                return Task::ready(());
            }
        };
        let snapshot = self.draft.staged.clone();
        let mut restart_labels: Vec<String> = restart
            .into_iter()
            .filter(|(path, _)| snapshot.contains_key(path))
            .map(|(_, label)| label)
            .collect();
        // A Load write ends the hold before it reports back, and ending it clears
        // `held_restart`, so the labels of earlier Saves are taken now.
        let held_labels = self.held_restart.clone();
        let rx = cx.global::<SettingsStore>().write_user_text(
            fs,
            self.draft.base.clone(),
            rendered.clone(),
            mode,
        );
        // The watcher may deliver the written text before the write reports back.
        let previous = self.last_written.replace(rendered.clone());
        self.busy = true;
        self.write_error = None;
        self.note = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = rx.await;
            this.update(cx, |file, cx| {
                file.busy = false;
                match result {
                    Ok(Ok(WriteOutcome::Written)) => {
                        let outside = file.outside.take();
                        // A written path the user set back to the old value while the write
                        // was in flight lost its staged edit then (it matched the old base);
                        // it is staged again, so the file goes back too.
                        let old = Draft::new(std::mem::take(&mut file.draft.base));
                        for path in snapshot.keys() {
                            if !file.draft.staged.contains_key(path) {
                                let undo = old
                                    .effective(path, None)
                                    .map_or(Staged::Remove, Staged::Set);
                                file.draft.staged.insert(path.clone(), undo);
                            }
                        }
                        // Edits the written text already has drop out; edits staged while the
                        // write was in flight stay staged.
                        file.draft.rebase(rendered);
                        file.kept_mine = false;
                        if let Some(change) = outside {
                            file.see_text(change.text);
                        }
                        if mode == WriteMode::Hold {
                            for label in restart_labels.drain(..) {
                                if !file.held_restart.contains(&label) {
                                    file.held_restart.push(label);
                                }
                            }
                        } else {
                            file.held_restart.clear();
                            for label in held_labels {
                                if !restart_labels.contains(&label) {
                                    restart_labels.push(label);
                                }
                            }
                        }
                        if mode == WriteMode::Load {
                            file.note = Some(if restart_labels.is_empty() {
                                APPLIED.to_string()
                            } else {
                                restart_note(&restart_labels)
                            });
                        }
                    }
                    Ok(Ok(WriteOutcome::Conflict { current })) => {
                        file.last_written = previous;
                        file.outside = Some(OutsideChange { text: current });
                    }
                    Ok(Err(error)) => {
                        file.last_written = previous;
                        file.write_error = Some(format!("{error:#}"));
                    }
                    Err(_) => {
                        file.last_written = previous;
                        file.write_error = Some("the settings file was not written".into());
                    }
                }
                file.log_header(cx);
                cx.notify();
            })
            .ok();
        })
    }
}

/// The header note after Apply.
pub const APPLIED: &str = "Applied";

/// The header note after an Apply that wrote settings that need a restart.
pub fn restart_note(labels: &[String]) -> String {
    format!("{}: takes effect after restart", labels.join(", "))
}

/// Every `EditorFile` of the process, by path.
#[derive(Default)]
pub struct EditorFiles {
    files: HashMap<PathBuf, Entity<EditorFile>>,
}

impl Global for EditorFiles {}
