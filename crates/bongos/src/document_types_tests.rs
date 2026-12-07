const DOCUMENT_TYPES_PLIST: &str = include_str!("../resources/info/DocumentTypes.plist");

#[test]
fn test_document_types_declare_kotlin_and_java_extensions() {
    let start = DOCUMENT_TYPES_PLIST
        .find("<key>CFBundleTypeExtensions</key>")
        .expect("CFBundleTypeExtensions key");
    let rest = &DOCUMENT_TYPES_PLIST[start..];
    let end = rest.find("</array>").expect("end of extensions array");
    let array = &rest[..end];
    for ext in ["kt", "kts", "java"] {
        assert!(
            array.contains(&format!("<string>{ext}</string>")),
            "CFBundleTypeExtensions is missing {ext}"
        );
    }
}
