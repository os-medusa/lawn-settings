// SPDX-License-Identifier: BSD-3-Clause
//! Network settings pages. All state comes from the live Lawn Framework
//! NetworkManager monitor; mutations are explicit requests to that service.
mod worker;
use crate::navigation::Page;
use gpui::{AnyView, App, Context, Div, Entity, Render, Rgba, Task, Window, div, prelude::*, px};
use lawn_clients::networkmanager::{model::Type, wifi::Security};
use lawn_toolkit::ui::{
    controls::{Button, button_with_state},
    event::{HIDDEN_TEXT_HINT, SENSITIVE_DATA_HINT, TextPurpose},
    input::{FieldFrame, InputMode, InputState},
    text_field::{EchoMode, TextField},
    text_field_view::TextFieldView,
    theme::Theme,
};
use worker::{Ap, Command, Data, Event, Identity, Profile, Replacement, Row};

pub(crate) fn view(page: Page, window: &mut Window, cx: &mut App) -> Option<AnyView> {
    match page {
        Page::Wlan | Page::Ethernet | Page::Network | Page::Vpn | Page::Hotspot => {
            Some(cx.new(|cx| NetworkView::new(page, window, cx)).into())
        }
        // No pretend desktop-independent system proxy service.
        _ => None,
    }
}

#[derive(Clone)]
struct JoinChoice {
    ap: Ap,
    name: String,
    replacement: Option<Replacement>,
    replacement_name: Option<String>,
}
struct NetworkView {
    page: Page,
    data: Option<Data>,
    notice: String,
    busy: bool,
    sender: async_channel::Sender<Command>,
    _events: Task<()>,
    password: Entity<TextFieldView>,
    hot_name: Entity<InputState>,
    hot_field: Entity<FieldFrame<InputMode>>,
    join: Option<JoinChoice>,
    forget: Option<Identity>,
}
fn secret_field() -> TextField {
    let mut f = TextField::new("");
    f.set_echo_mode(EchoMode::Password);
    f.input_purpose = TextPurpose::Password;
    f.input_hints = HIDDEN_TEXT_HINT | SENSITIVE_DATA_HINT;
    f.clipboard_enabled = false;
    f.context_menu_enabled = false;
    f.maximum_length = 64;
    f.placeholder = "Password".into();
    f
}
impl NetworkView {
    fn new(page: Page, w: &mut Window, cx: &mut Context<Self>) -> Self {
        let (sender, rx) = worker::spawn(matches!(page, Page::Wlan));
        let events = cx.spawn(async move |weak, cx| {
            while let Ok(event) = rx.recv().await {
                if weak
                    .update(cx, |this, cx| {
                        match event {
                            Event::Snapshot(next) => {
                                if this.data.as_ref().map(|s| s.owner.as_str())
                                    != next.as_ref().map(|s| s.owner.as_str())
                                {
                                    this.join = None;
                                    this.forget = None;
                                    this.password.update(cx, |v, cx| {
                                        v.field = secret_field();
                                        cx.notify();
                                    });
                                }
                                let stale_forget = this.forget.as_ref().is_some_and(|i| {
                                    next.as_ref().is_none_or(|s| {
                                        !s.profiles
                                            .iter()
                                            .any(|p| p.can_edit && Identity::of(&s.owner, p) == *i)
                                    })
                                });
                                let stale_join = this.join.as_ref().is_some_and(|j| {
                                    next.as_ref().is_none_or(|s| {
                                        !s.rows.iter().any(|r| {
                                            r.access_point == j.ap.path
                                                && r.ssid == j.ap.ssid
                                                && r.device == j.ap.device
                                                && r.security == j.ap.security
                                        }) || Self::replacement(s, &j.ap.device).ok().as_ref()
                                            != Some(&j.replacement)
                                    })
                                });
                                if stale_forget {
                                    this.forget = None;
                                    this.notice =
                                        "The saved profile changed. Review it again.".into();
                                }
                                if stale_join {
                                    this.join = None;
                                    this.password.update(cx, |v, cx| {
                                        v.field = secret_field();
                                        cx.notify();
                                    });
                                    this.notice =
                                        "The selected network or adapter changed. Select it again."
                                            .into();
                                }
                                if next.is_some() && this.notice == "Connecting to NetworkManager…"
                                {
                                    this.notice = "NetworkManager state received.".into();
                                }
                                this.data = next;
                            }
                            Event::Notice(n) => this.notice = n,
                            Event::Finished(n) => {
                                this.notice = n;
                                this.busy = false;
                            }
                        }
                        cx.notify();
                    })
                    .is_err()
                {
                    break;
                }
            }
            let _ = weak.update(cx, |this, cx| {
                this.busy = false;
                this.data = None;
                if !this.notice.contains("Reopen this settings page") {
                    this.notice =
                        format!("{} Reopen this settings page to reconnect.", this.notice);
                }
                cx.notify();
            });
        });
        let hot_name = cx.new(|cx| {
            InputState::new(w, cx)
                .placeholder("Hotspot name")
                .validate(|s, _| s.chars().count() <= 32)
        });
        let hot_field = cx.new(|cx| FieldFrame::input(&hot_name, "Hotspot name", cx));
        Self {
            page,
            data: None,
            notice: "Connecting to NetworkManager…".into(),
            busy: false,
            sender,
            _events: events,
            password: cx.new(|cx| TextFieldView::new(secret_field(), w, cx)),
            hot_name,
            hot_field,
            join: None,
            forget: None,
        }
    }
    fn clear_secret(&mut self, w: &mut Window, cx: &mut Context<Self>) {
        // Replace the native edit model as well as the visible text, so there
        // is no password in an undo history after submit or cancel.
        self.password = cx.new(|cx| TextFieldView::new(secret_field(), w, cx));
    }
    fn send(&mut self, cmd: Command, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        match self.sender.try_send(cmd) {
            Ok(()) => {
                self.busy = true;
                self.notice = "Sending your request to NetworkManager…".into();
            }
            Err(_) => self.notice = "The network worker is unavailable or already busy.".into(),
        }
        cx.notify();
    }
    fn button(
        &self,
        id: impl Into<gpui::SharedString>,
        label: &str,
        enabled: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
        action: impl Fn(&mut Self, &mut Window, &mut Context<Self>) + 'static,
    ) -> Button {
        let id: gpui::SharedString = id.into();
        button_with_state(id, label, !enabled, w, cx).on_click(cx.listener(
            move |this, _, w, cx| {
                if enabled && !this.busy {
                    action(this, w, cx);
                }
            },
        ))
    }
    fn section(title: &str, cx: &Context<Self>) -> Div {
        let t = Theme::current(cx);
        div()
            .flex()
            .flex_col()
            .w_full()
            .gap(px(t.medium_spacing as f32))
            .p(px(t.large_spacing as f32))
            .rounded(px(t.big_radius as f32))
            .bg(Rgba::from(t.second_background))
            .child(
                div()
                    .text_size(px((t.font_size() * 1.33).round() as f32))
                    .child(title.to_owned()),
            )
    }
    fn line(title: String, subtitle: String, cx: &Context<Self>) -> Div {
        let theme = Theme::current(cx);
        div()
            .flex()
            .flex_col()
            .flex_1()
            .min_w(px(0.))
            .gap(px((theme.small_spacing / 2.) as f32))
            .child(
                div()
                    .text_size(px((theme.font_size() * 1.17).round() as f32))
                    .child(title),
            )
            .child(
                div()
                    .text_size(px(theme.font_size() as f32))
                    .text_color(Rgba::from(theme.disabled_text))
                    .child(subtitle),
            )
    }
    fn row(label: Div, cx: &Context<Self>) -> Div {
        div()
            .flex()
            .items_center()
            .justify_between()
            .gap(px(Theme::current(cx).medium_spacing as f32))
            .w_full()
            .child(label)
    }
    fn controls(&self) -> bool {
        !self.busy
            && self.join.is_none()
            && self.forget.is_none()
            && self.data.as_ref().is_some_and(|s| s.can_mutate)
    }
    fn radio(&self, s: &Data, w: &mut Window, cx: &mut Context<Self>) -> Div {
        let on = s.wireless;
        let text = match (on, s.wireless_hardware) {
            (_, Some(false)) => "Hardware blocked or unavailable",
            (Some(true), _) => "Enabled",
            (Some(false), _) => "Disabled",
            _ => "State unavailable",
        };
        let owner = s.owner.clone();
        let b = self.button(
            "wifi-power",
            if on == Some(true) {
                "Turn off Wi-Fi"
            } else {
                "Turn on Wi-Fi"
            },
            self.controls()
                && on.is_some()
                && (on == Some(true) || s.wireless_hardware == Some(true)),
            w,
            cx,
            move |this, _, cx| {
                if let Some(on) = on {
                    this.send(
                        Command::Wireless {
                            owner: owner.clone(),
                            enabled: !on,
                        },
                        cx,
                    )
                }
            },
        );
        let owner = s.owner.clone();
        let scan = self.button(
            "wifi-scan",
            "Scan",
            self.controls() && s.can_scan,
            w,
            cx,
            move |this, _, cx| {
                this.send(
                    Command::Scan {
                        owner: owner.clone(),
                    },
                    cx,
                )
            },
        );
        Self::section("Wireless", cx)
            .child(
                Self::row(Self::line("Wi-Fi".into(), text.into(), cx), cx)
                    .child(b)
                    .child(scan),
            )
            .child("Turning Wi-Fi off may disconnect every wireless adapter.")
    }
    fn device_status(n: u32) -> &'static str {
        match n {
            10 => "Unmanaged",
            20 => "Unavailable",
            30 => "Disconnected",
            40..=90 => "Connecting",
            100 => "Activated",
            110 => "Disconnecting",
            120 => "Failed",
            _ => "Unknown",
        }
    }
    fn connection_status(n: u32) -> &'static str {
        match n {
            1 => "Connecting",
            2 => "Active",
            3 => "Disconnecting",
            4 => "Not active",
            _ => "Unknown",
        }
    }
    fn adapters(
        &self,
        s: &Data,
        kind: Option<Type>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let mut el = Self::section("Network adapters", cx);
        let mut count = 0;
        for d in s
            .devices
            .iter()
            .filter(|d| kind.is_none_or(|k| k == d.kind))
        {
            count += 1;
            let mut row = Self::row(
                Self::line(
                    d.name.clone(),
                    format!(
                        "{} · {}",
                        if d.kind == Type::Wired {
                            "Ethernet"
                        } else {
                            "Wi-Fi"
                        },
                        Self::device_status(d.state)
                    ),
                    cx,
                ),
                cx,
            );
            if let Some(a) = &d.active {
                // The adapter control must identify the actual reviewed
                // profile as well as the activation, including its scope.
                if let Some(p) = s
                    .profiles
                    .iter()
                    .find(|p| p.active.as_ref() == Some(a) && p.can_use)
                {
                    let identity = Identity::of(&s.owner, p);
                    let active = a.clone();
                    let device = d.path.clone();
                    let label = if p.shared == Some(true) {
                        "Disconnect shared profile"
                    } else {
                        "Disconnect"
                    };
                    row = row.child(self.button(
                        format!("adapter-disconnect:{}", d.path),
                        label,
                        self.controls(),
                        w,
                        cx,
                        move |this, _, cx| {
                            this.send(
                                Command::Disconnect {
                                    identity: identity.clone(),
                                    active: active.clone(),
                                    device: Some(device.clone()),
                                },
                                cx,
                            )
                        },
                    ));
                } else {
                    row = row.child("Active profile scope unavailable");
                }
            } else if d.kind == Type::Wired
                && d.state == 30
                && !s
                    .rows
                    .iter()
                    .any(|r| r.kind == Type::Wired && r.device == d.path)
            {
                let owner = s.owner.clone();
                let device = d.path.clone();
                row = row.child(self.button(
                    format!("adapter-create:{}", d.path),
                    "Create & connect (DHCP)",
                    self.controls() && s.can_save,
                    w,
                    cx,
                    move |this, _, cx| {
                        this.send(
                            Command::Wired {
                                owner: owner.clone(),
                                device: device.clone(),
                                replacement: None,
                            },
                            cx,
                        )
                    },
                ));
            }
            el = el.child(row);
        }
        if count == 0 {
            el = el.child("No managed adapters of this type were reported.");
        }
        el
    }
    fn replacement(s: &Data, device: &str) -> Result<Option<Replacement>, ()> {
        let d = s.devices.iter().find(|d| d.path == device).ok_or(())?;
        match (d.state, &d.active) {
            (30 | 120, None) => Ok(None),
            (100, Some(a)) => {
                let p = s
                    .profiles
                    .iter()
                    .find(|p| p.active.as_ref() == Some(a) && p.can_use && p.state == 2)
                    .ok_or(())?;
                Ok(Some(Replacement {
                    active: a.clone(),
                    identity: Identity::of(&s.owner, p),
                    name: p.name.clone(),
                    shared: p.shared == Some(true),
                }))
            }
            _ => Err(()),
        }
    }
    fn profile_activation(
        &self,
        source: &str,
        s: &Data,
        p: &Profile,
        device: Option<String>,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Button {
        let identity = Identity::of(&s.owner, p);
        let ready = match device.as_ref() {
            Some(d) => Self::replacement(s, d),
            None if p.kind == Type::Vpn => Ok(None),
            _ => Err(()),
        };
        let can_switch = ready.is_ok();
        let replacement = ready.ok().flatten();
        let label = if replacement.is_some() {
            "Switch connection"
        } else if device
            .as_ref()
            .is_some_and(|d| s.devices.iter().any(|v| v.path == *d && v.state == 120))
        {
            "Retry saved connection"
        } else {
            if p.hotspot {
                "Start hotspot"
            } else {
                if p.shared == Some(true) {
                    "Connect shared profile"
                } else {
                    "Connect"
                }
            }
        };
        // The subtitle in each row names the actual existing connection that
        // will be replaced. The command also pins that activation path.
        self.button(
            format!("{source}:activate:{}", p.path),
            label,
            self.controls()
                && can_switch
                && p.can_use
                && p.can_activate
                && !p.multiple
                && p.active.is_none(),
            w,
            cx,
            move |this, _, cx| {
                this.send(
                    Command::Activate {
                        identity: identity.clone(),
                        device: device.clone(),
                        replacement: replacement.clone(),
                    },
                    cx,
                )
            },
        )
    }
    fn profile_disconnect(
        &self,
        source: &str,
        s: &Data,
        p: &Profile,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Button> {
        if !p.can_use {
            return None;
        }
        let active = p.active.clone()?;
        let id = Identity::of(&s.owner, p);
        Some(self.button(
            format!("{source}:disconnect:{}", p.path),
            if p.state == 1 {
                "Cancel activation (disconnect)"
            } else if p.shared == Some(true) {
                "Disconnect shared profile"
            } else {
                "Disconnect"
            },
            self.controls(),
            w,
            cx,
            move |this, _, cx| {
                this.send(
                    Command::Disconnect {
                        identity: id.clone(),
                        active: active.clone(),
                        device: None,
                    },
                    cx,
                )
            },
        ))
    }
    fn wireless_rows(&self, s: &Data, w: &mut Window, cx: &mut Context<Self>) -> Div {
        let mut el = Self::section("Available networks", cx);
        let mut count = 0;
        for r in s.rows.iter().filter(|r| r.kind == Type::Wireless) {
            count += 1;
            let profile = s
                .profiles
                .iter()
                .find(|p| p.path == r.connection && p.uuid == r.uuid && !p.hotspot);
            let ready = Self::replacement(s, &r.device);
            let can_switch = ready.is_ok();
            let replace = ready.ok().flatten();
            let replacement_name = replace.as_ref().map(Replacement::label);
            let extra = if r.active_state == 4 {
                replacement_name
                    .as_ref()
                    .map(|n| format!(" · Replaces {n}"))
                    .unwrap_or_default()
            } else {
                String::new()
            };
            let detail = format!(
                "{} · {}% · {}{}{}",
                r.security.label(),
                r.signal,
                Self::connection_status(r.active_state),
                match profile.and_then(|p| p.shared) {
                    Some(true) => " · Saved for all users",
                    Some(false) => " · Saved restricted profile",
                    None if profile.is_some() => " · Saved scope unknown",
                    None => "",
                },
                extra
            );
            let mut row = Self::row(Self::line(r.unique_name.clone(), detail, cx), cx);
            if let Some(p) = profile {
                if let Some(b) =
                    self.profile_disconnect(&format!("wireless:{}", r.access_point), s, p, w, cx)
                {
                    row = row.child(b);
                } else if r.active_state == 4 {
                    row = row.child(self.profile_activation(
                        &format!("wireless:{}", r.access_point),
                        s,
                        p,
                        Some(r.device.clone()),
                        w,
                        cx,
                    ));
                }
            } else if r.active_state == 4 {
                let ap = Ap::of(&s.owner, r);
                let name = r.name.clone();
                let allowed = s.joinable.contains(&r.access_point);
                if allowed {
                    row = row.child(self.button(
                        format!("join:{}", r.access_point),
                        "Connect…",
                        self.controls() && s.can_save && can_switch,
                        w,
                        cx,
                        move |this, w, cx| {
                            this.clear_secret(w, cx);
                            this.join = Some(JoinChoice {
                                ap: ap.clone(),
                                name: name.clone(),
                                replacement: replace.clone(),
                                replacement_name: replacement_name.clone(),
                            });
                            cx.notify();
                        },
                    ));
                } else {
                    row = row.child(
                        div()
                            .text_size(px(Theme::current(cx).font_size() as f32))
                            .child(if r.security.enterprise() {
                                "New enterprise enrollment is not supported"
                            } else {
                                "New enrollment for this security or cipher is not supported"
                            }),
                    );
                }
            }
            el = el.child(row);
            if r.active_state == 2 {
                el = el.child(Self::details(r, cx));
            }
        }
        if count == 0 {
            el = el.child("No current Wi-Fi scan results. Enable Wi-Fi and scan.");
        }
        el
    }
    fn details(r: &Row, cx: &Context<Self>) -> Div {
        let theme = Theme::current(cx);
        let mut el = div()
            .flex()
            .flex_col()
            .text_size(px(theme.font_size() as f32))
            .gap(px((theme.small_spacing / 3.) as f32));
        for (name, value) in [
            ("Interface", &r.interface),
            ("IPv4", &r.details.ipv4_address),
            ("IPv6", &r.details.ipv6_address),
            ("Gateway", &r.details.gateway),
            ("DNS", &r.details.name_server),
            ("MAC", &r.details.mac_address),
        ] {
            if !value.is_empty() {
                el = el.child(format!("{name}: {value}"));
            }
        }
        el
    }
    fn join_form(&self, w: &mut Window, cx: &mut Context<Self>) -> Option<Div> {
        let j = self.join.clone()?;
        let j2 = j.clone();
        let can_save = self.data.as_ref().is_some_and(|s| {
            s.owner == j.ap.owner
                && s.can_save
                && s.joinable.contains(&j.ap.path)
                && Self::replacement(s, &j.ap.device).ok().as_ref() == Some(&j.replacement)
        });
        let mut el=Self::section("Connect to Wi-Fi",cx)
            .child(format!("{} • {}",j.name,j.ap.security.label()))
            .child("This creates a NetworkManager profile available only to your local account. NetworkManager saves the password; Lawn does not keep it. Automatic connection starts disabled.");
        if j.ap.security == Security::None {
            el = el.child("This is an open, unencrypted network.");
        }
        if let Some(n) = j.replacement_name.as_ref() {
            el = el.child(format!("This will replace {n} on the selected adapter."));
        }
        if j.ap.security.needs_password() {
            el = el.child(self.password.clone());
        }
        Some(
            el.child(
                div()
                    .flex()
                    .gap(px(8.))
                    .child(self.button(
                        "confirm-join",
                        "Connect & save",
                        !self.busy && can_save,
                        w,
                        cx,
                        move |this, w, cx| {
                            let password = if j2.ap.security.needs_password() {
                                this.password.read(cx).field.text().to_owned()
                            } else {
                                String::new()
                            };
                            this.clear_secret(w, cx);
                            this.join = None;
                            this.send(
                                Command::Join {
                                    access: j2.ap.clone(),
                                    password,
                                    replacement: j2.replacement.clone(),
                                },
                                cx,
                            );
                        },
                    ))
                    .child(self.button(
                        "cancel-join",
                        "Cancel",
                        !self.busy,
                        w,
                        cx,
                        |this, w, cx| {
                            this.join = None;
                            this.clear_secret(w, cx);
                            cx.notify();
                        },
                    )),
            ),
        )
    }
    fn profiles(
        &self,
        s: &Data,
        kind: Option<Type>,
        hotspot: bool,
        w: &mut Window,
        cx: &mut Context<Self>,
    ) -> Div {
        let title = if hotspot {
            "Saved hotspots"
        } else if kind == Some(Type::Vpn) {
            "Saved VPN connections"
        } else {
            "Saved connections"
        };
        let mut el = Self::section(title, cx);
        let mut count = 0;
        for p in s
            .profiles
            .iter()
            .filter(|p| p.hotspot == hotspot && kind.is_none_or(|k| k == p.kind))
        {
            count += 1;
            let applicable = s
                .rows
                .iter()
                .filter(|r| r.connection == p.path && r.uuid == p.uuid && r.kind == p.kind)
                .collect::<Vec<_>>();
            let mut subtitle = format!(
                "{} · {} · {}",
                if p.multiple {
                    "Multiple activations"
                } else {
                    Self::connection_status(p.state)
                },
                match p.shared {
                    Some(true) => "All users",
                    Some(false) => "Restricted profile",
                    None => "Ownership unknown",
                },
                match p.autoconnect {
                    Some(true) => "Automatic connection on",
                    Some(false) => "Automatic connection off",
                    None => "Automatic connection control unavailable",
                }
            );
            if p.kind == Type::Vpn && !p.status.is_empty() {
                subtitle.push_str(&format!(" · {}", p.status));
            }
            let device = if hotspot {
                s.hotspot.supported.then(|| s.hotspot.device.clone())
            } else if p.kind == Type::Vpn {
                None
            } else if applicable.len() == 1 {
                Some(applicable[0].device.clone())
            } else {
                None
            };
            if p.active.is_none() && !p.multiple {
                if let Some(d) = device.as_ref() {
                    match Self::replacement(s, d) {
                        Ok(Some(r)) => subtitle.push_str(&format!(" · Replaces {}", r.label())),
                        Err(()) => subtitle
                            .push_str(" · Adapter not ready or active profile scope unknown"),
                        _ => {}
                    }
                }
            }
            let mut row = Self::row(Self::line(p.name.clone(), subtitle, cx), cx);
            if let Some(b) = self.profile_disconnect("profile", s, p, w, cx) {
                row = row.child(b);
            } else if p.active.is_none() && !p.multiple && (p.kind == Type::Vpn || device.is_some())
            {
                row = row.child(self.profile_activation("profile", s, p, device, w, cx));
            }
            el = el.child(row);
            if p.state == 2 {
                if let Some(r) = applicable.iter().find(|r| r.active_state == 2) {
                    el = el.child(Self::details(r, cx));
                }
            }
            let mut edits = div().flex().gap(px(8.));
            if p.can_edit && !hotspot {
                if let Some(auto) = p.autoconnect {
                    let identity = Identity::of(&s.owner, p);
                    edits = edits.child(self.button(
                        format!("auto:{}", p.path),
                        if auto {
                            "Disable auto-connect"
                        } else {
                            "Enable auto-connect"
                        },
                        self.controls(),
                        w,
                        cx,
                        move |this, _, cx| {
                            this.send(
                                Command::AutoConnect {
                                    identity: identity.clone(),
                                    enabled: !auto,
                                },
                                cx,
                            )
                        },
                    ));
                }
            }
            let id = Identity::of(&s.owner, p);
            let selected = self.forget.as_ref() == Some(&id);
            if selected {
                edits = edits
                    .child(self.button(
                        format!("confirm-forget:{}", p.path),
                        "Confirm forget",
                        !self.busy
                            && s.can_mutate
                            && p.can_edit
                            && p.active.is_none()
                            && !p.multiple,
                        w,
                        cx,
                        move |this, _, cx| {
                            this.forget = None;
                            this.send(
                                Command::Forget {
                                    identity: id.clone(),
                                },
                                cx,
                            );
                        },
                    ))
                    .child(self.button(
                        format!("cancel-forget:{}", p.path),
                        "Cancel",
                        !self.busy,
                        w,
                        cx,
                        |this, _, cx| {
                            this.forget = None;
                            cx.notify();
                        },
                    ));
                el=el.child("Forgetting removes this exact saved profile (including saved credentials) from NetworkManager for its permitted users.");
            } else if p.can_edit {
                edits = edits.child(self.button(
                    format!("forget:{}", p.path),
                    "Forget…",
                    self.controls() && p.active.is_none() && !p.multiple,
                    w,
                    cx,
                    move |this, _, cx| {
                        this.forget = Some(id.clone());
                        cx.notify();
                    },
                ));
            }
            if !p.can_edit {
                edits =
                    edits.child("Shared or unverified profile: saved settings are read-only here.");
            }
            el = el.child(edits);
        }
        if count == 0 {
            el = el.child("No matching saved profiles were reported.");
        }
        el
    }
    fn hotspot_form(&self, s: &Data, w: &mut Window, cx: &mut Context<Self>) -> Div {
        let mut el = Self::section("Create a protected hotspot", cx);
        el=el.child("Share the connection using a WPA2 access point. The new NetworkManager profile is private to your local account and its password is saved by NetworkManager. Auto-connect remains off.");
        if !s.hotspot.supported {
            return el.child("No permitted WPA2 access-point adapter was reported.");
        }
        let owner = s.owner.clone();
        let device = s.hotspot.device.clone();
        let Ok(replacement) = Self::replacement(s, &device) else {
            return el
                .child("The adapter's current profile is not known or stable enough to replace.");
        };
        if replacement.as_ref().map(|x| x.active.as_str())
            != s.hotspot.replacement.as_ref().map(|x| x.0.as_str())
        {
            return el.child("The adapter's active connection changed.");
        }
        if let Some(old) = replacement.as_ref() {
            el = el.child(format!(
                "Starting this hotspot will replace {} on its adapter.",
                old.label()
            ));
        }
        el.child(self.hot_field.clone())
            .child(self.password.clone())
            .child(self.button(
                "create-hotspot",
                "Start hotspot & save",
                self.controls() && s.can_save,
                w,
                cx,
                move |this, w, cx| {
                    let name = this.hot_name.read(cx).value().to_string();
                    let password = this.password.read(cx).field.text().to_owned();
                    this.clear_secret(w, cx);
                    this.send(
                        Command::Hotspot {
                            owner: owner.clone(),
                            device: device.clone(),
                            replacement: replacement.clone(),
                            name,
                            password,
                        },
                        cx,
                    );
                },
            ))
            .child(self.button(
                "clear-hotspot-secret",
                "Clear password",
                !self.busy,
                w,
                cx,
                |this, w, cx| {
                    this.clear_secret(w, cx);
                    cx.notify();
                },
            ))
    }
}
impl Render for NetworkView {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let theme = Theme::current(cx).clone();
        let mut content = div()
            .flex()
            .flex_col()
            .w_full()
            .gap(px(theme.large_spacing as f32))
            .text_color(Rgba::from(theme.text))
            .child(
                div()
                    .rounded(px(theme.medium_radius as f32))
                    .p(px(theme.large_spacing as f32))
                    .text_size(px(theme.font_size() as f32))
                    .bg(Rgba::from(theme.second_background))
                    .child(self.notice.clone()),
            );
        if let Some(s) = self.data.clone() {
            if s.unreadable_profiles > 0 {
                content = content.child(format!(
                    "{} saved profiles could not be read. They are not silently treated as empty.",
                    s.unreadable_profiles
                ));
            }
            if !s.can_mutate {
                content = content.child(
                    "Network changes are available only in an ordinary, non-root desktop session.",
                );
            } else if !s.can_save {
                content=content.child("Private profile creation is unavailable for this account or NetworkManager policy.");
            }
            if self.busy {
                content = content.child(
                    "Leaving this page does not cancel a request already sent to NetworkManager.",
                );
            }
            match self.page{
                Page::Wlan=>{
                    content=content.child(self.radio(&s,w,cx)).child(self.adapters(&s,Some(Type::Wireless),w,cx));
                    if let Some(form)=self.join_form(w,cx){content=content.child(form);}
                    content=content.child(self.wireless_rows(&s,w,cx)).child(self.profiles(&s,Some(Type::Wireless),false,w,cx));
                }
                Page::Ethernet=>content=content.child(self.adapters(&s,Some(Type::Wired),w,cx)).child(self.profiles(&s,Some(Type::Wired),false,w,cx)),
                Page::Vpn=>content=content.child("Connect or disconnect existing NetworkManager VPN or WireGuard profiles. New plugin-specific sign-in and file import are not provided here.").child(self.profiles(&s,Some(Type::Vpn),false,w,cx)),
                Page::Hotspot=>content=content.child(self.hotspot_form(&s,w,cx)).child(self.profiles(&s,None,true,w,cx)),
                _=>{
                    content=content.child(Self::section("Network status",cx).child(match s.networking{Some(true)=>"NetworkManager networking enabled",Some(false)=>"NetworkManager networking disabled",None=>"Networking state unavailable"}))
                        .child(self.adapters(&s,None,w,cx))
                        .child(self.profiles(&s,None,false,w,cx));
                }
            }
        } else {
            content=content.child(Self::section("NetworkManager",cx).child("Waiting for a verified network snapshot. Controls are unavailable until the service responds."));
        }
        content
    }
}
