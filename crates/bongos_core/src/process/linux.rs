//! Process start times from `/proc`.

/// Field 22 of `/proc/<pid>/stat`: the start time in clock ticks since boot.
pub(super) fn start_time(pid: u32) -> Option<u64> {
    let text = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    parse_start_time(&text)
}

/// Field 22 of the text of a `stat` file. The command name (field 2) is in parentheses and may
/// hold spaces and parentheses, so the fields are counted after the last `)`; the first of them
/// is field 3, the state.
pub(super) fn parse_start_time(text: &str) -> Option<u64> {
    let rest = &text[text.rfind(')')? + 1..];
    rest.split_whitespace().nth(19)?.parse().ok()
}
