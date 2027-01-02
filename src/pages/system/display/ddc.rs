// SPDX-License-Identifier: BSD-3-Clause
//! An on-demand read on the existing Display worker. No DDC discovery in
//! snapshot(), in the GPUI thread, or in the one-second backlight observer.
use super::{Display, Target};
use crate::pages::system::{Action, Control, Row, Snapshot, worker::RequestGate};
use lawn_clients::{
    brightness::{
        BrightnessError,
        ddc::{DdcClient, DdcObservation, EXTERNAL},
    },
    display::{PhysicalDisplay, State},
};
use std::{
    cell::RefCell,
    time::{Duration, Instant},
};

#[derive(Clone, PartialEq, Eq)]
pub(in crate::pages) enum DdcChange {
    Read,
    Adjust {
        expected: DdcObservation,
        percent: Option<u8>,
    },
}

fn message(error: BrightnessError) -> String {
    use BrightnessError::*;
    match error {
        Unavailable => "Check that DDC/CI is enabled on this monitor, the supported ddcutil is installed, and your user has access.",
        Ambiguous => "Cannot identify a single DDC/CI target for this monitor.",
        InactiveSession => "Brightness is available only in an active, unlocked local session.",
        LegacyConflict => "Another brightness provider is active or its status is unknown.",
        Malformed => "The monitor did not report a usable DDC/CI luminance range.",
        InvalidValue => "Select a supported brightness from 1% to 100%.",
        Stale => "The monitor or its brightness changed. Read it again.",
        Cancelled => "The monitor brightness request was cancelled.",
        Deadline => "The DDC/CI operation timed out.",
        Rejected => "The monitor or provider did not accept this DDC/CI request.",
        Unconfirmed | ReadbackUnavailable => "The monitor did not confirm the requested value. Read its brightness again.",
    }.into()
}

// A read affordance is NOT a claim of DDC/CI support. Only the shared
// Framework can prove hardware identity and support for VCP luminance.
fn selected_external<'a>(state: &'a State, id: &str) -> Option<&'a PhysicalDisplay> {
    if !state.available() || !state.preview_token.is_empty() || id.is_empty() {
        return None;
    }
    let mut physical = state.physical.iter().filter(|p| p.session_id == id);
    let p = physical.next()?;
    (physical.next().is_none()
        && p.connection_type == EXTERNAL
        && state
            .logical
            .iter()
            .flat_map(|l| &l.destinations)
            .filter(|d| d.as_str() == id)
            .count()
            == 1)
        .then_some(p)
}

struct Reading {
    target: Target,
    seat: String,
    physical: PhysicalDisplay,
    result: Result<DdcObservation, String>,
    at: Instant,
}
impl Reading {
    fn current(&self, owner: &str, state: &State) -> bool {
        self.at.elapsed() < Duration::from_secs(90)
            && self.target.matches(owner, state)
            && self.seat == state.seat_id
            && selected_external(state, &self.physical.session_id) == Some(&self.physical)
    }
}

#[derive(Default)]
pub(super) struct MonitorBrightness(RefCell<Option<Reading>>);

impl MonitorBrightness {
    pub(super) fn clear(&self) {
        self.0.replace(None);
    }

    pub(super) fn append(
        &self,
        snapshot: &mut Snapshot,
        owner: &str,
        state: &State,
        preview_resolved: bool,
    ) {
        if !preview_resolved || !state.available() || !state.preview_token.is_empty() {
            self.clear();
            return;
        }
        if self
            .0
            .borrow()
            .as_ref()
            .is_some_and(|r| !r.current(owner, state))
        {
            self.clear();
        }
        let cached = self.0.borrow();
        for p in &state.physical {
            let id = &p.session_id;
            if selected_external(state, id).is_none() {
                continue;
            }
            let action = |change| Action::MonitorBrightness {
                target: Target::new(owner, state),
                id: id.clone(),
                change,
            };
            let reading = cached.as_ref().filter(|r| &r.physical == p);
            let row = match reading.map(|r| &r.result) {
                Some(Ok(value)) => Row::new(
                    "Monitor brightness",
                    format!(
                        "Last read: {}% · DDC/CI ({} of {})",
                        value.percent(),
                        value.current(),
                        value.maximum(),
                    ),
                )
                .control(Control::range(action(DdcChange::Adjust {
                    expected: value.clone(),
                    percent: None,
                })))
                .control(Control::new("Read again", action(DdcChange::Read))),
                Some(Err(reason)) => {
                    Row::new("Monitor brightness", format!("Unavailable · {reason}"))
                        .control(Control::new("Read again", action(DdcChange::Read)))
                }
                None => Row::new(
                    "Monitor brightness",
                    "Read this monitor’s hardware brightness via DDC/CI.",
                )
                .control(Control::new("Read brightness", action(DdcChange::Read))),
            };
            snapshot.rows.push(row.for_display(id));
        }
    }
}

impl Display {
    fn fresh_external(
        &self,
        target: &Target,
        id: &str,
    ) -> Result<(State, PhysicalDisplay), String> {
        let state = self.remote.fresh(&target.owner)?;
        self.reconcile(&target.owner, &state);
        if !target.matches(&target.owner, &state) || self.preview.borrow().is_some() {
            return Err(
                "Display state changed or preview is unresolved. Read brightness again.".into(),
            );
        }
        let p = selected_external(&state, id)
            .ok_or("This external monitor is unavailable or a display preview is active.")?
            .clone();
        Ok((state, p))
    }

    pub(super) fn ddc_request(
        &self,
        target: Target,
        id: &str,
        change: DdcChange,
        gate: &RequestGate<'_>,
    ) -> Result<String, String> {
        let (state, p) = self.fresh_external(&target, id)?;
        if let DdcChange::Adjust { expected, .. } = &change {
            let retained = self.ddc.0.borrow();
            if !retained.as_ref().is_some_and(|r| {
                r.current(&target.owner, &state)
                    && r.physical == p
                    && r.result.as_ref().ok() == Some(expected)
            }) {
                return Err("The monitor brightness reading has expired. Read it again.".into());
            }
        }
        self.ddc.clear();
        let write = matches!(change, DdcChange::Adjust { .. });
        let read = (|| -> Result<DdcObservation, String> {
            let (system, session) = self.brightness.buses()?;
            let client = DdcClient::new(system.native(), session.native());
            gate.require_open()?;
            match change {
                DdcChange::Read => async_io::block_on(client.observe(&target.owner, &state, &p)),
                DdcChange::Adjust {
                    expected,
                    percent: Some(percent),
                } => async_io::block_on(client.set_percent(
                    &target.owner,
                    &state,
                    &p,
                    &expected,
                    percent,
                    || gate.require_open().is_ok(),
                )),
                DdcChange::Adjust { percent: None, .. } => {
                    return Err("No brightness value selected.".into());
                }
            }
            .map_err(message)
        })();
        // DDC can be slow. Never publish either success or failure under a
        // replacement output, a new owner/revision, or a pending preview.
        let (after, current) = self.fresh_external(&target, id)?;
        if p != current || state.seat_id != after.seat_id {
            return Err(
                "Display changed during the request. Read the selected monitor again.".into(),
            );
        }
        let status = match &read {
            Ok(_) => Ok("Brightness read back from the requested monitor.".into()),
            Err(error) if write => Err(format!("Monitor brightness change not confirmed: {error}")),
            Err(error) => Err(format!("Cannot read monitor brightness: {error}")),
        };
        self.ddc.0.replace(Some(Reading {
            target,
            seat: state.seat_id,
            physical: p,
            result: read,
            at: Instant::now(),
        }));
        status
    }
}

#[cfg(test)]
mod tests {
    use super::super::tests::two_displays;
    use super::*;
    use crate::pages::system::ControlKind;

    #[test]
    fn external_read_is_not_a_slider_and_not_offered_for_builtin_virtual_or_unknown() {
        let mut state = two_displays();
        for (kind, supported) in [(EXTERNAL, true), (1, false), (3, false), (0, false)] {
            state.physical[0].connection_type = kind;
            let mut s = Snapshot::default();
            MonitorBrightness::default().append(&mut s, ":1.3", &state, true);
            let id = &state.physical[0].session_id;
            let read = Action::MonitorBrightness {
                target: Target::new(":1.3", &state),
                id: id.clone(),
                change: DdcChange::Read,
            };
            assert_eq!(s.offered(&read), supported);
            assert!(
                s.rows
                    .iter()
                    .flat_map(|r| &r.controls)
                    .all(|c| c.kind != ControlKind::Range)
            );
        }
    }

    #[test]
    fn ambiguous_and_inactive_outputs_do_not_offer_reads() {
        let mut state = two_displays();
        let a = &state.physical[0].session_id.clone();
        assert!(selected_external(&state, a).is_some());
        state.logical.push(state.logical[0].clone());
        assert!(selected_external(&state, a).is_none());
        state.logical.pop();
        state.physical.push(state.physical[0].clone());
        assert!(selected_external(&state, a).is_none());
        state.physical.pop();
        state.logical.remove(0);
        assert!(selected_external(&state, a).is_none());
    }

    #[test]
    fn cache_is_exact_and_waiting_for_a_preview_invalidates_it() {
        let mut state = two_displays();
        let original = state.clone();
        let mut saved = Reading {
            target: Target::new(":1.2", &state),
            seat: state.seat_id.clone(),
            physical: state.physical[0].clone(),
            result: Err("DDC/CI unavailable".into()),
            at: Instant::now(),
        };
        assert!(saved.current(":1.2", &state));
        assert!(!saved.current(":1.3", &state));
        state.applied_revision += 1;
        assert!(!saved.current(":1.2", &state));
        state = original.clone();
        state.physical[0].edid_key = "replaced".into();
        assert!(!saved.current(":1.2", &state));
        state = original.clone();
        state.seat_id.push('X');
        assert!(!saved.current(":1.2", &state));
        saved.at -= Duration::from_secs(91);
        assert!(!saved.current(":1.2", &original));
        saved.at = Instant::now();
        let ddc = MonitorBrightness(RefCell::new(Some(saved)));
        let mut snapshot = Snapshot::default();
        ddc.append(&mut snapshot, ":1.2", &original, true);
        assert!(snapshot.rows[0].detail.contains("Unavailable"));
        assert!(
            snapshot
                .rows
                .iter()
                .flat_map(|r| &r.controls)
                .all(|c| c.kind != ControlKind::Range)
        );
        let mut unresolved = Snapshot::default();
        ddc.append(&mut unresolved, ":1.2", &original, false);
        assert!(unresolved.rows.is_empty());
        assert!(ddc.0.borrow().is_none());
        state = original;
        state.preview_token = "a-foreign-preview".into();
        ddc.append(&mut unresolved, ":1.2", &state, true);
        assert!(unresolved.rows.is_empty());
    }
}
