//! The session types bongos ships, embedded from `chat-types/`. `seed` writes a type that has no
//! directory yet; nothing here is ever written over an existing file.

/// One shipped type: the directory name and its files, each as a name and its text.
#[derive(Clone, Copy, Debug)]
pub struct ShippedType {
    pub name: &'static str,
    pub files: &'static [(&'static str, &'static str)],
}

macro_rules! shipped_type {
    ($name:literal) => {
        ShippedType {
            name: $name,
            files: &[
                (
                    "type.toml",
                    include_str!(concat!("../chat-types/", $name, "/type.toml")),
                ),
                (
                    "context.md",
                    include_str!(concat!("../chat-types/", $name, "/context.md")),
                ),
            ],
        }
    };
}

/// The type of the session that publishes a diagram. It only runs the publish-diagram skill.
pub const PUBLISH_TYPE: &str = "publish";

/// Shipped types bongos starts itself; pickers never offer them.
pub const HIDDEN_TYPES: &[&str] = &[PUBLISH_TYPE];

/// The six shipped types, in the order the picker offers them (the hidden ones last).
pub const SHIPPED_TYPES: &[ShippedType] = &[
    shipped_type!("plan"),
    shipped_type!("implement"),
    shipped_type!("review"),
    shipped_type!("thinking"),
    shipped_type!("free"),
    shipped_type!("publish"),
];
