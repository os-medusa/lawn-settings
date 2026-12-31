//! Settings-specific layout and presentation, derived from the current Toolkit
//! theme. Pages share these surfaces without introducing another widget system.
use gpui::{Div, FontWeight, Rgba, div, prelude::*, px};
use lawn_toolkit::ui::theme::Theme;

pub(crate) struct Layout {
    pub sidebar: f32,
    pub padding: f32,
    pub column: f32,
}

impl Layout {
    pub fn new(width: f32, theme: &Theme) -> Self {
        let compact = width < 760.;
        let sidebar = if compact { 184. } else { 224. };
        let padding = if compact { 16. } else { 28. };
        let max_column = 720. * (theme.font_size() as f32 / 12.).max(1.);
        Self {
            sidebar,
            padding,
            column: (width - sidebar - 2. * padding - 1.).clamp(0., max_column),
        }
    }
}

pub(crate) fn secondary(t: &Theme) -> Rgba {
    t.text.with_alpha(0.72).into()
}

pub(crate) fn separator(t: &Theme) -> Rgba {
    t.text.with_alpha(0.10).into()
}

pub(crate) fn panel(t: &Theme) -> Div {
    div()
        .w_full()
        .flex()
        .flex_col()
        .rounded(px(t.big_radius as f32))
        .border_1()
        .border_color(separator(t))
        .bg(Rgba::from(t.second_background))
}

pub(crate) fn label(t: &Theme, title: String, detail: String) -> Div {
    div()
        .flex()
        .flex_col()
        .min_w(px(0.))
        .gap(px(4.))
        .child(div().font_weight(FontWeight::MEDIUM).child(title))
        .when(!detail.is_empty(), |el| {
            el.child(div().text_color(secondary(t)).child(detail))
        })
}

pub(crate) fn section_title(t: &Theme, title: impl Into<String>) -> Div {
    div()
        .text_size(px((t.font_size() as f32 * 1.17).round()))
        .font_weight(FontWeight::SEMIBOLD)
        .child(title.into())
}

pub(crate) fn notice(t: &Theme, message: impl Into<String>) -> Div {
    div()
        .w_full()
        .flex()
        .items_start()
        .gap(px(10.))
        .p(px(12.))
        .rounded(px(t.medium_radius as f32))
        .bg(Rgba::from(t.highlight.with_alpha(0.08)))
        .child(
            div()
                .mt(px(3.))
                .size(px(6.))
                .flex_none()
                .rounded_full()
                .bg(Rgba::from(t.highlight)),
        )
        .child(
            div()
                .flex_1()
                .min_w(px(0.))
                .text_color(secondary(t))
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
            let l = Layout::new(width, &Theme::light());
            assert!(l.column >= 420.);
            assert!(l.sidebar + 2. * l.padding + l.column + 1. <= width);
            assert!(l.column <= 720.);
        }
    }
}
