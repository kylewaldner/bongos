//! Follows the tree of a task while a details tab shows its Checks section, so the section's
//! tree keys are computed again after an edit. Nothing is watched while no tab shows the task,
//! and nothing reruns a check: a change only recomputes the keys.

use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::{Rc, Weak};
use std::sync::Arc;
use std::time::Duration;

use fs::{Fs, PathEvent, PathEventKind, Watcher};
use futures::StreamExt as _;
use futures::future::{Either, select};
use gpui::{App, AsyncApp, Subscription, Task};

/// One watch of a task's tree, stopped when the last holder drops it.
struct Watch {
    _task: Task<()>,
}

/// The watches of the tasks shown now, by task id, shared by every tab showing one.
#[derive(Clone, Default)]
pub(crate) struct TreeWatches(Rc<RefCell<HashMap<String, Weak<Watch>>>>);

impl TreeWatches {
    /// A hold on the watch of `task_id`, started by `start` when no tab holds one yet.
    pub(crate) fn hold(&self, task_id: &str, start: impl FnOnce() -> Task<()>) -> Subscription {
        let mut watches = self.0.borrow_mut();
        watches.retain(|_, watch| watch.strong_count() > 0);
        let watch = match watches.get(task_id).and_then(Weak::upgrade) {
            Some(watch) => watch,
            None => {
                let watch = Rc::new(Watch { _task: start() });
                watches.insert(task_id.to_string(), Rc::downgrade(&watch));
                watch
            }
        };
        Subscription::new(move || drop(watch))
    }

    /// Whether the tree of `task_id` is watched now.
    #[cfg(test)]
    pub(crate) fn is_watched(&self, task_id: &str) -> bool {
        self.0
            .borrow()
            .get(task_id)
            .is_some_and(|watch| watch.strong_count() > 0)
    }
}

/// Watches `tree` and calls `refresh` once the tree has been quiet for `debounce` after a
/// change in it: a file of the tree, or git's `HEAD`, index or refs. Ends when dropped.
pub(crate) fn watch_tree(
    fs: Arc<dyn Fs>,
    tree: PathBuf,
    debounce: Duration,
    refresh: impl Fn(&mut AsyncApp) + 'static,
    cx: &mut App,
) -> Task<()> {
    cx.spawn(async move |cx| {
        let (mut events, watcher) = fs.watch(&tree, debounce).await;
        add_dirs(fs.as_ref(), watcher.as_ref(), &tree, &tree).await;
        while let Some(batch) = events.next().await {
            follow_new_dirs(fs.as_ref(), watcher.as_ref(), &tree, &batch).await;
            if !batch.iter().any(|event| relevant(&tree, &event.path)) {
                continue;
            }
            // Every further event restarts the wait, so a burst of edits is one refresh.
            let ended = loop {
                let timer = cx.background_executor().timer(debounce);
                match select(events.next(), timer).await {
                    Either::Left((Some(batch), _)) => {
                        follow_new_dirs(fs.as_ref(), watcher.as_ref(), &tree, &batch).await;
                    }
                    Either::Left((None, _)) => break true,
                    Either::Right(_) => break false,
                }
            };
            refresh(cx);
            if ended {
                return;
            }
        }
    })
}

/// Whether a change at `path` can change the key of `tree`: anything in the tree outside
/// `.git`, and git's `HEAD`, index and refs.
pub(crate) fn relevant(tree: &Path, path: &Path) -> bool {
    let Ok(relative) = path.strip_prefix(tree) else {
        return false;
    };
    let git = Path::new(".git");
    match relative.strip_prefix(git) {
        Ok(inside) => {
            inside == Path::new("HEAD")
                || inside == Path::new("index")
                || inside.starts_with("refs")
                || inside.as_os_str().is_empty()
        }
        Err(_) => true,
    }
}

/// Whether the directory `dir` of `tree` is left unwatched: git's objects and everything of
/// `.git` but its refs, dependency folders and caches (a folder with a `CACHEDIR.TAG`).
async fn skipped(fs: &dyn Fs, tree: &Path, dir: &Path) -> bool {
    let Ok(relative) = dir.strip_prefix(tree) else {
        return true;
    };
    if let Ok(inside) = relative.strip_prefix(".git") {
        return !(inside.as_os_str().is_empty() || inside.starts_with("refs"));
    }
    relative
        .file_name()
        .is_some_and(|name| name == "node_modules")
        || fs
            .metadata(&dir.join("CACHEDIR.TAG"))
            .await
            .is_ok_and(|metadata| metadata.is_some_and(|metadata| !metadata.is_dir))
}

/// Watches `dir` and every directory under it that is not [`skipped`]. On Linux a watch is of
/// one directory only.
async fn add_dirs(fs: &dyn Fs, watcher: &dyn Watcher, tree: &Path, dir: &Path) {
    let mut pending = vec![dir.to_path_buf()];
    while let Some(dir) = pending.pop() {
        if skipped(fs, tree, &dir).await {
            continue;
        }
        watcher.add(&dir).ok();
        let Ok(mut entries) = fs.read_dir(&dir).await else {
            continue;
        };
        while let Some(entry) = entries.next().await {
            let Ok(entry) = entry else {
                continue;
            };
            if let Ok(Some(metadata)) = fs.metadata(&entry).await
                && metadata.is_dir
                && !metadata.is_symlink
            {
                pending.push(entry);
            }
        }
    }
}

/// Watches the directories `batch` created.
async fn follow_new_dirs(fs: &dyn Fs, watcher: &dyn Watcher, tree: &Path, batch: &[PathEvent]) {
    for event in batch {
        if event.kind == Some(PathEventKind::Created)
            && event.path != tree
            && fs.is_dir(&event.path).await
        {
            add_dirs(fs, watcher, tree, &event.path).await;
        }
    }
}
