//! The prompts pane provider: the global [`PromptPaneProvider`] builds the item that shows a
//! prompts file (a plain editor until feature 25 plugs in).

use std::rc::Rc;

use editor::Editor;
use gpui::{App, AppContext as _, Entity, SharedString, Window};
use language::Buffer;
use project::Project;
use workspace::item::ItemHandle;

/// Builds the item of the prompts pane for a prompts file. The default is a plain editor; feature
/// 25 installs its own with [`set_prompt_pane_provider`]. The item must act as an [`Editor`] for
/// `chat: send region` to read its text.
pub trait PromptPaneProvider: 'static {
    fn build_item(
        &self,
        buffer: Entity<Buffer>,
        project: Entity<Project>,
        window: &mut Window,
        cx: &mut App,
    ) -> Box<dyn ItemHandle>;

    /// Extra text for the session header about `item`, the item of the prompts pane (for
    /// feature 25, the mode line). Asked on every render; the view re-renders when the prompts
    /// editor changes, so it can follow point.
    fn mode_line(&self, _item: &dyn ItemHandle, _cx: &App) -> Option<SharedString> {
        None
    }
}

/// A plain text editor: no block rules, no `prompts:` commands.
struct PlainEditor;

impl PromptPaneProvider for PlainEditor {
    fn build_item(
        &self,
        buffer: Entity<Buffer>,
        project: Entity<Project>,
        window: &mut Window,
        cx: &mut App,
    ) -> Box<dyn ItemHandle> {
        Box::new(cx.new(|cx| Editor::for_buffer(buffer, Some(project), window, cx)))
    }
}

struct GlobalPromptPaneProvider(Rc<dyn PromptPaneProvider>);

impl gpui::Global for GlobalPromptPaneProvider {}

/// Replaces the default plain-editor provider of the prompts pane.
pub fn set_prompt_pane_provider(provider: impl PromptPaneProvider, cx: &mut App) {
    cx.set_global(GlobalPromptPaneProvider(Rc::new(provider)));
}

pub(crate) fn prompt_pane_provider(cx: &App) -> Rc<dyn PromptPaneProvider> {
    cx.try_global::<GlobalPromptPaneProvider>()
        .map(|global| global.0.clone())
        .unwrap_or_else(|| Rc::new(PlainEditor))
}
