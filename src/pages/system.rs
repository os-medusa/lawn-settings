//! Desktop-independent settings. Only the current page retains real clients;
//! GPUI receives immutable observations from a bounded owner-loop worker.
mod brightness;
mod display;
mod display_confirmation;
mod display_controls;
mod dock_desktop;
mod general;
mod hardware;
mod keyboard;
mod pointer;
mod worker;

use crate::{navigation::Page, style};
pub(crate) use display_confirmation::DisplayConfirmation;
use display_controls::CompactControl;
use gpui::{
    AnyView, App, AppContext, Context, Entity, Render, Subscription, Task, Window, div, prelude::*,
    px,
};
use lawn_clients::brightness::{MAX_PERCENT, MIN_PERCENT};
use lawn_toolkit::ui::{
    base_theme::tokens,
    controls::{button, button_with_state, radio, switch},
    geometry::PointF,
    input::{FieldFrame, InputMode, InputState},
    scroll_view::ScrollView,
    slider::Slider,
};
use std::{
    cell::Cell,
    collections::BTreeMap,
    rc::Rc,
    time::{Duration, Instant},
};

#[derive(Clone, PartialEq, Eq)]
pub(super) struct AudioIdentity {
    generation: u64,
    id: u32,
    serial: String,
    kind: lawn_clients::audio::Kind,
}

#[derive(Clone, PartialEq, Eq)]
pub(super) enum Action {
    BluetoothPower {
        owner: String,
        token: u64,
        path: String,
        enabled: bool,
    },
    BluetoothConnect {
        owner: String,
        token: u64,
        path: String,
        connected: bool,
    },
    AudioVolume {
        target: AudioIdentity,
        percent: u16,
    },
    AudioMute {
        target: AudioIdentity,
        muted: bool,
    },
    AudioDefault(AudioIdentity),
    BatteryRefresh {
        owner: String,
    },
    BatteryThreshold {
        owner: String,
        path: String,
        native_path: String,
        serial: Option<String>,
        enabled: bool,
    },
    PowerProfile {
        owner: String,
        profile: String,
    },
    Ntp {
        owner: String,
        enabled: bool,
    },
    Zone {
        owner: String,
        zone: String,
    },
    AccountRealName {
        owner: String,
        path: String,
        uid: u64,
        login: String,
        name: String,
    },
    PackageCheck,
    RefreshDock,
    RefreshDisplay,
    Brightness {
        expected: lawn_clients::brightness::BacklightObservation,
        target: Option<u8>,
    },
    MonitorBrightness {
        target: display::Target,
        id: String,
        change: display::DdcChange,
    },
    NightLight {
        target: display::Target,
        expected: lawn_clients::display::night_light::NightLightObservation,
        change: display::NightLightChange,
    },
    Display {
        target: display::Target,
        id: String,
        edit: display::Edit,
    },
    DisplayPreview {
        target: display::Target,
        token: String,
        keep: bool,
    },
    RefreshKeyboard,
    Keyboard {
        owner: String,
        change: keyboard::Change,
    },
    RefreshPointer(pointer::Device),
    Pointer {
        owner: String,
        device: pointer::Device,
        change: pointer::Change,
    },
}

impl Action {
    fn display_id(&self) -> Option<&str> {
        match self {
            Self::Display { id, .. } | Self::MonitorBrightness { id, .. } => Some(id),
            _ => None,
        }
    }
    fn observed_brightness(&self) -> Option<u8> {
        match self {
            Self::Brightness {
                expected,
                target: None,
            } => Some(expected.percent()),
            Self::MonitorBrightness {
                change:
                    display::DdcChange::Adjust {
                        expected,
                        percent: None,
                    },
                ..
            } => Some(expected.percent()),
            _ => None,
        }
    }
    fn accepts_input(&self) -> bool {
        matches!(self, Self::Zone { zone, .. } if zone.is_empty())
            || matches!(self, Self::AccountRealName { name, .. } if name.is_empty())
            || matches!(self, Self::Keyboard {change,..} if change.accepts_input())
    }
    fn with_input(&self, input: String) -> Self {
        match self {
            Self::Zone { owner, zone } if zone.is_empty() => Self::Zone {
                owner: owner.clone(),
                zone: input,
            },
            Self::AccountRealName {
                owner,
                path,
                uid,
                login,
                name,
            } if name.is_empty() => Self::AccountRealName {
                owner: owner.clone(),
                path: path.clone(),
                uid: *uid,
                login: login.clone(),
                name: input,
            },
            Self::Keyboard { owner, change } if change.accepts_input() => Self::Keyboard {
                owner: owner.clone(),
                change: change.with_input(input),
            },
            _ => self.clone(),
        }
    }
    fn range(&self) -> Option<(SliderRange, f64)> {
        if let Self::Pointer { change, .. } = self {
            change
                .range()
                .map(|(range, value)| (SliderRange::Pointer(range), value))
        } else if let Self::Keyboard { change, .. } = self {
            change
                .range()
                .map(|(range, value)| (SliderRange::Keyboard(range), value))
        } else if let Self::NightLight {
            expected,
            change: display::NightLightChange::Warmth(None),
            ..
        } = self
        {
            Some((
                SliderRange::NightLightKelvin,
                f64::from(expected.configuration.kelvin),
            ))
        } else if let Some(actual) = self.observed_brightness() {
            Some((
                SliderRange::Brightness {
                    observed_zero: actual == 0,
                },
                f64::from(actual),
            ))
        } else {
            None
        }
    }
    fn with_range(&self, value: f64) -> Option<Self> {
        if let Self::Pointer {
            owner,
            device,
            change,
        } = self
        {
            Some(Self::Pointer {
                owner: owner.clone(),
                device: *device,
                change: change.with_value(value)?,
            })
        } else if let Self::Keyboard { owner, change } = self {
            Some(Self::Keyboard {
                owner: owner.clone(),
                change: change.with_range(value)?,
            })
        } else if let Self::NightLight {
            target,
            expected,
            change: display::NightLightChange::Warmth(None),
        } = self
        {
            use lawn_clients::display::night_light::{KELVIN_STEP, MAX_KELVIN, MIN_KELVIN};
            if !value.is_finite()
                || value.fract() != 0.
                || !(f64::from(MIN_KELVIN)..=f64::from(MAX_KELVIN)).contains(&value)
                || (value as u32 - MIN_KELVIN) % KELVIN_STEP != 0
                || value as u32 == expected.configuration.kelvin
            {
                return None;
            }
            Some(Self::NightLight {
                target: target.clone(),
                expected: expected.clone(),
                change: display::NightLightChange::Warmth(Some(value as u32)),
            })
        } else if let Some(actual) = self.observed_brightness() {
            // No request to turn a backlight off. Preserve a reported 0%
            // as the initial observed value rather than clamping the UI.
            if !value.is_finite()
                || value.fract() != 0.
                || !(f64::from(MIN_PERCENT)..=f64::from(MAX_PERCENT)).contains(&value)
                || value as u8 == actual
            {
                return None;
            }
            match self {
                Self::Brightness { expected, .. } => Some(Self::Brightness {
                    expected: expected.clone(),
                    target: Some(value as u8),
                }),
                Self::MonitorBrightness {
                    target,
                    id,
                    change: display::DdcChange::Adjust { expected, .. },
                } => Some(Self::MonitorBrightness {
                    target: target.clone(),
                    id: id.clone(),
                    change: display::DdcChange::Adjust {
                        expected: expected.clone(),
                        percent: Some(value as u8),
                    },
                }),
                _ => None,
            }
        } else {
            None
        }
    }
    fn with_schedule(&self, start: u32, end: u32) -> Option<Self> {
        let Self::NightLight {
            target,
            expected,
            change: display::NightLightChange::Schedule(None),
        } = self
        else {
            return None;
        };
        if !display::valid_schedule(start, end)
            || (start, end)
                == (
                    expected.configuration.start_minute,
                    expected.configuration.end_minute,
                )
        {
            return None;
        }
        Some(Self::NightLight {
            target: target.clone(),
            expected: expected.clone(),
            change: display::NightLightChange::Schedule(Some((start, end))),
        })
    }
    fn matches_offer(&self, offer: &Self) -> bool {
        if let (
            Self::Keyboard { owner, change },
            Self::Keyboard {
                owner: old,
                change: offered,
            },
        ) = (self, offer)
        {
            return owner == old && change.matches_offer(offered);
        }
        if let (
            Self::Pointer {
                owner,
                device,
                change,
            },
            Self::Pointer {
                owner: o,
                device: d,
                change: c,
            },
        ) = (self, offer)
        {
            return owner == o && device == d && change.matches_offer(*c);
        }
        if let (
            Self::Brightness {
                expected,
                target: Some(value),
            },
            Self::Brightness {
                expected: observed,
                target: None,
            },
        ) = (self, offer)
        {
            return expected == observed
                && (MIN_PERCENT..=MAX_PERCENT).contains(value)
                && *value != expected.percent();
        }
        if let Self::MonitorBrightness {
            change:
                display::DdcChange::Adjust {
                    percent: Some(value),
                    ..
                },
            ..
        } = self
        {
            return offer.with_range(f64::from(*value)).as_ref() == Some(self);
        }
        if let Self::NightLight { change, .. } = self {
            match change {
                display::NightLightChange::Warmth(Some(value)) => {
                    return offer.with_range(f64::from(*value)).as_ref() == Some(self);
                }
                display::NightLightChange::Schedule(Some((start, end))) => {
                    return offer.with_schedule(*start, *end).as_ref() == Some(self);
                }
                _ => {}
            }
        }
        if self == offer {
            return true;
        }
        matches!((self, offer),
            (Self::Zone {owner, zone}, Self::Zone {owner: actual, zone: empty})
            if owner == actual && !zone.is_empty() && empty.is_empty())
            || matches!((self, offer), (Self::AccountRealName {owner,path,uid,login,name}, Self::AccountRealName {owner:actual,path:p,uid:u,login:l,name:empty}) if owner == actual && path == p && uid == u && login == l && !name.is_empty() && empty.is_empty())
    }
}

#[derive(Clone, Copy)]
enum SliderRange {
    Pointer(pointer::Range),
    Keyboard(keyboard::RepeatRange),
    Brightness { observed_zero: bool },
    NightLightKelvin,
}
impl SliderRange {
    fn bounds(self) -> (f64, f64, f64) {
        match self {
            Self::Pointer(r) => r.bounds(),
            Self::Keyboard(r) => r.bounds(),
            Self::NightLightKelvin => {
                use lawn_clients::display::night_light::{KELVIN_STEP, MAX_KELVIN, MIN_KELVIN};
                (
                    f64::from(MIN_KELVIN),
                    f64::from(MAX_KELVIN),
                    f64::from(KELVIN_STEP),
                )
            }
            Self::Brightness { observed_zero } => (
                if observed_zero {
                    0.
                } else {
                    f64::from(MIN_PERCENT)
                },
                f64::from(MAX_PERCENT),
                1.,
            ),
        }
    }
    fn display(self, v: f64) -> String {
        match self {
            Self::Pointer(r) => r.display(v),
            Self::Keyboard(r) => r.display(v),
            Self::Brightness { .. } => format!("{v:.0}%"),
            Self::NightLightKelvin => format!("{v:.0} K"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ControlKind {
    Button,
    Radio(bool),
    Switch(bool),
    Range,
    Schedule,
}
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Control {
    label: String,
    action: Action,
    confirmation: Option<String>,
    kind: ControlKind,
}
impl Control {
    fn new(label: impl Into<String>, action: Action) -> Self {
        Self {
            label: label.into(),
            action,
            confirmation: None,
            kind: ControlKind::Button,
        }
    }
    fn radio(label: impl Into<String>, action: Action, checked: bool) -> Self {
        Self {
            kind: ControlKind::Radio(checked),
            ..Self::new(label, action)
        }
    }
    fn switch(label: impl Into<String>, action: Action, checked: bool) -> Self {
        Self {
            kind: ControlKind::Switch(checked),
            ..Self::new(label, action)
        }
    }
    fn range(action: Action) -> Self {
        Self {
            kind: ControlKind::Range,
            ..Self::new("Apply", action)
        }
    }
    fn schedule(action: Action) -> Self {
        Self {
            kind: ControlKind::Schedule,
            ..Self::new("Apply schedule", action)
        }
    }
    fn confirm(mut self, text: impl Into<String>) -> Self {
        self.confirmation = Some(text.into());
        self
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum RowPresentation {
    #[default]
    Standard,
    Combo,
    Segments,
    Placement,
    Preview,
}
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Row {
    title: String,
    detail: String,
    controls: Vec<Control>,
    display: Option<String>,
    presentation: RowPresentation,
}
impl Row {
    fn new(title: impl Into<String>, detail: impl Into<String>) -> Self {
        Self {
            title: title.into(),
            detail: detail.into(),
            controls: Vec::new(),
            display: None,
            presentation: RowPresentation::Standard,
        }
    }
    fn present_as(mut self, presentation: RowPresentation) -> Self {
        self.presentation = presentation;
        self
    }
    fn for_display(mut self, id: &str) -> Self {
        self.display = Some(id.into());
        self
    }
    fn control(mut self, control: Control) -> Self {
        self.controls.push(control);
        self
    }
}
#[derive(Clone, Default, PartialEq, Eq)]
pub(super) struct Snapshot {
    note: String,
    rows: Vec<Row>,
    arrangement: Option<display::Arrangement>,
}
impl Snapshot {
    fn note(note: impl Into<String>) -> Self {
        Self {
            note: note.into(),
            rows: vec![],
            arrangement: None,
        }
    }
    fn with_arrangement(mut self, arrangement: display::Arrangement) -> Self {
        self.arrangement = Some(arrangement);
        self
    }
    fn row(mut self, row: Row) -> Self {
        self.rows.push(row);
        self
    }
    fn offered(&self, action: &Action) -> bool {
        self.rows
            .iter()
            .flat_map(|r| &r.controls)
            .any(|c| action.matches_offer(&c.action))
    }
}

pub(super) fn safe_text(value: impl AsRef<str>, max: usize) -> String {
    value.as_ref().chars().filter_map(|c| {
        // Device/application labels cannot inject another line or visually
        // reorder the surrounding controls with bidi formatting.
        if matches!(c,'\n'|'\r'|'\t') { Some(' ') }
        else if c.is_control() || matches!(c,'\u{061c}'|'\u{200b}'..='\u{200f}'|'\u{202a}'..='\u{202e}'|'\u{2060}'..='\u{206f}'|'\u{feff}') {None}
        else {Some(c)}
    }).take(max).collect()
}

pub(crate) fn view(
    page: Page,
    window: &mut Window,
    cx: &mut App,
    display_scroll: Option<Rc<ScrollView>>,
) -> Option<AnyView> {
    if !matches!(
        page,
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
            | Page::Keyboardlayout
    ) {
        return None;
    }
    Some(
        cx.new(|cx| SystemView::new(page, window, cx, display_scroll))
            .into(),
    )
}

#[cfg(all(test, feature = "visual-capture"))]
pub(crate) fn fixture(page: Page, w: &mut Window, cx: &mut App) -> AnyView {
    cx.new(|cx| {
        let mut view = SystemView::with_worker(page, w, cx, worker::Worker::fixture());
        view.replace(
            worker::Observation {
                revision: 1,
                completed_request: None,
                snapshot: pointer::fixture_snapshot(),
            },
            cx,
        );
        view
    })
    .into()
}

/// A conservative local display bound, initialized from the real epoch
/// deadline. A wall-clock change can shorten but cannot extend it. Every
/// local observation (including render and input) latches expiration.
struct PreviewBudget {
    started: Instant,
    initial_ms: Option<u64>,
    last_ms: Cell<Option<u64>>,
}
impl PreviewBudget {
    fn new(clock: &display::PreviewClock) -> Self {
        let started = Instant::now();
        let initial_ms = clock.remaining_ms();
        Self {
            started,
            initial_ms,
            last_ms: Cell::new(initial_ms),
        }
    }
    fn remaining(&self, clock: &display::PreviewClock) -> Option<u64> {
        let elapsed = self.started.elapsed().as_millis().min(u64::MAX as u128) as u64;
        let monotonic = self.initial_ms?.saturating_sub(elapsed);
        let remaining = monotonic
            .min(clock.remaining_ms()?)
            .min(self.last_ms.get()?);
        self.last_ms.set(Some(remaining));
        Some(remaining)
    }
}
struct PreviewTimer {
    clock: display::PreviewClock,
    budget: Rc<PreviewBudget>,
    // An unavailable observation retires the task immediately, but may
    // retain one dormant deadline bound until authoritative state returns.
    current: bool,
    _task: Option<Task<()>>,
}
pub(crate) struct SystemView {
    worker: worker::Worker,
    revision: u64,
    next_request: u64,
    pending: Option<u64>,
    note: String,
    rows: Vec<Row>,
    arrangement: Option<display::Arrangement>,
    preview_timer: Option<PreviewTimer>,
    selected_display: Option<String>,
    // The original SettingsWindow viewport, never a second scroll owner.
    display_scroll: Option<Rc<ScrollView>>,
    input: Option<(Entity<InputState>, Entity<FieldFrame<InputMode>>)>,
    confirmation: Option<(u64, Action, String)>,
    sliders: BTreeMap<(usize, usize), (Entity<Slider>, Subscription)>,
    compact: BTreeMap<usize, CompactControl>,
    night_schedule: Option<display::ScheduleEditor>,
    _updates: Task<()>,
}
impl SystemView {
    fn new(
        page: Page,
        window: &mut Window,
        cx: &mut Context<Self>,
        display_scroll: Option<Rc<ScrollView>>,
    ) -> Self {
        let mut view = Self::with_worker(page, window, cx, worker::Worker::start(page));
        if page == Page::Display {
            view.display_scroll = display_scroll;
        }
        view
    }
    fn with_worker(
        page: Page,
        window: &mut Window,
        cx: &mut Context<Self>,
        worker: worker::Worker,
    ) -> Self {
        let incoming = worker.updates.clone();
        let updates = cx.spawn(async move |weak, cx| {
            while let Ok(observed) = incoming.recv().await {
                if weak
                    .update(cx, |view, cx| view.replace(observed, cx))
                    .is_err()
                {
                    break;
                }
            }
        });
        let input =
            matches!(page, Page::Datetime | Page::Accounts | Page::Keyboardlayout).then(|| {
                let label = if page == Page::Datetime {
                    "IANA time zone, e.g. Europe/Paris"
                } else if page == Page::Keyboardlayout {
                    "XKB layout ID (e.g. us-dvorak)"
                } else {
                    "New display name"
                };
                let editor = cx.new(|cx| {
                    InputState::new(window, cx)
                        .placeholder(label)
                        .validate(|value, _| value.chars().count() <= 128)
                });
                let frame = cx.new(|cx| FieldFrame::input(&editor, label, cx));
                (editor, frame)
            });
        Self {
            worker,
            revision: 0,
            next_request: 0,
            pending: None,
            note: "Loading current system state…".into(),
            rows: vec![],
            arrangement: None,
            preview_timer: None,
            selected_display: None,
            display_scroll: None,
            input,
            confirmation: None,
            sliders: BTreeMap::new(),
            compact: BTreeMap::new(),
            night_schedule: None,
            _updates: updates,
        }
    }
    fn replace(&mut self, observed: worker::Observation, cx: &mut Context<Self>) {
        self.revision = observed.revision;
        if observed.revision == 0
            || self
                .pending
                .is_some_and(|id| observed.completed_request == Some(id))
        {
            self.pending = None;
        }
        self.note = observed.snapshot.note;
        self.selected_display = observed
            .snapshot
            .arrangement
            .as_ref()
            .and_then(|arrangement| {
                arrangement.selection(self.arrangement.as_ref(), self.selected_display.as_deref())
            });
        if observed
            .snapshot
            .arrangement
            .as_ref()
            .is_some_and(|current| current.new_preview(self.arrangement.as_ref()))
            && let Some(scroll) = &self.display_scroll
        {
            // A preview has a short compositor-owned deadline. Reveal it
            // on the actual transition even if the user was scrolled down
            // to a mode. Ordinary rerenders and monitor selection do not
            // reset this shared viewport.
            scroll.cancel_scroll();
            scroll.set_scroll_position(PointF::default());
        }
        self.arrangement = observed.snapshot.arrangement;
        self.update_preview_timer(cx);
        self.rows = observed.snapshot.rows;
        if self.night_schedule.as_ref().is_some_and(|editor| {
            !self
                .rows
                .iter()
                .flat_map(|row| &row.controls)
                .any(|control| {
                    control.kind == ControlKind::Schedule && editor.matches(&control.action)
                })
        }) {
            self.night_schedule = None;
        }
        self.rebuild_compact(cx);
        self.sliders.clear();
        for (row_index, row) in self.rows.iter().enumerate() {
            for (index, control) in row.controls.iter().enumerate() {
                if control.kind != ControlKind::Range {
                    continue;
                }
                let Some((range, value)) = control.action.range() else {
                    continue;
                };
                let slider = cx.new(|_| {
                    let mut slider = Slider::new();
                    let (low, high, step) = range.bounds();
                    slider.set_range(low, high);
                    slider.set_step_size(step);
                    slider.set_value(value);
                    slider.set_value_tool_tip(move |v| range.display(v));
                    slider.set_enabled(self.pending.is_none());
                    slider
                });
                let watch = cx.observe(&slider, |_, _, cx| cx.notify());
                self.sliders.insert((row_index, index), (slider, watch));
            }
        }
        // If the actual displayed state changed during confirmation, the
        // original action cannot silently apply to a new device/transaction.
        if self
            .confirmation
            .as_ref()
            .is_some_and(|(r, _, _)| *r != self.revision)
        {
            self.confirmation = None;
        }
        cx.notify();
    }
    fn update_preview_timer(&mut self, cx: &mut Context<Self>) {
        let Some(arrangement) = self.arrangement.as_ref() else {
            // An observation error does not prove that the compositor
            // ended its preview. Retire all live display/wake evidence,
            // but preserve the conservative bound for an exact recovery.
            if let Some(timer) = self.preview_timer.as_mut() {
                timer.current = false;
                drop(timer._task.take());
            }
            return;
        };
        let Some(clock) = arrangement.preview_clock().cloned() else {
            // Authoritative absence of a preview retires the budget too.
            drop(self.preview_timer.take());
            return;
        };
        if self
            .preview_timer
            .as_ref()
            .is_some_and(|timer| timer.current && timer.clock == clock)
        {
            return;
        }
        let old = self.preview_timer.take();
        // Keep the same monotonic bound across applied revision/ownership
        // observations of one actual token + deadline on the same scope.
        let budget = old
            .as_ref()
            .filter(|timer| clock.same_deadline(&timer.clock))
            .map(|timer| timer.budget.clone())
            .unwrap_or_else(|| Rc::new(PreviewBudget::new(&clock)));
        // Retire the former task before installing any replacement.
        drop(old);
        let task = budget
            .remaining(&clock)
            .filter(|remaining| *remaining > 0)
            .map(|mut remaining| {
                let watched = clock.clone();
                let watched_budget = budget.clone();
                cx.spawn(async move |weak, cx| {
                    while remaining > 0 {
                        cx.background_executor()
                            .timer(Duration::from_millis(remaining.min(1000)))
                            .await;
                        let next = weak
                            .update(cx, |view, cx| {
                                // UI-only repaint for the exact current observation.
                                // Never read a service, send a command, extend a
                                // server deadline or synthesize a rollback.
                                if view
                                    .arrangement
                                    .as_ref()
                                    .and_then(display::Arrangement::preview_clock)
                                    != Some(&watched)
                                {
                                    return None;
                                }
                                let timer = view.preview_timer.as_ref().filter(|timer| {
                                    timer.current
                                        && timer.clock == watched
                                        && Rc::ptr_eq(&timer.budget, &watched_budget)
                                })?;
                                let remaining = timer.budget.remaining(&watched);
                                cx.notify();
                                remaining
                            })
                            .ok()
                            .flatten();
                        let Some(next) = next else {
                            break;
                        };
                        remaining = next;
                    }
                })
            });
        self.preview_timer = Some(PreviewTimer {
            clock,
            budget,
            current: true,
            _task: task,
        });
    }

    fn preview_seconds(&self) -> Option<u64> {
        let clock = self.arrangement.as_ref()?.preview_clock()?;
        let timer = self
            .preview_timer
            .as_ref()
            .filter(|timer| timer.current && &timer.clock == clock)?;
        Some(timer.budget.remaining(clock)?.div_ceil(1000))
    }

    fn may_keep_preview(&self) -> bool {
        self.preview_seconds().is_some_and(|seconds| seconds > 0)
    }

    fn owned_display_preview(&self) -> bool {
        // Only a current owned observation can lock the Settings window.
        // Unavailable state withdraws the modal and exposes the genuine
        // Refresh/navigation controls; the dormant negative clock bound is
        // retained separately and never implies rollback or authority.
        self.preview_timer
            .as_ref()
            .is_some_and(|timer| timer.current && timer.clock.owned())
    }

    fn preview_control(&self, keep: bool) -> Option<&Control> {
        let clock = self.arrangement.as_ref()?.preview_clock()?;
        let timer = self.preview_timer.as_ref()?;
        if !timer.current || &timer.clock != clock {
            return None;
        }
        self.rows
            .iter()
            .filter(|row| row.presentation == RowPresentation::Preview)
            .flat_map(|row| &row.controls)
            .find(|control| {
                matches!(&control.action,
                Action::DisplayPreview { target, token, keep: offered }
                if *offered == keep && clock.owns(target, token))
            })
    }

    pub(crate) fn display_confirmation(&self) -> Option<DisplayConfirmation> {
        let timer = self
            .preview_timer
            .as_ref()
            .filter(|timer| timer.current && timer.clock.owned())?;
        Some(DisplayConfirmation::new(
            timer.clock.clone(),
            self.revision,
            self.preview_seconds(),
            self.pending.is_some(),
            self.preview_control(true).cloned(),
            self.preview_control(false).cloned(),
            self.note.clone(),
        ))
    }

    fn rebuild_compact(&mut self, cx: &mut Context<Self>) {
        // Retire the exact previous widgets and their observers/menu state
        // instead of replacing an open selector's indexed options.
        self.compact.clear();
        for (index, row) in self.rows.iter().enumerate() {
            if row
                .display
                .as_deref()
                .is_none_or(|id| self.selected_display.as_deref() == Some(id))
                && matches!(
                    row.presentation,
                    RowPresentation::Combo | RowPresentation::Segments
                )
                && let Some(control) =
                    CompactControl::new(index, row, self.revision, self.pending.is_none(), cx)
            {
                self.compact.insert(index, control);
            }
        }
    }
    fn select_display(&mut self, revision: u64, id: &str, cx: &mut Context<Self>) {
        if revision != self.revision
            || self.pending.is_some()
            || self.owned_display_preview()
            || !self
                .arrangement
                .as_ref()
                .is_some_and(|arrangement| arrangement.contains(id))
        {
            return;
        }
        if self.selected_display.as_deref() != Some(id) {
            self.selected_display = Some(id.into());
            self.rebuild_compact(cx);
            cx.notify();
        }
    }
    // Only the exact offered snapshot may submit an action. A click queued
    // before a service or device replacement must not target its successor.
    fn activate(&mut self, revision: u64, control: &Control, cx: &mut Context<Self>) {
        if revision != self.revision || self.pending.is_some() {
            return;
        }
        // A retained callback from a previously selected monitor must not
        // mutate that monitor after local selection changed, even when the
        // underlying worker revision (all offered controls) is unchanged.
        if let Some(id) = control.action.display_id()
            && self.selected_display.as_deref() != Some(id)
        {
            return;
        }
        // Only the exact currently offered owned preview controls can
        // decide a transaction. In particular, stale inline/background
        // callbacks cannot submit another command while its modal is open.
        if let Action::DisplayPreview { keep, .. } = &control.action {
            if self.preview_control(*keep) != Some(control) || (*keep && !self.may_keep_preview()) {
                return;
            }
        } else if self.owned_display_preview() {
            return;
        }
        let action = if control.action.accepts_input() {
            let value = self
                .input
                .as_ref()
                .map(|(editor, _)| editor.read(cx).value().trim().to_owned())
                .unwrap_or_default();
            if value.is_empty() {
                self.note = "Enter a value first.".into();
                cx.notify();
                return;
            }
            control.action.with_input(value)
        } else {
            control.action.clone()
        };
        if let Some(text) = &control.confirmation {
            self.confirmation = Some((revision, action, text.clone()));
            cx.notify();
        } else {
            self.send(revision, action, cx);
        }
    }
    fn send(&mut self, revision: u64, action: Action, cx: &mut Context<Self>) {
        if self.pending.is_some()
            || revision != self.revision
            || action
                .display_id()
                .is_some_and(|id| self.selected_display.as_deref() != Some(id))
        {
            return;
        }
        let Some(id) = self.next_request.checked_add(1) else {
            self.note = "Request counter exhausted; reopen this settings page.".into();
            cx.notify();
            return;
        };
        self.next_request = id;
        self.note = match self.worker.request(revision, id, action) {
            Ok(()) => {
                self.pending = Some(id);
                // Retire any open selector/menu at the pending edge, then
                // retain disabled selectors with the exact observed values.
                self.rebuild_compact(cx);
                for (slider, _) in self.sliders.values() {
                    slider.update(cx, |slider, cx| {
                        slider.set_enabled(false);
                        cx.notify();
                    });
                }
                "Request sent to settings worker; awaiting actual state.".into()
            }
            Err(error) => error,
        };
        cx.notify();
    }
}
impl Render for SystemView {
    fn render(&mut self, w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = tokens(cx);
        let colors = t.colors;
        let spacing = t.spacing;
        let font_size = f32::from(t.typography.md.size);
        let text = colors.foreground;
        let muted = colors.muted_foreground;
        let layout = style::Layout::new(f32::from(w.viewport_size().width), font_size);
        let mut content = div()
            .w_full()
            .flex()
            .flex_col()
            .gap(spacing.md)
            .text_color(text);
        if self.pending.is_some() {
            content = content.child(style::notice(cx, "Request pending…"));
        }
        let preview_active = self
            .arrangement
            .as_ref()
            .is_some_and(display::Arrangement::preview_active);
        if !preview_active && !self.note.is_empty() {
            content = content.child(style::notice(cx, self.note.clone()));
        }
        let preview_seconds = self.preview_seconds();
        let blocked = self.owned_display_preview();
        let revision = self.revision;
        let mut arrangement_view = self.arrangement.as_ref().map(|arrangement| {
            let weak = cx.weak_entity();
            let select: Rc<dyn Fn(&str, &mut App)> = Rc::new(move |id, cx| {
                let _ = weak.update(cx, |view, cx| view.select_display(revision, id, cx));
            });
            arrangement.render(
                self.selected_display.as_deref(),
                layout.column,
                !blocked && self.pending.is_none(),
                select,
                cx,
            )
        });
        let schedule_offer = self
            .rows
            .iter()
            .flat_map(|r| &r.controls)
            .find(|c| c.kind == ControlKind::Schedule)
            .map(|c| &c.action);
        if self.night_schedule.is_none()
            && let Some(offer) = schedule_offer
        {
            self.night_schedule = display::ScheduleEditor::new(offer.clone(), w, cx);
        }
        let mut placement = None;
        let mut panel = style::panel(cx);
        let mut visible_rows = 0usize;
        for (row_index, row) in self.rows.iter().enumerate() {
            // The owned actions exist only in the window's modal host.
            if blocked && row.presentation == RowPresentation::Preview {
                continue;
            }
            if row
                .display
                .as_deref()
                .is_some_and(|id| self.selected_display.as_deref() != Some(id))
            {
                continue;
            }
            let compact = self.compact.get_mut(&row_index);
            let factor = (font_size / 12.).max(1.);
            let width = (layout.column - 2. * f32::from(spacing.lg) - 4.).max(0.);
            let compact_horizontal = compact.is_some() && layout.column >= 430. * factor;
            let is_compact = compact.is_some();
            let mut controls = div().flex().gap(spacing.sm).items_center().flex_wrap();
            if let Some(widget) = compact {
                let extent = if compact_horizontal {
                    (260. * factor).min(width)
                } else {
                    width
                };
                controls = controls.child(widget.element(extent, w, cx));
            } else {
                if row
                    .controls
                    .iter()
                    .any(|control| control.action.accepts_input())
                {
                    if let Some((_, input)) = &self.input {
                        controls = controls.child(div().w_full().child(input.clone()));
                    }
                }
                for (index, control) in row.controls.iter().enumerate() {
                    // Never reuse a Display action focus key for a different
                    // operation/revision (especially Refresh -> timed Keep).
                    // Never include a preview token in focus keys.
                    let id = gpui::SharedString::from(match &control.action {
                        Action::RefreshDisplay => format!("display:{revision}:refresh"),
                        Action::Brightness { .. } => format!("display:{revision}:backlight"),
                        Action::MonitorBrightness { id, .. } => {
                            format!("display:{revision}:ddc:{id:?}:{index}")
                        }
                        Action::NightLight { .. } => {
                            format!("display:{revision}:night-light:{row_index}:{index}")
                        }
                        Action::Display { id, edit, .. } => {
                            format!(
                                "display:{revision}:monitor:{id:?}:{edit:?}:{row_index}:{index}"
                            )
                        }
                        Action::DisplayPreview { keep, .. } => {
                            format!("display:{revision}:preview:{keep}")
                        }
                        _ => format!("action:{row_index}:{index}"),
                    });
                    let control = control.clone();
                    match control.kind {
                        ControlKind::Radio(checked) => {
                            let weak = cx.weak_entity();
                            controls = controls.child(
                                radio(
                                    id,
                                    control.label.clone(),
                                    checked,
                                    blocked || self.pending.is_some(),
                                    cx,
                                )
                                .on_change(
                                    move |selected, _, _, cx| {
                                        if selected && !checked {
                                            let _ = weak.update(cx, |this, cx| {
                                                this.activate(revision, &control, cx)
                                            });
                                        }
                                    },
                                ),
                            );
                        }
                        ControlKind::Switch(checked) => {
                            let weak = cx.weak_entity();
                            controls = controls.child(
                                switch(id, "", checked, blocked || self.pending.is_some(), cx)
                                    .accessibility_label(control.label.clone())
                                    .on_change(move |selected, _, _, cx| {
                                        if selected != checked {
                                            let _ = weak.update(cx, |this, cx| {
                                                this.activate(revision, &control, cx)
                                            });
                                        }
                                    }),
                            );
                        }
                        ControlKind::Range => {
                            if let Some((slider, _)) = self.sliders.get(&(row_index, index)) {
                                let slider = slider.clone();
                                let Some((range, actual)) = control.action.range() else {
                                    continue;
                                };
                                let draft = slider.read(cx).value();
                                controls = controls
                                    .child(slider.clone())
                                    .child(div().text_color(muted).child(range.display(draft)))
                                    .child(
                                        button_with_state(
                                            id,
                                            "Apply",
                                            blocked || self.pending.is_some() || draft == actual,
                                            w,
                                            cx,
                                        )
                                        .on_click(
                                            cx.listener(move |this, _, _, cx| {
                                                if this.revision == revision
                                                    && this.pending.is_none()
                                                    && !this.owned_display_preview()
                                                {
                                                    let value = slider.read(cx).value();
                                                    if let Some(action) =
                                                        control.action.with_range(value)
                                                    {
                                                        this.send(revision, action, cx);
                                                    }
                                                }
                                            }),
                                        ),
                                    );
                            }
                        }
                        ControlKind::Schedule => {
                            if let Some(editor) = self.night_schedule.as_ref()
                                && editor.matches(&control.action)
                            {
                                controls = controls.child(editor.element(
                                    revision,
                                    blocked || self.pending.is_some(),
                                    w,
                                    cx,
                                ));
                            }
                        }
                        ControlKind::Button => {
                            let disabled = blocked || self.pending.is_some();
                            let button =
                                button_with_state(id, control.label.clone(), disabled, w, cx)
                                    .min_w(px(80. * (font_size / 12.).max(1.)))
                                    .flex_none();
                            controls = controls.child(button.on_click(cx.listener(
                                move |this, _, _, cx| this.activate(revision, &control, cx),
                            )));
                        }
                    }
                }
            }
            let horizontal = if is_compact {
                compact_horizontal
            } else {
                row.controls.len() == 1
                    && !row.controls[0].action.accepts_input()
                    && (matches!(row.controls[0].kind, ControlKind::Switch(_))
                        || (row.controls[0].kind == ControlKind::Button
                            && row.controls[0].label.chars().count() <= 22))
                    && layout.column >= 380. * factor
            };
            let label = if row.presentation == RowPresentation::Preview {
                let time = match preview_seconds {
                    Some(seconds) if seconds > 0 => format!("{seconds} s remaining"),
                    Some(_) => "Deadline reached · Awaiting compositor".into(),
                    None => "Awaiting compositor deadline".into(),
                };
                div()
                    .flex()
                    .flex_col()
                    .gap(spacing.xs)
                    .child(style::section_title(cx, format!("{} · {time}", row.title)))
                    .child(div().text_color(muted).child(row.detail.clone()))
            } else {
                style::label(
                    cx,
                    row.title.clone(),
                    if is_compact {
                        String::new()
                    } else {
                        row.detail.clone()
                    },
                )
            };
            let body = div()
                .w_full()
                .flex()
                .min_h(px(48.))
                .gap(spacing.md)
                .when(horizontal, |el| el.items_center().justify_between())
                .when(!horizontal, |el| el.flex_col())
                .child(label.when(horizontal, |el| el.flex_1()))
                .when(!row.controls.is_empty(), |el| {
                    el.child(controls.when(horizontal, |el| el.flex_none()))
                });
            if row.presentation == RowPresentation::Placement && arrangement_view.is_some() {
                // Reuse the actual offered directional actions adjacent to
                // the map, without inventing drag or a second placement row.
                placement = Some(body);
                continue;
            }
            if visible_rows > 0 {
                panel = panel.child(div().mx(spacing.lg).h(px(1.)).bg(colors.border));
            }
            visible_rows += 1;
            let body = body.p(spacing.lg);
            panel = if is_compact {
                // A semantic group supplies the field name while the
                // Toolkit Select/RadioGroup supplies actual value and actions.
                panel.child(
                    body.id(("display-field", row_index))
                        .role(gpui::Role::Group)
                        .aria_label(row.title.clone()),
                )
            } else {
                panel.child(body)
            };
        }
        if !preview_active && let Some(mut view) = arrangement_view.take() {
            if let Some(placement) = placement.take() {
                view = view
                    .child(div().h(px(1.)).bg(colors.border))
                    .child(placement);
            }
            content = content.child(view);
        }
        if visible_rows != 0 {
            content = content.child(panel);
        }
        // A real compositor preview expires after 15 seconds. Put its
        // available actions and ownership message above the diagram/notes,
        // even on a short window or after a scale change.
        if preview_active {
            if !self.note.is_empty() {
                content = content.child(style::notice(cx, self.note.clone()));
            }
            if let Some(view) = arrangement_view.take() {
                content = content.child(view);
            }
        }
        if let Some((_, _, text)) = &self.confirmation {
            content = content.child(
                style::panel(cx)
                    .gap(spacing.md)
                    .p(spacing.lg)
                    .child(text.clone())
                    .child(
                        div()
                            .flex()
                            .gap(spacing.md)
                            .child(button("cancel", "Cancel", w, cx).on_click(cx.listener(
                                |this, _, _, cx| {
                                    this.confirmation = None;
                                    cx.notify();
                                },
                            )))
                            .child(
                                button_with_state(
                                    "confirm",
                                    "Confirm",
                                    self.pending.is_some(),
                                    w,
                                    cx,
                                )
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        if this.revision == revision
                                            && let Some((pending_revision, action, _)) =
                                                this.confirmation.take()
                                            && pending_revision == revision
                                        {
                                            this.send(revision, action, cx);
                                        }
                                    },
                                )),
                            ),
                    ),
            );
        }
        content
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn untrusted_labels_cannot_inject_lines_or_bidi_formatting() {
        assert_eq!(safe_text("Device\ntext\u{202e}!", 32), "Device text!");
    }
    #[test]
    fn typed_input_is_bound_to_the_offered_owner_and_account() {
        let offer = Action::AccountRealName {
            owner: ":1.12".into(),
            path: "/org/freedesktop/Accounts/User1000".into(),
            uid: 1000,
            login: "local".into(),
            name: String::new(),
        };
        assert!(offer.accepts_input());
        let supplied = offer.with_input("Display name".into());
        assert!(supplied.matches_offer(&offer));
        let Action::AccountRealName {
            owner: _,
            path,
            uid,
            login,
            name,
        } = supplied
        else {
            unreachable!()
        };
        let new_owner = Action::AccountRealName {
            owner: ":1.13".into(),
            path,
            uid,
            login,
            name,
        };
        assert!(!new_owner.matches_offer(&offer));
    }
    #[test]
    fn stale_device_actions_are_not_interchangeable() {
        let offer = Action::BluetoothConnect {
            owner: ":1.2".into(),
            path: "/org/bluez/hci0/dev_a".into(),
            token: 1,
            connected: true,
        };
        let stale = Action::BluetoothConnect {
            owner: ":1.2".into(),
            path: "/org/bluez/hci0/dev_a".into(),
            token: 2,
            connected: true,
        };
        assert!(!stale.matches_offer(&offer));
        assert!(offer.matches_offer(&offer));
    }
}
