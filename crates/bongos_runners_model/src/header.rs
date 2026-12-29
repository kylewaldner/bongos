//! The header above the chart: a summary of the project, authority, lane counts and remote read.

use crate::layout::{SpanSlot, StyleSpan, format_age, truncate};
use crate::state::ColorRole;

const WIDE_WIDTH: usize = 80;
const MAX_PROJECT_WIDTH: usize = 32;
const NARROW_PROJECT_WIDTH: usize = 14;
const SEPARATOR: &str = "  ";

/// The figures the header shows, as plain values.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Header {
    /// The project name.
    pub project: String,
    /// Whether the authority is local.
    pub authority_local: bool,
    /// The hosted caps, for example from the lanes view.
    pub caps_line: Option<String>,
    /// How many local lanes are busy.
    pub local_busy: usize,
    /// How many local lanes there are.
    pub local_total: usize,
    /// How many tasks are ready.
    pub ready: usize,
    /// How many tasks are waiting.
    pub waiting: usize,
    /// The age of the last remote read, in milliseconds.
    pub remote_age_ms: Option<i64>,
    /// Whether the remote read is out of date.
    pub stale: bool,
    /// An error to show on its own line.
    pub error: Option<String>,
    /// The clock skew against the host, in seconds; shown only when positive.
    pub skew_seconds: Option<i64>,
    /// The preformatted end of the window, when the view is not following now.
    pub not_following_until: Option<String>,
}

/// A line under construction: pieces of text with optional styles.
#[derive(Default)]
struct Piece {
    text: String,
    spans: Vec<StyleSpan>,
}

impl Piece {
    fn push(&mut self, text: &str, slot: Option<SpanSlot>) {
        let start = self.text.chars().count();
        self.text.push_str(text);
        if let Some(slot) = slot {
            let end = self.text.chars().count();
            if start < end {
                self.spans.push(StyleSpan { start, end, slot });
            }
        }
    }

    fn is_empty(&self) -> bool {
        self.text.is_empty()
    }

    /// Clips the text to `width` columns and the spans with it.
    fn finish(self, width: usize) -> (String, Vec<StyleSpan>) {
        let text = truncate(&self.text, width);
        let length = text.chars().count();
        let spans = self
            .spans
            .into_iter()
            .filter_map(|span| {
                let end = span.end.min(length);
                (span.start < end).then_some(StyleSpan { end, ..span })
            })
            .collect();
        (text, spans)
    }
}

impl Header {
    fn show_hosted(&self) -> bool {
        !(self.authority_local && self.caps_line.is_none())
    }

    fn primary(&self, narrow: bool) -> Piece {
        let project_width = if narrow {
            NARROW_PROJECT_WIDTH
        } else {
            MAX_PROJECT_WIDTH
        };
        let authority = if self.authority_local {
            "authority local"
        } else {
            "authority hosted"
        };
        let mut piece = Piece::default();
        piece.push(&truncate(&self.project, project_width), None);
        piece.push(
            &format!(
                "{SEPARATOR}{authority}{SEPARATOR}local {}/{} busy{SEPARATOR}ready {}{SEPARATOR}waiting {}",
                self.local_busy, self.local_total, self.ready, self.waiting
            ),
            None,
        );
        piece
    }

    fn hosted(&self) -> Piece {
        let mut piece = Piece::default();
        if !self.show_hosted() {
            return piece;
        }
        if let Some(caps) = &self.caps_line {
            piece.push(caps, None);
        }
        let mut remote = match self.remote_age_ms {
            Some(age) => format!("remote read {} ago", format_age(age)),
            None => "remote not read".to_string(),
        };
        let mut slot = None;
        if self.stale {
            remote.push_str(" (stale)");
            slot = Some(SpanSlot::Role(ColorRole::Warning));
        }
        if !piece.is_empty() {
            piece.push(SEPARATOR, None);
        }
        piece.push(&remote, slot);
        piece
    }

    /// The header's lines and the style spans of each, none wider than `width` columns.
    ///
    /// Below 80 columns the summary takes two lines when it has hosted parts: the project,
    /// authority and counts first, then the caps and the remote read.
    pub fn lines(&self, width: usize) -> (Vec<String>, Vec<Vec<StyleSpan>>) {
        let narrow = width < WIDE_WIDTH;
        let mut pieces = Vec::new();
        let mut primary = self.primary(narrow);
        let hosted = self.hosted();
        if narrow {
            pieces.push(primary);
            if !hosted.is_empty() {
                pieces.push(hosted);
            }
        } else {
            if !hosted.is_empty() {
                let offset = primary.text.chars().count() + SEPARATOR.chars().count();
                primary.push(SEPARATOR, None);
                primary.text.push_str(&hosted.text);
                primary
                    .spans
                    .extend(hosted.spans.into_iter().map(|span| StyleSpan {
                        start: span.start + offset,
                        end: span.end + offset,
                        ..span
                    }));
            }
            pieces.push(primary);
        }
        if let Some(error) = &self.error {
            let mut piece = Piece::default();
            piece.push(error, Some(SpanSlot::Role(ColorRole::Error)));
            pieces.push(piece);
        }
        if let Some(skew) = self.skew_seconds.filter(|skew| *skew > 0) {
            let mut piece = Piece::default();
            piece.push(&format!("clock skew +{skew}s vs github"), None);
            pieces.push(piece);
        }
        if let Some(until) = &self.not_following_until {
            let mut piece = Piece::default();
            piece.push(
                &format!("window ends {until}, not following now (. returns)"),
                None,
            );
            pieces.push(piece);
        }
        pieces.into_iter().map(|piece| piece.finish(width)).unzip()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINUTE: i64 = 60_000;

    fn hosted_header() -> Header {
        Header {
            project: "bongos".into(),
            authority_local: false,
            caps_line: Some("caps 3 jobs".into()),
            local_busy: 1,
            local_total: 4,
            ready: 2,
            waiting: 5,
            remote_age_ms: Some(2 * MINUTE),
            ..Header::default()
        }
    }

    fn slice(line: &str, span: &StyleSpan) -> String {
        line.chars()
            .skip(span.start)
            .take(span.end - span.start)
            .collect()
    }

    #[test]
    fn a_local_only_header_has_no_hosted_parts() {
        let header = Header {
            authority_local: true,
            remote_age_ms: Some(MINUTE),
            ..hosted_header()
        };
        let header = Header {
            caps_line: None,
            ..header
        };
        let (lines, _) = header.lines(120);
        assert_eq!(lines.len(), 1);
        assert!(lines[0].contains("local 1/4 busy"));
        assert!(!lines[0].contains("remote"));
        assert!(!lines[0].contains("caps"));
    }

    #[test]
    fn a_stale_header_warns_over_the_remote_text() {
        let header = Header {
            stale: true,
            ..hosted_header()
        };
        let (lines, spans) = header.lines(120);
        assert!(lines[0].contains("remote read 2m ago (stale)"));
        let warning = spans[0]
            .iter()
            .find(|span| span.slot == SpanSlot::Role(ColorRole::Warning))
            .expect("warning span");
        assert_eq!(slice(&lines[0], warning), "remote read 2m ago (stale)");
    }

    #[test]
    fn the_error_line_carries_an_error_span() {
        let header = Header {
            error: Some("gh failed".into()),
            ..hosted_header()
        };
        let (lines, spans) = header.lines(120);
        assert_eq!(lines.last().map(String::as_str), Some("gh failed"));
        assert_eq!(
            spans.last().unwrap(),
            &[StyleSpan {
                start: 0,
                end: 9,
                slot: SpanSlot::Role(ColorRole::Error)
            }]
        );
    }

    #[test]
    fn the_skew_note_shows_only_with_positive_skew() {
        for skew in [None, Some(0)] {
            let header = Header {
                skew_seconds: skew,
                ..hosted_header()
            };
            assert_eq!(header.lines(120).0.len(), 1);
        }
        let header = Header {
            skew_seconds: Some(7),
            ..hosted_header()
        };
        assert_eq!(
            header.lines(120).0.last().map(String::as_str),
            Some("clock skew +7s vs github")
        );
    }

    #[test]
    fn the_not_following_note_names_the_end() {
        let header = Header {
            not_following_until: Some("11:30".into()),
            ..hosted_header()
        };
        assert_eq!(
            header.lines(120).0.last().map(String::as_str),
            Some("window ends 11:30, not following now (. returns)")
        );
    }

    #[test]
    fn the_summary_wraps_under_80_columns() {
        let header = hosted_header();
        assert_eq!(header.lines(79).0.len(), 2);
        assert_eq!(header.lines(80).0.len(), 1);
        let local = Header {
            authority_local: true,
            caps_line: None,
            ..hosted_header()
        };
        assert_eq!(local.lines(40).0.len(), 1);
    }

    #[test]
    fn lines_fit_and_spans_stay_inside() {
        let header = Header {
            project: "a very long project name that keeps going".into(),
            stale: true,
            error: Some("an error message that is far too long for the width".into()),
            skew_seconds: Some(3),
            not_following_until: Some("11:30".into()),
            ..hosted_header()
        };
        for width in [0, 1, 10, 30, 60, 79, 80, 200] {
            let (lines, spans) = header.lines(width);
            assert_eq!(lines.len(), spans.len());
            for (line, spans) in lines.iter().zip(&spans) {
                let length = line.chars().count();
                assert!(length <= width, "{length} > {width}");
                assert!(
                    spans
                        .iter()
                        .all(|span| span.start < span.end && span.end <= length)
                );
            }
        }
    }
}
