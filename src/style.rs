//! Settings-specific layout and presentation, derived from the current Toolkit
//! theme. Pages share these surfaces without introducing another widget system.
use gpui::{App, Div, FontWeight, div, prelude::*, px};
use lawn_toolkit::ui::base_theme::tokens;

pub(crate) struct Layout {
    pub sidebar: f32,
    pub padding: f32,
    pub column: f32,
}

impl Layout {
    pub fn new(width: f32, font_size: f32) -> Self {
        let compact = width < 760.;
        let sidebar = if compact { 184. } else { 224. };
        let padding = if compact { 16. } else { 28. };
        let max_column = 720. * (font_size / 12.).max(1.);
        Self {
            sidebar,
            padding,
            column: (width - sidebar - 2. * padding - 1.).clamp(0., max_column),
        }
    }
}

pub(crate) fn panel(cx: &App) -> Div {
    let t = tokens(cx);
    div()
        .w_full()
        .flex()
        .flex_col()
        .rounded(t.radius.lg)
        .border_1()
        .border_color(t.colors.border)
        .bg(t.colors.surface)
}

pub(crate) fn label(cx: &App, title: String, detail: String) -> Div {
    let t = tokens(cx);
    div()
        .flex()
        .flex_col()
        .min_w(px(0.))
        .gap(t.spacing.xs)
        .child(div().font_weight(FontWeight::MEDIUM).child(title))
        .when(!detail.is_empty(), |el| {
            el.child(div().text_color(t.colors.muted_foreground).child(detail))
        })
}

pub(crate) fn section_title(cx: &App, title: impl Into<String>) -> Div {
    div()
        .text_size(tokens(cx).typography.lg.size)
        .font_weight(FontWeight::SEMIBOLD)
        .child(title.into())
}

pub(crate) fn notice(cx: &App, message: impl Into<String>) -> Div {
    let t = tokens(cx);
    div()
        .w_full()
        .flex()
        .items_start()
        .gap(t.spacing.md)
        .p(t.spacing.lg)
        .rounded(t.radius.md)
        .bg(t.colors.secondary)
        .child(
            div()
                .mt(t.spacing.xs)
                .size(t.spacing.sm)
                .flex_none()
                .rounded(t.radius.full)
                .bg(t.colors.primary),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .text_color(t.colors.secondary_foreground)
                .child(message.into()),
        )
}

pub(crate) fn group_title(group: u8) -> &'static str {
    match group {
        1 => "Connections & devices",
        2 => "System & desktop",
        3 => "Sound & notifications",
        4 => "Privacy & power",
        5 => "Input devices",
        _ => "Settings",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn column_fits_compact_and_wide_windows() {
        for width in [640., 720., 760., 880., 1280., 1920.] {
            let l = Layout::new(width, 12.);
            assert!(l.column >= 420.);
            assert!(l.sidebar + 2. * l.padding + l.column + 1. <= width);
            assert!(l.column <= 720.);
        }
    }
}
