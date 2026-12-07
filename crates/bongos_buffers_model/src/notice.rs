//! The notice shown when quitting with unsaved scratch text.

/// Lists, in order, the buffers whose char count is greater than
/// `threshold`. Returns `None` when there are none.
pub fn quit_notice<S: AsRef<str>>(buffers: &[(S, usize)], threshold: usize) -> Option<String> {
    let names: Vec<&str> = buffers
        .iter()
        .filter(|(_, chars)| *chars > threshold)
        .map(|(name, _)| name.as_ref())
        .collect();
    if names.is_empty() {
        None
    } else {
        Some(format!(
            "Scratch buffers with text will be discarded: {}",
            names.join(", ")
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lists_only_buffers_over_the_threshold_in_order() {
        let buffers = [("*scratch*", 10), ("a", 0), ("b", 3), ("c", 1)];
        assert_eq!(
            quit_notice(&buffers, 0).as_deref(),
            Some("Scratch buffers with text will be discarded: *scratch*, b, c")
        );
        assert_eq!(
            quit_notice(&buffers, 3).as_deref(),
            Some("Scratch buffers with text will be discarded: *scratch*")
        );
        assert_eq!(quit_notice(&buffers, 10), None);
    }
}
