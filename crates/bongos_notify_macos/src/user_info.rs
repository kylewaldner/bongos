use bongos_notify_model::Target;

/// The key under which a notification's user info holds its target URL.
pub const URL_KEY: &str = "url";

/// The user info entries for a notification that opens `target` when clicked:
/// exactly one entry, `url`.
pub fn user_info_url(target: &Target) -> Vec<(&'static str, String)> {
    vec![(URL_KEY, target.url())]
}

#[cfg(test)]
#[path = "user_info_tests.rs"]
mod tests;
