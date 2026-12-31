//! The page dispatcher is the only connection between navigation and
//! independent typed desktop-service clients.
mod network;
mod system;

use crate::navigation::Page;
use gpui::{AnyView, App, Window};

/// Only actual implemented pages return a view. The shell renders title
/// and navigation for unsupported/desktop-specific pages, never fake
/// controls or synthetic success state.
pub(crate) fn view(page: Page, window: &mut Window, cx: &mut App) -> Option<AnyView> {
    match page {
        Page::Wlan | Page::Ethernet | Page::Network | Page::Vpn | Page::Hotspot => {
            network::view(page, window, cx)
        }
        Page::Dock
        | Page::Display
        | Page::Bluetooth
        | Page::Sound
        | Page::Battery
        | Page::Power
        | Page::Datetime
        | Page::About
        | Page::Accounts
        | Page::Fingerprint
        | Page::Softwareupdate
        | Page::Defaultapps
        | Page::Language
        | Page::Licenses
        | Page::Mouse
        | Page::Touchpad
        | Page::Keyboard
        | Page::Keyboardlayout => system::view(page, window, cx),
        _ => None,
    }
}

#[cfg(all(test, feature = "visual-capture"))]
pub(crate) use system::fixture;
