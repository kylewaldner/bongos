//! Same-failure keys: digits become `#` and path-like tokens become `<path>`, so equal
//! failures in different runs compare equal.

pub fn normalize_key(key: &str) -> String {
    let mut out = String::new();
    for (index, token) in key.split(':').enumerate() {
        if index > 0 {
            out.push(':');
        }
        let mut last_digit = false;
        for word in split_keep_spaces(token) {
            if word.chars().all(char::is_whitespace) {
                out.push_str(word);
            } else if is_path_like(word) {
                out.push_str("<path>");
            } else {
                for c in word.chars() {
                    if c.is_ascii_digit() {
                        if !last_digit {
                            out.push('#');
                        }
                        last_digit = true;
                    } else {
                        last_digit = false;
                        out.push(c);
                    }
                }
            }
        }
    }
    out
}

fn split_keep_spaces(text: &str) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut start = 0;
    let mut in_space = None;
    for (index, c) in text.char_indices() {
        let space = c.is_whitespace();
        if in_space.is_some_and(|previous| previous != space) {
            parts.push(&text[start..index]);
            start = index;
        }
        in_space = Some(space);
    }
    if start < text.len() {
        parts.push(&text[start..]);
    }
    parts
}

fn is_path_like(word: &str) -> bool {
    word.contains('/') || word.starts_with("~") || word.contains('\\')
}
