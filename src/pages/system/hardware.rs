// SPDX-License-Identifier: BSD-3-Clause
//! Real hardware/service clients only. No compositor preferences, automatic
//! pairing agent registration, speculative audio values or direct sysfs writes.
use super::{
    Action, AudioIdentity, Control, Row, Snapshot, safe_text,
    worker::{Owner, RequestGate, Source},
};
use crate::navigation::Page;
use lawn_clients::{
    audio::{Kind, Session},
    bluez::{BluetoothObject, Manager as BluetoothManager},
    fprint::{self, Finger, Reader},
    powerprofiles::{self, PowerProfiles},
    upower::{self, Device},
};
use lawn_toolkit::base::{
    dbus::Connection,
    dbus_types::{OwnedObjectPath, VariantMap},
    event_loop::EventLoop,
    signal::Subscription,
};
use std::{
    cell::{Cell, RefCell},
    rc::{Rc, Weak},
    time::{Duration, Instant},
};

pub(super) fn create(page: Page, ev: &Rc<EventLoop>) -> Option<Rc<dyn Source>> {
    match page {
        Page::Bluetooth => Some(Rc::new(Bluetooth::new(ev))),
        Page::Sound => Some(Audio::new(ev)),
        Page::Battery => Some(Rc::new(Battery::new(ev))),
        Page::Power => Some(Rc::new(Power::new(ev))),
        Page::Fingerprint => Some(Rc::new(Fingerprints::new(ev))),
        _ => None,
    }
}

fn changed() -> String {
    "The current device or service state changed.".into()
}

struct Bluetooth {
    ev: Rc<EventLoop>,
    bus: Option<Connection>,
    owner: Owner,
    observed_owner: RefCell<String>,
    model: RefCell<Rc<BluetoothManager>>,
    device_failed: Rc<Cell<bool>>,
    device_failed_sub: RefCell<Subscription>,
    serial: Cell<u64>,
    tokens: RefCell<Vec<(u64, Weak<BluetoothObject>)>>,
}
impl Bluetooth {
    fn new(ev: &Rc<EventLoop>) -> Self {
        let bus = Connection::system().ok();
        let model = BluetoothManager::new(ev, bus.clone());
        let device_failed = Rc::new(Cell::new(false));
        let flag = device_failed.clone();
        let sub = model.device_failed.connect(move |_| flag.set(true));
        Self {
            owner: Owner::new(ev, bus.clone(), lawn_clients::bluez::SERVICE),
            ev: ev.clone(),
            model: RefCell::new(model),
            device_failed,
            device_failed_sub: RefCell::new(sub),
            bus,
            observed_owner: RefCell::default(),
            serial: Cell::new(0),
            tokens: RefCell::new(vec![]),
        }
    }
    fn token(&self, object: &Rc<BluetoothObject>) -> u64 {
        let mut tokens = self.tokens.borrow_mut();
        tokens.retain(|(_, value)| value.strong_count() != 0);
        if let Some((n, _)) = tokens
            .iter()
            .find(|(_, value)| value.upgrade().is_some_and(|o| Rc::ptr_eq(&o, object)))
        {
            return *n;
        }
        let n = self
            .serial
            .get()
            .checked_add(1)
            .expect("local object token");
        self.serial.set(n);
        tokens.push((n, Rc::downgrade(object)));
        n
    }
    fn current(&self, token: u64, path: &str) -> Result<Rc<BluetoothObject>, String> {
        let object = self.model.borrow().object(path).ok_or_else(changed)?;
        if self.token(&object) != token {
            return Err(changed());
        }
        Ok(object)
    }
}
impl Source for Bluetooth {
    fn snapshot(&self) -> Snapshot {
        let Some(owner) = self.owner.current() else {
            if !self.observed_owner.borrow().is_empty() {
                self.observed_owner.borrow_mut().clear();
                self.tokens.borrow_mut().clear();
                self.device_failed.set(false);
            }
            return Snapshot::note(if self.model.borrow().ready() {
                "BlueZ service unavailable."
            } else {
                "Waiting for BlueZ…"
            });
        };
        if self.observed_owner.borrow().as_str() != owner {
            self.observed_owner.replace(owner.clone());
            self.tokens.borrow_mut().clear();
            let model = BluetoothManager::new(&self.ev, self.bus.clone());
            let flag = self.device_failed.clone();
            // Disconnect old owner/model before observing the replacement.
            drop(
                self.device_failed_sub
                    .replace(model.device_failed.connect(move |_| flag.set(true))),
            );
            self.device_failed.set(false);
            self.model.replace(model);
        }
        let model = self.model.borrow();
        let failed = self.device_failed.get() || !model.error_text().is_empty();
        if !model.ready() || !model.operational() {
            return Snapshot::note(if failed {
                "BlueZ reported an operation error; current adapter state is unavailable."
            } else {
                "Waiting for actual Bluetooth adapter state…"
            });
        }
        let mut snapshot = Snapshot::note(if failed {
            "BlueZ reported an operation error. Check the current device state.".into()
        } else if model.hardware_blocked() {
            "Bluetooth is blocked by a physical switch.".to_owned()
        } else {
            "Connect or disconnect previously paired devices. New pairing is not enabled here."
                .to_owned()
        });
        let adapters = model.adapters();
        if adapters.is_empty() {
            snapshot = snapshot.row(Row::new(
                "Bluetooth adapters",
                "No adapter reported by BlueZ.",
            ));
        }
        for adapter in adapters {
            let powered = adapter.powered();
            let token = self.token(&adapter);
            let mut row = Row::new(
                safe_text(adapter.name(), 160),
                if powered { "Powered on" } else { "Powered off" },
            );
            if !adapter.busy() && (powered || !model.hardware_blocked()) {
                row = row.control(Control::new(
                    if powered { "Turn off" } else { "Turn on" },
                    Action::BluetoothPower {
                        owner: owner.clone(),
                        token,
                        path: adapter.path.clone(),
                        enabled: !powered,
                    },
                ));
            }
            snapshot = snapshot.row(row);
        }
        for device in model.devices().into_iter().filter(|d| d.paired()).take(128) {
            let connected = device.connected();
            let token = self.token(&device);
            let mut detail = if connected {
                "Connected".to_owned()
            } else {
                "Paired, disconnected".to_owned()
            };
            if device.busy() {
                detail = "Working…".into();
            }
            let mut row = Row::new(safe_text(device.name(), 160), detail);
            if !device.busy() && !device.blocked() && model.enabled() {
                row = row.control(Control::new(
                    if connected { "Disconnect" } else { "Connect" },
                    Action::BluetoothConnect {
                        owner: owner.clone(),
                        token,
                        path: device.path.clone(),
                        connected: !connected,
                    },
                ));
            }
            snapshot = snapshot.row(row);
        }
        snapshot
    }
    fn request(&self, action: Action, gate: &RequestGate<'_>) -> Result<String, String> {
        let model = self.model.borrow();
        if !model.operational() {
            return Err(changed());
        }
        match action {
            Action::BluetoothPower {
                owner,
                token,
                path,
                enabled,
            } => {
                self.owner.exact(&owner)?;
                if self.observed_owner.borrow().as_str() != owner {
                    return Err(changed());
                }
                let adapter = self.current(token, &path)?;
                if !adapter.is_adapter()
                    || adapter.busy()
                    || adapter.powered() == enabled
                    || (enabled && model.hardware_blocked())
                {
                    return Err(changed());
                }
                gate.require_open()?;
                self.device_failed.set(false);
                model.clear_error();
                adapter.set_powered(enabled);
            }
            Action::BluetoothConnect {
                owner,
                token,
                path,
                connected,
            } => {
                self.owner.exact(&owner)?;
                if self.observed_owner.borrow().as_str() != owner {
                    return Err(changed());
                }
                let device = self.current(token, &path)?;
                if !device.is_device()
                    || !device.paired()
                    || device.blocked()
                    || device.busy()
                    || device.connected() == connected
                    || !model.enabled()
                {
                    return Err(changed());
                }
                gate.require_open()?;
                self.device_failed.set(false);
                model.clear_error();
                if connected {
                    device.connect_to_device()
                } else {
                    device.disconnect_from_device()
                }
            }
            _ => return Err(changed()),
        }
        Ok("Bluetooth request submitted; waiting for BlueZ observation.".into())
    }
}

// One native Framework PipeWire session, one readiness watch; never
// dispatch periodically while connected. Same EventLoop owner as view.
struct Audio {
    ev: Rc<EventLoop>,
    session: RefCell<Session>,
    watch: Cell<Option<u64>>,
    timer: Cell<Option<u64>>,
    generation: Cell<u64>,
    error: RefCell<String>,
}
impl Audio {
    fn new(ev: &Rc<EventLoop>) -> Rc<Self> {
        let audio = Rc::new(Self {
            ev: ev.clone(),
            session: RefCell::new(Session::new(None)),
            watch: Cell::new(None),
            timer: Cell::new(None),
            generation: Cell::new(0),
            error: RefCell::new(String::new()),
        });
        audio.dispatch(0);
        audio
    }
    fn unwatch(&self) {
        if let Some(id) = self.watch.take() {
            self.ev.unwatch(id);
        }
    }
    fn stop_timer(&self) {
        if let Some(id) = self.timer.take() {
            self.ev.stop_timer(id);
        }
    }
    fn reconnect(self: &Rc<Self>, delay: Duration) {
        self.stop_timer();
        let weak = Rc::downgrade(self);
        match self
            .ev
            .start_timer(delay.max(Duration::from_millis(10)), false, move |_| {
                if let Some(audio) = weak.upgrade() {
                    audio.timer.set(None);
                    audio.dispatch(0);
                }
            }) {
            Ok(id) => self.timer.set(Some(id)),
            Err(_) => {
                self.error
                    .replace("PipeWire retry timer unavailable.".into());
            }
        }
    }
    fn reset(self: &Rc<Self>, reason: String) {
        self.unwatch();
        self.session.replace(Session::new(None));
        self.error.replace(reason);
        self.reconnect(Duration::from_secs(1));
    }
    fn dispatch(self: &Rc<Self>, flags: u32) {
        self.stop_timer();
        if flags & (libc::EPOLLHUP | libc::EPOLLERR) as u32 != 0 {
            self.reset("PipeWire connection closed.".into());
            return;
        }
        let result = self.session.borrow_mut().dispatch(Duration::ZERO);
        let connected = self.session.borrow().backend().is_some();
        if !connected {
            self.unwatch();
            self.error.replace("PipeWire unavailable.".into());
            let retry = self
                .session
                .borrow()
                .retry_at()
                .unwrap_or_else(Instant::now);
            self.reconnect(retry.saturating_duration_since(Instant::now()));
            return;
        }
        if result.is_err() {
            self.reset("PipeWire dispatch failed.".into());
            return;
        }
        if self.watch.get().is_none() {
            let weak = Rc::downgrade(self);
            let watch = {
                let session = self.session.borrow();
                let Some(backend) = session.backend() else {
                    return;
                };
                self.ev.watch(
                    backend.readiness_fd(),
                    libc::EPOLLIN as u32,
                    move |_, flags| {
                        if let Some(audio) = weak.upgrade() {
                            audio.dispatch(flags);
                        }
                    },
                )
            };
            match watch {
                Ok(id) => {
                    self.watch.set(Some(id));
                    self.generation.set(
                        self.generation
                            .get()
                            .checked_add(1)
                            .expect("audio connection generation"),
                    );
                }
                Err(_) => {
                    self.reset("PipeWire readiness watch unavailable.".into());
                    return;
                }
            }
        }
        self.error.replace(String::new());
    }
    fn identity(&self, node: &lawn_clients::audio::AudioObject) -> AudioIdentity {
        AudioIdentity {
            generation: self.generation.get(),
            id: node.id,
            serial: node.property("object.serial").to_owned(),
            kind: node.kind,
        }
    }
}
impl Drop for Audio {
    fn drop(&mut self) {
        self.unwatch();
        self.stop_timer();
    }
}
impl Source for Audio {
    fn snapshot(&self) -> Snapshot {
        let session = self.session.borrow();
        let Some(backend) = session.backend() else {
            return Snapshot::note(if self.error.borrow().is_empty() {
                "Connecting to PipeWire…".into()
            } else {
                self.error.borrow().clone()
            });
        };
        let registry = backend.snapshot();
        let mut snapshot = Snapshot::note(
            "Actual PipeWire input and output. Volume changes use five-percent steps; no amplification beyond 100%.",
        );
        for (kind, title) in [(Kind::Sink, "Output"), (Kind::Source, "Input")] {
            let default = registry.default_node(kind).map(|n| n.id);
            let nodes = registry.by_kind(kind).take(128).collect::<Vec<_>>();
            if nodes.is_empty() {
                snapshot = snapshot.row(Row::new(title, "No device reported."));
            }
            for node in nodes {
                let name = if node.description().is_empty() {
                    node.name()
                } else {
                    node.description()
                };
                let identity = self.identity(node);
                let mut detail = if default == Some(node.id) {
                    "Default device".to_owned()
                } else {
                    "Available device".to_owned()
                };
                let valid_volume = !node.volumes.is_empty()
                    && node.volumes.iter().all(|v| v.is_finite() && *v >= 0.0);
                let percent = if valid_volume {
                    Some((node.volume() * 100.0).round().clamp(0.0, u16::MAX as f64) as u16)
                } else {
                    None
                };
                if let Some(p) = percent {
                    detail.push_str(&format!(
                        " · {p}% · {}",
                        if node.muted { "Muted" } else { "Unmuted" }
                    ));
                } else {
                    detail.push_str(" · Volume not reported");
                }
                let mut row = Row::new(format!("{title}: {}", safe_text(name, 160)), detail);
                if !identity.serial.is_empty() {
                    if let Some(p) = percent.filter(|_| node.writable) {
                        if p > 0 {
                            row = row.control(Control::new(
                                if p > 155 { "Decrease volume" } else { "− 5%" },
                                Action::AudioVolume {
                                    target: identity.clone(),
                                    percent: p.saturating_sub(5).min(150),
                                },
                            ));
                        }
                        if p < 100 {
                            row = row.control(Control::new(
                                "+ 5%",
                                Action::AudioVolume {
                                    target: identity.clone(),
                                    percent: p.saturating_add(5).min(100),
                                },
                            ));
                        }
                        row = row.control(Control::new(
                            if node.muted { "Unmute" } else { "Mute" },
                            Action::AudioMute {
                                target: identity.clone(),
                                muted: !node.muted,
                            },
                        ));
                    }
                    if default != Some(node.id) {
                        row = row
                            .control(Control::new("Set default", Action::AudioDefault(identity)));
                    }
                }
                snapshot = snapshot.row(row);
            }
        }
        snapshot
    }
    fn request(&self, action: Action, gate: &RequestGate<'_>) -> Result<String, String> {
        let target = match &action {
            Action::AudioVolume { target, .. }
            | Action::AudioMute { target, .. }
            | Action::AudioDefault(target) => target,
            _ => return Err(changed()),
        };
        let session = self.session.borrow();
        let backend = session.backend().ok_or_else(changed)?;
        let registry = backend.snapshot();
        let node = registry.objects.get(&target.id).ok_or_else(changed)?;
        if &self.identity(node) != target || target.serial.is_empty() {
            return Err(changed());
        }
        let result = match action {
            Action::AudioVolume { percent, .. } => {
                if !node.writable
                    || node.volumes.is_empty()
                    || !node.volumes.iter().all(|x| x.is_finite() && *x >= 0.0)
                {
                    return Err(changed());
                }
                let current = (node.volume() * 100.0).round();
                if percent > 100 && (percent > 150 || f64::from(percent) >= current) {
                    return Err(changed());
                }
                gate.require_open()?;
                backend.set_volume(node.id, f64::from(percent) / 100.0)
            }
            Action::AudioMute { muted, .. } if node.writable => {
                gate.require_open()?;
                backend.set_muted(node.id, muted)
            }
            Action::AudioDefault(_) => {
                gate.require_open()?;
                backend.set_default(node.id, true)
            }
            _ => return Err(changed()),
        };
        result.map_err(|_| "PipeWire rejected the request.")?;
        Ok("Audio request submitted; waiting for PipeWire observation.".into())
    }
}

fn value<T: TryFrom<lawn_toolkit::base::dbus_types::Variant>>(
    map: &VariantMap,
    key: &str,
) -> Option<T> {
    map.get(key)?.try_clone().ok()?.try_into().ok()
}
fn charge_state(map: &VariantMap) -> &'static str {
    match value::<u32>(map, "State") {
        Some(1) => "Charging",
        Some(2) => "Discharging",
        Some(3) => "Empty",
        Some(4) => "Fully charged",
        Some(5) => "Pending charge",
        Some(6) => "Pending discharge",
        _ => "State not reported",
    }
}
struct Battery {
    ev: Rc<EventLoop>,
    bus: Option<Connection>,
    owner: Owner,
    observed_owner: RefCell<String>,
    display: RefCell<Rc<Device>>,
    devices: RefCell<Vec<Rc<Device>>>,
    error: RefCell<String>,
}
impl Battery {
    fn new(ev: &Rc<EventLoop>) -> Self {
        let bus = Connection::system().ok();
        Self {
            ev: ev.clone(),
            owner: Owner::new(ev, bus.clone(), upower::SERVICE),
            display: RefCell::new(Device::new(ev, upower::DISPLAY_DEVICE, bus.clone())),
            bus,
            observed_owner: RefCell::new(String::new()),
            devices: RefCell::new(vec![]),
            error: RefCell::new(String::new()),
        }
    }
    fn enumerate(&self, owner: &str) -> Result<(), String> {
        let bus = self.owner.exact(owner)?;
        let p = bus.proxy(owner, upower::PATH, upower::SERVICE);
        let paths: Vec<OwnedObjectPath> = p
            .call_blocking("EnumerateDevices", &())
            .map_err(|_| "System service request failed or authorization was denied.")?;
        if paths.len() > 128 {
            return Err("Too many UPower objects.".into());
        }
        let devices = paths
            .into_iter()
            .filter(|p| p.as_str().starts_with("/org/freedesktop/UPower/devices/"))
            .map(|p| Device::new(&self.ev, p.as_str(), self.bus.clone()))
            .collect();
        self.devices.replace(devices);
        Ok(())
    }
    fn check_owner(&self, owner: &str) {
        if self.observed_owner.borrow().as_str() != owner {
            self.observed_owner.replace(owner.into());
            self.display.replace(Device::new(
                &self.ev,
                upower::DISPLAY_DEVICE,
                self.bus.clone(),
            ));
            self.devices.borrow_mut().clear();
            self.error
                .replace(self.enumerate(owner).err().unwrap_or_default());
        }
    }
}
impl Source for Battery {
    fn snapshot(&self) -> Snapshot {
        let Some(owner) = self.owner.current() else {
            return Snapshot::note("UPower unavailable.");
        };
        self.check_owner(&owner);
        let mut s = Snapshot::note(self.error.borrow().clone());
        let display = self.display.borrow();
        if display.is_ready() {
            let props = display.properties();
            if value::<u32>(&props, "Type") == Some(2)
                && value::<bool>(&props, "IsPresent") == Some(true)
            {
                let charge = value::<f64>(&props, "Percentage")
                    .filter(|v| v.is_finite() && (0.0..=100.0).contains(v));
                let details =
                    charge.map_or_else(|| "Charge not reported".into(), |p| format!("{p:.0}%"));
                s = s.row(Row::new(
                    "Battery charge",
                    format!("{details} · {}", charge_state(&props)),
                ));
            } else {
                s = s.row(Row::new("Battery charge", "No present battery reported."));
            }
        } else {
            s = s.row(Row::new("Battery charge", "Reading UPower state…"));
        }
        for device in self.devices.borrow().iter() {
            if !device.is_ready() {
                continue;
            }
            let props = device.properties();
            if value::<u32>(&props, "Type") != Some(2)
                || value::<bool>(&props, "IsPresent") != Some(true)
            {
                continue;
            }
            let name = value::<String>(&props, "Model")
                .filter(|s| !s.is_empty())
                .unwrap_or("Battery".into());
            let native_path = value::<String>(&props, "NativePath").unwrap_or_default();
            let serial = value::<String>(&props, "Serial");
            let mut row = Row::new(safe_text(name, 160), charge_state(&props));
            if !native_path.is_empty()
                && native_path.len() <= 4096
                && serial.as_ref().is_none_or(|s| s.len() <= 512)
                && device.charge_threshold_supported()
                && value::<bool>(&props, "ChargeThresholdEnabled").is_some()
            {
                let enabled = device.charge_threshold_enabled();
                row = row.control(Control::new(
                    if enabled {
                        "Disable charge limit"
                    } else {
                        "Enable charge limit"
                    },
                    Action::BatteryThreshold {
                        owner: owner.clone(),
                        path: device.path().into(),
                        native_path,
                        serial,
                        enabled: !enabled,
                    },
                ));
            }
            s = s.row(row);
        }
        s.row(Row::new("Devices","Read actual UPower batteries. Desktop battery icon preferences are not managed here.")
            .control(Control::new("Refresh",Action::BatteryRefresh{owner})))
    }
    fn request(&self, action: Action, gate: &RequestGate<'_>) -> Result<String, String> {
        match action {
            Action::BatteryRefresh { owner } => {
                self.enumerate(&owner)?;
                self.error.replace(String::new());
                Ok("Battery inventory requested.".into())
            }
            Action::BatteryThreshold {
                owner,
                path,
                native_path,
                serial,
                enabled,
            } => {
                let bus = self.owner.exact(&owner)?;
                let d = self
                    .devices
                    .borrow()
                    .iter()
                    .find(|d| d.path() == path)
                    .cloned()
                    .ok_or_else(changed)?;
                if !d.is_ready()
                    || !d.charge_threshold_supported()
                    || d.charge_threshold_enabled() == enabled
                    || native_path.is_empty()
                    || value::<String>(&d.properties(), "NativePath").as_deref()
                        != Some(native_path.as_str())
                    || value::<String>(&d.properties(), "Serial") != serial
                {
                    return Err(changed());
                }
                // Same Toolkit D-Bus transport, pinned actual owner. Fresh
                // actual supported capability/readback rather than guessing.
                let mut p = bus.proxy(&owner, &path, "org.freedesktop.UPower.Device");
                p.set_timeout(Duration::from_secs(120));
                p.set_interactive_authorization_allowed(true);
                let props = async_io::block_on(p.get_all())
                    .map_err(|_| "System service request failed or authorization was denied.")?;
                if value::<u32>(&props, "Type") != Some(2)
                    || value::<bool>(&props, "IsPresent") != Some(true)
                    || value::<bool>(&props, "ChargeThresholdSupported") != Some(true)
                    || value::<bool>(&props, "ChargeThresholdEnabled") != Some(!enabled)
                    || value::<String>(&props, "NativePath").as_deref()
                        != Some(native_path.as_str())
                    || value::<String>(&props, "Serial") != serial
                {
                    return Err(changed());
                }
                // Reconfirm original owner, then no slow preflight after the final page/credential check.
                self.owner.exact(&owner)?;
                gate.require_open()?;
                let _: () = p
                    .call_blocking("EnableChargeThreshold", &(enabled,))
                    .map_err(|_| "System service request failed or authorization was denied.")?;
                self.owner.exact(&owner)?;
                let actual: bool = bool::try_from(
                    async_io::block_on(p.get_property("ChargeThresholdEnabled")).map_err(
                        |_| "System service request failed or authorization was denied.",
                    )?,
                )
                .map_err(|_| "Threshold readback unavailable.")?;
                Ok(format!(
                    "UPower reports charge limit {}.",
                    if actual { "enabled" } else { "disabled" }
                ))
            }
            _ => Err(changed()),
        }
    }
}

struct Power {
    owner: Owner,
    model: RefCell<Rc<PowerProfiles>>,
    ev: Rc<EventLoop>,
    bus: Option<Connection>,
    observed_owner: RefCell<String>,
}
impl Power {
    fn new(ev: &Rc<EventLoop>) -> Self {
        let bus = Connection::system().ok();
        Self {
            owner: Owner::new(ev, bus.clone(), powerprofiles::SERVICE),
            model: RefCell::new(PowerProfiles::new(ev, bus.clone())),
            ev: ev.clone(),
            bus,
            observed_owner: RefCell::default(),
        }
    }
}
impl Source for Power {
    fn snapshot(&self) -> Snapshot {
        let Some(owner) = self.owner.current() else {
            return Snapshot::note("Power profiles service unavailable.");
        };
        if self.observed_owner.borrow().as_str() != owner {
            self.observed_owner.replace(owner.clone());
            self.model
                .replace(PowerProfiles::new(&self.ev, self.bus.clone()));
        }
        let m = self.model.borrow();
        if !m.is_ready() {
            return Snapshot::note("Reading available power profiles…");
        }
        let active = m.active_profile();
        let profiles = m.profiles();
        if active.is_empty() || profiles.is_empty() {
            return Snapshot::note("Power profiles not reported.");
        }
        let mut s=Snapshot::note("Power Profiles Daemon only. Desktop idle and display/sleep policies are not managed here.")
            .row(Row::new("Active profile",safe_text(&active,100)));
        if !m.performance_degraded().is_empty() {
            s = s.row(Row::new(
                "Performance condition",
                "The system reports a performance limitation.",
            ));
        }
        for profile in profiles.into_iter().filter(|p| !p.is_empty()).take(32) {
            if profile != active {
                s = s.row(
                    Row::new(safe_text(&profile, 100), "Available").control(Control::new(
                        "Select",
                        Action::PowerProfile {
                            owner: owner.clone(),
                            profile,
                        },
                    )),
                );
            }
        }
        s
    }
    fn request(&self, action: Action, gate: &RequestGate<'_>) -> Result<String, String> {
        let Action::PowerProfile { owner, profile } = action else {
            return Err(changed());
        };
        let bus = self.owner.exact(&owner)?;
        if !self.model.borrow().profiles().contains(&profile) {
            return Err(changed());
        }
        // Framework's convenience setter is intentionally optimistic. Use
        // the same typed Toolkit transport for this checked real reply and
        // actual readback, not an optimistic local profile change.
        let mut p = bus.proxy(&owner, powerprofiles::PATH, powerprofiles::SERVICE);
        p.set_interactive_authorization_allowed(true);
        p.set_timeout(Duration::from_secs(120));
        let value = lawn_toolkit::base::dbus_types::Variant::from(zbus_string(&profile));
        gate.require_open()?;
        async_io::block_on(p.set_property("ActiveProfile", &value))
            .map_err(|_| "System service request failed or authorization was denied.")?;
        self.owner.exact(&owner)?;
        let actual = String::try_from(
            async_io::block_on(p.get_property("ActiveProfile"))
                .map_err(|_| "System service request failed or authorization was denied.")?,
        )
        .map_err(|_| "Power profile readback unavailable.")?;
        Ok(format!(
            "Power Profiles Daemon reports: {}.",
            safe_text(actual, 100)
        ))
    }
}
fn zbus_string(s: &str) -> lawn_toolkit::base::dbus::zvariant::Str<'static> {
    lawn_toolkit::base::dbus::zvariant::Str::from(s.to_owned())
}

// Framework's reader can safely list enrollment metadata, but its current
// Claim/EnrollStart/Stop/Release chain resolves the well-known service
// repeatedly. Do not offer a biometric mutation until that chain retains
// the exact original device and service owner.
struct Fingerprints {
    ev: Rc<EventLoop>,
    bus: Option<Connection>,
    owner: Owner,
    observed_owner: RefCell<String>,
    reader: RefCell<Rc<Reader>>,
}
impl Fingerprints {
    fn new(ev: &Rc<EventLoop>) -> Self {
        let bus = Connection::system().ok();
        Self {
            owner: Owner::new(ev, bus.clone(), fprint::SERVICE),
            reader: RefCell::new(Reader::new(ev, bus.clone())),
            ev: ev.clone(),
            bus,
            observed_owner: RefCell::default(),
        }
    }
}
impl Source for Fingerprints {
    fn snapshot(&self) -> Snapshot {
        let Some(owner) = self.owner.current() else {
            return Snapshot::note("Fingerprint service unavailable.");
        };
        if self.observed_owner.borrow().as_str() != owner {
            self.observed_owner.replace(owner);
            self.reader.replace(Reader::new(&self.ev, self.bus.clone()));
        }
        let reader = self.reader.borrow();
        if !reader.is_ready() {
            return Snapshot::note("Reading fingerprint device status…");
        }
        if !reader.is_available() {
            return Snapshot::note("No fingerprint reader reported by fprintd.");
        }
        let mut s=Snapshot::note("Read-only fingerprint information. Enrollment and removal are not available in this release; Settings never stores biometric data.")
            .row(Row::new("Fingerprint reader",safe_text(reader.name(),180)));
        // Framework marks the lookup listed even on an error. Only an
        // actual successful list (including genuine NoEnrolledPrints) can
        // justify "Not enrolled".
        if let Some(status) =
            finger_list_unavailable(reader.is_listed(), !reader.list_error().is_empty())
        {
            return s.row(Row::new("Enrolled fingerprints", status));
        }
        let enrolled = reader.enrolled();
        for finger in fprint::FINGERS {
            s = s.row(Row::new(
                finger_label(finger),
                if enrolled.contains(&finger) {
                    "Enrolled"
                } else {
                    "Not enrolled"
                },
            ));
        }
        s
    }
    fn request(&self, _: Action, _: &RequestGate<'_>) -> Result<String, String> {
        Err(changed())
    }
}
fn finger_label(f: Finger) -> &'static str {
    match f {
        Finger::LeftThumb => "Left thumb",
        Finger::LeftIndex => "Left index finger",
        Finger::LeftMiddle => "Left middle finger",
        Finger::LeftRing => "Left ring finger",
        Finger::LeftLittle => "Left little finger",
        Finger::RightThumb => "Right thumb",
        Finger::RightIndex => "Right index finger",
        Finger::RightMiddle => "Right middle finger",
        Finger::RightRing => "Right ring finger",
        Finger::RightLittle => "Right little finger",
    }
}

fn finger_list_unavailable(listed: bool, reported_error: bool) -> Option<&'static str> {
    if reported_error {
        Some("fprintd did not return the enrollment list.")
    } else if !listed {
        Some("Reading enrollment status…")
    } else {
        None
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn listed_error_is_not_an_empty_successful_fingerprint_list() {
        assert!(finger_list_unavailable(true, true).is_some());
        assert!(finger_list_unavailable(false, false).is_some());
        assert!(finger_list_unavailable(false, true).is_some());
        assert_eq!(finger_list_unavailable(true, false), None);
    }
}
