//! D34: raw REPL output, as a terminal would show it. The bytes a command
//! printed in its PTY are replayed into a `vt100` screen (colours, `\r`,
//! cursor moves, clears, the alternate screen of full-screen programs), then
//! drawn as styled spans.
//!
//! The screen is as wide as the command's PTY and as tall as its output
//! (nothing scrolls away); a full-screen program shows its last screen.

use leptos::prelude::*;
use std::num::NonZero;

/// At most this many lines are drawn (the output itself is kept whole).
const MAX_ROWS: usize = 5000;

/// One run of characters with the same style.
#[derive(Debug, Clone, PartialEq)]
pub struct Span {
    pub text: String,
    /// CSS (`color:…;font-weight:bold;…`), empty for the default style.
    pub style: String,
}

/// The screen after `bytes`, as lines of spans (trailing empty lines
/// dropped).
pub fn render(bytes: &[u8], cols: u16) -> Vec<Vec<Span>> {
    let lines = bytes.iter().filter(|b| **b == b'\n').count() + 1;
    let rows = NonZero::<u16>::new((lines + 24).min(MAX_ROWS) as u16).expect("at least one row");
    let cols = NonZero::<u16>::new(cols.max(20)).expect("at least 20 columns");
    let mut parser = vt100::Parser::new(rows, cols, 0);
    parser.process(bytes);
    let screen = parser.screen();
    let mut out = Vec::new();
    for row in 0..rows.get() {
        let mut spans: Vec<Span> = Vec::new();
        for col in 0..cols.get() {
            let Some(cell) = screen.cell(row, col) else {
                continue;
            };
            if cell.is_wide_continuation() {
                continue;
            }
            let text = if cell.has_contents() {
                cell.contents()
            } else {
                " "
            };
            let style = style_of(cell);
            match spans.last_mut() {
                Some(last) if last.style == style => last.text.push_str(text),
                _ => spans.push(Span {
                    text: text.to_string(),
                    style,
                }),
            }
        }
        // trailing blanks of the default style
        if let Some(last) = spans.last_mut()
            && last.style.is_empty()
        {
            let trimmed = last.text.trim_end().len();
            last.text.truncate(trimmed);
            if last.text.is_empty() {
                spans.pop();
            }
        }
        out.push(spans);
    }
    while out.last().is_some_and(Vec::is_empty) {
        out.pop();
    }
    out
}

fn style_of(cell: &vt100::Cell) -> String {
    let (mut fg, mut bg) = (color(cell.fgcolor()), color(cell.bgcolor()));
    if cell.inverse() {
        (fg, bg) = (
            Some(bg.unwrap_or_else(|| "var(--term-bg)".to_string())),
            Some(fg.unwrap_or_else(|| "var(--term-fg)".to_string())),
        );
    }
    let mut style = String::new();
    if let Some(fg) = fg {
        style.push_str(&format!("color:{fg};"));
    }
    if let Some(bg) = bg {
        style.push_str(&format!("background:{bg};"));
    }
    if cell.bold() {
        style.push_str("font-weight:bold;");
    }
    if cell.dim() {
        style.push_str("opacity:.7;");
    }
    if cell.italic() {
        style.push_str("font-style:italic;");
    }
    if cell.underline() {
        style.push_str("text-decoration:underline;");
    }
    style
}

/// xterm's 16 base colours.
const BASE: [&str; 16] = [
    "#000000", "#cd3131", "#0dbc79", "#e5e510", "#2472c8", "#bc3fbc", "#11a8cd", "#e5e5e5",
    "#666666", "#f14c4c", "#23d18b", "#f5f543", "#3b8eea", "#d670d6", "#29b8db", "#ffffff",
];

fn color(color: vt100::Color) -> Option<String> {
    match color {
        vt100::Color::Default => None,
        vt100::Color::Idx(i) if i < 16 => Some(BASE[i as usize].to_string()),
        // the 6×6×6 cube
        vt100::Color::Idx(i) if i < 232 => {
            let i = i - 16;
            let level = |v: u8| if v == 0 { 0 } else { 55 + 40 * v };
            Some(format!(
                "#{:02x}{:02x}{:02x}",
                level(i / 36),
                level((i / 6) % 6),
                level(i % 6)
            ))
        }
        vt100::Color::Idx(i) => {
            let v = 8 + 10 * (i - 232);
            Some(format!("#{v:02x}{v:02x}{v:02x}"))
        }
        vt100::Color::Rgb(r, g, b) => Some(format!("#{r:02x}{g:02x}{b:02x}")),
    }
}

/// A terminal output block.
#[component]
pub fn Screen(#[prop(into)] bytes: Signal<Vec<u8>>, cols: u16) -> impl IntoView {
    let lines = Memo::new(move |_| bytes.with(|b| render(b, cols)));
    view! {
        <pre class="term-out">
            <For each=move || lines.get().into_iter().enumerate() key=|(i, line)| (*i, line.clone().into_iter().map(|s| s.text).collect::<String>()) let:line>
                <div class="term-line">
                    {line.1.into_iter().map(|span| if span.style.is_empty() {
                        view! { <span>{span.text}</span> }.into_any()
                    } else {
                        view! { <span style=span.style>{span.text}</span> }.into_any()
                    }).collect_view()}
                </div>
            </For>
        </pre>
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(lines: &[Vec<Span>]) -> Vec<String> {
        lines
            .iter()
            .map(|l| l.iter().map(|s| s.text.as_str()).collect())
            .collect()
    }

    #[test]
    fn plain_lines_and_carriage_returns() {
        let lines = render(b"one\r\ntwo\r\n", 80);
        assert_eq!(text(&lines), ["one", "two"]);
        // a progress bar rewritten in place shows its last state
        let lines = render(b"10%\r50%\r100%\r\ndone\r\n", 80);
        assert_eq!(text(&lines), ["100%", "done"]);
    }

    #[test]
    fn colours_become_styles() {
        let lines = render(b"\x1b[1;31mred\x1b[0m plain\r\n", 80);
        assert_eq!(lines[0][0].text, "red");
        assert_eq!(lines[0][0].style, "color:#cd3131;font-weight:bold;");
        assert_eq!(lines[0][1].text, " plain");
        assert!(lines[0][1].style.is_empty());
        assert_eq!(color(vt100::Color::Idx(196)).as_deref(), Some("#ff0000"));
        assert_eq!(color(vt100::Color::Idx(232)).as_deref(), Some("#080808"));
    }

    #[test]
    fn a_full_screen_program_shows_its_last_screen() {
        // clear, then write at row 3 col 5
        let lines = render(b"junk\r\n\x1b[2J\x1b[3;5Htop line", 80);
        assert_eq!(text(&lines), ["", "", "    top line"]);
    }

    #[test]
    fn invalid_utf8_does_not_break_rendering() {
        let lines = render(b"a\xffb\r\n", 80);
        assert_eq!(lines.len(), 1);
        assert!(text(&lines)[0].starts_with('a'));
    }
}
