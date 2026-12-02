//! Splitting text into bounded chunks.

/// Splits `text` into chunks of at most `max` bytes, always on char
/// boundaries. A single char larger than `max` becomes a chunk of its own.
/// A `max` of 0 is treated as 1. Concatenating the chunks gives `text`
/// exactly.
pub fn chunks(text: &str, max: usize) -> impl Iterator<Item = &str> {
    let max = max.max(1);
    let mut rest = text;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let mut end = max.min(rest.len());
        while !rest.is_char_boundary(end) {
            end -= 1;
        }
        if end == 0 {
            end = rest.chars().next().map_or(rest.len(), char::len_utf8);
        }
        let (head, tail) = rest.split_at(end);
        rest = tail;
        Some(head)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn chunks_never_split_a_char_and_rejoin_exactly() {
        let text = "ab\u{e9}\u{4e2d}\u{1f600}cd\n";
        for max in 0..=9 {
            let parts: Vec<&str> = chunks(text, max).collect();
            assert_eq!(parts.concat(), text);
            for part in &parts {
                assert!(!part.is_empty());
                assert!(part.len() <= max.max(1) || part.chars().count() == 1);
            }
        }
        assert_eq!(chunks("", 4).count(), 0);
    }
}
