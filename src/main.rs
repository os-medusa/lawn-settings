// SPDX-License-Identifier: BSD-3-Clause
mod cli;
mod navigation;
mod pages;
mod shell;

use gpui::{
    App, AppContext, AsyncApp, Bounds, WindowBackgroundAppearance, WindowBounds, WindowOptions, px,
    size,
};
use lawn_toolkit::ui::{application::Application, theme::Theme};
use shell::SettingsWindow;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

const APP_ID: &str = "ru.medusium.lawn.Settings";

fn ordinary_user(real_uid: libc::uid_t, effective_uid: libc::uid_t) -> bool {
    real_uid != 0 && real_uid == effective_uid
}

fn main() {
    if let Err(message) = run() {
        eprintln!("lawn-settings: {message}");
        std::process::exit(1);
    }
}
fn run() -> Result<(), &'static str> {
    let arguments = std::env::args_os()
        .skip(1)
        .map(|arg| {
            arg.into_string()
                .map_err(|_| "Arguments must be valid UTF-8")
        })
        .collect::<Result<Vec<_>, _>>()?;
    let page = match cli::parse(arguments)? {
        cli::Command::Help => {
            println!(
                "Lawn Settings\nUsage: lawn-settings [-m MODULE | --module MODULE | --help | --version]"
            );
            println!("Modules:");
            for entry in navigation::PAGES {
                println!("  {:18} {}", entry.id, entry.title);
            }
            return Ok(());
        }
        cli::Command::Version => {
            println!("lawn-settings {}", env!("CARGO_PKG_VERSION"));
            return Ok(());
        }
        cli::Command::Open(page) => page,
    };
    // SAFETY: these libc getters take no pointers and report the process's
    // actual kernel credentials. Do not derive authority from login env.
    let (real_uid, effective_uid) = unsafe { (libc::getuid(), libc::geteuid()) };
    if !ordinary_user(real_uid, effective_uid) {
        return Err("Settings must run as an ordinary user, not root or an elevated process");
    }
    if std::env::var_os("WAYLAND_DISPLAY").is_none() && std::env::var_os("WAYLAND_SOCKET").is_none()
    {
        return Err("A native Wayland session is required");
    }

    // Ordinary native application window; no compositor-specific protocol,
    // custom D-Bus service, or desktop shell needs to be running.
    let window_failed = Arc::new(AtomicBool::new(false));
    let failure = Arc::clone(&window_failed);
    Application::default().with_id(APP_ID).run(
        gpui_platform::application(),
        move |cx: &mut App| {
            Theme::set_current(shell::platform_theme(cx.window_appearance()), cx);
            cx.on_window_closed(|cx, _| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
            let bounds = Bounds::centered(None, size(px(880.), px(620.)), cx);
            let task = cx.open_window(
                WindowOptions {
                    app_id: Some(APP_ID.into()),
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    window_background: WindowBackgroundAppearance::Opaque,
                    window_min_size: Some(size(px(640.), px(500.))),
                    ..Default::default()
                },
                move |window, cx| {
                    window.set_window_title("Settings");
                    cx.new(|cx| SettingsWindow::new(page, window, cx))
                },
            );
            cx.spawn(async move |cx: &mut AsyncApp| {
                if task.await.is_err() {
                    failure.store(true, Ordering::Release);
                    let _ = cx.update(|cx| cx.quit());
                }
            })
            .detach();
            cx.activate(true);
        },
    );
    if window_failed.load(Ordering::Acquire) {
        Err("The native Settings window could not be opened")
    } else {
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::ordinary_user;

    #[test]
    fn rejects_root_and_mismatched_kernel_user_ids() {
        assert!(ordinary_user(1000, 1000));
        assert!(!ordinary_user(0, 0));
        assert!(!ordinary_user(0, 1000));
        assert!(!ordinary_user(1000, 0));
        assert!(!ordinary_user(1000, 1001));
    }
}
