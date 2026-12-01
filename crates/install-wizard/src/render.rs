use std::fmt::Write;

use crate::style::{Line, Span, Style};

pub const WIDTH: usize = 80;
pub const HEIGHT: usize = 24;
const BODY_ROWS: usize = HEIGHT - 4;
pub const INNER: usize = WIDTH - 4;
const RESET: &str = "\x1b[0m";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub rows: Vec<Line>,
}

fn escape(style: Style) -> &'static str {
    match style {
        Style::Normal => "",
        Style::Bold => "\x1b[1m",
        Style::Dim => "\x1b[2m",
        Style::Selected => "\x1b[7m",
        Style::Good => "\x1b[32m",
        Style::Warning => "\x1b[33m",
        Style::Bad => "\x1b[31m",
    }
}

fn fitted(line: &Line, width: usize) -> Line {
    let mut spans = Vec::new();
    let mut room = width;
    for span in &line.spans {
        let taken: String = span.text.chars().take(room).collect();
        room -= taken.chars().count();
        spans.push(Span { text: taken, style: span.style });
    }
    spans.push(Span { text: " ".repeat(room), style: Style::Normal });
    Line { spans }
}

impl Frame {
    #[must_use]
    pub fn framed(title: &str, position: &str, body: &[Line], keys: &str) -> Self {
        let left = format!("┌─ Amafu installer ─ {title} ");
        let right = format!(" {position} ─┐");
        let fill = WIDTH.saturating_sub(left.chars().count() + right.chars().count());
        let mut rows = vec![Line::plain(format!("{left}{}{right}", "─".repeat(fill)))];
        for index in 0..BODY_ROWS {
            let line = body.get(index).cloned().unwrap_or_default();
            let mut row = Line::plain("│ ");
            row.spans.extend(fitted(&line, INNER).spans);
            row.spans.push(Span { text: String::from(" │"), style: Style::Normal });
            rows.push(row);
        }
        rows.push(Line::plain(format!("├{}┤", "─".repeat(WIDTH - 2))));
        let mut footer = Line::plain("│ ");
        footer.spans.extend(fitted(&Line::styled(keys, Style::Dim), INNER).spans);
        footer.spans.push(Span { text: String::from(" │"), style: Style::Normal });
        rows.push(footer);
        rows.push(Line::plain(format!("└{}┘", "─".repeat(WIDTH - 2))));
        Self { rows }
    }

    #[must_use]
    pub fn plain_text(&self) -> String {
        self.rows
            .iter()
            .map(|row| row.spans.iter().map(|span| span.text.as_str()).collect::<String>())
            .collect::<Vec<_>>()
            .join("\n")
    }

    #[must_use]
    pub fn terminal_text(&self) -> String {
        let mut text = String::from("\x1b[H\x1b[2J");
        for (index, row) in self.rows.iter().enumerate() {
            let _ = write!(text, "\x1b[{};1H", index + 1);
            for span in &row.spans {
                let start = escape(span.style);
                text.push_str(start);
                text.push_str(&span.text);
                if !start.is_empty() {
                    text.push_str(RESET);
                }
            }
        }
        text
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_frame_is_exactly_eighty_by_twenty_four() {
        let long = Line::plain("x".repeat(200));
        let frame =
            Frame::framed("Install disk", "5 of 7", &[Line::plain("short"), long], "[Enter] continue");
        let text = frame.plain_text();
        let rows: Vec<&str> = text.lines().collect();
        assert_eq!(rows.len(), HEIGHT);
        assert!(rows.iter().all(|row| row.chars().count() == WIDTH), "{text}");
        assert!(rows[0].contains("Install disk") && rows[0].ends_with("5 of 7 ─┐"));
    }
}
