//! The item of the Chats list's prompts pane (design D22). Installed once at init and kept for
//! the process; it reads `prompts.enabled` on each call. The editor it builds gets the mode the way
//! every editor does (it attaches only while the setting is on), so while off the pane holds a
//! plain editor with no addon.

use bongos_chat::PromptPaneProvider;
use editor::Editor;
use gpui::{App, AppContext as _, Entity, Window};
use language::Buffer;
use project::Project;
use settings::Settings as _;
use workspace::ItemHandle;

use crate::PromptsSettings;

/// The prompts pane provider of the prompts mode.
pub struct PromptsPaneProvider;

impl PromptPaneProvider for PromptsPaneProvider {
    fn build_item(
        &self,
        buffer: Entity<Buffer>,
        project: Entity<Project>,
        window: &mut Window,
        cx: &mut App,
    ) -> Box<dyn ItemHandle> {
        // A prompts file the chat was pointed at (`prompts: use file`) may have another name, so
        // the language, and with it the mode, is applied each time the pane loads.
        if PromptsSettings::get_global(cx).enabled {
            crate::language::apply(&project, &buffer, cx);
        }
        Box::new(cx.new(|cx| Editor::for_buffer(buffer, Some(project), window, cx)))
    }
}

/// Installs the provider, whatever `prompts.enabled` says.
pub(crate) fn install(cx: &mut App) {
    bongos_chat::set_prompt_pane_provider(PromptsPaneProvider, cx);
}
