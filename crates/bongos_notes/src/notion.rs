//! The seam between notes and a Notion integration. Nothing registers a bridge by default, so
//! notes work without one; whoever provides a bridge installs it with `set_notion_bridge`.

use std::path::Path;
use std::sync::Arc;

use gpui::{App, Global, Task, Window};

/// What notes need from a Notion integration.
pub trait NotionBridge: 'static {
    /// Whether an access token is available.
    fn has_token(&self, cx: &App) -> bool;

    /// Fetches the title of the page at `url`.
    fn fetch_title(&self, url: &str, cx: &mut App) -> Task<anyhow::Result<String>>;

    /// Pulls the page linked by `link_path` into the notes of `scope_dir`.
    fn pull(&self, scope_dir: &Path, link_path: &Path, window: &mut Window, cx: &mut App);

    /// Pushes the note at `note_path` of `scope_dir` to its page.
    fn push(&self, scope_dir: &Path, note_path: &Path, window: &mut Window, cx: &mut App);
}

struct GlobalNotionBridge(Arc<dyn NotionBridge>);

impl Global for GlobalNotionBridge {}

/// Installs the bridge, replacing any earlier one.
pub fn set_notion_bridge(bridge: Arc<dyn NotionBridge>, cx: &mut App) {
    cx.set_global(GlobalNotionBridge(bridge));
}

/// The installed bridge, or `None` when nobody installed one.
pub fn notion_bridge(cx: &App) -> Option<Arc<dyn NotionBridge>> {
    cx.try_global::<GlobalNotionBridge>()
        .map(|global| global.0.clone())
}

#[cfg(any(test, feature = "test-support"))]
pub use fake::FakeNotionBridge;

#[cfg(any(test, feature = "test-support"))]
mod fake {
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    use gpui::{App, Task, Window};

    use super::NotionBridge;

    /// A bridge for tests: a settable token flag, a canned title result and a record of the
    /// pulls and pushes it was asked for, as `(scope_dir, path)` pairs.
    #[derive(Default)]
    pub struct FakeNotionBridge {
        token: Mutex<bool>,
        title: Mutex<Option<Result<String, String>>>,
        pulls: Mutex<Vec<(PathBuf, PathBuf)>>,
        pushes: Mutex<Vec<(PathBuf, PathBuf)>>,
    }

    impl FakeNotionBridge {
        pub fn new() -> Self {
            Self::default()
        }

        pub fn set_has_token(&self, has_token: bool) {
            *self.token.lock().unwrap() = has_token;
        }

        /// The result `fetch_title` returns from now on; an `Err` carries the error message.
        pub fn set_title(&self, title: Result<String, String>) {
            *self.title.lock().unwrap() = Some(title);
        }

        pub fn pulls(&self) -> Vec<(PathBuf, PathBuf)> {
            self.pulls.lock().unwrap().clone()
        }

        pub fn pushes(&self) -> Vec<(PathBuf, PathBuf)> {
            self.pushes.lock().unwrap().clone()
        }
    }

    impl NotionBridge for FakeNotionBridge {
        fn has_token(&self, _cx: &App) -> bool {
            *self.token.lock().unwrap()
        }

        fn fetch_title(&self, _url: &str, _cx: &mut App) -> Task<anyhow::Result<String>> {
            let result = match self.title.lock().unwrap().clone() {
                Some(Ok(title)) => Ok(title),
                Some(Err(message)) => Err(anyhow::anyhow!(message)),
                None => Err(anyhow::anyhow!("no title set")),
            };
            Task::ready(result)
        }

        fn pull(&self, scope_dir: &Path, link_path: &Path, _window: &mut Window, _cx: &mut App) {
            self.pulls
                .lock()
                .unwrap()
                .push((scope_dir.to_path_buf(), link_path.to_path_buf()));
        }

        fn push(&self, scope_dir: &Path, note_path: &Path, _window: &mut Window, _cx: &mut App) {
            self.pushes
                .lock()
                .unwrap()
                .push((scope_dir.to_path_buf(), note_path.to_path_buf()));
        }
    }
}
