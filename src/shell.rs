use crate::{
    navigation::{History, Page, visible},
    pages, style,
};
use gpui::{
    AnyView, App, AppContext, Context, Entity, EntityId, FocusHandle, Render, SharedString,
    Subscription, Window, div, prelude::*, px,
};
use lawn_toolkit::ui::{
    base_theme::{color, tokens},
    color_id::ColorId,
    controls::{Button, button_with_state},
    icon::ThemeIcon,
    input::{FieldFrame, InputEvent, InputMode, InputState},
    scroll_view::ScrollView,
};

use std::rc::Rc;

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
    content_scroll: Rc<ScrollView>,
    active: Option<AnyView>,
    _display_watch: Option<Subscription>,
    display_heading: FocusHandle,
    display_modal: Option<DisplayModal>,
}

// One retained focus scope per actual owned preview lifetime. Keeping it
// through countdown repaint and worker request completion avoids reopening
// or transferring a previous transaction's keyboard focus to a new one.
struct DisplayModal {
    source: EntityId,
    period: pages::DisplayConfirmation,
    host: FocusHandle,
    revert: FocusHandle,
    keep: FocusHandle,
}
impl DisplayModal {
    fn new(source: EntityId, period: pages::DisplayConfirmation, cx: &mut App) -> Self {
        Self {
            source,
            period,
            host: cx.focus_handle(),
            revert: cx.focus_handle(),
            keep: cx.focus_handle(),
        }
    }
    fn matches(&self, source: EntityId, period: &pages::DisplayConfirmation) -> bool {
        self.source == source && self.period.same_period(period)
    }
    fn contains_focus(&self, w: &Window) -> bool {
        self.host.is_focused(w) || self.revert.is_focused(w) || self.keep.is_focused(w)
    }
    fn safe_focus(&self, state: &pages::DisplayConfirmation, w: &mut Window, cx: &mut App) {
        if state.revert_enabled() {
            self.revert.focus(w, cx);
        } else {
            self.host.focus(w, cx);
        }
    }
    fn confine_focus(&self, state: &pages::DisplayConfirmation, w: &mut Window, cx: &mut App) {
        if !self.contains_focus(w)
            || (self.keep.is_focused(w) && !state.keep_enabled())
            || (self.revert.is_focused(w) && !state.revert_enabled())
        {
            self.safe_focus(state, w, cx);
        }
    }
    fn tab(&self, state: &pages::DisplayConfirmation, reverse: bool, w: &mut Window, cx: &mut App) {
        match (state.revert_enabled(), state.keep_enabled()) {
            (true, true) => {
                if self.revert.is_focused(w) || (reverse && !self.keep.is_focused(w)) {
                    self.keep.focus(w, cx);
                } else {
                    self.revert.focus(w, cx);
                }
            }
            (false, true) => self.keep.focus(w, cx),
            _ => self.safe_focus(state, w, cx),
        }
    }
}
impl SettingsWindow {
    pub(crate) fn new(page: Page, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let scroll = Rc::new(ScrollView::new());
        let active = pages::view(page, window, cx, &scroll);
        Self::with_view_and_scroll(page, window, cx, active, scroll)
    }

    #[cfg(all(test, feature = "visual-capture"))]
    pub(crate) fn with_view(
        page: Page,
        window: &mut Window,
        cx: &mut Context<Self>,
        active: Option<AnyView>,
    ) -> Self {
        Self::with_view_and_scroll(page, window, cx, active, Rc::new(ScrollView::new()))
    }

    fn with_view_and_scroll(
        page: Page,
        window: &mut Window,
        cx: &mut Context<Self>,
        active: Option<AnyView>,
        content_scroll: Rc<ScrollView>,
    ) -> Self {
        let editor = cx.new(|cx| InputState::new(window, cx).placeholder("Search settings"));
        let search = cx.new(|cx| FieldFrame::search(&editor, "Search settings", cx));
        cx.subscribe(&editor, |this, field, event: &InputEvent, cx| {
            if matches!(event, InputEvent::Change) && !this.display_confirmation_active(cx) {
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

        let _display_watch = Self::watch_display(page, active.as_ref(), cx);
        Self {
            history: History::new(page),
            search,
            query: String::new(),
            sidebar_scroll: ScrollView::new(),
            content_scroll,
            active,
            _display_watch,
            display_heading: cx.focus_handle(),
            display_modal: None,
        }
    }

    fn display_view(page: Page, active: Option<&AnyView>) -> Option<Entity<pages::SystemView>> {
        if page == Page::Display {
            active?.clone().downcast().ok()
        } else {
            None
        }
    }
    fn watch_display(
        page: Page,
        active: Option<&AnyView>,
        cx: &mut Context<Self>,
    ) -> Option<Subscription> {
        let source = Self::display_view(page, active)?;
        // The actual page observation (including timer-only repaint) is
        // the only owner of modal visibility; no duplicated polling/worker.
        Some(cx.observe(&source, |_, _, cx| cx.notify()))
    }
    fn display_confirmation(
        &self,
        cx: &App,
    ) -> Option<(Entity<pages::SystemView>, pages::DisplayConfirmation)> {
        let source = Self::display_view(self.history.current(), self.active.as_ref())?;
        let period = source.read(cx).display_confirmation()?;
        Some((source, period))
    }
    fn display_confirmation_active(&self, cx: &App) -> bool {
        self.display_confirmation(cx).is_some()
    }

    fn navigate(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        if !self.display_confirmation_active(cx) && self.history.navigate(page) {
            self.open(page, window, cx);
        }
    }

    fn open(&mut self, page: Page, window: &mut Window, cx: &mut Context<Self>) {
        self._display_watch = None;
        self.active = None;
        self.content_scroll = Rc::new(ScrollView::new());
        self.active = pages::view(page, window, cx, &self.content_scroll);
        self._display_watch = Self::watch_display(page, self.active.as_ref(), cx);
        cx.notify();
    }

    fn group_label(title: &'static str, cx: &gpui::App, spaced: bool) -> impl IntoElement {
        let t = tokens(cx);
        div()
            .px(t.spacing.lg)
            .pt(if spaced { t.spacing.lg } else { t.spacing.xxs })
            .pb(t.spacing.xs)
            .font_weight(gpui::FontWeight::SEMIBOLD)
            .text_size(t.typography.sm.size)
            .text_color(t.colors.muted_foreground)
            .child(title)
    }

    fn route_row(
        page: Page,
        selected: bool,
        sidebar: bool,
        blocked: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let item = page.info();
        let t = tokens(cx);
        let colors = t.colors;
        let spacing = t.spacing;
        let radius = t.radius;
        let font_size = t.typography.md.size;
        let text = if selected {
            colors.accent_foreground
        } else {
            colors.foreground
        };
        let selected_color = colors.accent;
        let accent = colors.primary;
        let hover = if selected {
            colors.accent
        } else {
            colors.muted
        };
        let focus = colors.ring;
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
            .disabled(blocked)
            .accessibility_label(aria)
            .focus_visible(move |style| style.border_color(focus))
            .border(px(1.))
            .border_color(gpui::transparent_black())
            .w_full()
            .min_h((font_size + spacing.md * 2.).max(px(if sidebar { 36. } else { 48. })))
            .flex()
            .items_center()
            .justify_start()
            .gap(spacing.md)
            .px(spacing.sm)
            .rounded(radius.sm)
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
                        .text_color(colors.muted_foreground)
                        .child("›"),
                )
            })
            .on_click(cx.listener(move |this, _, window, cx| this.navigate(page, window, cx)))
    }
}
impl Render for SettingsWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let confirmation = self.display_confirmation(cx);
        let blocked = confirmation.is_some();
        if let Some((source, period)) = confirmation.as_ref() {
            if !self
                .display_modal
                .as_ref()
                .is_some_and(|modal| modal.matches(source.entity_id(), period))
            {
                // Each actual new preview receives new focus handles. The
                // period is not a UI key or a new request capability.
                let modal = DisplayModal::new(source.entity_id(), period.clone(), cx);
                modal.safe_focus(period, window, cx);
                self.display_modal = Some(modal);
            }
            if let Some(modal) = &self.display_modal {
                modal.confine_focus(period, window, cx);
            }
        } else if let Some(modal) = self.display_modal.take() {
            if modal.contains_focus(window) && self.history.current() == Page::Display {
                // The edited control may have been retired by the actual
                // mode revision. Restore to the stable page heading, never
                // to a stale index or previous Keep button.
                self.display_heading.focus(window, cx);
            }
        }
        let t = tokens(cx);
        let colors = t.colors;
        let spacing = t.spacing;
        let typography = t.typography.clone();
        let background = colors.background;
        let sidebar_bg = colors.surface;
        let mute = colors.muted_foreground;
        let text = colors.foreground;
        let sidebar_margin = spacing.lg;
        let layout = style::Layout::new(
            f32::from(window.viewport_size().width),
            f32::from(typography.md.size),
        );
        let header_border = color(ColorId::HeaderSeparator, cx);
        let page = self.history.current();
        let in_search = !self.query.trim().is_empty();

        let mut sidebar_items = div()
            .flex()
            .flex_col()
            .w_full()
            .px(spacing.sm)
            .pb(sidebar_margin);
        if in_search {
            sidebar_items = sidebar_items.child(Self::group_label("Search results", cx, false));
        }
        let mut previous_group = None;
        let mut found = false;
        for item in visible(&self.query) {
            found = true;
            if !in_search && previous_group != Some(item.group) {
                sidebar_items = sidebar_items.child(Self::group_label(
                    style::group_title(item.group),
                    cx,
                    previous_group.is_some(),
                ));
            }
            previous_group = Some(item.group);
            let selected =
                item.page == page || (!in_search && page.info().parent == Some(item.page));
            sidebar_items = sidebar_items.child(Self::route_row(
                item.page, selected, true, blocked, window, cx,
            ));
        }
        if !found {
            sidebar_items = sidebar_items.child(
                div()
                    .py(sidebar_margin)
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
            .border_color(colors.border)
            .child(
                div()
                    .p(spacing.lg)
                    .gap(spacing.lg)
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .text_size(typography.xl.size * 1.25)
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child("Settings"),
                    )
                    // Do not mount an interactive editor while the display
                    // dialog owns the window, or let it receive old input.
                    .when(!blocked, |el| el.child(self.search.clone()))
                    .when(blocked, |el| {
                        el.child(
                            div()
                                .w_full()
                                .min_h(px(30.))
                                .px(spacing.md)
                                .flex()
                                .items_center()
                                .text_color(mute)
                                .child(if in_search {
                                    self.query.clone()
                                } else {
                                    "Search settings".into()
                                }),
                        )
                    }),
            )
            .child(
                div()
                    .flex_1()
                    .min_h(px(0.))
                    .when(blocked, |el| el.overflow_hidden())
                    .child(if blocked {
                        sidebar_items.into_any_element()
                    } else {
                        self.sidebar_scroll
                            .element("navigation-scroll", sidebar_items)
                            .into_any_element()
                    }),
            );

        let controls = div()
            .flex()
            .items_center()
            .gap(spacing.md)
            .child(
                button_with_state(
                    "history-back",
                    "‹",
                    blocked || !self.history.can_back(),
                    window,
                    cx,
                )
                .w(px(34.))
                .min_h(px(32.))
                .accessibility_label("Back")
                .on_click(cx.listener(|this, _, window, cx| {
                    if !this.display_confirmation_active(cx)
                        && let Some(page) = this.history.back()
                    {
                        this.open(page, window, cx);
                    }
                })),
            )
            .child(
                button_with_state(
                    "history-forward",
                    "›",
                    blocked || !self.history.can_forward(),
                    window,
                    cx,
                )
                .w(px(34.))
                .min_h(px(32.))
                .accessibility_label("Forward")
                .on_click(cx.listener(|this, _, window, cx| {
                    if !this.display_confirmation_active(cx)
                        && let Some(page) = this.history.forward()
                    {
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
            .gap(spacing.lg)
            .child(
                div()
                    .flex_1()
                    .min_w(px(0.))
                    .flex()
                    .flex_col()
                    .gap(spacing.sm)
                    .child(
                        div()
                            .text_color(mute)
                            .font_weight(gpui::FontWeight::MEDIUM)
                            .child(category),
                    )
                    .child(
                        div()
                            .when(page == Page::Display && !blocked, |el| {
                                el.track_focus(&self.display_heading)
                            })
                            .text_size(typography.xl.size * 1.6)
                            .font_weight(gpui::FontWeight::SEMIBOLD)
                            .child(page.info().title),
                    ),
            )
            .child(controls.flex_none());

        // Subpage routes remain visible even when the current category's
        // desktop-specific controls have not been implemented.
        let mut routes = style::panel(cx).p(spacing.sm);
        let mut has_routes = false;
        for child in page.children() {
            if has_routes {
                routes = routes.child(div().mx(spacing.md).h(px(1.)).bg(colors.border));
            }
            has_routes = true;
            routes = routes.child(Self::route_row(child, false, false, blocked, window, cx));
        }
        let mut body = div()
            .w_full()
            .max_w(px(layout.column))
            .flex()
            .flex_col()
            .gap(spacing.xl);
        if has_routes {
            body = body.child(routes);
        }
        if let Some(active) = &self.active {
            body = body.child(active.clone());
        }

        if !has_routes && self.active.is_none() {
            body = body.child(
                style::panel(cx)
                    .p(spacing.xl)
                    .child(style::section_title(cx, "Not available yet"))
                    .child(
                        div()
                            .mt(spacing.sm)
                            .text_color(mute)
                            .child("This page does not have a settings service yet."),
                    ),
            );
        }

        let mut root = div()
            .size_full()
            .relative()
            .flex()
            .bg(background)
            .text_color(text)
            .text_size(typography.md.size)
            .font_family(typography.sans)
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
                            .pt(spacing.xl)
                            .pb(spacing.xl)
                            .flex()
                            .justify_center()
                            .border_b_1()
                            .border_color(header_border)
                            .child(header),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_h(px(0.))
                            .when(blocked, |el| el.overflow_hidden())
                            .child({
                                let body = div()
                                    .w_full()
                                    .flex()
                                    .flex_col()
                                    .items_center()
                                    .px(px(layout.padding))
                                    .py(spacing.xl)
                                    .child(body);
                                if blocked {
                                    body.into_any_element()
                                } else {
                                    self.content_scroll
                                        .element("settings-content", body)
                                        .into_any_element()
                                }
                            }),
                    ),
            )
            // Base's Dialog has a genuine modal host, but Settings is a
            // direct GPUI root, not Base's Root wrapper. Confine Tab here
            // without changing keyboard behavior on unrelated pages.
            .capture_key_down(cx.listener(|this, event: &gpui::KeyDownEvent, window, cx| {
                let Some((source, period)) = this.display_confirmation(cx) else {
                    return;
                };
                let Some(modal) = this
                    .display_modal
                    .as_ref()
                    .filter(|modal| modal.matches(source.entity_id(), &period))
                else {
                    window.prevent_default();
                    cx.stop_propagation();
                    return;
                };
                if !modal.contains_focus(window) {
                    modal.safe_focus(&period, window, cx);
                    window.prevent_default();
                    cx.stop_propagation();
                } else if event.keystroke.key == "tab" {
                    modal.tab(&period, event.keystroke.modifiers.shift, window, cx);
                    window.prevent_default();
                    cx.stop_propagation();
                }
            }));
        if let (Some((source, period)), Some(modal)) = (confirmation, self.display_modal.as_ref()) {
            root = root.child(period.element(
                &source,
                &modal.host,
                &modal.revert,
                &modal.keep,
                window,
                cx,
            ));
        }
        root
    }
}
