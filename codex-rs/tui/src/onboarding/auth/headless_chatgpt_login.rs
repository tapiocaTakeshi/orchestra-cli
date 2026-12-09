use ratatui::buffer::Buffer;
use ratatui::layout::Rect;
use ratatui::prelude::Widget;
use ratatui::style::Stylize;
use ratatui::text::Line;
use ratatui::widgets::Paragraph;
use ratatui::widgets::Wrap;

use crate::motion::MotionMode;
use crate::motion::shimmer_text;

use super::AuthModeWidget;
use super::ContinueWithDeviceCodeState;
use super::mark_url_hyperlink;

pub(super) fn render_device_code_login(
    widget: &AuthModeWidget,
    area: Rect,
    buf: &mut Buffer,
    state: &ContinueWithDeviceCodeState,
) {
    let banner = if state.is_showing_copyable_auth() {
        "Finish signing in via your browser"
    } else {
        "Preparing device code login"
    };

    let mut spans = vec!["  ".into()];
    if widget.animations_enabled && !widget.animations_suppressed.get() {
        widget
            .request_frame
            .schedule_frame_in(std::time::Duration::from_millis(100));
        spans.extend(shimmer_text(banner, MotionMode::Animated));
    } else {
        spans.push(banner.into());
    }

    render_device_code_prompt(
        area,
        buf,
        spans.into(),
        state
            .verification_url
            .as_deref()
            .zip(state.user_code.as_deref()),
        [
            "  1. Open this link in your browser and sign in",
            "  2. Enter this one-time code after you are signed in (expires in 15 minutes)",
        ],
        widget.cancel_binding(),
    );
}

pub(crate) fn render_device_code_prompt<'a>(
    area: Rect,
    buf: &mut Buffer,
    heading: Line<'a>,
    prompt: Option<(&'a str, &'a str)>,
    [open_link, enter_code]: [&str; 2],
    cancel: crate::key_hint::KeyBinding,
) {
    let mut lines = vec![heading, "".into()];
    let verification_url = if let Some((verification_url, user_code)) = prompt {
        lines.push(open_link.into());
        lines.push("".into());
        lines.push(Line::from(vec![
            "  ".into(),
            verification_url.cyan().underlined(),
        ]));
        lines.push("".into());
        lines.push(enter_code.into());
        lines.push("".into());
        lines.push(Line::from(vec!["  ".into(), user_code.cyan().bold()]));
        lines.push("".into());
        lines.push(
            "  Continue only if you started this login in Codex. If a website or another person gave you this code, cancel."
                .dim()
                .into(),
        );
        lines.push("".into());
        Some(verification_url)
    } else {
        lines.push("  Requesting a one-time code...".dim().into());
        lines.push("".into());
        None
    };

    lines.push(Line::from(vec![
        "  Press ".dim(),
        cancel.into(),
        " to cancel".dim(),
    ]));
    Paragraph::new(lines)
        .wrap(Wrap { trim: false })
        .render(area, buf);

    if let Some(url) = verification_url {
        mark_url_hyperlink(buf, area, url);
    }
}
