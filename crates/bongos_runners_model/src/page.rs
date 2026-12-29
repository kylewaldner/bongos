//! The whole page: the header lines followed by the chart.

use crate::header::Header;
use crate::layout::{Page, ViewState, layout, truncate};
use crate::model::ChartRun;

/// The widest page drawn; a wider request is capped to this many columns.
const MAX_WIDTH: usize = 4096;
const EMPTY_NOTE: &str = "no runs in the window";

/// The header lines (keyless) followed by the chart of `runs`, each line at most `width` columns.
///
/// When the window holds no runs a `no runs in the window` line ends the page.
pub fn page(runs: &[ChartRun], header: &Header, view: &ViewState, width: usize, now: i64) -> Page {
    let width = width.min(MAX_WIDTH);
    let (lines, spans) = header.lines(width);
    let keys = vec![None; lines.len()];
    let mut page = Page { lines, spans, keys };
    let chart = layout(runs, view, width, now);
    let empty = chart.keys.iter().all(Option::is_none);
    page.lines.extend(chart.lines);
    page.spans.extend(chart.spans);
    page.keys.extend(chart.keys);
    if empty {
        page.lines.push(truncate(EMPTY_NOTE, width));
        page.spans.push(Vec::new());
        page.keys.push(None);
    }
    page
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::RunKey;
    use crate::state::{RunState, RunSystem};

    /// 2026-01-01 12:00:00 UTC, in Unix milliseconds.
    const NOW: i64 = 1_767_268_800_000;
    const MINUTE: i64 = 60_000;

    fn run(id: &str, state: RunState, start_ago: i64) -> ChartRun {
        ChartRun {
            key: RunKey::Local(id.to_string()),
            system: RunSystem::Local,
            lane: id.to_string(),
            engine: None,
            task: Some("t1".to_string()),
            step: None,
            state,
            start: NOW - start_ago * MINUTE,
            end: (state != RunState::Running).then_some(NOW - 5 * MINUTE),
            run_id: None,
            run_url: None,
            stale: false,
            dimmed: false,
            skewed: false,
        }
    }

    fn runs() -> Vec<ChartRun> {
        vec![
            run("lane1", RunState::Running, 30),
            run("lane2", RunState::Finished, 40),
        ]
    }

    fn header() -> Header {
        Header {
            project: "bongos".into(),
            authority_local: true,
            local_busy: 1,
            local_total: 2,
            ..Header::default()
        }
    }

    fn check_invariants(page: &Page, width: usize) {
        assert_eq!(page.lines.len(), page.spans.len());
        assert_eq!(page.lines.len(), page.keys.len());
        assert!(page.lines.iter().all(|line| line.chars().count() <= width));
    }

    #[test]
    fn at_60_columns_every_run_line_fits_and_holds_its_tag() {
        let page = page(&runs(), &header(), &ViewState::default(), 60, NOW);
        check_invariants(&page, 60);
        for (tag, lane) in [("run", "lane1"), ("done", "lane2")] {
            let line = page
                .lines
                .iter()
                .zip(&page.keys)
                .find(|(line, key)| key.is_some() && line.contains(lane))
                .map(|(line, _)| line)
                .expect("run line");
            assert!(line.contains(tag), "{line}");
        }
    }

    #[test]
    fn at_40_columns_the_list_form_shows_every_field() {
        let page = page(&runs(), &header(), &ViewState::default(), 40, NOW);
        check_invariants(&page, 40);
        let line = page
            .lines
            .iter()
            .find(|line| line.contains("lane1"))
            .expect("run line");
        for part in ["run", "local", "lane1", "t1", "30m"] {
            assert!(line.contains(part), "{line}");
        }
    }

    #[test]
    fn header_lines_have_no_keys_and_come_first() {
        let header = Header {
            error: Some("boom".into()),
            ..header()
        };
        let (header_lines, _) = header.lines(100);
        let page = page(&runs(), &header, &ViewState::default(), 100, NOW);
        check_invariants(&page, 100);
        assert_eq!(page.lines[..header_lines.len()], header_lines[..]);
        assert!(page.keys[..header_lines.len()].iter().all(Option::is_none));
        assert!(page.keys[header_lines.len()..].iter().any(Option::is_some));
    }

    #[test]
    fn an_empty_window_still_shows_the_header_and_a_note() {
        let page = page(&[], &header(), &ViewState::default(), 100, NOW);
        check_invariants(&page, 100);
        assert_eq!(
            page.lines.last().map(String::as_str),
            Some("no runs in the window")
        );
        let page = super::page(&[], &header(), &ViewState::default(), 10, NOW);
        check_invariants(&page, 10);
    }
}
