// SPDX-License-Identifier: BSD-3-Clause
//! Keyboard preferences belong to the compositor, not the settings window.
use super::{
    Action, Control, Row, Snapshot,
    worker::{Remote, RequestGate, Source},
};
use crate::navigation::Page;
use lawn_toolkit::base::{dbus_types::VariantMap, event_loop::EventLoop};
use std::rc::Rc;

const SERVICE: &str = "ru.medusium.lawn.Keyboard1";
const PATH: &str = "/ru/medusium/lawn/Keyboard";
const SWITCHES: [&str; 3] = ["Super+Space", "Alt+Shift", "Ctrl+Shift"];
const CONVENTIONS: [&str; 2] = ["command", "pc"];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RepeatRange {
    Delay,
    Interval,
}
impl RepeatRange {
    pub(super) fn bounds(self) -> (f64, f64, f64) {
        match self {
            Self::Delay => (150., 2000., 50.),
            Self::Interval => (20., 2000., 10.),
        }
    }
    pub(super) fn display(self, v: f64) -> String {
        format!("{v:.0} ms")
    }
    fn valid(self, v: i32) -> bool {
        let (lo, hi, _) = self.bounds();
        (lo as i32..=hi as i32).contains(&v)
    }
    fn method(self) -> &'static str {
        match self {
            Self::Delay => "setRepeatDelay",
            Self::Interval => "setRepeatInterval",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Change {
    Repeat(bool),
    Adjust {
        range: RepeatRange,
        expected: i32,
        target: Option<i32>,
    },
    Active {
        expected: String,
        target: String,
    },
    Layouts {
        expected: Vec<String>,
        target: Vec<String>,
    },
    Add {
        expected: Vec<String>,
        id: String,
    },
    Switch {
        expected: String,
        target: String,
    },
    Convention {
        expected: String,
        target: String,
    },
}
fn valid_id(s: &str) -> bool {
    !s.is_empty()
        && s.len() <= 64
        && s.as_bytes()[0].is_ascii_alphanumeric()
        && !s.ends_with('-')
        && s.bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_'))
}
fn valid_list(v: &[String]) -> bool {
    (1..=4).contains(&v.len())
        && v.iter()
            .enumerate()
            .all(|(i, s)| valid_id(s) && !v[..i].contains(s))
}
impl Change {
    pub(super) fn accepts_input(&self) -> bool {
        matches!(self, Self::Add { id, .. } if id.is_empty())
    }
    pub(super) fn with_input(&self, id: String) -> Self {
        match self {
            Self::Add { expected, id: old } if old.is_empty() => Self::Add {
                expected: expected.clone(),
                id,
            },
            _ => self.clone(),
        }
    }
    pub(super) fn range(&self) -> Option<(RepeatRange, f64)> {
        match self {
            Self::Adjust {
                range,
                expected,
                target: None,
            } => Some((*range, f64::from(*expected))),
            _ => None,
        }
    }
    pub(super) fn with_range(&self, value: f64) -> Option<Self> {
        let Self::Adjust {
            range,
            expected,
            target: None,
        } = self
        else {
            return None;
        };
        if !value.is_finite()
            || value.fract() != 0.
            || value < i32::MIN as f64
            || value > i32::MAX as f64
            || !range.valid(value as i32)
        {
            return None;
        }
        Some(Self::Adjust {
            range: *range,
            expected: *expected,
            target: Some(value as i32),
        })
    }
    pub(super) fn matches_offer(&self, offer: &Self) -> bool {
        match (self, offer) {
            (
                Self::Add { expected, id },
                Self::Add {
                    expected: old,
                    id: empty,
                },
            ) => expected == old && empty.is_empty() && valid_id(id),
            (
                Self::Adjust {
                    range,
                    expected,
                    target: Some(v),
                },
                Self::Adjust {
                    range: r,
                    expected: e,
                    target: None,
                },
            ) => range == r && expected == e && range.valid(*v),
            _ => self == offer,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct Observed {
    repeat: bool,
    delay: i32,
    interval: i32,
    active: String,
    layouts: Vec<String>,
    switching: String,
    convention: String,
}
impl Observed {
    fn read(p: &VariantMap) -> Option<Self> {
        let v = |key: &str| p.get(key)?.try_clone().ok();
        let s = Self {
            repeat: bool::try_from(p.get("repeatEnabled")?).ok()?,
            delay: i32::try_from(v("repeatDelay")?).ok()?,
            interval: i32::try_from(v("repeatInterval")?).ok()?,
            active: String::try_from(v("layout")?).ok()?,
            layouts: Vec::<String>::try_from(v("layouts")?).ok()?,
            switching: String::try_from(v("layoutSwitchShortcut")?).ok()?,
            convention: String::try_from(v("shortcutConvention")?).ok()?,
        };
        (valid_list(&s.layouts)
            && s.layouts.contains(&s.active)
            && RepeatRange::Delay.valid(s.delay)
            && RepeatRange::Interval.valid(s.interval)
            && SWITCHES.contains(&s.switching.as_str())
            && CONVENTIONS.contains(&s.convention.as_str()))
        .then_some(s)
    }
    fn value(&self, r: RepeatRange) -> i32 {
        match r {
            RepeatRange::Delay => self.delay,
            RepeatRange::Interval => self.interval,
        }
    }
    fn target_layouts(&self, c: &Change) -> Option<Vec<String>> {
        match c {
            Change::Layouts { expected, target }
                if *expected == self.layouts && valid_list(target) =>
            {
                Some(target.clone())
            }
            Change::Add { expected, id } if *expected == self.layouts && valid_id(id) => {
                let mut target = expected.clone();
                target.push(id.clone());
                valid_list(&target).then_some(target)
            }
            _ => None,
        }
    }
    fn permits(&self, c: &Change) -> bool {
        match c {
            Change::Repeat(v) => self.repeat == *v,
            Change::Adjust {
                range,
                expected,
                target: Some(v),
            } => self.repeat && self.value(*range) == *expected && range.valid(*v),
            Change::Active { expected, target } => {
                self.active == *expected && self.layouts.contains(target)
            }
            Change::Switch { expected, target } => {
                self.switching == *expected && SWITCHES.contains(&target.as_str())
            }
            Change::Convention { expected, target } => {
                self.convention == *expected && CONVENTIONS.contains(&target.as_str())
            }
            _ => self.target_layouts(c).is_some(),
        }
    }
    fn confirms(&self, c: &Change, target_layouts: Option<&[String]>) -> bool {
        match c {
            Change::Repeat(v) => self.repeat != *v,
            Change::Adjust {
                range,
                target: Some(v),
                ..
            } => self.value(*range) == *v,
            Change::Active { target, .. } => self.active == *target,
            Change::Switch { target, .. } => self.switching == *target,
            Change::Convention { target, .. } => self.convention == *target,
            _ => target_layouts.is_some_and(|v| v == self.layouts.as_slice()),
        }
    }
    fn snapshot(&self, page: Page, owner: &str) -> Snapshot {
        let action = |change| Action::Keyboard {
            owner: owner.to_owned(),
            change,
        };
        let mut s = Snapshot::note("Keyboard preferences reported by Lawn Compositor.").row(
            Row::new("Lawn keyboard service", "Connected")
                .control(Control::new("Refresh", Action::RefreshKeyboard)),
        );
        if page == Page::Keyboard {
            s = s.row(
                Row::new("Key repeat", if self.repeat { "On" } else { "Off" }).control(
                    Control::switch(
                        "Key repeat",
                        action(Change::Repeat(self.repeat)),
                        self.repeat,
                    ),
                ),
            );
            if self.repeat {
                for (range, label) in [
                    (RepeatRange::Delay, "Delay until repeat"),
                    (RepeatRange::Interval, "Repeat interval"),
                ] {
                    let value = self.value(range);
                    s = s.row(Row::new(label, range.display(f64::from(value))).control(
                        Control::range(action(Change::Adjust {
                            range,
                            expected: value,
                            target: None,
                        })),
                    ));
                }
            }
            let mut row = Row::new("Switch layout shortcut", &self.switching);
            for choice in SWITCHES {
                row = row.control(Control::radio(
                    choice,
                    action(Change::Switch {
                        expected: self.switching.clone(),
                        target: choice.into(),
                    }),
                    choice == self.switching,
                ));
            }
            s = s.row(row);
            let mut row = Row::new("Shortcut convention", &self.convention);
            for (choice, label) in [("command", "Command / Super"), ("pc", "PC / Ctrl")] {
                row = row.control(Control::radio(
                    label,
                    action(Change::Convention {
                        expected: self.convention.clone(),
                        target: choice.into(),
                    }),
                    choice == self.convention,
                ));
            }
            s.row(row)
                .row(Row::new("Keyboard layouts", self.layouts.join(", ")))
        } else {
            for (i, id) in self.layouts.iter().enumerate() {
                let mut row = Row::new(
                    format!("{}. {id}", i + 1),
                    if *id == self.active { "Active" } else { "" },
                );
                if *id != self.active {
                    row = row.control(Control::new(
                        "Activate",
                        action(Change::Active {
                            expected: self.active.clone(),
                            target: id.clone(),
                        }),
                    ));
                }
                if i > 0 {
                    let mut target = self.layouts.clone();
                    target.swap(i, i - 1);
                    row = row.control(Control::new(
                        "Move up",
                        action(Change::Layouts {
                            expected: self.layouts.clone(),
                            target,
                        }),
                    ));
                }
                if i + 1 < self.layouts.len() {
                    let mut target = self.layouts.clone();
                    target.swap(i, i + 1);
                    row = row.control(Control::new(
                        "Move down",
                        action(Change::Layouts {
                            expected: self.layouts.clone(),
                            target,
                        }),
                    ));
                }
                if self.layouts.len() > 1 {
                    let mut target = self.layouts.clone();
                    target.remove(i);
                    row = row.control(Control::new(
                        "Remove",
                        action(Change::Layouts {
                            expected: self.layouts.clone(),
                            target,
                        }),
                    ));
                }
                s = s.row(row);
            }
            if self.layouts.len() < 4 {
                s = s.row(
                    Row::new(
                        "Add layout",
                        "Enter an installed XKB layout or layout-variant, e.g. de or us-dvorak.",
                    )
                    .control(Control::new(
                        "Add",
                        action(Change::Add {
                            expected: self.layouts.clone(),
                            id: String::new(),
                        }),
                    )),
                );
            }
            s
        }
    }
}

pub(super) fn create(page: Page, ev: &Rc<EventLoop>) -> Option<Rc<dyn Source>> {
    matches!(page, Page::Keyboard | Page::Keyboardlayout)
        .then(|| Rc::new(Keyboard::new(page, ev)) as Rc<dyn Source>)
}
struct Keyboard {
    page: Page,
    remote: Remote<Observed>,
}
impl Keyboard {
    fn new(page: Page, ev: &Rc<EventLoop>) -> Self {
        Self {
            page,
            remote: Remote::new(ev, SERVICE, PATH, |p| {
                Observed::read(p)
                    .ok_or("Invalid keyboard preferences reported by Lawn Compositor.".into())
            }),
        }
    }
}
impl Source for Keyboard {
    fn snapshot(&self) -> Snapshot {
        match self.remote.observe(false) {
            Ok((owner, current)) => current.snapshot(self.page, &owner),
            Err(reason) => Snapshot::note(reason).row(
                Row::new("Keyboard", "No current preferences available.")
                    .control(Control::new("Refresh", Action::RefreshKeyboard)),
            ),
        }
    }
    fn request(&self, action: Action, gate: &RequestGate<'_>) -> Result<String, String> {
        if action == Action::RefreshKeyboard {
            self.remote.observe(true)?;
            return Ok("Keyboard preferences refreshed.".into());
        }
        let Action::Keyboard { owner, change } = action else {
            return Err("Unsupported keyboard action.".into());
        };
        let fresh = self.remote.fresh(&owner)?;
        if !fresh.permits(&change) {
            return Err("Keyboard state changed or requested value is invalid.".into());
        }
        let layouts = fresh.target_layouts(&change);
        let proxy = self.remote.proxy(&owner)?;
        gate.require_open()?;
        let accepted = match &change {
            Change::Repeat(v) => proxy
                .call_blocking::<_, ()>("setRepeatEnabled", &(!v,))
                .is_ok(),
            Change::Adjust {
                range,
                target: Some(v),
                ..
            } => proxy.call_blocking::<_, ()>(range.method(), &(*v,)).is_ok(),
            Change::Active { target, .. } => proxy
                .call_blocking::<_, bool>("setLayout", &(target,))
                .unwrap_or(false),
            Change::Switch { target, .. } => proxy
                .call_blocking::<_, bool>("setLayoutSwitchShortcut", &(target,))
                .unwrap_or(false),
            Change::Convention { target, .. } => proxy
                .call_blocking::<_, bool>("setShortcutConvention", &(target,))
                .unwrap_or(false),
            _ => layouts.as_ref().is_some_and(|v| {
                proxy
                    .call_blocking::<_, bool>("setLayouts", &(v,))
                    .unwrap_or(false)
            }),
        };
        let after = self.remote.fresh(&owner);
        if !accepted || !after?.confirms(&change, layouts.as_deref()) {
            return Err("Compositor did not confirm the requested keyboard change.".into());
        }
        Ok("Compositor reports the requested keyboard setting.".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn state() -> Observed {
        Observed {
            repeat: true,
            delay: 500,
            interval: 40,
            active: "us".into(),
            layouts: vec!["us".into(), "de".into()],
            switching: "Super+Space".into(),
            convention: "command".into(),
        }
    }
    #[test]
    fn layout_edits_require_exact_order_and_keep_one_to_four_unique_ids() {
        let s = state();
        let offered = Change::Add {
            expected: s.layouts.clone(),
            id: String::new(),
        };
        let add = offered.with_input("us-dvorak".into());
        assert!(add.matches_offer(&offered));
        assert_eq!(s.target_layouts(&add).unwrap(), ["us", "de", "us-dvorak"]);
        assert!(!s.permits(&offered.with_input("us".into())));
        assert!(!s.permits(&Change::Layouts {
            expected: vec!["de".into(), "us".into()],
            target: vec!["de".into()]
        }));
        assert!(!s.permits(&Change::Layouts {
            expected: s.layouts.clone(),
            target: vec![]
        }));
        assert!(!s.permits(&offered.with_input("../us".into())));
    }
    #[test]
    fn repeat_slider_checks_integer_bounds_and_fresh_value() {
        let s = state();
        let offered = Change::Adjust {
            range: RepeatRange::Delay,
            expected: 500,
            target: None,
        };
        assert!(offered.with_range(100.).is_none());
        assert!(offered.with_range(500.5).is_none());
        let target = offered.with_range(600.).unwrap();
        assert!(target.matches_offer(&offered));
        assert!(s.permits(&target));
        assert!(!s.confirms(&target, None));
        let mut newer = s.clone();
        newer.delay = 550;
        assert!(!newer.permits(&target));
    }
}
