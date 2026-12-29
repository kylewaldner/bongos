//! Tests of `emacs: toggle meta key`: what it writes and where the palette lists it.

use std::sync::Arc;

use command_palette_hooks::CommandPaletteFilter;
use fs::{FakeFs, Fs};
use gpui::TestAppContext;
use settings::SettingsStore;

use crate::actions::ToggleMetaKey;
use crate::meta_key::{palette_gate, toggle_meta_key};

fn settings_file_text(fs: &FakeFs) -> String {
    let path = fs
        .files()
        .into_iter()
        .find(|path| path.file_name().is_some_and(|name| name == "settings.json"))
        .expect("the settings file was written");
    String::from_utf8(
        fs.read_file_sync(&path)
            .expect("the settings file is readable"),
    )
    .expect("the settings file is text")
}

#[gpui::test]
async fn toggle_writes_the_other_value_and_then_back(cx: &mut TestAppContext) {
    let fs = FakeFs::new(cx.executor());
    cx.update(|cx| {
        let store = SettingsStore::test(cx);
        cx.set_global(store);
    });
    let dyn_fs: Arc<dyn Fs> = fs.clone();

    // Unset means Command, so the first toggle writes Option.
    cx.update(|cx| toggle_meta_key(dyn_fs.clone(), cx));
    cx.run_until_parked();
    assert!(
        settings_file_text(&fs).contains("\"macos_meta_key\": \"option\""),
        "{}",
        settings_file_text(&fs)
    );

    cx.update(|cx| toggle_meta_key(dyn_fs.clone(), cx));
    cx.run_until_parked();
    assert!(
        settings_file_text(&fs).contains("\"macos_meta_key\": \"command\""),
        "{}",
        settings_file_text(&fs)
    );
}

#[gpui::test]
fn the_command_is_hidden_off_macos_and_listed_on_macos(cx: &mut TestAppContext) {
    cx.update(|cx| {
        command_palette_hooks::init(cx);

        palette_gate(false).apply(cx);
        assert!(
            CommandPaletteFilter::try_global(cx)
                .unwrap()
                .is_hidden(&ToggleMetaKey)
        );

        palette_gate(true).apply(cx);
        assert!(
            !CommandPaletteFilter::try_global(cx)
                .unwrap()
                .is_hidden(&ToggleMetaKey)
        );
    });
}
