use crate::{
    navigation::{History, Page, visible},
    pages, style,
};
use gpui::{
    AnyView, AppContext, Context, Entity, Render, Rgba, SharedString, Window, div, prelude::*, px,
};
use lawn_toolkit::ui::{
    controls::{Button, button_with_state},
    icon::ThemeIcon,
    input::{FieldFrame, InputEvent, InputMode, InputState},
    scroll_view::ScrollView,
    theme::Theme,
};

/// Only the current page's view is retained. A navigation change drops its
/// entity before creating the next. Page workers must not keep a strong view
/// handle: use weak UI ownership and close their command channel on drop.
/// Cancellation cannot undo an already sent service request; a later view
/// must observe actual service state rather than assume that request failed.
pub(crate) struct SettingsWindow {
    history: History,
    search: Entity<FieldFrame<InputMode>>,
    query: String,
    sidebar_scroll: ScrollView,
    content_scroll: ScrollView,
    active: Option<AnyView>,
}
impl SettingsWindow {
    pub(crate) fn new(page: Page, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let active = pages::view(page, window, cx);
        Self::with_view(page, window, cx, active)
    }

    pub(crate) fn with_view(
        page: Page,
        window: &mut Window,
        cx: &mut Context<Self>,
        active: Option<AnyView>,
    ) -> Self {
        let editor = cx.new(|cx| InputState::new(window, cx).placeholder("Search settings"));
        let search = cx.new(|cx| FieldFrame::search(&editor, "Search settings", cx));
        cx.subscribe(&editor, |this, field, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) {
                this.query = field.read(cx).value().to_string();
                this.sidebar_scroll = ScrollView::new();
                cx.notify();
            }
        })
        .detach();

        cx.observe_window_appearance(window, |_, window, cx| {
            crate::appearance::sync(window.appearance(), cx);
        })
        .detach();

        Self {
            history: History::new(page),
            search,
            query: String::new(),
            sidebar_scroll: ScrollView::new(),
            content_scroll: ScrollView::new(),
            active,
        }
    }

    fn navigate(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        if self.history.navigate(page) {
            self.open(page, window, cx);
        }
    }

    fn open(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        self.active = None;
        self.active = pages::view(page, window, cx);
        self.content_scroll = ScrollView::new();
        cx.notify();
    }

    fn group_label(title: &'static str, theme: &Theme, spaced: bool) -> impl IntoElement {
        div()
            .px(px(12.))
            .pt(px(if spaced { 14. } else { 2. }))
            .pb(px(4.))
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .text_size(px((theme.font_size() as f32 * 0.92).max(10.)))
            .text_color(style::secondary(theme))
            .child(title)
    }

    fn route_row(
        page: Page,
        selected: bool,
        sidebar: bool,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let item = page.info();
        let text = Rgba::from(theme.text);
        let selected_color = Rgba::from(theme.highlight.with_alpha(0.14));
        let accent = Rgba::from(theme.highlight);
        let hover = if selected {
            Rgba::from(theme.highlight.with_alpha(0.20))
        } else {
            Rgba::from(theme.alternate_background)
        };
        let focus = accent;
        let id = SharedString::from(format!(
            "{}-{}",
            if sidebar { "sidebar" } else { "route" },
            item.id
        ));
        let aria = if selected {
            format!("{}, current page", item.title)
        } else {
            item.title.to_owned()
        };
        let icon = ThemeIcon::new(item.icon, if sidebar { 20. } else { 24. }).element(window, cx);
        Button::new(id)
            .accessibility_label(aria)
            .focus_visible(move |style| style.border_color(focus))
            .border(px(1.))
            .border_color(gpui::transparent_black())
            .w_full()
            .min_h(px((theme.font_size() as f32
                + 2. * theme.medium_spacing as f32)
                .max(if sidebar { 36. } else { 48. })))
            .flex()
            .items_center()
            .justify_start()
            .gap(px(theme.medium_spacing as f32))
            .px(px(8.))
            .rounded(px(theme.small_radius as f32))
            .cursor_pointer()
            .text_color(text)
            .when(selected, |element| element.bg(selected_color))
            .hover(move |style| style.bg(hover))
            .when(sidebar, |el| {
                el.child(
                    div()
                        .w(px(3.))
                        .h(px(18.))
                        .flex_none()
                        .rounded_full()
                        .when(selected, |el| el.bg(accent)),
                )
            })
            .child(icon)
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .when(selected, |el| el.font_weight(gpui::FontWeight::SEMIBOLD))
                    .child(item.title),
            )
            .when(!sidebar, |el| {
                el.child(
                    div()
                        .text_size(px(20.))
                        .text_color(style::secondary(theme))
                        .child("›"),
                )
            })
            .on_click(cx.listener(move |this, _, window, cx| this.navigate(page, window, cx)))
    }
}
impl Render for SettingsWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::current(cx).clone();
        let background = Rgba::from(theme.background);
        let sidebar_bg = Rgba::from(theme.second_background);
        let mute = style::secondary(&theme);
        let text = Rgba::from(theme.text);
        let sidebar_margin = theme.large_spacing as f32;
        let layout = style::Layout::new(f32::from(window.viewport_size().width), &theme);
        let page = self.history.current();
        let in_search = !self.query.trim().is_empty();

        let mut sidebar_items = div()
            .flex()
            .flex_col()
            .w_full()
            .px(px(8.))
            .pb(px(sidebar_margin));
        if in_search {
            sidebar_items = sidebar_items.child(Self::group_label("Search results", &theme, false));
        }
        let mut previous_group = None;
        let mut found = false;
        for item in visible(&self.query) {
            found = true;
            if !in_search && previous_group != Some(item.group) {
                sidebar_items = sidebar_items.child(Self::group_label(
                    style::group_title(item.group),
                    &theme,
                    previous_group.is_some(),
                ));
            }
            previous_group = Some(item.group);
            let selected =
                item.page == page || (!in_search && page.info().parent == Some(item.page));
            sidebar_items = sidebar_items.child(Self::route_row(
                item.page, selected, true, &theme, window, cx,
            ));
        }
        if !found {
            sidebar_items = sidebar_items.child(
                div()
                    .py(px(sidebar_margin))
                    .text_color(mute)
                    .child("No matching settings"),
            );
        }
        let sidebar = div()
            .w(px(layout.sidebar))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .bg(sidebar_bg)
            .border_r_1()
            .border_color(style::separator(&theme))
            .child(
                div()
                    .p(px(14.))
                    .gap(px(12.))
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_size(px((theme.font_size() as f32 * 1.6).round()))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child("Settings"),
                    )
                    .child(self.search.clone()),
            )
            .child(
                div().flex_1().min_h(px(0.)).child(
                    self.sidebar_scroll
                        .element("navigation-scroll", sidebar_items),
                ),
            );

        let controls = div()
            .flex()
            .items_center()
            .gap(px(theme.medium_spacing as f32))
            .child(
                button_with_state("history-back", "‹", !self.history.can_back(), window, cx)
                    .w(px(34.))
                    .min_h(px(32.))
                    .accessibility_label("Back")
                    .on_click(cx.listener(|this, _, window, cx| {
                        if let Some(page) = this.history.back() {
                            this.open(page, window, cx);
                        }
                    })),
            )
            .child(
                button_with_state(
                    "history-forward",
                    "›",
                    !self.history.can_forward(),
                    window,
                    cx,
                )
                .w(px(34.))
                .min_h(px(32.))
                .accessibility_label("Forward")
                .on_click(cx.listener(|this, _, window, cx| {
                    if let Some(page) = this.history.forward() {
                        this.open(page, window, cx);
                    }
                })),
            );
        let category = page
            .info()
            .parent
            .map(|p| p.info().title)
            .unwrap_or_else(|| style::group_title(page.info().group));
        let header = div()
            .w_full()
            .max_w(px(layout.column))
            .flex()
            .items_center()
            .justify_between()
            .gap(px(12.))
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .gap(px(5.))
                    .child(
                        div()
                            .text_color(mute)
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .child(category),
                    )
                    .child(
                        div()
                            .text_size(px((theme.font_size() * 2.1).round() as f32))
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(page.info().title),
                    ),
            )
            .child(controls.flex_none());

        // Subpage routes remain visible even when the current category's
        // desktop-specific controls have not been implemented.
        let mut routes = style::panel(&theme).p(px(6.));
        let mut has_routes = false;
        for child in page.children() {
            if has_routes {
                routes = routes.child(div().mx(px(10.)).h(px(1.)).bg(style::separator(&theme)));
            }
            has_routes = true;
            routes = routes.child(Self::route_row(child, false, false, &theme, window, cx));
        }
        let mut body = div()
            .w_full()
            .max_w(px(layout.column))
            .flex()
            .flex_col()
            .gap(px(16.));
        if has_routes {
            body = body.child(routes);
        }
        if let Some(active) = &self.active {
            body = body.child(active.clone());
        }

        if !has_routes && self.active.is_none() {
            body = body.child(
                style::panel(&theme)
                    .p(px(20.))
                    .child(style::section_title(&theme, "Not available yet"))
                    .child(
                        div()
                            .mt(px(6.))
                            .text_color(mute)
                            .child("This page does not have a settings service yet."),
                    ),
            );
        }

        div()
            .size_full()
            .flex()
            .bg(background)
            .text_color(text)
            .text_size(px(theme.font_size() as f32))
            .when(!theme.font_family.is_empty(), |element| {
                element.font_family(theme.font_family.clone())
            })
            .child(sidebar)
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .h_full()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .w_full()
                            .flex_none()
                            .px(px(layout.padding))
                            .pt(px(20.))
                            .pb(px(16.))
                            .flex()
                            .justify_center()
                            .border_b_1()
                            .border_color(style::separator(&theme))
                            .child(header),
                    )
                    .child(
                        div().flex_1().min_h(px(0.)).child(
                            self.content_scroll.element(
                                "settings-content",
                                div()
                                    .w_full()
                                    .flex()
                                    .flex_col()
                                    .items_center()
                                    .px(px(layout.padding))
                                    .py(px(18.))
                                    .child(body),
                            ),
                        ),
                    ),
            )
    }
}
