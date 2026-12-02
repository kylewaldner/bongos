use assets::Assets;
use gpui::AssetSource as _;

/// Returns the typographic family (name ID 16), falling back to the family (name ID 1).
fn family_name(path: &str) -> String {
    let bytes = Assets
        .load(path)
        .unwrap_or_else(|error| panic!("{path} is not embedded: {error}"))
        .unwrap_or_else(|| panic!("{path} is not embedded"));
    let face = ttf_parser::Face::parse(&bytes, 0)
        .unwrap_or_else(|error| panic!("{path} is not a valid font: {error}"));
    let find = |name_id: u16| {
        face.names()
            .into_iter()
            .filter(|name| name.name_id == name_id)
            .find_map(|name| name.to_string())
    };
    find(ttf_parser::name_id::TYPOGRAPHIC_FAMILY)
        .or_else(|| find(ttf_parser::name_id::FAMILY))
        .unwrap_or_else(|| panic!("{path} has no family name"))
}

#[test]
fn test_bundled_inter_and_jetbrains_mono_family_names() {
    let inter = [
        "Inter-Regular.ttf",
        "Inter-Italic.ttf",
        "Inter-SemiBold.ttf",
        "Inter-SemiBoldItalic.ttf",
    ];
    for file in inter {
        let path = format!("fonts/inter/{file}");
        assert_eq!(family_name(&path), "Inter", "{path}");
    }

    let jetbrains_mono = [
        "JetBrainsMono-Regular.ttf",
        "JetBrainsMono-Italic.ttf",
        "JetBrainsMono-Bold.ttf",
        "JetBrainsMono-BoldItalic.ttf",
    ];
    for file in jetbrains_mono {
        let path = format!("fonts/jetbrains-mono/{file}");
        assert_eq!(family_name(&path), "JetBrains Mono", "{path}");
    }
}
