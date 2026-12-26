// SPDX-License-Identifier: BSD-3-Clause
use crate::{
    navigation::{History, Page, visible},
    pages,
};
use gpui::{
    AccessibleAction, AnyView, AppContext, Context, Entity, KeyDownEvent, KeyUpEvent, Render, Rgba,
    Role, SharedString, Window, WindowAppearance, div, prelude::*, px,
};
use lawn_toolkit::ui::{
    button::{Button, ButtonClicked},
    icon::ThemeIcon,
    scroll_view::ScrollView,
    search_field::SearchField,
    text_field_view::{TextFieldEvent, TextFieldView},
    theme::Theme,
};

const SIDEBAR_WIDTH: f32 = 216.;
const SIDEBAR_MIN_WIDTH: f32 = 180.;
const SIDEBAR_MARGIN: f32 = 12.;
const SIDEBAR_ROW_HEIGHT: f32 = 34.;
const GROUP_GAP: f32 = 16.;
const CONTENT_MARGIN: f32 = 24.;
const SECTION_GAP: f32 = 24.;

pub(crate) fn platform_theme(appearance: WindowAppearance) -> Theme {
    let mut theme = if matches!(
        appearance,
        WindowAppearance::Dark | WindowAppearance::VibrantDark
    ) {
        Theme::dark()
    } else {
        Theme::light()
    };
    // Keep the Toolkit palette, but do not require its default Cutefish
    // artwork. Inspect only standard installed generic theme indexes;
    // Toolkit still performs the actual icon lookup and fallback.
    theme.icon_theme = if [
        "/usr/local/share/icons/Adwaita/index.theme",
        "/usr/share/icons/Adwaita/index.theme",
    ]
    .iter()
    .any(|path| std::path::Path::new(path).is_file())
    {
        "Adwaita"
    } else {
        "hicolor"
    }
    .into();
    theme
}

/// Only the current page's view is retained. A navigation change drops its
/// entity before creating the next. Page workers must not keep a strong view
/// handle: use weak UI ownership and close their command channel on drop.
/// Cancellation cannot undo an already sent service request; a later view
/// must observe actual service state rather than assume that request failed.
pub(crate) struct SettingsWindow {
    history: History,
    search: Entity<TextFieldView>,
    query: String,
    back: Entity<Button>,
    forward: Entity<Button>,
    sidebar_scroll: ScrollView,
    content_scroll: ScrollView,
    active: Option<AnyView>,
}
impl SettingsWindow {
    pub(crate) fn new(page: Page, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| SearchField::new("Search settings").into_view(window, cx));
        cx.subscribe(&search, |this, field, event: &TextFieldEvent, cx| {
            if *event == TextFieldEvent::Changed {
                this.query = field.read(cx).field.text().to_owned();
                this.sidebar_scroll = ScrollView::new();
                cx.notify();
            }
        })
        .detach();

        let back = cx.new(|_| {
            let mut button = Button::new("Back");
            button.set_enabled(false);
            button
        });
        let forward = cx.new(|_| {
            let mut button = Button::new("Forward");
            button.set_enabled(false);
            button
        });
        cx.subscribe_in(&back, window, |this, _, _: &ButtonClicked, window, cx| {
            if let Some(page) = this.history.back() {
                this.open(page, window, cx);
            }
        })
        .detach();
        cx.subscribe_in(
            &forward,
            window,
            |this, _, _: &ButtonClicked, window, cx| {
                if let Some(page) = this.history.forward() {
                    this.open(page, window, cx);
                }
            },
        )
        .detach();
        cx.observe_window_appearance(window, |_, window, cx| {
            let next = platform_theme(window.appearance());
            if Theme::current(cx).dark_mode != next.dark_mode {
                Theme::set_current(next, cx);
            }
        })
        .detach();

        Self {
            history: History::new(page),
            search,
            query: String::new(),
            back,
            forward,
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
        self.back.update(cx, |button, cx| {
            button.set_enabled(self.history.can_back());
            cx.notify();
        });
        self.forward.update(cx, |button, cx| {
            button.set_enabled(self.history.can_forward());
            cx.notify();
        });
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
        let weak = cx.weak_entity();
        div()
            .id(id)
            .role(Role::Button)
            .aria_label(aria)
            .tab_index(0)
            .focus_visible(move |style| style.border_color(focus))
            .border(px(1.))
            .border_color(gpui::transparent_black())
            .w_full()
            .h(px(if sidebar { SIDEBAR_ROW_HEIGHT } else { 40. }))
            .flex()
            .items_center()
            .gap(px(8.))
            .px(px(8.))
            .rounded(px(theme.small_radius as f32))
            .cursor_pointer()
            .text_color(text)
            .when(selected, |element| element.bg(selected_color))
            .hover(move |style| style.bg(hover))
            .child(icon)
            .child(div().flex_1().min_w(px(0.)).child(item.title))
            .on_click(cx.listener(move |this, _, window, cx| this.navigate(page, window, cx)))
            .on_key_down(cx.listener(move |this, e: &KeyDownEvent, window, cx| {
                if !e.keystroke.modifiers.modified() && e.keystroke.key == "enter" {
                    this.navigate(page, window, cx);
                    cx.stop_propagation();
                }
            }))
            .on_key_up(cx.listener(move |this, e: &KeyUpEvent, window, cx| {
                if !e.keystroke.modifiers.modified() && e.keystroke.key == "space" {
                    this.navigate(page, window, cx);
                    cx.stop_propagation();
                }
            }))
            .on_a11y_action(AccessibleAction::Click, move |_, window, cx| {
                let _ = weak.update(cx, |this, cx| this.navigate(page, window, cx));
            })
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
        let page = self.history.current();
        let in_search = !self.query.trim().is_empty();

        let mut sidebar_items = div()
            .flex()
            .flex_col()
            .w_full()
            .px(px(SIDEBAR_MARGIN))
            .pb(px(SIDEBAR_MARGIN));
        let mut previous_group = None;
        let mut found = false;
        for item in visible(&self.query) {
            found = true;
            if !in_search && previous_group.is_some_and(|g| g != item.group) {
                sidebar_items = sidebar_items.child(div().h(px(GROUP_GAP)));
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
                    .py(px(12.))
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
            .child(div().p(px(SIDEBAR_MARGIN)).child(self.search.clone()))
            .child(
                div().flex_1().min_h(px(0.)).child(
                    self.sidebar_scroll
                        .element("navigation-scroll", sidebar_items),
                ),
            );

        let controls = div()
            .flex()
            .items_center()
            .gap(px(8.))
            .child(self.back.clone())
            .child(self.forward.clone());
        let header = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(px(8.))
            .child(controls)
            .child(
                div()
                    .text_size(px(23.))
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
            .p(px(8.));
        let mut has_routes = false;
        for child in page.children() {
            has_routes = true;
            routes = routes.child(Self::route_row(child, false, false, &theme, window, cx));
        }
        let mut body = div()
            .w_full()
            .flex()
            .flex_col()
            .px(px(CONTENT_MARGIN))
            .pt(px(12.))
            .pb(px(CONTENT_MARGIN))
            .gap(px(SECTION_GAP))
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
