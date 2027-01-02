// SPDX-License-Identifier: BSD-3-Clause
//! Native compositor color policy. Settings edits its observed configuration;
//! it owns neither the local-time schedule nor any display color transform.
use super::{Display, Target};
use crate::{
    pages::system::{
        Action, Control, Row, RowPresentation, Snapshot, SystemView, safe_text,
        worker::{Remote, RequestGate},
    },
    style,
};
use gpui::{Context, Div, Entity, Role, Subscription, Window, div, prelude::*};
use lawn_clients::display::{
    PATH, SERVICE, State,
    night_light::{
        KELVIN_STEP, MAX_KELVIN, MIN_KELVIN, NightLightClient, NightLightConfiguration,
        NightLightMode, NightLightObservation, NightLightStatus,
    },
};
use lawn_toolkit::{
    base::event_loop::EventLoop,
    ui::{
        base_theme::tokens,
        controls::button_with_state,
        input::{HourCycle, TimeField, TimeFieldState, TimePrecision},
    },
};
use std::{cell::RefCell, rc::Rc};

#[derive(Clone, PartialEq, Eq)]
pub(in crate::pages) enum NightLightChange {
    Enable(bool),
    Mode(NightLightMode),
    Warmth(Option<u32>),
    Schedule(Option<(u32, u32)>),
    // The native server explicitly supports idempotent reapply to retire
    // a compatibility client's transient color override.
    RestoreSaved,
}
pub(in crate::pages::system) fn valid_schedule(start: u32, end: u32) -> bool {
    start < 1440 && end < 1440 && start != end
}

impl NightLightChange {
    fn apply(&self, observed: &NightLightObservation) -> Option<NightLightConfiguration> {
        let current = &observed.configuration;
        if self == &Self::RestoreSaved {
            return (observed.available
                && observed.can_configure
                && observed.status == NightLightStatus::LegacyOverride
                && current.is_valid())
            .then(|| current.clone());
        }
        let mut config = current.clone();
        match self {
            Self::Enable(enabled) => config.enabled = *enabled,
            Self::Mode(mode) => config.mode = *mode,
            Self::Warmth(Some(kelvin))
                if (MIN_KELVIN..=MAX_KELVIN).contains(kelvin)
                    && (*kelvin - MIN_KELVIN) % KELVIN_STEP == 0 =>
            {
                config.kelvin = *kelvin;
            }
            Self::Schedule(Some((start, end)))
                if current.mode == NightLightMode::Custom && valid_schedule(*start, *end) =>
            {
                config.start_minute = *start;
                config.end_minute = *end;
            }
            _ => return None,
        }
        (config != *current && config.is_valid()).then_some(config)
    }
}

fn minute_text(minute: u32) -> String {
    format!("{:02}:{:02}", minute / 60, minute % 60)
}

fn matching_owner(owner: &str, display: &State, observed: &NightLightObservation) -> bool {
    display.available()
        && observed.owner == owner
        && display.instance_id == observed.instance_id
        && display.seat_id == observed.seat_id
}

pub(super) struct NightLight {
    remote: Remote<NightLightObservation>,
    display_scope: RefCell<Option<Target>>,
}

impl NightLight {
    pub(super) fn new(ev: &Rc<EventLoop>) -> Self {
        Self {
            remote: Remote::with_transport(
                ev,
                SERVICE,
                PATH,
                |bus, owner| {
                    async_io::block_on(NightLightClient::new(bus.clone(), owner).observe())
                        .map_err(|e| safe_text(e.message, 220))
                },
                |bus, owner| {
                    async_io::block_on(NightLightClient::new(bus.clone(), owner).changes())
                        .map_err(|e| safe_text(e.message, 220))
                },
            ),
            display_scope: RefCell::new(None),
        }
    }

    pub(super) fn invalidate(&self) {
        self.display_scope.replace(None);
    }

    pub(super) fn append(
        &self,
        snapshot: &mut Snapshot,
        owner: &str,
        state: &State,
        preview_resolved: bool,
    ) {
        // Keep the mode preview dialog and its priority. A color policy
        // action must never race an unresolved preview in this page.
        if !state.preview_token.is_empty() || !preview_resolved {
            self.invalidate();
            return;
        }
        if !state.available() {
            self.invalidate();
            snapshot.rows.push(unavailable());
            return;
        }
        let current = Target::new(owner, state);
        let changed = self.display_scope.replace(Some(current.clone())).as_ref() != Some(&current);
        let rows = match self.remote.observe(changed) {
            Ok((actual_owner, observed))
                if actual_owner == owner && matching_owner(owner, state, &observed) =>
            {
                night_rows(owner, state, &observed)
            }
            _ => vec![unavailable()],
        };
        // Global system policy, adjacent to (but never part of) hardware
        // backlight and the selected monitor's per-output controls.
        snapshot
            .rows
            .splice(1.min(snapshot.rows.len())..1.min(snapshot.rows.len()), rows);
    }
}

pub(super) fn unavailable() -> Row {
    Row::new(
        "Night Light",
        "Current compositor color policy is unavailable.",
    )
}

fn night_rows(owner: &str, display: &State, observed: &NightLightObservation) -> Vec<Row> {
    if !display.preview_token.is_empty() {
        return vec![];
    }
    // Revision zero / unavailable is the absence of the native policy
    // controller. Its wire defaults are NOT saved user preferences.
    if !observed.available || observed.revision == 0 {
        return vec![unavailable()];
    }
    let config = &observed.configuration;
    let coherent = matching_owner(owner, display, observed)
        && config.is_valid()
        && (MIN_KELVIN..=MAX_KELVIN).contains(&observed.target_kelvin)
        && (!observed.can_configure || observed.available)
        && observed.requested_outputs <= observed.supported_outputs;
    if !coherent {
        return vec![unavailable()];
    }
    let status = match observed.status {
        NightLightStatus::Unavailable => "Unavailable on the current outputs",
        NightLightStatus::Neutral if !config.enabled => "Off",
        NightLightStatus::Neutral
            if config.kelvin != MAX_KELVIN
                && config.mode == NightLightMode::Custom
                && !observed.active =>
        {
            "Outside the scheduled hours"
        }
        NightLightStatus::Neutral => "Neutral target",
        NightLightStatus::Warming => "Warmer color requested",
        NightLightStatus::Deferred => "Temporarily paused by the compositor",
        NightLightStatus::LegacyOverride => "A separate legacy color request is active",
    };
    let mut detail = format!(
        "{status} · {} eligible display(s)",
        observed.supported_outputs
    );
    if matches!(observed.status, NightLightStatus::Warming) {
        detail.push_str(&format!(
            " · Target {} K on {} display(s)",
            observed.target_kelvin, observed.requested_outputs,
        ));
    }
    let action = |change| Action::NightLight {
        target: Target::new(owner, display),
        expected: observed.clone(),
        change,
    };
    let adjustable = observed.available && observed.can_configure;
    if !adjustable {
        detail.push_str(" · Editing unavailable");
    }
    let mut main = Row::new("Night Light", detail);
    if adjustable {
        main = main.control(Control::switch(
            "Night Light enabled",
            action(NightLightChange::Enable(!config.enabled)),
            config.enabled,
        ));
        if observed.status == NightLightStatus::LegacyOverride {
            main = main.control(Control::new(
                "Restore saved policy",
                action(NightLightChange::RestoreSaved),
            ));
        }
    }
    let mut rows = vec![main];
    let mode = match config.mode {
        NightLightMode::Manual => "Always while enabled",
        NightLightMode::Custom => "Custom hours",
    };
    // Show the actual saved values while temporarily unavailable, without
    // interactive controls. Disable/enable remains one server policy.
    let mut warmth = Row::new(
        "Color temperature",
        format!(
            "Saved target: {} K (approximate) · Lower is warmer",
            config.kelvin
        ),
    );
    let mut schedule = Row::new("Schedule", mode).present_as(RowPresentation::Combo);
    if adjustable {
        warmth = warmth.control(Control::range(action(NightLightChange::Warmth(None))));
        for (candidate, label) in [
            (NightLightMode::Manual, "Always while enabled"),
            (NightLightMode::Custom, "Custom hours"),
        ] {
            schedule = schedule.control(Control::radio(
                label,
                action(NightLightChange::Mode(candidate)),
                config.mode == candidate,
            ));
        }
    }
    rows.push(warmth);
    rows.push(schedule);
    if config.mode == NightLightMode::Custom {
        let detail = format!(
            "Saved: {} – {} local time{}",
            minute_text(config.start_minute),
            minute_text(config.end_minute),
            if config.start_minute > config.end_minute {
                " · Ends the next day"
            } else {
                ""
            },
        );
        let mut hours = Row::new("Custom hours", detail);
        if adjustable {
            hours = hours.control(Control::schedule(action(NightLightChange::Schedule(None))));
        }
        rows.push(hours);
    }
    rows
}

impl Display {
    pub(super) fn night_light_request(
        &self,
        target: Target,
        expected: NightLightObservation,
        change: NightLightChange,
        gate: &RequestGate<'_>,
    ) -> Result<String, String> {
        let state = self.remote.fresh(&target.owner)?;
        self.reconcile(&target.owner, &state);
        if !target.matches(&target.owner, &state)
            || !state.preview_token.is_empty()
            || self.preview.borrow().is_some()
            || !matching_owner(&target.owner, &state, &expected)
        {
            return Err(
                "Display configuration changed or the earlier preview is unresolved.".into(),
            );
        }
        let actual = self.night_light.remote.fresh(&target.owner)?;
        if actual != expected || !actual.available || !actual.can_configure {
            return Err(
                "Night Light changed or is unavailable. Review the current controls.".into(),
            );
        }
        let config = change
            .apply(&actual)
            .ok_or("Choose a different valid Night Light setting.")?;
        // Use the actual owner and same worker transport, and ask the
        // Framework to revalidate the complete observed policy before send.
        let bus = self.night_light.remote.exact_bus(&target.owner)?.clone();
        let client = NightLightClient::new(bus, target.owner.clone());
        let result = async_io::block_on(
            client.set_configuration(&actual, &config, || gate.require_open().is_ok()),
        );
        // Force a real refresh on either success or failure. Never
        // synthesize an accepted configuration or retry an uncertain write.
        let after = self.night_light.remote.fresh(&target.owner);
        let result = result.map_err(|e| safe_text(e.message, 220))?;
        let after = after?;
        let display = self.remote.fresh(&target.owner)?;
        self.reconcile(&target.owner, &display);
        if !matching_owner(&target.owner, &display, &after)
            || !target.matches(&target.owner, &display)
            || !display.preview_token.is_empty()
            || self.preview.borrow().is_some()
            || after.owner != result.owner
            || after.instance_id != result.instance_id
            || after.seat_id != result.seat_id
            || after.revision != result.revision
            || after.configuration != config
        {
            return Err(
                "Night Light configuration result not confirmed. Review current state.".into(),
            );
        }
        if change == NightLightChange::RestoreSaved
            && after.status == NightLightStatus::LegacyOverride
        {
            return Err(
                "Night Light policy submitted, but the legacy override is still reported.".into(),
            );
        }
        Ok("Night Light configuration confirmed by the compositor.".into())
    }
}

/// Two native Toolkit time fields hold a local draft only while their
/// complete original offer remains visible. No private policy timer, text
/// parser, or additional event source. Submit both times as one transaction.
pub(in crate::pages::system) struct ScheduleEditor {
    offer: Action,
    start: Entity<TimeFieldState>,
    end: Entity<TimeFieldState>,
    _watch: [Subscription; 2],
}

impl ScheduleEditor {
    pub(in crate::pages::system) fn new(
        offer: Action,
        window: &mut Window,
        cx: &mut Context<SystemView>,
    ) -> Option<Self> {
        let Action::NightLight {
            expected,
            change: NightLightChange::Schedule(None),
            ..
        } = &offer
        else {
            return None;
        };
        if !valid_schedule(
            expected.configuration.start_minute,
            expected.configuration.end_minute,
        ) {
            return None;
        }
        // The native TimeField consumes its own civil time type. Conversion
        // from the validated wire minutes uses its HH:MM representation;
        // no new editor model, timezone handling, or dependency.
        let start = minute_text(expected.configuration.start_minute)
            .parse()
            .ok()?;
        let end = minute_text(expected.configuration.end_minute)
            .parse()
            .ok()?;
        let first = cx.new(|cx| {
            let mut state = TimeFieldState::new(window, cx)
                .precision(TimePrecision::Minute)
                .hour_cycle(HourCycle::H23);
            state.set_time(start, window, cx);
            state
        });
        let last = cx.new(|cx| {
            let mut state = TimeFieldState::new(window, cx)
                .precision(TimePrecision::Minute)
                .hour_cycle(HourCycle::H23);
            state.set_time(end, window, cx);
            state
        });
        let watch_first = cx.observe(&first, |_, _, cx| cx.notify());
        let watch_last = cx.observe(&last, |_, _, cx| cx.notify());
        Some(Self {
            offer,
            start: first,
            end: last,
            _watch: [watch_first, watch_last],
        })
    }

    pub(in crate::pages::system) fn matches(&self, offer: &Action) -> bool {
        &self.offer == offer
    }

    fn draft(&self, cx: &gpui::App) -> (u32, u32) {
        let first = self.start.read(cx).time();
        let last = self.end.read(cx).time();
        (
            u32::from(first.hour() as u8) * 60 + u32::from(first.minute() as u8),
            u32::from(last.hour() as u8) * 60 + u32::from(last.minute() as u8),
        )
    }

    pub(in crate::pages::system) fn element(
        &self,
        revision: u64,
        blocked: bool,
        window: &mut Window,
        cx: &mut Context<SystemView>,
    ) -> Div {
        let t = tokens(cx);
        let (spacing, colors, radius) = (t.spacing, t.colors, t.radius);
        let field = |id: String, label: &str, entity: &Entity<TimeFieldState>| {
            // Native TimeField supplies segment selection, editing, focus and
            // accessibility value. Only decorate its existing segment slot.
            div()
                .id(format!("{id}:group"))
                .role(Role::Group)
                .aria_label(label.to_owned())
                .flex()
                .items_center()
                .justify_between()
                .gap(spacing.sm)
                .child(style::label(cx, label.to_owned(), String::new()))
                .child(
                    TimeField::new(id, entity)
                        .disabled(blocked)
                        .flex()
                        .items_center()
                        .gap(spacing.xs)
                        .p(spacing.sm)
                        .border_1()
                        .border_color(colors.border)
                        .rounded(radius.sm)
                        .render_segment(|segment, state, _, cx| {
                            let t = tokens(cx);
                            segment
                                .px(t.spacing.xs)
                                .rounded(t.radius.sm)
                                .when(state.is_selected(), |part| {
                                    part.bg(t.colors.primary)
                                        .text_color(t.colors.primary_foreground)
                                })
                                .into_any_element()
                        }),
                )
        };
        let (start, end) = self.draft(cx);
        let can_apply = self.offer.with_schedule(start, end).is_some();
        let offer = self.offer.clone();
        div()
            .w_full()
            .flex()
            .flex_col()
            .gap(spacing.sm)
            .child(field(
                format!("night-start:{revision}"),
                "Start time",
                &self.start,
            ))
            .child(field(
                format!("night-end:{revision}"),
                "End time",
                &self.end,
            ))
            .when(start == end, |el| {
                el.child(div().text_color(colors.muted_foreground).child(
                    "Start and end must differ. Choose Always while enabled for a full day.",
                ))
            })
            .when(start > end, |el| {
                el.child(
                    div()
                        .text_color(colors.muted_foreground)
                        .child("This schedule would end the next day."),
                )
            })
            .child(
                div().flex().justify_end().child(
                    button_with_state(
                        format!("night-schedule-apply:{revision}"),
                        "Apply schedule",
                        blocked || !can_apply,
                        window,
                        cx,
                    )
                    .on_click(cx.listener(move |view, _, _, cx| {
                        if view.revision != revision
                            || view.pending.is_some()
                            || view.owned_display_preview()
                        {
                            return;
                        }
                        let Some(editor) = view
                            .night_schedule
                            .as_ref()
                            .filter(|editor| editor.matches(&offer))
                        else {
                            return;
                        };
                        let (start, end) = editor.draft(cx);
                        if let Some(action) = offer.with_schedule(start, end) {
                            view.send(revision, action, cx);
                        }
                    })),
                ),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::two_displays;
    use super::*;
    use crate::pages::system::ControlKind;

    fn example(state: &State) -> NightLightObservation {
        NightLightObservation {
            owner: ":1.17".into(),
            instance_id: state.instance_id.clone(),
            seat_id: state.seat_id.clone(),
            revision: 4,
            available: true,
            can_configure: true,
            configuration: NightLightConfiguration {
                enabled: true,
                mode: NightLightMode::Custom,
                kelvin: 4300,
                start_minute: 21 * 60 + 13,
                end_minute: 6 * 60 + 48,
            },
            active: false,
            target_kelvin: MAX_KELVIN,
            status: NightLightStatus::Neutral,
            supported_outputs: 2,
            requested_outputs: 0,
        }
    }

    #[test]
    fn observed_custom_schedule_has_exact_time_draft_and_atomic_apply() {
        let state = two_displays();
        let actual = example(&state);
        let rows = night_rows(":1.17", &state, &actual);
        assert_eq!(rows.len(), 4);
        assert!(rows[0].detail.contains("Outside the scheduled hours"));
        assert!(rows[3].detail.contains("21:13 – 06:48"));
        assert!(rows[3].detail.contains("Ends the next day"));
        assert!(rows.iter().all(|row| row.display.is_none()));
        assert_eq!(rows[3].controls.len(), 1);
        assert!(rows[3].controls[0].kind == ControlKind::Schedule);
        let offered = &rows[3].controls[0].action;
        assert!(offered.with_schedule(0, 0).is_none());
        assert!(offered.with_schedule(1440, 0).is_none());
        assert!(offered.with_schedule(21 * 60 + 13, 6 * 60 + 48).is_none());
        let requested = offered.with_schedule(1439, 0).unwrap();
        assert!(requested.matches_offer(offered));
        let Action::NightLight {
            expected, change, ..
        } = requested
        else {
            panic!("expected schedule");
        };
        assert_eq!(expected, actual);
        let config = change.apply(&expected).unwrap();
        assert_eq!((config.start_minute, config.end_minute), (1439, 0));
        assert_eq!(config.kelvin, expected.configuration.kelvin);
        assert_eq!(config.enabled, expected.configuration.enabled);
        assert_eq!(config.mode, expected.configuration.mode);

        let mut replaced = actual.clone();
        replaced.revision += 1;
        let rows = night_rows(":1.17", &state, &replaced);
        assert!(
            !offered
                .with_schedule(1439, 0)
                .unwrap()
                .matches_offer(&rows[3].controls[0].action)
        );
    }

    #[test]
    fn only_observed_available_configurable_current_owner_can_offer_controls() {
        let mut state = two_displays();
        let mut actual = example(&state);
        let valid = night_rows(":1.17", &state, &actual);
        assert_eq!(valid[0].controls.len(), 1);
        actual.can_configure = false;
        assert!(
            night_rows(":1.17", &state, &actual)
                .iter()
                .all(|r| r.controls.is_empty())
        );
        actual.can_configure = true;
        assert!(
            night_rows(":1.18", &state, &actual)
                .iter()
                .all(|r| r.controls.is_empty())
        );
        actual.available = false;
        assert!(
            night_rows(":1.17", &state, &actual)
                .iter()
                .all(|r| r.controls.is_empty())
        );
        actual.available = true;
        state.preview_token = "foreign mode preview".into();
        assert!(night_rows(":1.17", &state, &actual).is_empty());
    }

    #[test]
    fn missing_policy_does_not_publish_default_values_but_a_deferred_policy_keeps_its_saved_values()
    {
        let state = two_displays();
        let mut actual = example(&state);
        actual.can_configure = false;
        actual.status = NightLightStatus::Unavailable;
        actual.supported_outputs = 0;
        actual.available = false;
        actual.revision = 0;
        let missing = night_rows(":1.17", &state, &actual);
        assert!(missing == vec![unavailable()]);
        actual.available = true;
        let invalid = night_rows(":1.17", &state, &actual);
        assert!(invalid == vec![unavailable()]);
        actual.revision = 7;
        let saved = night_rows(":1.17", &state, &actual);
        assert_eq!(saved.len(), 4);
        assert!(saved[1].detail.contains("4300 K"));
        assert!(saved[3].detail.contains("21:13 – 06:48"));
        assert!(saved.iter().all(|r| r.controls.is_empty()));
        actual.status = NightLightStatus::Deferred;
        actual.supported_outputs = 2;
        assert_eq!(night_rows(":1.17", &state, &actual).len(), 4);
    }

    #[test]
    fn restore_saved_policy_is_an_explicit_legacy_override_action_only() {
        let state = two_displays();
        let mut actual = example(&state);
        let action = |expected: &NightLightObservation| Action::NightLight {
            target: Target::new(":1.17", &state),
            expected: expected.clone(),
            change: NightLightChange::RestoreSaved,
        };
        assert!(NightLightChange::RestoreSaved.apply(&actual).is_none());
        assert!(
            night_rows(":1.17", &state, &actual)
                .iter()
                .flat_map(|r| &r.controls)
                .all(|c| c.action != action(&actual))
        );
        actual.status = NightLightStatus::LegacyOverride;
        assert_eq!(
            NightLightChange::RestoreSaved.apply(&actual),
            Some(actual.configuration.clone())
        );
        assert!(
            night_rows(":1.17", &state, &actual)
                .iter()
                .flat_map(|r| &r.controls)
                .any(|c| c.action == action(&actual))
        );
        actual.can_configure = false;
        assert!(NightLightChange::RestoreSaved.apply(&actual).is_none());
        assert!(
            night_rows(":1.17", &state, &actual)
                .iter()
                .flat_map(|r| &r.controls)
                .all(|c| c.action != action(&actual))
        );
    }

    #[test]
    fn neutral_kelvin_is_not_mistaken_for_outside_the_schedule() {
        let state = two_displays();
        let mut actual = example(&state);
        actual.configuration.kelvin = MAX_KELVIN;
        actual.active = false;
        for mode in [NightLightMode::Manual, NightLightMode::Custom] {
            actual.configuration.mode = mode;
            let rows = night_rows(":1.17", &state, &actual);
            assert!(rows[0].detail.contains("Neutral target"));
            assert!(!rows[0].detail.contains("Outside"));
        }
    }

    #[test]
    fn temperature_uses_actual_native_bounds_and_never_changes_brightness_or_schedule() {
        let state = two_displays();
        let actual = example(&state);
        let rows = night_rows(":1.17", &state, &actual);
        let offer = &rows[1].controls[0].action;
        assert_eq!(
            offer.range().unwrap().1,
            f64::from(actual.configuration.kelvin)
        );
        assert!(offer.with_range(f64::NAN).is_none());
        assert!(offer.with_range(3001.).is_none());
        assert!(offer.with_range(2000.).is_none());
        assert!(offer.with_range(4300.).is_none());
        let changed = offer.with_range(3500.).unwrap();
        assert!(changed.matches_offer(offer));
        let Action::NightLight {
            expected, change, ..
        } = changed
        else {
            panic!("wrong action");
        };
        let config = change.apply(&expected).unwrap();
        assert_eq!(config.kelvin, 3500);
        assert_eq!(config.start_minute, expected.configuration.start_minute);
        assert_eq!(config.end_minute, expected.configuration.end_minute);

        let mut actual = actual;
        actual.status = NightLightStatus::Warming;
        actual.requested_outputs = 2;
        actual.target_kelvin = 4300;
        let rows = night_rows(":1.17", &state, &actual);
        assert!(rows[0].detail.contains("Warmer color requested"));
        assert!(!rows[0].detail.contains("applied"));
    }
}
