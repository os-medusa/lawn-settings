// SPDX-License-Identifier: BSD-3-Clause
//! Mouse and touchpad preferences are owned by Lawn Compositor's session
//! services. The view observes their real state and submits typed requests
//! to the exact current owner; it never edits compositor configuration files.
use super::{
    Action, Control, Row, Snapshot,
    worker::{Owner, RequestGate, Source},
};
use crate::navigation::Page;
use futures_lite::StreamExt;
use lawn_toolkit::base::{
    dbus::{Connection, Proxy, Slot},
    dbus_types::VariantMap,
    event_loop::EventLoop,
};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    rc::Rc,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Device {
    Mouse,
    Touchpad,
}
impl Device {
    fn service(self) -> &'static str {
        match self {
            Self::Mouse => "ru.medusium.lawn.Mouse1",
            Self::Touchpad => "ru.medusium.lawn.Touchpad1",
        }
    }
    fn path(self) -> &'static str {
        match self {
            Self::Mouse => "/ru/medusium/lawn/Mouse",
            Self::Touchpad => "/ru/medusium/lawn/Touchpad",
        }
    }
    fn title(self) -> &'static str {
        match self {
            Self::Mouse => "Mouse",
            Self::Touchpad => "Touchpad",
        }
    }
    fn flags(self) -> &'static [Flag] {
        match self {
            Self::Mouse => &[Flag::LeftHanded, Flag::NaturalScroll, Flag::Acceleration],
            Self::Touchpad => &[
                Flag::Enabled,
                Flag::DisableWithMouse,
                Flag::DisableWhileTyping,
                Flag::TapToClick,
                Flag::TapDragging,
                Flag::NaturalScroll,
                Flag::TwoFingerSecondaryClick,
            ],
        }
    }
    fn ranges(self) -> &'static [Range] {
        match self {
            Self::Mouse => &[Range::PointerAcceleration],
            Self::Touchpad => &[Range::PointerAcceleration, Range::ScrollSpeed],
        }
    }
    fn proxy(self, bus: &Connection, owner: &str) -> Proxy {
        let mut proxy = bus.proxy(owner, self.path(), self.service());
        proxy.set_timeout(Duration::from_secs(3));
        proxy
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Flag {
    LeftHanded,
    NaturalScroll,
    Acceleration,
    Enabled,
    DisableWithMouse,
    DisableWhileTyping,
    TapToClick,
    TapDragging,
    TwoFingerSecondaryClick,
}
impl Flag {
    fn property(self) -> &'static str {
        match self {
            Self::LeftHanded => "leftHanded",
            Self::NaturalScroll => "naturalScroll",
            Self::Acceleration => "acceleration",
            Self::Enabled => "enabled",
            Self::DisableWithMouse => "disableWithMouse",
            Self::DisableWhileTyping => "disableWhileTyping",
            Self::TapToClick => "tapToClick",
            Self::TapDragging => "tapDragging",
            Self::TwoFingerSecondaryClick => "twoFingerSecondaryClick",
        }
    }
    fn setter(self) -> &'static str {
        match self {
            Self::LeftHanded => "setLeftHanded",
            Self::NaturalScroll => "setNaturalScroll",
            Self::Acceleration => "setAcceleration",
            Self::Enabled => "setEnabled",
            Self::DisableWithMouse => "setDisableWithMouse",
            Self::DisableWhileTyping => "setDisableWhileTyping",
            Self::TapToClick => "setTapToClick",
            Self::TapDragging => "setTapDragging",
            Self::TwoFingerSecondaryClick => "setTwoFingerSecondaryClick",
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::LeftHanded => "Left-handed buttons",
            Self::NaturalScroll => "Natural scrolling",
            Self::Acceleration => "Pointer acceleration profile",
            Self::Enabled => "Touchpad enabled",
            Self::DisableWithMouse => "Disable when a mouse is connected",
            Self::DisableWhileTyping => "Disable while typing",
            Self::TapToClick => "Tap to click",
            Self::TapDragging => "Tap and drag",
            Self::TwoFingerSecondaryClick => "Two-finger secondary click",
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Range {
    PointerAcceleration,
    ScrollSpeed,
}
impl Range {
    fn property(self) -> &'static str {
        match self {
            Self::PointerAcceleration => "pointerAcceleration",
            Self::ScrollSpeed => "scrollSpeed",
        }
    }
    fn setter(self) -> &'static str {
        match self {
            Self::PointerAcceleration => "setPointerAcceleration",
            Self::ScrollSpeed => "setScrollSpeed",
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::PointerAcceleration => "Pointer speed",
            Self::ScrollSpeed => "Scroll speed",
        }
    }
    pub(super) fn bounds(self) -> (f64, f64, f64) {
        match self {
            Self::PointerAcceleration => (-1., 1., 0.1),
            Self::ScrollSpeed => (0.1, 2., 0.1),
        }
    }
    fn valid(self, value: f64) -> bool {
        let (low, high, _) = self.bounds();
        value.is_finite() && (low..=high).contains(&value)
    }
    pub(super) fn display(self, value: f64) -> String {
        match self {
            Self::PointerAcceleration => format!("{:+.0}%", value * 100.),
            Self::ScrollSpeed => format!("{value:.2}"),
        }
    }
}
/// f64 bit patterns retain the exact observed value for the stale-state
/// check. Values are decoded and range-checked before being submitted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Change {
    Toggle {
        flag: Flag,
        expected: bool,
    },
    Adjust {
        range: Range,
        expected: u64,
        target: Option<u64>,
    },
}
impl Change {
    pub(super) fn range(self) -> Option<(Range, f64)> {
        match self {
            Self::Adjust {
                range,
                expected,
                target: None,
            } => Some((range, f64::from_bits(expected))),
            _ => None,
        }
    }
    pub(super) fn with_value(self, value: f64) -> Option<Self> {
        match self {
            Self::Adjust {
                range,
                expected,
                target: None,
            } if range.valid(value) => Some(Self::Adjust {
                range,
                expected,
                target: Some(value.to_bits()),
            }),
            _ => None,
        }
    }
    pub(super) fn matches_offer(self, offer: Self) -> bool {
        match (self, offer) {
            (Self::Toggle { .. }, Self::Toggle { .. }) => self == offer,
            (
                Self::Adjust {
                    range,
                    expected,
                    target: Some(target),
                },
                Self::Adjust {
                    range: r,
                    expected: e,
                    target: None,
                },
            ) => range == r && expected == e && range.valid(f64::from_bits(target)),
            _ => false,
        }
    }
}
#[derive(Clone, Debug, PartialEq, Eq)]
struct Observed {
    available: bool,
    flags: BTreeMap<Flag, bool>,
    ranges: BTreeMap<Range, u64>,
}
impl Observed {
    fn read(device: Device, props: &VariantMap) -> Result<Self, String> {
        let bool_prop = |key: &str| props.get(key).and_then(|v| bool::try_from(v).ok());
        let available =
            bool_prop("available").ok_or("Compositor did not report device availability.")?;
        let flags = device
            .flags()
            .iter()
            .filter_map(|&flag| {
                if flag == Flag::TwoFingerSecondaryClick
                    && bool_prop("secondaryClickConfigurable") != Some(true)
                {
                    return None;
                }
                Some((flag, bool_prop(flag.property())?))
            })
            .collect();
        let ranges = device
            .ranges()
            .iter()
            .filter_map(|&range| {
                let value = f64::try_from(props.get(range.property())?.try_clone().ok()?).ok()?;
                range.valid(value).then_some((range, value.to_bits()))
            })
            .collect();
        Ok(Self {
            available,
            flags,
            ranges,
        })
    }
    fn permits(&self, change: Change) -> bool {
        self.available
            && match change {
                Change::Toggle { flag, expected } => self.flags.get(&flag) == Some(&expected),
                Change::Adjust {
                    range,
                    expected,
                    target: Some(target),
                } => {
                    self.ranges.get(&range) == Some(&expected)
                        && range.valid(f64::from_bits(target))
                }
                _ => false,
            }
    }
    fn confirms(&self, change: Change) -> bool {
        self.available
            && match change {
                Change::Toggle { flag, expected } => self.flags.get(&flag) == Some(&!expected),
                Change::Adjust {
                    range,
                    target: Some(target),
                    ..
                } => self.ranges.get(&range) == Some(&target),
                _ => false,
            }
    }
    fn snapshot(&self, device: Device, owner: &str) -> Snapshot {
        let page = Snapshot::note(if self.available {
            "Changes are reported by the compositor; hardware capabilities vary."
        } else {
            "No matching input device is currently reported by the compositor."
        })
        .row(
            Row::new(
                device.title(),
                if self.available {
                    "Available"
                } else {
                    "Unavailable"
                },
            )
            .control(Control::new("Refresh", Action::RefreshPointer(device))),
        );
        if !self.available {
            return page;
        }
        let mut page = page;
        for &flag in device.flags() {
            let Some(&value) = self.flags.get(&flag) else {
                continue;
            };
            let action = Action::Pointer {
                owner: owner.to_owned(),
                device,
                change: Change::Toggle {
                    flag,
                    expected: value,
                },
            };
            let mut control = Control::switch(flag.label(), action, value);
            if value && flag == Flag::Enabled {
                control = control.confirm(
                    "Disable the touchpad? Make sure you have another way to control the pointer.",
                );
            }
            page =
                page.row(Row::new(flag.label(), if value { "On" } else { "Off" }).control(control));
        }
        for &range in device.ranges() {
            let Some(&expected) = self.ranges.get(&range) else {
                continue;
            };
            let action = Action::Pointer {
                owner: owner.to_owned(),
                device,
                change: Change::Adjust {
                    range,
                    expected,
                    target: None,
                },
            };
            page = page.row(
                Row::new(
                    range.label(),
                    format!("Current: {}", range.display(f64::from_bits(expected))),
                )
                .control(Control::range(action)),
            );
        }
        page
    }
}

pub(super) fn create(page: Page, ev: &Rc<EventLoop>) -> Option<Rc<dyn Source>> {
    let device = match page {
        Page::Mouse => Device::Mouse,
        Page::Touchpad => Device::Touchpad,
        _ => return None,
    };
    Some(Rc::new(Pointer::new(device, ev)))
}
struct Watch {
    _slot: Slot,
    alive: Arc<AtomicBool>,
}
struct State {
    owner: String,
    observed: Result<Observed, String>,
    watch: Option<Watch>,
}
struct Pointer {
    device: Device,
    bus: Option<Connection>,
    owner: Owner,
    ev: Rc<EventLoop>,
    dirty: Arc<AtomicBool>,
    state: RefCell<Option<State>>,
}
impl Pointer {
    fn new(device: Device, ev: &Rc<EventLoop>) -> Self {
        let bus = Connection::session().ok();
        Self {
            device,
            bus: bus.clone(),
            owner: Owner::new(ev, bus, device.service()),
            ev: ev.clone(),
            dirty: Arc::new(AtomicBool::new(true)),
            state: RefCell::new(None),
        }
    }
    fn read(&self, owner: &str) -> Result<Observed, String> {
        let bus = self.owner.exact(owner)?;
        let proxy = self.device.proxy(bus, owner);
        let props = async_io::block_on(proxy.get_all())
            .map_err(|_| "Cannot read compositor input preferences.")?;
        self.owner.exact(owner)?;
        Observed::read(self.device, &props)
    }
    fn subscribe(&self, owner: &str) -> Result<Watch, String> {
        let bus = self.owner.exact(owner)?;
        let proxy = self.device.proxy(bus, owner);
        // Install the exact-owner signal match before the first GetAll.
        let mut stream = async_io::block_on(proxy.signals(None))
            .map_err(|_| "Cannot watch compositor input preferences.")?;
        let dirty = self.dirty.clone();
        let wake = self.ev.handle();
        let alive = Arc::new(AtomicBool::new(true));
        let task_alive = alive.clone();
        let slot = bus.spawn(async move {
            while let Some(message) = stream.next().await {
                let member = message.header().member().map(|m| m.as_str().to_owned());
                if member
                    .as_deref()
                    .is_some_and(|name| name.ends_with("Changed"))
                {
                    dirty.store(true, Ordering::Release);
                    let _ = wake.post(|_| {});
                }
            }
            task_alive.store(false, Ordering::Release);
            dirty.store(true, Ordering::Release);
            let _ = wake.post(|_| {});
        });
        Ok(Watch { _slot: slot, alive })
    }
    fn refresh(&self) {
        let Some(owner) = self.owner.current() else {
            self.state.replace(None);
            return;
        };
        let replaced = self
            .state
            .borrow()
            .as_ref()
            .is_none_or(|s| s.owner != owner);
        if replaced {
            self.state.replace(None);
            self.dirty.store(true, Ordering::Release);
        }
        if !self.dirty.swap(false, Ordering::AcqRel) {
            return;
        }
        let needs_signal = self.state.borrow().as_ref().is_none_or(|s| {
            s.watch
                .as_ref()
                .is_none_or(|w| !w.alive.load(Ordering::Acquire))
        });
        if needs_signal {
            match self.subscribe(&owner) {
                Ok(slot) => {
                    self.state.replace(Some(State {
                        owner: owner.clone(),
                        observed: self.read(&owner),
                        watch: Some(slot),
                    }));
                }
                Err(err) => {
                    self.state.replace(Some(State {
                        owner,
                        observed: Err(err),
                        watch: None,
                    }));
                }
            }
        } else {
            let next = self.read(&owner);
            if let Some(state) = self.state.borrow_mut().as_mut() {
                state.observed = next;
            }
        }
    }
    fn cache(&self, owner: &str, observed: Result<Observed, String>) {
        if let Some(state) = self
            .state
            .borrow_mut()
            .as_mut()
            .filter(|s| s.owner == owner)
        {
            state.observed = observed;
        }
    }
}
impl Source for Pointer {
    fn snapshot(&self) -> Snapshot {
        self.refresh();
        let state = self.state.borrow();
        match state.as_ref() {
            Some(State {
                owner,
                observed: Ok(current),
                ..
            }) => current.snapshot(self.device, owner),
            _ => {
                let reason = match state.as_ref() {
                    Some(State {
                        observed: Err(err), ..
                    }) => err.clone(),
                    _ if self.bus.is_none() => "Session D-Bus unavailable.".into(),
                    _ => format!("{} compositor service unavailable.", self.device.title()),
                };
                Snapshot::note(reason).row(
                    Row::new(
                        self.device.title(),
                        "Current input settings are unavailable.",
                    )
                    .control(Control::new("Refresh", Action::RefreshPointer(self.device))),
                )
            }
        }
    }
    fn request(&self, action: Action, gate: &RequestGate<'_>) -> Result<String, String> {
        if action == Action::RefreshPointer(self.device) {
            self.dirty.store(true, Ordering::Release);
            self.refresh();
            return match self.state.borrow().as_ref() {
                Some(State {
                    observed: Ok(_), ..
                }) => Ok("Input preferences refreshed.".into()),
                Some(State {
                    observed: Err(err), ..
                }) => Err(err.clone()),
                None => Err("Compositor input service unavailable.".into()),
            };
        }
        let Action::Pointer {
            owner,
            device,
            change,
        } = action
        else {
            return Err("Unsupported input action.".into());
        };
        if device != self.device {
            return Err("Input device changed.".into());
        }
        let fresh = self.read(&owner);
        self.cache(&owner, fresh.clone());
        let fresh = fresh?;
        if !fresh.permits(change) {
            return Err("Input settings changed. Review the current values.".into());
        }
        let bus = self.owner.exact(&owner)?;
        let proxy = self.device.proxy(bus, &owner);
        gate.require_open()?;
        let result = match change {
            Change::Toggle { flag, expected } => {
                proxy.call_blocking::<_, ()>(flag.setter(), &(!expected,))
            }
            Change::Adjust {
                range,
                target: Some(target),
                ..
            } => proxy.call_blocking::<_, ()>(range.setter(), &(f64::from_bits(target),)),
            _ => return Err("No input value submitted.".into()),
        };
        let observed = self.read(&owner);
        self.cache(&owner, observed.clone());
        if result.is_err() {
            return Err("Compositor rejected or did not confirm the input request.".into());
        }
        if !observed?.confirms(change) {
            return Err("Compositor did not report the requested value.".into());
        }
        Ok("Compositor reports the requested input setting.".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lawn_toolkit::base::dbus_types::Variant;
    fn props() -> VariantMap {
        [
            ("available".into(), Variant::from(true)),
            ("naturalScroll".into(), Variant::from(false)),
            ("pointerAcceleration".into(), Variant::from(0.25f64)),
            ("twoFingerSecondaryClick".into(), Variant::from(true)),
            ("secondaryClickConfigurable".into(), Variant::from(false)),
        ]
        .into_iter()
        .collect()
    }
    #[test]
    fn unavailable_or_unsupported_properties_never_offer_mutation() {
        let mut data = props();
        let observed = Observed::read(Device::Touchpad, &data).unwrap();
        assert!(!observed.flags.contains_key(&Flag::TwoFingerSecondaryClick));
        assert!(observed.permits(Change::Toggle {
            flag: Flag::NaturalScroll,
            expected: false
        }));
        assert!(!observed.permits(Change::Toggle {
            flag: Flag::NaturalScroll,
            expected: true
        }));
        data.insert("available".into(), Variant::from(false));
        assert!(
            !Observed::read(Device::Touchpad, &data)
                .unwrap()
                .permits(Change::Toggle {
                    flag: Flag::NaturalScroll,
                    expected: false
                })
        );
        data.insert("available".into(), Variant::from(5u32));
        assert!(Observed::read(Device::Touchpad, &data).is_err());
    }
    #[test]
    fn slider_accepts_only_bounded_target_for_reviewed_observation() {
        let current = 0.25f64.to_bits();
        let offer = Change::Adjust {
            range: Range::PointerAcceleration,
            expected: current,
            target: None,
        };
        assert!(offer.with_value(f64::NAN).is_none());
        assert!(offer.with_value(1.1).is_none());
        let actual = offer.with_value(-0.5).unwrap();
        assert!(actual.matches_offer(offer));
        let observed = Observed::read(Device::Mouse, &props()).unwrap();
        assert!(observed.permits(actual));
        assert!(!observed.confirms(actual));
        let stale = Change::Adjust {
            range: Range::PointerAcceleration,
            expected: 0f64.to_bits(),
            target: Some(-0.5f64.to_bits()),
        };
        assert!(!stale.matches_offer(offer));
        assert!(!observed.permits(stale));
    }
}
