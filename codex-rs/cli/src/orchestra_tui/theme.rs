//! Colors, logo and text styling of the Orchestra TUI.
//!
//! A near-black canvas, gray text and rounded hairline borders, with color kept for
//! meaning (status, commands, errors) and red for the brand mark. The palette follows
//! Grok Build's GrokNight theme. Colors are reduced for terminals without true color.

use std::sync::OnceLock;

use ratatui::style::Color;
use ratatui::style::Modifier;
use ratatui::style::Style;
use ratatui::text::Line;
use ratatui::text::Span;
use ratatui::widgets::Block;
use ratatui::widgets::BorderType;

/// The Orchestra logo, a ring closed by an arrow, in braille dots.
const LOGO: [&str; 11] = [
    "⠀⠀⠀⠀⠀⣀⡤⠀⣀⣙⡛⠻⢷⣶⣦⣄⡀⠀⠀⠀⠀⠀",
    "⠀⠀⠀⠀⢊⣥⣶⣾⣿⣿⡿⠃⠼⢯⣟⡛⠿⣶⣄⠀⠀⠀",
    "⠀⠀⣠⣾⣿⣿⠟⠋⠉⠉⠀⠀⠀⠀⠈⠙⢷⣦⡙⢧⡀⠀",
    "⠀⣼⣿⣿⡿⠁⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠹⣿⡌⢧⠀",
    "⢸⡿⣿⣿⠁⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⢻⣿⡜⡆",
    "⣿⢁⣿⣿⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⢸⣿⣇⠃",
    "⢹⠈⣿⣿⡀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⣾⣿⠏⡀",
    "⠈⡆⢻⣿⣷⡄⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⠀⣼⡿⢋⣴⠁",
    "⠀⠈⢆⠻⣿⣿⣶⣄⡀⠀⠀⠀⠀⠀⠀⠔⢚⣡⣴⡿⠃⠀",
    "⠀⠀⠀⠑⢌⡻⣿⣿⣿⣿⣶⣶⣶⣶⣶⣿⣿⡿⠋⠀⠀⠀",
    "⠀⠀⠀⠀⠀⠈⠙⠻⠿⢿⣿⣿⡿⠿⠟⠛⠁⠀⠀⠀⠀⠀",
];
const LOGO_WIDTH: usize = 22;
const HERO_MAX_WIDTH: usize = 78;
/// Below this the logo is dropped so the text keeps its room.
const HERO_LOGO_MIN_WIDTH: usize = 62;
const HERO_MENU: [(&str, &str); 4] = [
    ("モデルを選ぶ", "Ctrl+O"),
    ("プロジェクトを選ぶ", "Ctrl+P"),
    ("リモート操作", "Ctrl+R"),
    ("終了", "Ctrl+C"),
];

pub(super) struct Theme {
    pub bg: Color,
    pub bg_raised: Color,
    pub bg_selected: Color,
    pub text: Color,
    pub text_soft: Color,
    pub muted: Color,
    pub dim: Color,
    pub border: Color,
    pub border_active: Color,
    pub brand: Color,
    pub model: Color,
    pub heading: Color,
    pub running: Color,
    pub command: Color,
    pub preview: Color,
    pub success: Color,
    pub error: Color,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ColorLevel {
    True,
    Indexed,
    Basic,
}

impl Theme {
    pub(super) fn current() -> &'static Theme {
        static THEME: OnceLock<Theme> = OnceLock::new();
        THEME.get_or_init(|| {
            let level = match supports_color::on_cached(supports_color::Stream::Stdout) {
                Some(level) if level.has_16m => ColorLevel::True,
                Some(level) if level.has_256 => ColorLevel::Indexed,
                _ => ColorLevel::Basic,
            };
            Theme::for_level(level)
        })
    }

    #[allow(clippy::disallowed_methods)]
    fn for_level(level: ColorLevel) -> Self {
        let color = |r, g, b, basic| match level {
            ColorLevel::True => rgb(r, g, b),
            ColorLevel::Indexed => Color::Indexed(nearest_indexed(r, g, b)),
            ColorLevel::Basic => basic,
        };
        Self {
            bg: color(20, 20, 20, Color::Reset),
            bg_raised: color(36, 36, 36, Color::Reset),
            bg_selected: color(54, 54, 54, Color::DarkGray),
            text: color(225, 225, 225, Color::Reset),
            text_soft: color(200, 200, 200, Color::Reset),
            muted: color(120, 120, 120, Color::DarkGray),
            dim: color(96, 96, 96, Color::DarkGray),
            border: color(50, 50, 55, Color::DarkGray),
            border_active: color(80, 80, 88, Color::Gray),
            brand: color(220, 20, 40, Color::Red),
            model: color(26, 188, 156, Color::Cyan),
            heading: color(122, 162, 247, Color::Blue),
            running: color(187, 154, 247, Color::Magenta),
            command: color(224, 175, 104, Color::Yellow),
            preview: color(255, 219, 141, Color::Yellow),
            success: color(158, 206, 106, Color::Green),
            error: color(247, 118, 142, Color::Red),
        }
    }

    pub(super) fn canvas(&self) -> Style {
        Style::default().fg(self.text_soft).bg(self.bg)
    }

    /// A rounded box on the canvas.
    pub(super) fn panel(&self, border: Color) -> Block<'static> {
        Block::bordered()
            .border_type(BorderType::Rounded)
            .border_style(Style::default().fg(border))
            .style(self.canvas())
    }
}

#[allow(clippy::disallowed_methods)]
fn rgb(r: u8, g: u8, b: u8) -> Color {
    Color::Rgb(r, g, b)
}

/// The closest entry of the xterm color cube or gray ramp.
fn nearest_indexed(r: u8, g: u8, b: u8) -> u8 {
    const STEPS: [u8; 6] = [0, 95, 135, 175, 215, 255];
    let distance = |a: (u8, u8, u8)| {
        let square = |x: u8, y: u8| u32::from(x.abs_diff(y)).pow(2);
        square(a.0, r) + square(a.1, g) + square(a.2, b)
    };
    (16..=255u8)
        .min_by_key(|&index| {
            if index >= 232 {
                let gray = 8 + 10 * (index - 232);
                distance((gray, gray, gray))
            } else {
                let cube = usize::from(index - 16);
                distance((STEPS[cube / 36], STEPS[cube / 6 % 6], STEPS[cube % 6]))
            }
        })
        .unwrap_or(16)
}

pub(super) fn text_width(text: &str) -> usize {
    Line::from(text).width()
}

/// Splits `text` into rows of at most `width` columns. Always returns at least one row.
pub(super) fn wrap_columns(text: &str, width: usize) -> Vec<String> {
    let mut rows = vec![String::new()];
    let mut used = 0;
    let mut utf8 = [0; 4];
    for ch in text.chars() {
        let columns = text_width(ch.encode_utf8(&mut utf8));
        if used > 0 && used + columns > width {
            rows.push(String::new());
            used = 0;
        }
        if let Some(row) = rows.last_mut() {
            row.push(ch);
        }
        used += columns;
    }
    rows
}

/// Shortens `text` from the left, keeping its end (the folder name of a path).
pub(super) fn keep_end(text: &str, width: usize) -> String {
    if text_width(text) <= width {
        return text.to_string();
    }
    let mut rest = text;
    while !rest.is_empty() && text_width(rest) + 1 > width {
        let mut chars = rest.chars();
        chars.next();
        rest = chars.as_str();
    }
    format!("…{rest}")
}

/// The start card: logo, version, folder and the main keys.
pub(super) fn hero_lines(theme: &Theme, width: usize, folder: &str) -> Vec<Line<'static>> {
    let box_width = width.min(HERO_MAX_WIDTH);
    let show_logo = box_width >= HERO_LOGO_MIN_WIDTH && !legacy_console();
    let logo_columns = if show_logo { LOGO_WIDTH + 3 } else { 0 };
    // Border and two columns of padding on each side.
    let content = box_width.saturating_sub(6 + logo_columns);
    if content < 26 {
        return vec![title_line(theme), Line::default()];
    }

    let mut rows = vec![
        title_line(theme),
        Line::styled(keep_end(folder, content), Style::default().fg(theme.muted)),
        Line::default(),
    ];
    rows.extend(HERO_MENU.iter().map(|(label, key)| {
        let gap = content.saturating_sub(text_width(label) + key.len());
        Line::from(vec![
            Span::styled(*label, Style::default().fg(theme.text_soft)),
            Span::raw(" ".repeat(gap)),
            Span::styled(*key, Style::default().fg(theme.dim)),
        ])
    }));

    if show_logo {
        // Center the text beside the taller logo.
        let missing = LOGO.len().saturating_sub(rows.len());
        rows.splice(0..0, vec![Line::default(); missing / 2]);
        rows.resize(rows.len().max(LOGO.len()), Line::default());
    }

    let border = Style::default().fg(theme.border);
    let margin = " ".repeat((width - box_width) / 2);
    let edge = |left: &str, right: &str| {
        Line::styled(
            format!("{margin}{left}{}{right}", "─".repeat(box_width - 2)),
            border,
        )
    };
    let blank = Line::from(vec![
        Span::styled(format!("{margin}│"), border),
        Span::raw(" ".repeat(box_width - 2)),
        Span::styled("│", border),
    ]);
    let mut lines = vec![edge("╭", "╮"), blank.clone()];
    for (index, row) in rows.into_iter().enumerate() {
        let pad = content.saturating_sub(row.width());
        let mut spans = vec![Span::styled(format!("{margin}│  "), border)];
        if show_logo {
            let art = LOGO.get(index).copied().unwrap_or_default();
            spans.push(Span::styled(
                format!("{art:LOGO_WIDTH$}"),
                Style::default().fg(theme.brand),
            ));
            spans.push(Span::raw("   "));
        }
        spans.extend(row.spans.into_iter().map(|span| {
            let style = row.style.patch(span.style);
            span.style(style)
        }));
        spans.push(Span::raw(" ".repeat(pad)));
        spans.push(Span::styled("  │", border));
        lines.push(Line::from(spans));
    }
    lines.extend([blank, edge("╰", "╯")]);
    lines
}

fn title_line(theme: &Theme) -> Line<'static> {
    let version = env!("CARGO_PKG_VERSION");
    let mut spans = vec![Span::styled(
        "Orchestra CLI",
        Style::default().fg(theme.text).add_modifier(Modifier::BOLD),
    )];
    // Local builds carry the workspace's placeholder version.
    if version != "0.0.0" {
        spans.push(Span::styled(
            format!("  v{version}"),
            Style::default().fg(theme.muted),
        ));
    }
    Line::from(spans)
}

/// The old Windows console has no braille glyphs; Windows Terminal sets `WT_SESSION`.
fn legacy_console() -> bool {
    cfg!(windows)
        && std::env::var_os("WT_SESSION").is_none()
        && std::env::var_os("TERM_PROGRAM").is_none()
}

/// Styles the agents' Markdown line by line; `in_code` carries the fence state.
pub(super) fn answer_line(theme: &Theme, text: &str, in_code: &mut bool) -> Line<'static> {
    let trimmed = text.trim_start();
    if trimmed.starts_with("```") {
        *in_code = !*in_code;
        return Line::styled(text.to_string(), Style::default().fg(theme.dim));
    }
    let style = if *in_code {
        Style::default().fg(theme.muted)
    } else if trimmed.starts_with('#') && trimmed.trim_start_matches('#').starts_with(' ') {
        Style::default()
            .fg(theme.heading)
            .add_modifier(Modifier::BOLD)
    } else {
        Style::default().fg(theme.text_soft)
    };
    Line::styled(text.to_string(), style)
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;

    #[test]
    fn wraps_wide_characters_by_column() {
        assert_eq!(wrap_columns("", 4), vec![""]);
        assert_eq!(wrap_columns("日本語ab", 5), vec!["日本", "語ab"]);
        assert_eq!(wrap_columns("日", 1), vec!["日"]);
    }

    #[test]
    fn hero_rows_share_one_width_at_every_size() {
        let theme = Theme::for_level(ColorLevel::True);
        for width in 0..120 {
            let lines = hero_lines(
                &theme,
                width,
                "/home/ユーザー/とても/長い/フォルダ/プロジェクト",
            );
            if lines.len() > 2 {
                let expected = lines[0].width();
                assert!(expected <= width);
                assert!(lines.iter().all(|line| line.width() == expected), "{width}");
            }
        }
    }

    #[test]
    fn reduces_colors_to_the_xterm_palette() {
        assert_eq!(nearest_indexed(20, 20, 20), 233);
        assert_eq!(nearest_indexed(255, 255, 255), 231);
        assert_eq!(Theme::for_level(ColorLevel::Basic).bg, Color::Reset);
    }

    #[test]
    fn code_fences_do_not_style_comments_as_headings() {
        let theme = Theme::for_level(ColorLevel::True);
        let mut in_code = false;
        let colors: Vec<_> = ["# Title", "```sh", "# comment", "```", "#tag"]
            .iter()
            .map(|text| answer_line(&theme, text, &mut in_code).style.fg)
            .collect();
        assert_eq!(
            colors,
            [
                theme.heading,
                theme.dim,
                theme.muted,
                theme.dim,
                theme.text_soft
            ]
            .map(Some)
        );
    }
}
