//! Shared welcome header for the existing sign-in and Bedrock onboarding pickers.
//! A big red "ORCHESTRA CLI" banner sits on top when the terminal is wide enough.

use crossterm::event::KeyEvent;
use crossterm::event::KeyEventKind;
use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::prelude::Widget;
use ratatui::style::Color;
use ratatui::style::Modifier;
use ratatui::style::Style;
use ratatui::style::Stylize;
use ratatui::text::Line;
use ratatui::widgets::Clear;
use ratatui::widgets::Paragraph;
use ratatui::widgets::WidgetRef;
use ratatui::widgets::Wrap;
use std::cell::Cell;
use std::cell::RefCell;

use crate::empty_state_animation::EmptyStateAnimation;
use crate::empty_state_animation::Presentation;
use crate::key_hint::KeyBindingListExt;
use crate::onboarding::keys;
use crate::onboarding::onboarding_screen::KeyboardHandler;
use crate::onboarding::onboarding_screen::StepStateProvider;
use crate::tui::FrameRequester;
use crate::tui::TuiEvent;

use super::onboarding_screen::StepState;

pub(crate) struct WelcomeWidget {
    pub is_logged_in: bool,
    animation: RefCell<EmptyStateAnimation>,
    request_frame: FrameRequester,
    animations_enabled: bool,
    presentation: Cell<Presentation>,
    focused: Cell<bool>,
    layout_area: Cell<Option<Rect>>,
}

impl KeyboardHandler for WelcomeWidget {
    /// Replay the welcome animation when the existing logo shortcut fires.
    ///
    /// The key list includes compatibility variants for terminals that report
    /// modifier bits differently.
    fn handle_key_event(&mut self, key_event: KeyEvent) {
        if !self.animations_enabled {
            return;
        }
        if key_event.kind == KeyEventKind::Press && keys::TOGGLE_ANIMATION.is_pressed(key_event) {
            self.animation.get_mut().start_fresh();
            self.request_frame.schedule_frame();
        }
    }
}

impl WelcomeWidget {
    pub(crate) fn new(
        is_logged_in: bool,
        request_frame: FrameRequester,
        animations_enabled: bool,
    ) -> Self {
        let mut animation = EmptyStateAnimation::default();
        animation.start_fresh();
        Self {
            is_logged_in,
            animation: RefCell::new(animation),
            request_frame,
            animations_enabled,
            presentation: Cell::new(Presentation::Animated),
            focused: Cell::new(/*value*/ true),
            layout_area: Cell::new(None),
        }
    }

    pub(crate) fn update_layout_area(&self, area: Rect) {
        self.layout_area.set(Some(area));
    }

    pub(crate) fn set_presentation(&self, presentation: Presentation) {
        if presentation == Presentation::Hidden {
            self.animation.borrow_mut().pause_clock();
        }
        self.presentation.set(presentation);
    }

    pub(super) fn handle_draw_event(&self, event: &TuiEvent, focused: bool) {
        if matches!(event, TuiEvent::Resize(_) | TuiEvent::Resume) {
            self.animation.borrow_mut().invalidate_window_size();
        }
        if matches!(event, TuiEvent::Resume) {
            self.set_presentation(Presentation::Hidden);
        }
        self.focused.set(focused);
    }
}

impl WidgetRef for &WelcomeWidget {
    fn render_ref(&self, area: Rect, buf: &mut Buffer) {
        Clear.render(area, buf);
        let layout_area = self.layout_area.get().unwrap_or(area);
        let show_banner = layout_area.width >= BANNER_MIN_WIDTH;

        let banner_rows = if show_banner {
            render_banner(area, buf);
            BANNER_HEIGHT + 1
        } else {
            0
        };
        let mut lines: Vec<Line> = vec![Line::default(); usize::from(banner_rows)];
        if !show_banner {
            lines.push(Line::from(vec!["  ".into(), "ORCHESTRA CLI".red().bold()]));
            lines.push(Line::default());
        }
        lines.push(Line::from(vec![
            "  ".into(),
            "Welcome to ".into(),
            "Orchestra CLI".red().bold(),
            ", He-ro's command-line coding agent".into(),
        ]));

        Paragraph::new(lines)
            .wrap(Wrap { trim: false })
            .render(area, buf);
    }
}

/// Pixel rows for the big "ORCHESTRA CLI" banner, one string per row.
/// `#` is a lit pixel; everything else is empty.
const BANNER_GLYPHS: &[[&str; 5]] = &[
    ["#   ", " #  ", "  # ", " #  ", "#   "],
    ["  ", "  ", "  ", "  ", "  "],
    [" ### ", "#   #", "#   #", "#   #", " ### "],
    ["#### ", "#   #", "#### ", "#  # ", "#   #"],
    [" ####", "#    ", "#    ", "#    ", " ####"],
    ["#   #", "#   #", "#####", "#   #", "#   #"],
    ["#####", "#    ", "#### ", "#    ", "#####"],
    [" ####", "#    ", " ### ", "    #", "#### "],
    ["#####", "  #  ", "  #  ", "  #  ", "  #  "],
    ["#### ", "#   #", "#### ", "#  # ", "#   #"],
    [" ### ", "#   #", "#####", "#   #", "#   #"],
    ["  ", "  ", "  ", "  ", "  "],
    [" ####", "#    ", "#    ", "#    ", " ####"],
    ["#    ", "#    ", "#    ", "#    ", "#####"],
    ["###", " # ", " # ", " # ", "###"],
];
const BANNER_LEFT: u16 = 2;
const BANNER_GLYPH_ROWS: u16 = 5;
/// Glyph rows plus one row of drop shadow.
const BANNER_HEIGHT: u16 = BANNER_GLYPH_ROWS + 1;
const BANNER_MIN_WIDTH: u16 = 84;

/// Collect the lit pixels of the banner as (column, row) offsets.
fn banner_pixels() -> Vec<(u16, u16)> {
    let mut pixels = Vec::new();
    let mut x = 0u16;
    for glyph in BANNER_GLYPHS {
        let mut width = 0u16;
        for (y, row) in glyph.iter().enumerate() {
            width = width.max(row.chars().count() as u16);
            for (dx, ch) in row.chars().enumerate() {
                if ch == '#' {
                    pixels.push((x + dx as u16, y as u16));
                }
            }
        }
        x += width + 1;
    }
    pixels
}

/// Draw the red block-letter banner with a dark red drop shadow.
fn render_banner(area: Rect, buf: &mut Buffer) {
    let pixels = banner_pixels();
    let mut put = |dx: u16, dy: u16, style: Style| {
        let x = area.x + BANNER_LEFT + dx;
        let y = area.y + dy;
        if x < area.right() && y < area.bottom() {
            buf[(x, y)].set_symbol("\u{2588}").set_style(style);
        }
    };
    // 256-colour dark red (#5f0000) keeps the shadow subtle behind the red letters.
    let shadow = Style::default().fg(Color::Indexed(52));
    for &(dx, dy) in &pixels {
        put(dx + 1, dy + 1, shadow);
    }
    let lit = Style::default().fg(Color::Red).add_modifier(Modifier::BOLD);
    for &(dx, dy) in &pixels {
        put(dx, dy, lit);
    }
}

impl StepStateProvider for WelcomeWidget {
    fn get_step_state(&self) -> StepState {
        match self.is_logged_in {
            true => StepState::Hidden,
            false => StepState::Complete,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pretty_assertions::assert_eq;
    use ratatui::buffer::Buffer;
    use ratatui::layout::Rect;

    fn row_containing(buf: &Buffer, needle: &str) -> Option<u16> {
        (0..buf.area.height).find(|&y| {
            let mut row = String::new();
            for x in 0..buf.area.width {
                row.push_str(buf[(x, y)].symbol());
            }
            row.contains(needle)
        })
    }

    #[test]
    fn welcome_renders_banner_when_wide() {
        let widget = WelcomeWidget::new(
            /*is_logged_in*/ false,
            FrameRequester::test_dummy(),
            /*animations_enabled*/ true,
        );
        let area = Rect::new(0, 0, BANNER_MIN_WIDTH, 20);
        let mut buf = Buffer::empty(area);
        (&widget).render_ref(area, &mut buf);

        assert_eq!(row_containing(&buf, "Welcome"), Some(BANNER_HEIGHT + 1));
        assert!(
            banner_pixels()
                .iter()
                .all(|&(x, _)| x + BANNER_LEFT + 1 < BANNER_MIN_WIDTH)
        );
    }

    #[test]
    fn welcome_uses_text_title_when_narrow() {
        let widget = WelcomeWidget::new(
            /*is_logged_in*/ false,
            FrameRequester::test_dummy(),
            /*animations_enabled*/ true,
        );
        let area = Rect::new(0, 0, BANNER_MIN_WIDTH - 1, 20);
        let mut buf = Buffer::empty(area);
        (&widget).render_ref(area, &mut buf);

        assert_eq!(row_containing(&buf, "ORCHESTRA CLI"), Some(0));
        assert_eq!(row_containing(&buf, "Welcome"), Some(2));
    }

    #[test]
    fn welcome_logo_layout() {
        let (width, height) = (160, 48);
        let widget = WelcomeWidget::new(
            /*is_logged_in*/ false,
            FrameRequester::test_dummy(),
            /*animations_enabled*/ true,
        );
        // The first focused draw shows the intact logo at exactly zero elapsed time.
        let area = Rect::new(/*x*/ 0, /*y*/ 0, width, height);
        let mut buf = Buffer::empty(area);
        (&widget).render_ref(area, &mut buf);
        let visible = (0..height)
            .map(|y| {
                (0..width)
                    .map(|x| buf[(x, y)].symbol())
                    .collect::<String>()
                    .trim_end()
                    .to_owned()
            })
            .collect::<Vec<_>>()
            .join("\n");
        insta::assert_snapshot!(format!("welcome_logo_{width}x{height}"), visible.trim_end());
    }
}
