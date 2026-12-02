//! Trimming the head of a buffer that outgrew its limit.

/// How many bytes to delete from the start of the buffer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Trim {
    pub drop_bytes: usize,
}

/// Plans a trim for a buffer of `len` bytes about to receive `incoming`
/// bytes, with a size `limit`.
///
/// Returns `None` when `len + incoming <= limit`. Otherwise the target is
/// to keep the newest three quarters of the limit: `drop = len + incoming -
/// limit * 3 / 4`, clamped to `len`. The cut then moves forward to a line
/// start (the byte just after a `'\n'`) at or after the target when `head`
/// contains one; otherwise to the next char boundary at or after the target.
///
/// `head` is the buffer's leading text, covering at least the bytes up to
/// and beyond the target. The result never exceeds `len`. When `head` ends
/// before any line start or boundary is found, the target itself is used.
pub fn trim_plan(len: usize, incoming: usize, limit: usize, head: &str) -> Option<Trim> {
    let total = len.saturating_add(incoming);
    if total <= limit {
        return None;
    }
    let target = total.saturating_sub(limit * 3 / 4).min(len);
    let bytes = head.as_bytes();
    let search_from = target.min(bytes.len());
    // The byte before a line start must be a newline; the start itself may
    // be exactly at `target` when the byte before it is a newline.
    let line_start = (search_from.max(1)..=bytes.len()).find(|&i| bytes[i - 1] == b'\n');
    let drop_bytes = match line_start {
        Some(i) if i >= target && i <= len => i,
        _ => {
            let mut i = search_from;
            while i < bytes.len() && !head.is_char_boundary(i) {
                i += 1;
            }
            i.max(search_from).min(len)
        }
    };
    Some(Trim { drop_bytes })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_trim_under_the_limit() {
        assert_eq!(trim_plan(50, 50, 100, &"a".repeat(50)), None);
        assert_eq!(trim_plan(0, 0, 0, ""), None);
    }

    #[test]
    fn trim_keeps_three_quarters_at_a_line_start() {
        // 10 lines of 10 bytes ("123456789\n"); limit 100, incoming 10.
        let head = "123456789\n".repeat(10);
        // total 110, keep 75, target drop 35, next line start is 40.
        let trim = trim_plan(100, 10, 100, &head).unwrap();
        assert_eq!(trim.drop_bytes, 40);
        assert_eq!(&head.as_bytes()[..trim.drop_bytes][39], &b'\n');
    }

    #[test]
    fn huge_single_line_trims_at_a_char_boundary() {
        let head = "\u{e9}".repeat(60); // 120 bytes, no newline
        // total 130, keep 75 (limit 100), target drop 55: inside a char.
        let trim = trim_plan(120, 10, 100, &head).unwrap();
        assert_eq!(trim.drop_bytes, 56);
        assert!(head.is_char_boundary(trim.drop_bytes));
    }
}
