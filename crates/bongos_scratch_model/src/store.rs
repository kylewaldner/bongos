//! The on-disk note store: one `<id>.md` file per note and an `index.json` beside them.
//!
//! Every write is atomic and durable: the bytes go to a hidden temp file in the same folder, the
//! temp file is synced, renamed over the target, and then the folder is synced. A note is always
//! written before the index entry that describes it, so a crash between the two leaves the note
//! intact and the next load repairs the entry from the file.
//!
//! All calls are synchronous `std::fs`; callers run them on background tasks.

use std::collections::BTreeSet;
use std::fmt;
use std::fs::{self, File, Metadata};
use std::io::{self, Read, Write};
use std::path::Path;
use std::sync::Arc;

use chrono::{DateTime, Duration, Utc};
use rand::Rng;

use crate::index::{Damaged, Fingerprint, Index, IndexEntry, SortChoice, SortKey};
use crate::names::{NameError, next_numbered, same_name, validate_note_name};
use crate::note::{NoteId, NoteMeta, ScratchClock, ScratchDirs, title_of};

const NOTE_EXTENSION: &str = ".md";
const TMP_MARKER: &str = ".tmp-";
const TMP_SUFFIX_LEN: usize = 8;
const TMP_MAX_AGE: Duration = Duration::seconds(60);
const DAMAGED_INDEX_NAME: &str = "index.json.damaged";
/// Notes without a name are named `scratch-<n>`.
pub const DEFAULT_NAME_PREFIX: &str = "scratch";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WriteOutcome {
    /// The note was written; this is its new fingerprint.
    Written(Fingerprint),
    /// The file already holds this text; nothing was written.
    Unchanged,
    /// The file is not what the caller last saw (changed, created or deleted by someone else); it
    /// was left untouched.
    Conflict,
}

/// What loading or reconciling the folder found and repaired.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LoadReport {
    /// No index existed; an empty one was written.
    pub first_use: bool,
    /// The index did not parse; it was renamed to `index.json.damaged` and rebuilt from the files.
    pub damaged_index: Option<Damaged>,
    /// Note files that had no entry.
    pub added: Vec<NoteId>,
    /// Entries whose file is gone.
    pub dropped: Vec<NoteId>,
    /// Entries whose file length or mtime differed, so the file was read and hashed again.
    pub rehashed: Vec<NoteId>,
    /// The subset of `rehashed` whose contents really changed (modified and title refreshed).
    pub changed: Vec<NoteId>,
    /// Temp files older than a minute that were removed.
    pub swept_tmp: usize,
    /// Whitespace-only note files that were removed.
    pub swept_blank: Vec<NoteId>,
    /// Note files that could not be read; their entries are kept as they were.
    pub unreadable: Vec<NoteId>,
    /// Notes that had no name and were given a `scratch-<n>` one, in naming order.
    pub named: Vec<NoteId>,
    /// Saving the repaired index failed; the next write retries it.
    pub index_error: Option<String>,
}

/// Why naming or renaming a note was refused or failed.
#[derive(Debug)]
pub enum NoteNameError {
    /// The name is not a valid note name.
    Invalid(NameError),
    /// Another note already has this name (ignoring case).
    Taken(String),
    /// There is no note with this id.
    NotFound(NoteId),
    /// A note with this id already exists, so it cannot be created.
    Exists(NoteId),
    Io(io::Error),
}

impl fmt::Display for NoteNameError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            NoteNameError::Invalid(error) => error.fmt(f),
            NoteNameError::Taken(name) => write!(f, "A note named {name} already exists"),
            NoteNameError::NotFound(id) => write!(f, "No scratch note {id}"),
            NoteNameError::Exists(id) => write!(f, "Scratch note {id} already exists"),
            NoteNameError::Io(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for NoteNameError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            NoteNameError::Invalid(error) => Some(error),
            NoteNameError::Io(error) => Some(error),
            _ => None,
        }
    }
}

impl From<io::Error> for NoteNameError {
    fn from(error: io::Error) -> Self {
        NoteNameError::Io(error)
    }
}

impl NoteNameError {
    fn into_io(self) -> io::Error {
        match self {
            NoteNameError::Io(error) => error,
            NoteNameError::Taken(_) | NoteNameError::Exists(_) => {
                io::Error::new(io::ErrorKind::AlreadyExists, self)
            }
            NoteNameError::NotFound(_) => io::Error::new(io::ErrorKind::NotFound, self),
            NoteNameError::Invalid(_) => io::Error::new(io::ErrorKind::InvalidInput, self),
        }
    }
}

pub struct NoteStore {
    dirs: ScratchDirs,
    clock: Arc<dyn ScratchClock>,
    index: Index,
    /// The in-memory index has changes that are not on disk yet.
    index_dirty: bool,
    /// Why the last index save (or the folder sync after a note write) failed; the next save
    /// retries it.
    index_error: Option<String>,
}

impl NoteStore {
    /// Opens the notes folder, creating it on first use, and reconciles the index with the files.
    /// Every note without a name is named `scratch-<n>` (see `reconcile`); `reserved` names are
    /// treated as taken and never assigned. Errors only when the folder cannot be created or
    /// listed, or the index cannot be read or set aside.
    pub fn open(
        dirs: ScratchDirs,
        clock: Arc<dyn ScratchClock>,
        reserved: &[String],
    ) -> io::Result<(NoteStore, LoadReport)> {
        create_private_dir(&dirs.root)?;
        let mut report = LoadReport::default();
        let index_path = dirs.index_path();
        let index = match fs::read(&index_path) {
            Ok(bytes) => match Index::parse(&bytes) {
                Ok(index) => index,
                Err(damaged) => {
                    fs::rename(&index_path, dirs.root.join(DAMAGED_INDEX_NAME))?;
                    sync_dir(&dirs.root)?;
                    report.damaged_index = Some(damaged);
                    Index::default()
                }
            },
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                report.first_use = true;
                Index::default()
            }
            Err(error) => return Err(error),
        };
        let index_dirty = report.first_use || report.damaged_index.is_some();
        let mut store = NoteStore {
            dirs,
            clock,
            index,
            index_dirty,
            index_error: None,
        };
        store.scan(true, &mut report)?;
        store.name_unnamed(reserved, &mut report);
        store.save_after_scan(&mut report);
        Ok((store, report))
    }

    /// Brings the index in line with the files on disk: adds files with no entry, drops entries
    /// with no file and rehashes files whose length or mtime changed. Unlike `open`, it never
    /// sweeps temp or blank files, since an editor may be writing them right now.
    ///
    /// Then every entry without a name is named `scratch-<n>`, in order of (created, id), each
    /// `n` the lowest whose name no named note holds (ignoring case) and that is not in
    /// `reserved`. The index is saved once, after naming. The names depend only on the index and
    /// the files, so a crash or failed save before that save yields the same names next time.
    pub fn reconcile(&mut self, reserved: &[String]) -> io::Result<LoadReport> {
        let mut report = LoadReport::default();
        self.scan(false, &mut report)?;
        self.name_unnamed(reserved, &mut report);
        self.save_after_scan(&mut report);
        Ok(report)
    }

    /// Names every unnamed entry `scratch-<n>`; see `reconcile`.
    fn name_unnamed(&mut self, reserved: &[String], report: &mut LoadReport) {
        let mut unnamed: Vec<(DateTime<Utc>, NoteId)> = self
            .index
            .notes
            .iter()
            .filter(|(_, entry)| entry.name.is_none())
            .map(|(id, entry)| (entry.created, id.clone()))
            .collect();
        if unnamed.is_empty() {
            return;
        }
        unnamed.sort();
        let mut taken: Vec<String> = reserved.to_vec();
        taken.extend(
            self.index
                .notes
                .values()
                .filter_map(|entry| entry.name.clone()),
        );
        for (_, id) in unnamed {
            let name = next_numbered(DEFAULT_NAME_PREFIX, &taken);
            taken.push(name.clone());
            if let Some(entry) = self.index.notes.get_mut(&id) {
                entry.name = Some(name);
            }
            self.index_dirty = true;
            report.named.push(id);
        }
    }

    /// Whether `name` is free for note `id`: valid and not held (ignoring case) by another note.
    fn check_name(&self, id: &NoteId, name: &str) -> Result<(), NoteNameError> {
        validate_note_name(name).map_err(NoteNameError::Invalid)?;
        let taken = self.index.notes.iter().any(|(other, entry)| {
            other != id
                && entry
                    .name
                    .as_deref()
                    .is_some_and(|held| same_name(held, name))
        });
        if taken {
            return Err(NoteNameError::Taken(name.to_string()));
        }
        Ok(())
    }

    /// Creates note `id` named `name` holding `text`. The note file is written before its entry,
    /// so a crash between the two leaves an orphan file that the next open or reconcile names
    /// `scratch-<n>`. Refuses an invalid or taken name and an id that already has a note.
    pub fn create_named(
        &mut self,
        id: &NoteId,
        name: &str,
        text: &str,
        now: DateTime<Utc>,
    ) -> Result<Fingerprint, NoteNameError> {
        if self.index.notes.contains_key(id) {
            return Err(NoteNameError::Exists(id.clone()));
        }
        self.check_name(id, name)?;
        match self.write_note(id, text, now, None, Some(name))? {
            WriteOutcome::Written(print) => Ok(print),
            WriteOutcome::Unchanged => self
                .fingerprint(id)
                .ok_or_else(|| NoteNameError::NotFound(id.clone())),
            WriteOutcome::Conflict => Err(NoteNameError::Exists(id.clone())),
        }
    }

    /// Renames note `id` to `name` and saves the index. Refuses an invalid name or one another
    /// note holds (ignoring case); changing only the case of the note's own name is allowed.
    pub fn rename(&mut self, id: &NoteId, name: &str) -> Result<(), NoteNameError> {
        if !self.index.notes.contains_key(id) {
            return Err(NoteNameError::NotFound(id.clone()));
        }
        self.check_name(id, name)?;
        if let Some(entry) = self.index.notes.get_mut(id) {
            entry.name = Some(name.to_string());
        }
        self.index_dirty = true;
        self.save_index()?;
        Ok(())
    }

    pub fn dirs(&self) -> &ScratchDirs {
        &self.dirs
    }

    pub fn sort(&self) -> SortChoice {
        self.index.sort
    }

    pub fn fingerprint(&self, id: &NoteId) -> Option<Fingerprint> {
        self.index.notes.get(id).map(|entry| Fingerprint {
            len: entry.len,
            mtime: entry.mtime,
            digest: entry.digest.clone(),
        })
    }

    /// Every note, in the index's sort order. Not reversed means newest first; notes never opened
    /// come last when sorting by opened.
    pub fn notes(&self) -> Vec<NoteMeta> {
        let mut notes: Vec<NoteMeta> = self
            .index
            .notes
            .iter()
            .map(|(id, entry)| NoteMeta {
                id: id.clone(),
                name: entry.name.clone().unwrap_or_default(),
                title: (!entry.title.is_empty()).then(|| entry.title.clone()),
                created: entry.created,
                modified: entry.modified,
                opened: entry.opened,
            })
            .collect();
        let by = self.index.sort.by;
        let key = |note: &NoteMeta| match by {
            SortKey::Created => Some(note.created),
            SortKey::Modified => Some(note.modified),
            SortKey::Opened => note.opened,
        };
        notes.sort_by(|a, b| key(b).cmp(&key(a)).then_with(|| b.id.cmp(&a.id)));
        if self.index.sort.reversed {
            notes.reverse();
        }
        notes
    }

    pub fn read_note(&self, id: &NoteId) -> io::Result<(String, Fingerprint)> {
        let (bytes, metadata) = read_with_metadata(&self.dirs.note_path(id))?;
        let print = Fingerprint::of(&bytes, mtime_of(&metadata)?);
        let text = String::from_utf8(bytes)
            .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
        Ok((text, print))
    }

    /// Writes a note's text. `expected` is the fingerprint the caller last read or wrote, or `None`
    /// for a note the caller believes has no file yet. The write is a `Conflict`, and the file is
    /// left untouched, when the file's contents differ from `expected`, when `expected` is `None`
    /// and a file exists, or when `expected` is set and the file is gone. A touched-only file (same
    /// contents, new mtime) is not a conflict, and a file that already holds `text` is `Unchanged`.
    /// The check and the rename are not atomic together: an outside write landing between them is
    /// overwritten.
    ///
    /// `name` is used only when this call creates the note's entry, so the entry and its name
    /// land in one index save; it is refused (`InvalidInput` or `AlreadyExists`) before anything
    /// is written when invalid or held by another note.
    pub fn write_note(
        &mut self,
        id: &NoteId,
        text: &str,
        edited_at: DateTime<Utc>,
        expected: Option<&Fingerprint>,
        name: Option<&str>,
    ) -> io::Result<WriteOutcome> {
        let name = name.filter(|_| !self.index.notes.contains_key(id));
        if let Some(name) = name {
            self.check_name(id, name).map_err(NoteNameError::into_io)?;
        }
        let path = self.dirs.note_path(id);
        let current = match read_with_metadata(&path) {
            Ok((bytes, metadata)) => Some(Fingerprint::of(&bytes, mtime_of(&metadata)?)),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Err(error) => return Err(error),
        };
        let new_digest = Fingerprint::of(text.as_bytes(), edited_at).digest;

        // A file that already holds the caller's text is never a conflict, whatever `expected`
        // says: this covers a retry after an error and an outside writer saving the same text.
        if let Some(current) = current
            .as_ref()
            .filter(|current| current.digest == new_digest)
        {
            self.sync_unchanged_entry(id, text, edited_at, current, name);
            if self.index_dirty {
                // The file is right; an index failure is kept for the next write to retry.
                self.save_index().ok();
            }
            return Ok(WriteOutcome::Unchanged);
        }
        match (&current, expected) {
            (None, None) => {}
            (Some(current), Some(expected)) if current.digest == expected.digest => {}
            _ => return Ok(WriteOutcome::Conflict),
        }

        // Errors up to and including the rename leave the old file and entry whole.
        replace_file(&self.dirs.root, &path, text.as_bytes())?;
        // From here the new text is on disk, so the caller must get its fingerprint: a later
        // failure (folder sync, metadata, index save) is recorded in `index_error` and the index
        // is saved again by the next write instead of failing this one.
        let mut late_error = sync_dir(&self.dirs.root).err();
        let mtime = match fs::metadata(&path).and_then(|metadata| mtime_of(&metadata)) {
            Ok(mtime) => mtime,
            Err(error) => {
                // A wrong mtime only makes the next reconcile rehash the file.
                late_error.get_or_insert(error);
                edited_at
            }
        };
        let print = Fingerprint {
            len: text.len() as u64,
            mtime,
            digest: new_digest,
        };
        let title = title_of(text).unwrap_or_default();
        let entry = self
            .index
            .notes
            .entry(id.clone())
            .or_insert_with(|| IndexEntry {
                created: edited_at,
                modified: edited_at,
                opened: None,
                title: String::new(),
                len: 0,
                mtime: print.mtime,
                digest: String::new(),
                name: name.map(str::to_string),
            });
        entry.modified = edited_at;
        entry.title = title;
        entry.len = print.len;
        entry.mtime = print.mtime;
        entry.digest = print.digest.clone();
        self.index_dirty = true;
        // A failed save records itself in `index_error` and leaves the index dirty.
        self.save_index().ok();
        if let Some(error) = late_error {
            // Saving again on the next write syncs the folder again.
            self.index_dirty = true;
            self.index_error = Some(error.to_string());
        }
        Ok(WriteOutcome::Written(print))
    }

    /// Brings the entry of a note whose file already holds `text` in line with the file, marking
    /// the index dirty when anything changed or the entry is new.
    fn sync_unchanged_entry(
        &mut self,
        id: &NoteId,
        text: &str,
        edited_at: DateTime<Utc>,
        current: &Fingerprint,
        name: Option<&str>,
    ) {
        match self.index.notes.get_mut(id) {
            None => {
                self.index.notes.insert(
                    id.clone(),
                    IndexEntry {
                        created: edited_at,
                        modified: current.mtime,
                        opened: None,
                        title: title_of(text).unwrap_or_default(),
                        len: current.len,
                        mtime: current.mtime,
                        digest: current.digest.clone(),
                        name: name.map(str::to_string),
                    },
                );
                self.index_dirty = true;
            }
            Some(entry) => {
                if entry.digest != current.digest {
                    entry.modified = current.mtime;
                    entry.title = title_of(text).unwrap_or_default();
                    entry.digest = current.digest.clone();
                    self.index_dirty = true;
                }
                if entry.len != current.len || entry.mtime != current.mtime {
                    entry.len = current.len;
                    entry.mtime = current.mtime;
                    self.index_dirty = true;
                }
            }
        }
    }

    /// The last index save error, if the index on disk is still behind; cleared by the next
    /// successful save. `write_note` reports a failure after its note rename here, not as `Err`.
    pub fn index_error(&self) -> Option<&str> {
        self.index_error.as_deref()
    }

    pub fn set_opened(&mut self, id: &NoteId, time: DateTime<Utc>) -> io::Result<()> {
        let entry = self.index.notes.get_mut(id).ok_or_else(|| {
            io::Error::new(io::ErrorKind::NotFound, format!("no scratch note {id}"))
        })?;
        entry.opened = Some(time);
        self.index_dirty = true;
        self.save_index()
    }

    /// Removes the note file, then its entry.
    pub fn delete(&mut self, id: &NoteId) -> io::Result<()> {
        match fs::remove_file(self.dirs.note_path(id)) {
            Ok(()) => sync_dir(&self.dirs.root)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        if self.index.notes.remove(id).is_some() {
            self.index_dirty = true;
        }
        if self.index_dirty {
            self.save_index()?;
        }
        Ok(())
    }

    pub fn set_sort(&mut self, sort: SortChoice) -> io::Result<()> {
        self.index.sort = sort;
        self.index_dirty = true;
        self.save_index()
    }

    /// Saves the index, recording a failure in `index_error` (and clearing it on success).
    fn save_index(&mut self) -> io::Result<()> {
        let result = write_atomic(
            &self.dirs.root,
            &self.dirs.index_path(),
            &self.index.to_bytes(),
        );
        match &result {
            Ok(()) => {
                self.index_dirty = false;
                self.index_error = None;
            }
            Err(error) => self.index_error = Some(error.to_string()),
        }
        result
    }

    fn save_after_scan(&mut self, report: &mut LoadReport) {
        if self.index_dirty {
            if let Err(error) = self.save_index() {
                report.index_error = Some(error.to_string());
            }
        }
    }

    fn scan(&mut self, sweep: bool, report: &mut LoadReport) -> io::Result<()> {
        let now = self.clock.now();
        let mut present = BTreeSet::new();
        for dir_entry in fs::read_dir(&self.dirs.root)? {
            let dir_entry = dir_entry?;
            if !dir_entry
                .file_type()
                .is_ok_and(|file_type| file_type.is_file())
            {
                continue;
            }
            let file_name = dir_entry.file_name();
            let Some(name) = file_name.to_str() else {
                continue;
            };
            let path = dir_entry.path();
            if name.starts_with('.') {
                if sweep
                    && name.contains(TMP_MARKER)
                    && is_old(&path, now)
                    && fs::remove_file(&path).is_ok()
                {
                    report.swept_tmp += 1;
                }
                continue;
            }
            let Some(id) = name.strip_suffix(NOTE_EXTENSION).and_then(NoteId::parse) else {
                continue;
            };
            if self.scan_note(&id, &path, sweep, report) {
                present.insert(id);
            }
        }
        let gone: Vec<NoteId> = self
            .index
            .notes
            .keys()
            .filter(|id| !present.contains(*id))
            .cloned()
            .collect();
        for id in gone {
            self.index.notes.remove(&id);
            self.index_dirty = true;
            report.dropped.push(id);
        }
        for ids in [
            &mut report.added,
            &mut report.rehashed,
            &mut report.changed,
            &mut report.swept_blank,
            &mut report.unreadable,
        ] {
            ids.sort();
        }
        Ok(())
    }

    /// Reconciles one note file with its entry. Returns false when the file was swept as blank
    /// (its entry is removed here, so it is not reported as dropped).
    fn scan_note(
        &mut self,
        id: &NoteId,
        path: &Path,
        sweep: bool,
        report: &mut LoadReport,
    ) -> bool {
        let stat = fs::metadata(path).and_then(|metadata| {
            let mtime = mtime_of(&metadata)?;
            Ok((metadata.len(), mtime))
        });
        let Ok((len, mtime)) = stat else {
            report.unreadable.push(id.clone());
            return true;
        };
        let stale = self
            .index
            .notes
            .get(id)
            .map(|entry| entry.len != len || entry.mtime != mtime);
        // A blank note has no title, so only untitled entries need reading to sweep blanks.
        let untitled = self
            .index
            .notes
            .get(id)
            .is_some_and(|entry| entry.title.is_empty());
        if stale == Some(false) && !(sweep && untitled) {
            return true;
        }
        let Ok((bytes, metadata)) = read_with_metadata(path) else {
            report.unreadable.push(id.clone());
            return true;
        };
        let Ok(mtime) = mtime_of(&metadata) else {
            report.unreadable.push(id.clone());
            return true;
        };
        let text = String::from_utf8_lossy(&bytes);
        if sweep && text.trim().is_empty() && fs::remove_file(path).is_ok() {
            self.index.notes.remove(id);
            self.index_dirty = true;
            report.swept_blank.push(id.clone());
            return false;
        }
        let print = Fingerprint::of(&bytes, mtime);
        let title = title_of(&text).unwrap_or_default();
        match self.index.notes.get_mut(id) {
            None => {
                let created = metadata.created().map(DateTime::from).unwrap_or(mtime);
                self.index.notes.insert(
                    id.clone(),
                    IndexEntry {
                        created,
                        modified: mtime,
                        opened: None,
                        title,
                        len: print.len,
                        mtime: print.mtime,
                        digest: print.digest,
                        name: None,
                    },
                );
                self.index_dirty = true;
                report.added.push(id.clone());
            }
            Some(entry) => {
                if entry.len != print.len || entry.mtime != print.mtime {
                    report.rehashed.push(id.clone());
                    self.index_dirty = true;
                }
                if entry.digest != print.digest {
                    entry.modified = print.mtime;
                    entry.title = title;
                    report.changed.push(id.clone());
                    self.index_dirty = true;
                }
                entry.len = print.len;
                entry.mtime = print.mtime;
                entry.digest = print.digest;
            }
        }
        true
    }
}

fn mtime_of(metadata: &Metadata) -> io::Result<DateTime<Utc>> {
    metadata.modified().map(DateTime::from)
}

fn read_with_metadata(path: &Path) -> io::Result<(Vec<u8>, Metadata)> {
    let mut file = File::open(path)?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    let metadata = file.metadata()?;
    Ok((bytes, metadata))
}

/// A temp file counts as old when its mtime is more than a minute before the clock's now.
fn is_old(path: &Path, now: DateTime<Utc>) -> bool {
    fs::metadata(path)
        .and_then(|metadata| mtime_of(&metadata))
        .is_ok_and(|mtime| now - mtime > TMP_MAX_AGE)
}

fn create_private_dir(root: &Path) -> io::Result<()> {
    if let Some(parent) = root
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)?;
    }
    let mut builder = fs::DirBuilder::new();
    builder.recursive(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::DirBuilderExt;
        builder.mode(0o700);
    }
    builder.create(root)
}

/// Writes `bytes` to `target` through a synced temp file renamed over it, then syncs the folder.
/// On failure before the rename the temp file is removed and `target` is left as it was.
fn write_atomic(dir: &Path, target: &Path, bytes: &[u8]) -> io::Result<()> {
    replace_file(dir, target, bytes)?;
    sync_dir(dir)
}

/// Writes `bytes` to a synced temp file in `dir` and renames it over `target`, without syncing
/// the folder. On error the temp file is removed (only if this call created it) and `target` is
/// left as it was.
fn replace_file(dir: &Path, target: &Path, bytes: &[u8]) -> io::Result<()> {
    let name = target
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "bad scratch file name"))?;
    let mut rng = rand::rng();
    let suffix: String = (0..TMP_SUFFIX_LEN)
        .map(|_| char::from(b'a' + rng.random_range(0..26u8)))
        .collect();
    let tmp = dir.join(format!(".{name}{TMP_MARKER}{suffix}"));
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    // An `AlreadyExists` error here is another writer's temp file, which must not be removed.
    let mut file = options.open(&tmp)?;
    let result = (|| {
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&tmp, target)
    })();
    if result.is_err() {
        fs::remove_file(&tmp).ok();
    }
    result
}

fn sync_dir(dir: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        File::open(dir)?.sync_all()?;
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
    }
    Ok(())
}
