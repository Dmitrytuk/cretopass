//! The shared alert card.
//!
//! An alert reports something the user must read — a successful export, an
//! import, a refused action. It holds no input. The Home and Tree screens keep
//! their own modal wrappers for key handling and status-bar parts, but both draw
//! this one card through [`render_alert`], so an outcome never looks different
//! from one screen to the other.

use ratatui::Frame;
use ratatui::layout::{Alignment, Rect};
use ratatui::text::{Line, Span, Text};
use ratatui::widgets::{Block, Borders, Clear, Paragraph, Wrap};

use super::style::ElementStyle;
use super::texts;

/// What an alert reports, which decides how it is coloured.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AlertKind {
    /// A positive outcome: an export, an import, a saved setting, a copy.
    Success,
    /// A refusal or a failure the user must act on.
    Error,
}

impl AlertKind {
    /// The border and title style for this outcome.
    fn block(self) -> ElementStyle {
        match self {
            Self::Success => ElementStyle::AlertSuccessBlock,
            Self::Error => ElementStyle::AlertErrorBlock,
        }
    }

    /// The message style for this outcome.
    fn text(self) -> ElementStyle {
        match self {
            Self::Success => ElementStyle::AlertSuccessText,
            Self::Error => ElementStyle::AlertErrorText,
        }
    }
}

/// Draws the alert card centred over `area`.
///
/// The card is three-fifths of the screen wide and grows tall enough for the
/// wrapped message, clamped so it never covers the last row; the text is centred
/// in the card. Wrapping matters: a notice longer than one line would otherwise
/// be clipped mid-word at the card's edge.
pub fn render_alert(frame: &mut Frame, area: Rect, message: &str, kind: AlertKind) {
    let lines = vec![
        Line::from(""),
        Line::from(Span::styled(message, kind.text().style())),
        Line::from(""),
    ];
    let paragraph = Paragraph::new(Text::from(lines))
        .alignment(Alignment::Center)
        .wrap(Wrap { trim: true });

    // Two blank framing rows plus the wrapped message; `Paragraph::line_count`
    // is unstable in ratatui 0.28, so the card measures the wrap itself.
    let content_rows = message_rows(message, inner_width(area)).saturating_add(2);
    let overlay_area = centered_overlay(area, content_rows);
    let block = Block::default()
        .title(texts::ALERT_TITLE)
        .borders(Borders::ALL)
        .style(kind.block().style());

    let inner = block.inner(overlay_area);
    frame.render_widget(Clear, overlay_area);
    frame.render_widget(block, overlay_area);
    frame.render_widget(paragraph, inner);
}

/// The width available to the message text: the card is three-fifths of the
/// screen wide and loses two columns to the border.
fn inner_width(area: Rect) -> u16 {
    (area.width.saturating_mul(3) / 5).saturating_sub(2)
}

/// How many rows `message` occupies when word-wrapped to `width` columns.
///
/// This mirrors the greedy word wrap of [`Paragraph`], which cannot be asked
/// directly (`Paragraph::line_count` is unstable in ratatui 0.28). It counts
/// characters rather than display widths and treats `\n` as a hard break, which
/// is exact for the alert copy — plain sentences and ordinary paths. A wide glyph
/// (`☃`) or a combining mark could size the card up to a column too narrow; it
/// clips then, it cannot panic.
fn message_rows(message: &str, width: u16) -> usize {
    message.split('\n').map(|line| line_rows(line, width)).sum()
}

/// Rows for one line without a hard break.
fn line_rows(line: &str, width: u16) -> usize {
    let width = usize::from(width.max(1));
    let mut rows = 1;
    let mut used = 0;

    for word in line.split_whitespace() {
        let len = word.chars().count();
        let gap = usize::from(used > 0);

        if used > 0 && used + gap + len <= width {
            used += gap + len;
            continue;
        }
        if used > 0 {
            rows += 1; // the word starts a new row
        }
        // A word wider than the card breaks across rows of its own.
        rows += len.saturating_sub(1) / width;
        used = if len % width == 0 { width } else { len % width };
    }

    rows
}

/// A centred overlay three-fifths of the screen wide and `content_rows` tall plus
/// the border, clamped so it never covers the last row.
fn centered_overlay(area: Rect, content_rows: usize) -> Rect {
    let height = (u16::try_from(content_rows)
        .unwrap_or(u16::MAX)
        .saturating_add(2))
    .min(area.height.saturating_sub(2));
    Rect {
        x: area.width / 5,
        y: area.height.saturating_sub(height) / 2,
        width: area.width.saturating_mul(3) / 5,
        height,
    }
}

#[cfg(test)]
mod tests {
    use ratatui::Terminal;
    use ratatui::backend::TestBackend;

    use super::*;
    use crate::theming::palette;

    /// Renders an alert and returns the whole buffer as a string.
    fn render_to_text(kind: AlertKind) -> String {
        let mut terminal = Terminal::new(TestBackend::new(60, 20)).unwrap();
        terminal
            .draw(|frame| {
                let area = frame.area();
                render_alert(frame, area, "saved", kind);
            })
            .unwrap();
        terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect::<String>()
    }

    #[test]
    fn both_kinds_draw_the_message_and_title() {
        for kind in [AlertKind::Success, AlertKind::Error] {
            let text = render_to_text(kind);
            assert!(
                text.contains("saved"),
                "message missing for {kind:?}: {text}"
            );
            assert!(text.contains(texts::ALERT_TITLE.trim()));
        }
    }

    #[test]
    fn the_block_border_is_coloured_by_outcome() {
        let scheme = palette();
        assert_eq!(AlertKind::Success.block().style().fg, Some(scheme.success));
        assert_eq!(AlertKind::Error.block().style().fg, Some(scheme.danger));
    }

    #[test]
    fn the_message_is_coloured_by_outcome() {
        let scheme = palette();
        assert_eq!(AlertKind::Success.text().style().fg, Some(scheme.success));
        assert_eq!(AlertKind::Error.text().style().fg, Some(scheme.text));
    }

    #[test]
    fn the_overlay_stays_inside_a_terminal_smaller_than_it() {
        let rect = centered_overlay(Rect::new(0, 0, 2, 2), 3);
        assert!(rect.right() <= 2);
        assert!(rect.bottom() <= 2);
    }

    #[test]
    fn message_rows_counts_the_greedy_wrap() {
        assert_eq!(message_rows("saved", 46), 1);
        assert_eq!(message_rows("", 46), 1);
        // Two words that only fit on separate rows.
        assert_eq!(message_rows("aaaaaaaaaa bbbbbbbbbb", 10), 2);
        // A word wider than the card breaks into its own rows.
        assert_eq!(message_rows("abcdefghijkl", 5), 3);
        // A hard break is its own row, not part of a wrapped line.
        assert_eq!(message_rows("one\ntwo", 46), 2);
    }

    /// A notice longer than one line must wrap and grow the card instead of
    /// being clipped at its edge — the bug that hid the heal reassurance.
    #[test]
    fn a_long_message_wraps_and_stays_fully_visible() {
        let message = texts::MSG_HEAL_DUPLICATE_IDS
            .replace("{n}", "2")
            .replace("{entries}", "entries");
        assert!(message.len() > 60, "the notice must exercise wrapping");

        let mut terminal = Terminal::new(TestBackend::new(80, 24)).unwrap();
        terminal
            .draw(|frame| {
                let area = frame.area();
                render_alert(frame, area, &message, AlertKind::Success);
            })
            .unwrap();
        let rendered: String = terminal
            .backend()
            .buffer()
            .content
            .iter()
            .map(|cell| cell.symbol())
            .collect();
        // Drop the card's border glyphs so words split across rows rejoin.
        let rendered = rendered.replace(['│', '─', '┌', '┐', '└', '┘', ' '], " ");
        let compact = rendered.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            compact.contains("saving is automatic"),
            "the tail of the notice is clipped: {compact}"
        );
        assert!(
            compact.contains("Repaired 2 entries"),
            "the head of the notice is missing: {compact}"
        );
    }
}
