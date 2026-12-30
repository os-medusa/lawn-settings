// SPDX-FileCopyrightText: 2026 Reion Wong <reionwong@gmail.com>
// SPDX-License-Identifier: BSD-3-Clause
//! The upstream settings taxonomy and stable module names, independent of
//! hardware discovery, a compositor service, or a live connection.

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub(crate) enum Page {
    Wlan,
    Ethernet,
    Bluetooth,
    Network,
    Battery,
    General,
    Appearance,
    Dock,
    Display,
    Menubar,
    Background,
    Notifications,
    Sound,
    Privacy,
    Power,
    Fingerprint,
    Accounts,
    Keyboard,
    Mouse,
    Touchpad,
    Touchscreen,
    About,
    Language,
    Datetime,
    Defaultapps,
    Softwareupdate,
    Vpn,
    Proxy,
    Hotspot,
    Fonts,
    Icontheme,
    Cursortheme,
    Keyboardlayout,
    Hotcorners,
    Shortcuts,
    Licenses,
}

#[derive(Clone, Copy)]
pub(crate) struct PageInfo {
    pub page: Page,
    pub id: &'static str,
    pub title: &'static str,
    pub icon: &'static str,
    pub group: u8,
    pub parent: Option<Page>,
    keywords: &'static str,
}

macro_rules! entry {
    ($page:ident, $id:literal, $title:literal, $icon:literal, $group:literal, $keywords:literal) => {
        PageInfo {
            page: Page::$page,
            id: $id,
            title: $title,
            icon: $icon,
            group: $group,
            parent: None,
            keywords: $keywords,
        }
    };
    ($page:ident, $id:literal, $title:literal, $icon:literal, $group:literal, $keywords:literal, $parent:ident) => {
        PageInfo {
            parent: Some(Page::$parent),
            ..entry!($page, $id, $title, $icon, $group, $keywords)
        }
    };
}

// Keep stable IDs/order/groupings for launchers and navigation. Freedesktop
// icon names resolve through the toolkit, not copied upstream artwork.
pub(crate) static PAGES: [PageInfo; 36] = [
    entry!(
        Wlan,
        "wlan",
        "Wi-Fi",
        "network-wireless",
        1,
        "wireless wlan internet access point password dns ip"
    ),
    entry!(
        Ethernet,
        "ethernet",
        "Ethernet",
        "network-wired",
        1,
        "wired lan cable internet dns ip"
    ),
    entry!(
        Bluetooth,
        "bluetooth",
        "Bluetooth",
        "bluetooth",
        1,
        "device pairing wireless headset"
    ),
    entry!(
        Network,
        "network",
        "Network",
        "network-workgroup",
        1,
        "internet vpn proxy hotspot"
    ),
    entry!(
        Battery,
        "battery",
        "Battery",
        "battery",
        1,
        "charge health capacity battery history"
    ),
    entry!(
        General,
        "general",
        "General",
        "preferences-system",
        2,
        "system information default applications time language update"
    ),
    entry!(
        Appearance,
        "appearance",
        "Appearance",
        "preferences-desktop-theme",
        2,
        "theme light dark accent fonts icons cursor"
    ),
    entry!(
        Dock,
        "dock",
        "Dock & Desktop",
        "preferences-desktop",
        2,
        "taskbar dock desktop corners application launcher classic fullscreen material glass frosted solid"
    ),
    entry!(
        Display,
        "display",
        "Display",
        "video-display",
        2,
        "monitor screen scaling resolution brightness rotation"
    ),
    entry!(
        Menubar,
        "menubar",
        "Menu Bar",
        "preferences-system",
        2,
        "top bar status controls"
    ),
    entry!(
        Background,
        "background",
        "Wallpaper",
        "preferences-desktop-wallpaper",
        2,
        "desktop background image"
    ),
    entry!(
        Notifications,
        "notifications",
        "Notifications",
        "preferences-system-notifications",
        3,
        "alerts banners do not disturb"
    ),
    entry!(
        Sound,
        "sound",
        "Sound",
        "audio-volume-high",
        3,
        "sound audio volume speaker input output microphone"
    ),
    entry!(
        Privacy,
        "privacy",
        "Privacy",
        "system-lock-screen",
        4,
        "permissions privacy camera computer control"
    ),
    entry!(
        Power,
        "power",
        "Power",
        "preferences-system-power-management",
        4,
        "energy performance sleep display power saving"
    ),
    entry!(
        Fingerprint,
        "fingerprint",
        "Fingerprint",
        "fingerprint",
        4,
        "biometrics sensor unlock reader"
    ),
    entry!(
        Accounts,
        "accounts",
        "Users",
        "system-users",
        4,
        "accounts password account user login administrator avatar"
    ),
    entry!(
        Keyboard,
        "keyboard",
        "Keyboard",
        "input-keyboard",
        5,
        "key repeat input layout shortcuts"
    ),
    entry!(
        Mouse,
        "mouse",
        "Mouse",
        "input-mouse",
        5,
        "mouse pointer scrolling speed buttons"
    ),
    entry!(
        Touchpad,
        "touchpad",
        "Touchpad",
        "input-touchpad",
        5,
        "trackpad gestures tap scrolling"
    ),
    entry!(
        Touchscreen,
        "touchscreen",
        "Touchscreen",
        "input-touchscreen",
        5,
        "touch screen panel"
    ),
    entry!(
        About,
        "about",
        "About",
        "help-about",
        2,
        "system os version kernel processor memory storage hardware",
        General
    ),
    entry!(
        Language,
        "language",
        "Language & Region",
        "preferences-desktop-locale",
        2,
        "locale language region formats country",
        General
    ),
    entry!(
        Datetime,
        "datetime",
        "Date & Time",
        "preferences-system-time",
        2,
        "clock time zone timezone ntp sync",
        General
    ),
    entry!(
        Defaultapps,
        "defaultapps",
        "Default Apps",
        "preferences-desktop-default-applications",
        2,
        "browser email terminal default mime",
        General
    ),
    entry!(
        Softwareupdate,
        "softwareupdate",
        "Software Update",
        "system-software-update",
        2,
        "updates packages security upgrade",
        General
    ),
    entry!(
        Vpn,
        "vpn",
        "VPN",
        "network-vpn",
        1,
        "virtual private network wireguard openvpn",
        Network
    ),
    entry!(
        Proxy,
        "proxy",
        "Proxy",
        "network-transmit-receive",
        1,
        "http https socks pac proxy",
        Network
    ),
    entry!(
        Hotspot,
        "hotspot",
        "Hotspot",
        "network-wireless-hotspot",
        1,
        "tethering share internet access point",
        Network
    ),
    entry!(
        Fonts,
        "fonts",
        "Fonts",
        "preferences-desktop-font",
        2,
        "font typeface size hinting",
        Appearance
    ),
    entry!(
        Icontheme,
        "icontheme",
        "Icon Theme",
        "preferences-desktop-icons",
        2,
        "icons theme",
        Appearance
    ),
    entry!(
        Cursortheme,
        "cursortheme",
        "Cursor Style",
        "input-mouse",
        2,
        "cursor pointer theme size",
        Appearance
    ),
    entry!(
        Keyboardlayout,
        "keyboardlayout",
        "Keyboard Layout",
        "input-keyboard",
        5,
        "input source language layout",
        Keyboard
    ),
    entry!(
        Hotcorners,
        "hotcorners",
        "Hot Corners",
        "preferences-desktop",
        2,
        "screen corners show desktop windows",
        Dock
    ),
    entry!(
        Shortcuts,
        "shortcuts",
        "Keyboard Shortcuts",
        "preferences-desktop-keyboard-shortcuts",
        5,
        "hotkeys keybindings keyboard shortcuts",
        Keyboard
    ),
    entry!(
        Licenses,
        "licenses",
        "Open-Source Licenses",
        "help-about",
        2,
        "license copyright source code open source",
        General
    ),
];

impl Page {
    pub(crate) fn info(self) -> &'static PageInfo {
        PAGES
            .iter()
            .find(|entry| entry.page == self)
            .expect("registered page")
    }
    pub(crate) fn parse(module: &str) -> Option<Self> {
        PAGES
            .iter()
            .find(|entry| entry.id == module)
            .map(|entry| entry.page)
    }
    pub(crate) fn children(self) -> impl Iterator<Item = Page> {
        PAGES
            .iter()
            .filter(move |entry| entry.parent == Some(self))
            .map(|entry| entry.page)
    }
}

pub(crate) fn visible(query: &str) -> impl Iterator<Item = &'static PageInfo> {
    let query = query.trim().to_lowercase();
    PAGES.iter().filter(move |page| {
        if query.is_empty() {
            page.parent.is_none()
        } else {
            let haystack = format!("{} {} {}", page.id, page.title, page.keywords).to_lowercase();
            query.split_whitespace().all(|word| haystack.contains(word))
        }
    })
}

const HISTORY_LIMIT: usize = 50;
pub(crate) struct History {
    pages: Vec<Page>,
    cursor: usize,
}
impl History {
    pub(crate) fn new(page: Page) -> Self {
        Self {
            pages: vec![page],
            cursor: 0,
        }
    }
    pub(crate) fn current(&self) -> Page {
        self.pages[self.cursor]
    }
    pub(crate) fn can_back(&self) -> bool {
        self.cursor != 0
    }
    pub(crate) fn can_forward(&self) -> bool {
        self.cursor + 1 < self.pages.len()
    }
    pub(crate) fn navigate(&mut self, page: Page) -> bool {
        if page == self.current() {
            return false;
        }
        self.pages.truncate(self.cursor + 1);
        self.pages.push(page);
        if self.pages.len() > HISTORY_LIMIT {
            self.pages.remove(0);
        }
        self.cursor = self.pages.len() - 1;
        true
    }
    pub(crate) fn back(&mut self) -> Option<Page> {
        if !self.can_back() {
            return None;
        }
        self.cursor -= 1;
        Some(self.current())
    }
    pub(crate) fn forward(&mut self) -> Option<Page> {
        if !self.can_forward() {
            return None;
        }
        self.cursor += 1;
        Some(self.current())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    #[test]
    fn exact_modules_and_valid_hierarchy() {
        assert_eq!(PAGES.len(), 36);
        let mut ids = HashSet::new();
        let mut pages = HashSet::new();
        for entry in PAGES {
            assert!(ids.insert(entry.id));
            assert!(pages.insert(entry.page));
            assert_eq!(Page::parse(entry.id), Some(entry.page));
            if let Some(parent) = entry.parent {
                assert_ne!(entry.page, parent);
                assert!(parent.info().parent.is_none());
                assert_eq!(parent.info().group, entry.group);
            }
        }
        assert_eq!(visible("").count(), 21);
        assert_eq!(Page::parse("background"), Some(Page::Background));
        assert_eq!(Page::parse("wallpaper"), None);
        assert_eq!(Page::parse("../wlan"), None);
        assert_eq!(Page::Network.children().count(), 3);
        assert_eq!(Page::General.children().count(), 6);
    }
    #[test]
    fn search_includes_children_and_words() {
        assert!(visible("TIME ZONE").any(|e| e.page == Page::Datetime));
        assert!(visible("wireguard").any(|e| e.page == Page::Vpn));
        assert!(visible("cursor style").any(|e| e.page == Page::Cursortheme));
        assert_eq!(visible("wireguard mouse").count(), 0);
    }
    #[test]
    fn bounded_history_and_forward_is_truncated() {
        let mut h = History::new(Page::General);
        assert!(!h.navigate(Page::General));
        for i in 0..100 {
            h.navigate(if i % 2 == 0 {
                Page::Wlan
            } else {
                Page::Bluetooth
            });
        }
        assert_eq!(h.pages.len(), HISTORY_LIMIT);
        assert_eq!(h.current(), Page::Bluetooth);
        assert_eq!(h.back(), Some(Page::Wlan));
        assert_eq!(h.forward(), Some(Page::Bluetooth));
        assert_eq!(h.back(), Some(Page::Wlan));
        assert!(h.navigate(Page::About));
        assert!(!h.can_forward());
        assert_eq!(h.current(), Page::About);
    }
}
