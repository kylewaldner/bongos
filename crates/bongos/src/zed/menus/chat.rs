use gpui::App;

use super::{Entry, MenuPlatform, MenuSpec};

pub fn menu(_platform: MenuPlatform, _cx: &mut App) -> MenuSpec {
    MenuSpec::new(
        "Chat",
        vec![
            Entry::action("New Chat", bongos_chat::chat::New),
            Entry::action("New Chat with Options…", bongos_chat::chat::NewWithOptions),
            Entry::action("Chats", bongos_chat::chat::ShowList),
            Entry::action("Switch Chat…", bongos_chat::chat::OpenAny),
            Entry::action("Next Chat", bongos_chat::chat::Next),
            Entry::action("Previous Chat", bongos_chat::chat::Previous),
            Entry::action("Close Chat", bongos_chat::chat::Close),
            Entry::Separator,
            Entry::action("Send Prompt", bongos_prompts::prompts::Send),
            Entry::action("New Prompt", bongos_prompts::prompts::New),
            Entry::action("Open Prompts", bongos_prompts::prompts::Open),
            Entry::action("Use Prompt File…", bongos_prompts::prompts::UseFile),
        ],
    )
}
