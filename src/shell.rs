// SPDX-License-Identifier: BSD-3-Clause
use crate::{
    navigation::{History, Page, visible},
    pages,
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

const SIDEBAR_WIDTH: f32 = 216.;
const SIDEBAR_MIN_WIDTH: f32 = 180.;
const SIDEBAR_ROW_HEIGHT: f32 = 34.;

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
            active: pages::view(page, window, cx),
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

    fn route_row(
        page: Page,
        selected: bool,
        sidebar: bool,
        theme: &Theme,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let item = page.info();
        let text = Rgba::from(if selected {
            theme.highlighted_text
        } else {
            theme.text
        });
        let selected_color = Rgba::from(theme.highlight);
        let hover = Rgba::from(if selected {
            theme.highlight
        } else {
            theme.alternate_background
        });
        let focus = Rgba::from(if selected {
            theme.highlighted_text
        } else {
            theme.highlight
        });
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
        let icon = ThemeIcon::new(item.icon, 24.).element(window, cx);
        Button::new(id)
            .accessibility_label(aria)
            .focus_visible(move |style| style.border_color(focus))
            .border(px(1.))
            .border_color(gpui::transparent_black())
            .w_full()
            .min_h(px((theme.font_size() as f32
                + 2. * theme.medium_spacing as f32)
                .max(if sidebar { SIDEBAR_ROW_HEIGHT } else { 40. })))
            .flex()
            .items_center()
            .justify_start()
            .gap(px(theme.medium_spacing as f32))
            .px(px(theme.medium_spacing as f32))
            .rounded(px(theme.small_radius as f32))
            .cursor_pointer()
            .text_color(text)
            .when(selected, |element| element.bg(selected_color))
            .hover(move |style| style.bg(hover))
            .child(icon)
            .child(div().flex_1().min_w(px(0.)).child(item.title))
            .on_click(cx.listener(move |this, _, window, cx| this.navigate(page, window, cx)))
    }
}
impl Render for SettingsWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::current(cx).clone();
        let background = Rgba::from(theme.background);
        let sidebar_bg = Rgba::from(theme.second_background);
        let card = Rgba::from(theme.second_background);
        let mute = Rgba::from(theme.disabled_text);
        let text = Rgba::from(theme.text);
        let sidebar_margin = theme.large_spacing as f32;
        let content_margin = sidebar_margin * 2.;
        let page = self.history.current();
        let in_search = !self.query.trim().is_empty();

        let mut sidebar_items = div()
            .flex()
            .flex_col()
            .w_full()
            .px(px(sidebar_margin))
            .pb(px(sidebar_margin));
        let mut previous_group = None;
        let mut found = false;
        for item in visible(&self.query) {
            found = true;
            if !in_search && previous_group.is_some_and(|g| g != item.group) {
                sidebar_items = sidebar_items.child(div().h(px(2. * theme.medium_spacing as f32)));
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
        let sidebar_width = if f32::from(window.viewport_size().width) < 720. {
            SIDEBAR_MIN_WIDTH
        } else {
            SIDEBAR_WIDTH
        };
        let sidebar = div()
            .w(px(sidebar_width))
            .min_w(px(SIDEBAR_MIN_WIDTH))
            .flex_none()
            .h_full()
            .flex()
            .flex_col()
            .bg(sidebar_bg)
            .child(div().p(px(sidebar_margin)).child(self.search.clone()))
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
                .accessibility_label("Forward")
                .on_click(cx.listener(|this, _, window, cx| {
                    if let Some(page) = this.history.forward() {
                        this.open(page, window, cx);
                    }
                })),
            );
        let header = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(theme.medium_spacing as f32))
            .child(controls)
            .child(
                div()
                    .text_size(px((theme.font_size() * 1.9).round() as f32))
                    .font_weight(gpui::FontWeight::SEMIBOLD)
                    .child(page.info().title),
            );

        // Subpage routes remain visible even when the current category's
        // desktop-specific controls have not been implemented.
        let mut routes = div()
            .w_full()
            .flex()
            .flex_col()
            .rounded(px(theme.big_radius as f32))
            .bg(card)
            .p(px(theme.medium_spacing as f32));
        let mut has_routes = false;
        for child in page.children() {
            has_routes = true;
            routes = routes.child(Self::route_row(child, false, false, &theme, window, cx));
        }
        let mut body = div()
            .w_full()
            .flex()
            .flex_col()
            .px(px(content_margin))
            .pt(px(sidebar_margin))
            .pb(px(content_margin))
            .gap(px(content_margin))
            .child(header);
        if has_routes {
            body = body.child(routes);
        }
        if let Some(active) = &self.active {
            body = body.child(active.clone());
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
                    .child(self.content_scroll.element("settings-content", body)),
            )
    }
}
