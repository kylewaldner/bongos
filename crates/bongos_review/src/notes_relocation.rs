//! What the notes of a pull request need when its head moved: the texts of the changed files at the
//! new head and at the merge base, and the `prev-head` marker to remove once the notes were
//! found again ([`NotesFile::relocate`](crate::notes_file::NotesFile::relocate) does the finding
//! and the write).
//!
//! [`Relocator`] is the part that touches git. [`GitRelocator`] is the real one; a test supplies
//! its own, so no test runs git for this.

use std::path::PathBuf;
use std::sync::Arc;

use bongos_review_model::{PrFile, PrKey};
use futures::FutureExt as _;
use futures::future::BoxFuture;

use crate::notes_file::{PrevHeadMarker, RelocationSources, ReviewRefPrevHead, SideTexts};
use crate::objects::{Blob, ObjectStore, ObjectsError, Store};
use crate::store::HeadMoved;

/// The largest file text a relocation reads, in bytes; a larger file counts as gone, so its notes
/// go stale rather than being searched.
pub const MAX_RELOCATION_BYTES: u64 = 5 * 1024 * 1024;

/// Finds what [`NotesFile::relocate`](crate::notes_file::NotesFile::relocate) needs after the head
/// of a pull request moved.
pub trait Relocator: Send + Sync {
    /// The texts of the changed `files` and the marker to remove afterwards, or why they could
    /// not be read.
    fn prepare(
        &self,
        moved: HeadMoved,
        files: Vec<PrFile>,
    ) -> BoxFuture<'static, Result<(RelocationSources, Arc<dyn PrevHeadMarker>), String>>;
}

/// Reads the blobs from the git store of the pull request.
pub struct GitRelocator {
    pub objects: ObjectStore,
    pub key: PrKey,
    pub repository: Option<PathBuf>,
}

impl Relocator for GitRelocator {
    fn prepare(
        &self,
        moved: HeadMoved,
        files: Vec<PrFile>,
    ) -> BoxFuture<'static, Result<(RelocationSources, Arc<dyn PrevHeadMarker>), String>> {
        let objects = self.objects.clone();
        let key = self.key.clone();
        let repository = self.repository.clone();
        async move {
            let to_string = |error: ObjectsError| error.to_string();
            let store = objects
                .resolve_store(&key, repository)
                .await
                .map_err(to_string)?;
            let sources = load_relocation_sources(&objects, &store, &files, &moved)
                .await
                .map_err(to_string)?;
            let marker: Arc<dyn PrevHeadMarker> = Arc::new(ReviewRefPrevHead {
                objects,
                store,
                key,
            });
            Ok((sources, marker))
        }
        .boxed()
    }
}

fn is_absent(oid: &str) -> bool {
    oid.chars().all(|c| c == '0')
}

async fn read_text(
    reader: &mut crate::objects::BlobReader,
    oid: &str,
) -> Result<Option<String>, ObjectsError> {
    if is_absent(oid) {
        return Ok(None);
    }
    Ok(match reader.read(oid, MAX_RELOCATION_BYTES).await? {
        Blob::Data(bytes) => Some(String::from_utf8_lossy(&bytes).into_owned()),
        Blob::Missing | Blob::TooLarge { .. } => None,
    })
}

/// The texts of the files the head move changed: the head side from each file's new blob, the base
/// side from its old one. A file with no blob on a side (added, deleted, binary, too large) has no
/// text there, so a note on it is not found. Both sides carry the new head's commit, which is the
/// commit new notes record.
pub async fn load_relocation_sources(
    objects: &ObjectStore,
    store: &Store,
    files: &[PrFile],
    moved: &HeadMoved,
) -> Result<RelocationSources, ObjectsError> {
    let mut head = SideTexts {
        sha: moved.new.clone(),
        ..SideTexts::default()
    };
    let mut base = head.clone();
    let changed: Vec<&PrFile> = files
        .iter()
        .filter(|file| !file.binary && moved.changed_files.contains(&file.path))
        .collect();
    if changed.is_empty() {
        return Ok(RelocationSources { head, base });
    }
    let mut reader = objects.blob_reader(store)?;
    for file in changed {
        if let Some(text) = read_text(&mut reader, &file.new_oid).await? {
            head.texts.insert(file.path.clone(), text);
        }
        if let Some(text) = read_text(&mut reader, &file.old_oid).await? {
            base.texts.insert(file.path.clone(), text);
        }
    }
    Ok(RelocationSources { head, base })
}
