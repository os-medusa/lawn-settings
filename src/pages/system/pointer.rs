// SPDX-License-Identifier: BSD-3-Clause
//! Mouse and touchpad preferences are owned by Lawn Compositor's session
//! services. The view observes their real state and submits typed requests
//! to the exact current owner; it never edits compositor configuration files.
use super::{
    Action, Control, Row, Snapshot,
    worker::{Remote, RequestGate, Source},
};
use crate::navigation::Page;
use lawn_toolkit::base::{dbus_types::VariantMap, event_loop::EventLoop};
use std::{collections::BTreeMap, rc::Rc};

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

#[cfg(all(test, feature = "visual-capture"))]
pub(super) fn fixture_snapshot() -> Snapshot {
    let device = Device::Touchpad;
    Observed {
        available: true,
        flags: device
            .flags()
            .iter()
            .copied()
            .map(|flag| {
                (
                    flag,
                    !matches!(flag, Flag::DisableWithMouse | Flag::NaturalScroll),
                )
            })
            .collect(),
        ranges: [
            (Range::PointerAcceleration, 0.2f64.to_bits()),
            (Range::ScrollSpeed, 1.0f64.to_bits()),
        ]
        .into_iter()
        .collect(),
    }
    .snapshot(device, ":fixture")
}

pub(super) fn create(page: Page, ev: &Rc<EventLoop>) -> Option<Rc<dyn Source>> {
    let device = match page {
        Page::Mouse => Device::Mouse,
        Page::Touchpad => Device::Touchpad,
        _ => return None,
    };
    Some(Rc::new(Pointer::new(device, ev)))
}
struct Pointer {
    device: Device,
    remote: Remote<Observed>,
}
impl Pointer {
    fn new(device: Device, ev: &Rc<EventLoop>) -> Self {
        Self {
            device,
            remote: Remote::new(ev, device.service(), device.path(), move |p| {
                Observed::read(device, p)
            }),
        }
    }
}
impl Source for Pointer {
    fn snapshot(&self) -> Snapshot {
        match self.remote.observe(false) {
            Ok((owner, current)) => current.snapshot(self.device, &owner),
            Err(reason) => Snapshot::note(reason).row(
                Row::new(
                    self.device.title(),
                    "Current input settings are unavailable.",
                )
                .control(Control::new("Refresh", Action::RefreshPointer(self.device))),
            ),
        }
    }
    fn request(&self, action: Action, gate: &RequestGate<'_>) -> Result<String, String> {
        if action == Action::RefreshPointer(self.device) {
            self.remote.observe(true)?;
            return Ok("Input preferences refreshed.".into());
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
        let fresh = self.remote.fresh(&owner)?;
        if !fresh.permits(change) {
            return Err("Input settings changed. Review the current values.".into());
        }
        let proxy = self.remote.proxy(&owner)?;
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
        let observed = self.remote.fresh(&owner);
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
            target: Some((-0.5f64).to_bits()),
        };
        assert!(!stale.matches_offer(offer));
        assert!(!observed.permits(stale));
    }
}
