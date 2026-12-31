//! Opt-in visual fixture using the actual Settings shell and typed page renderer.
//! Does not start a D-Bus service worker or submit a settings mutation.
use crate::{navigation::Page, pages, shell::SettingsWindow};
use gpui::{AppContext, HeadlessAppContext, px, size};
use lawn_toolkit::ui::theme::{Theme, accent};
use std::{path::PathBuf, sync::Arc};

#[test]
#[ignore = "requires the GPUI offscreen renderer and a Vulkan software or hardware adapter"]
fn capture_settings() {
    let root =
        PathBuf::from(std::env::var_os("LAWN_SETTINGS_CAPTURE_DIR").expect("capture directory"));
    std::fs::create_dir_all(&root).unwrap();
    for (name, page, dark, width, height) in [
        ("general-light", Page::General, false, 880., 620.),
        ("general-accent", Page::General, false, 880., 620.),
        ("touchpad-light", Page::Touchpad, false, 880., 620.),
        ("touchpad-dark", Page::Touchpad, true, 880., 620.),
        ("touchpad-compact", Page::Touchpad, false, 640., 500.),
    ] {
        let mut theme = if dark { Theme::dark() } else { Theme::light() };
        if name == "general-accent" {
            theme.highlight = accent::RED;
        }
        theme.font_family = "Noto Sans".into();
        theme.icon_theme = if dark { "breeze-dark" } else { "breeze" }.into();
        let mut app = HeadlessAppContext::with_platform(
            gpui_platform::current_text_system(),
            Arc::new(()),
            gpui_platform::current_headless_renderer,
        );
        app.update(|cx| {
            lawn_toolkit::ui::init(cx);
            crate::appearance::install_fixture(cx);
            Theme::set_current(theme.clone(), cx);
        });
        let handle = app
            .open_window(size(px(width), px(height)), move |w, cx| {
                let active = (page == Page::Touchpad).then(|| pages::fixture(page, w, cx));
                cx.new(|cx| SettingsWindow::with_view(page, w, cx, active))
            })
            .unwrap();
        app.simulate_window_scale_factor_change(handle.into(), 1.);
        app.run_until_parked();
        app.update(|cx| Theme::set_current(theme, cx));
        for _ in 0..3 {
            app.update_window(handle.into(), |_, w, cx| w.draw(cx).clear(cx))
                .unwrap();
            app.run_until_parked();
        }
        let rgba = app.capture_screenshot(handle.into()).unwrap();
        assert_eq!(rgba.dimensions(), (width as u32, height as u32));
        let corner = rgba.get_pixel(width as u32 - 2, 2);
        assert_eq!(corner[0] < 100, dark, "expected fixture theme");
        if name == "general-accent" {
            // The selected sidebar mark uses the active Toolkit primary token.
            // Look for a vertical run away from the text and icon lanes.
            let expected = accent::RED;
            let matches = |x, y| {
                let p = rgba.get_pixel(x, y);
                p[0].abs_diff(expected.r) <= 4
                    && p[1].abs_diff(expected.g) <= 4
                    && p[2].abs_diff(expected.b) <= 4
            };
            assert!(
                (6..26).any(|x| (100..470).any(|y| (y..y + 8).all(|yy| matches(x, yy)))),
                "selected route follows overridden Toolkit accent"
            );
        }
        rgba.save(root.join(format!("{name}.png"))).unwrap();
    }
}
