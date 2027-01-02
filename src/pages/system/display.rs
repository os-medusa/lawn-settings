// SPDX-License-Identifier: BSD-3-Clause
//! UI adapter to the Framework's native DisplayConfig client and output model.
//! Every configuration is a compositor-owned preview; only this page's exact
//! preview may be kept or reverted. The compositor owns rollback and storage.
mod arrangement;
mod ddc;
mod night_light;
pub(super) use arrangement::{Arrangement, PreviewClock};
pub(super) use ddc::DdcChange;
pub(super) use night_light::{NightLightChange, ScheduleEditor, valid_schedule};

use super::{
    Action, Control, Row, RowPresentation, Snapshot,
    brightness::Brightness,
    safe_text,
    worker::{Remote, RequestGate, Source},
};
use crate::navigation::Page;
use lawn_clients::display::{
    DisplayClient, Operation, Output, OutputModel, PATH, ROTATION, SCALE, SERVICE, SOFTWARE_MIRROR,
    SUPPORTED_SCALES, State,
};
use lawn_toolkit::base::event_loop::EventLoop;
use std::{
    cell::RefCell,
    rc::Rc,
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Target {
    owner: String,
    instance: String,
    generation: u64,
    revision: u64,
}
impl Target {
    fn new(owner: &str, s: &State) -> Self {
        Self {
            owner: owner.to_owned(),
            instance: s.instance_id.clone(),
            generation: s.topology_generation,
            revision: s.applied_revision,
        }
    }
    fn matches(&self, owner: &str, s: &State) -> bool {
        s.available() && self == &Self::new(owner, s)
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Side {
    Left,
    Right,
    Above,
    Below,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Edit {
    Enabled(bool),
    Primary,
    Scale(u32),
    Rotation(u32),
    Resolution(i32, i32),
    Refresh(usize),
    Position(Side),
    Mirror(Option<String>),
}
impl Edit {
    fn apply(&self, id: &str, state: &State, m: &mut OutputModel) -> bool {
        let Some(i) = m.rows().iter().position(|r| r.id() == id) else {
            return false;
        };
        let r = &m.rows()[i];
        let caps = r.physical.capabilities;
        match self {
            Self::Enabled(v) => r.selected_mode().is_some() && m.set_enabled(i, *v),
            Self::Primary => r.mirror_source.is_empty() && m.set_primary(i),
            Self::Scale(v) => {
                r.enabled
                    && caps & SCALE != 0
                    && scale_choices(r).contains(v)
                    && m.set_scale(i, f64::from(*v) / 120.)
            }
            Self::Rotation(v) => r.enabled && caps & ROTATION != 0 && m.set_rotation(i, *v),
            Self::Resolution(w, h) => {
                r.enabled
                    && r.resolutions()
                        .iter()
                        .position(|size| *size == (*w, *h))
                        .is_some_and(|idx| m.set_resolution(i, idx))
            }
            Self::Refresh(idx) => {
                r.enabled
                    && r.refresh_modes()
                        .iter()
                        .position(|mode| mode == idx)
                        .is_some_and(|idx| m.set_refresh_rate(i, idx))
            }
            Self::Position(side) => {
                if !r.enabled || r.primary || !r.mirror_source.is_empty() {
                    return false;
                }
                let Some(primary) = state.logical.iter().find(|l| l.primary) else {
                    return false;
                };
                let Some(current) = state
                    .logical
                    .iter()
                    .find(|l| l.destinations.iter().any(|d| d == id))
                else {
                    return false;
                };
                let pos = match side {
                    Side::Left => primary.x.checked_sub(current.width).map(|x| (x, primary.y)),
                    Side::Right => primary.x.checked_add(primary.width).map(|x| (x, primary.y)),
                    Side::Above => primary
                        .y
                        .checked_sub(current.height)
                        .map(|y| (primary.x, y)),
                    Side::Below => primary
                        .y
                        .checked_add(primary.height)
                        .map(|y| (primary.x, y)),
                };
                pos.is_some_and(|p| m.set_position(i, p))
            }
            Self::Mirror(source) => {
                if !r.enabled {
                    return false;
                }
                let source =
                    match source {
                        // Extending a currently mirrored destination removes
                        // its association; no new mirror capability is needed.
                        None if !r.mirror_source.is_empty() => None,
                        None => return false,
                        Some(id) if caps & SOFTWARE_MIRROR != 0 => {
                            let Some(j) = m.rows().iter().enumerate().position(|(j, o)| {
                                j != i && o.id() == id && eligible_mirror_source(o)
                            }) else {
                                return false;
                            };
                            Some(j)
                        }
                        Some(_) => return false,
                    };
                m.set_mirror_source(i, source)
            }
        }
    }
}
// Keep only existing Framework presets and the compositor's own
// reported current/recommended numerators in its supported range. The
// action uses the exact 1/120 value, not its rounded percentage label.
fn scale_choices(output: &Output) -> Vec<u32> {
    let mut values = SUPPORTED_SCALES
        .iter()
        .map(|scale| (*scale * 120.).round() as u32)
        .chain([output.scale120, output.physical.recommended_scale120])
        .filter(|v| (120..=480).contains(v))
        .collect::<Vec<_>>();
    values.sort_unstable();
    values.dedup();
    values
}
fn scale_label(numerator: u32) -> String {
    let percentage = f64::from(numerator) * 100. / 120.;
    if numerator % 6 == 0 {
        format!("{percentage:.0}%")
    } else if numerator % 3 == 0 {
        format!("{percentage:.1}%")
    } else {
        format!("{percentage:.2}%")
    }
}
fn eligible_mirror_source(output: &Output) -> bool {
    output.enabled
        && output.mirror_source.is_empty()
        && output.physical.capabilities & SOFTWARE_MIRROR != 0
}
#[derive(Clone, Debug, PartialEq, Eq)]
struct Preview {
    target: Target,
    token: String,
    deadline: u64,
}
impl Preview {
    fn claim(owner: &str, before: &State, op: &Operation, after: &State) -> Option<Self> {
        if !before.preview_token.is_empty()
            || !op.succeeded
            || op.degraded
            || after.preview_token.is_empty()
            || before.instance_id != after.instance_id
            || before.topology_generation != after.topology_generation
            || op.generation != after.topology_generation
            || op.revision != after.applied_revision
            || after.applied_revision <= before.applied_revision
        {
            return None;
        }
        Some(Self {
            target: Target::new(owner, after),
            token: after.preview_token.clone(),
            deadline: after.preview_deadline_ms,
        })
    }
    fn matches(&self, owner: &str, s: &State) -> bool {
        self.target.matches(owner, s)
            && self.token == s.preview_token
            && self.deadline == s.preview_deadline_ms
    }
}
fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(u64::MAX, |v| v.as_millis().min(u64::MAX as u128) as u64)
}
fn succeeded(o: &Operation) -> bool {
    o.succeeded && !o.degraded
}
fn failure(o: Operation) -> String {
    let message = safe_text(o.message, 300);
    if message.is_empty() {
        format!("Display configuration rejected (code {}).", o.error_code)
    } else {
        message
    }
}
fn model(state: &State) -> OutputModel {
    let mut m = OutputModel::default();
    m.set_state(state);
    m
}
fn edit_action(owner: &str, state: &State, id: &str, edit: Edit) -> Action {
    Action::Display {
        target: Target::new(owner, state),
        id: id.to_owned(),
        edit,
    }
}
fn display_name(m: &OutputModel, i: usize) -> String {
    let name = m
        .name(i)
        .or_else(|| m.rows().get(i).map(|r| r.physical.connector_name.clone()))
        .unwrap_or_default();
    let name = safe_text(name, 128);
    if name.is_empty() {
        format!("Display {}", i + 1)
    } else {
        name
    }
}
fn observed_snapshot(owner: &str, state: &State, owned: Option<&Preview>) -> Snapshot {
    if !state.available() {
        return unavailable("No active display configuration reported.");
    }
    let m = model(state);
    let own_preview = owned.is_some_and(|p| p.matches(owner, state));
    let mut s = Snapshot::note(
        "Changes use a 15-second compositor preview and are automatically rolled back unless kept.",
    )
    .with_arrangement(Arrangement::new(owner, state, &m, own_preview));
    let summary = Row::new(
        "Display configuration",
        format!("{} connected", state.physical.len()),
    )
    .control(Control::new("Refresh", Action::RefreshDisplay));
    if !state.preview_token.is_empty() {
        let row = Row::new(
            "Pending preview",
            if own_preview {
                "Keep only if all displays are usable. Unconfirmed changes automatically roll back."
            } else {
                "A display preview belongs to another request. Wait for it to finish."
            },
        )
        .present_as(RowPresentation::Preview);
        let row = if let Some(p) = owned.filter(|p| p.matches(owner, state)) {
            row.control(Control::new(
                "Keep changes",
                Action::DisplayPreview {
                    target: p.target.clone(),
                    token: p.token.clone(),
                    keep: true,
                },
            ))
            .control(Control::new(
                "Revert",
                Action::DisplayPreview {
                    target: p.target.clone(),
                    token: p.token.clone(),
                    keep: false,
                },
            ))
        } else {
            row
        };
        return s.row(row).row(summary);
    }
    s = s.row(summary);
    let count = m.rows().iter().filter(|o| o.enabled).count();
    for (i, o) in m.rows().iter().enumerate() {
        let name = display_name(&m, i);
        let ca = o.physical.capabilities;
        let action = |e| edit_action(owner, state, o.id(), e);
        let mut row = Row::new(
            format!("{}. {}", i + 1, name),
            format!(
                "{} · {}{}",
                safe_text(&o.physical.connector_name, 64),
                if o.enabled { "Enabled" } else { "Disabled" },
                if o.primary { " · Primary" } else { "" }
            ),
        );
        if o.selected_mode().is_some() && (!o.enabled || count > 1) {
            row = row.control(Control::switch(
                "Display enabled",
                action(Edit::Enabled(!o.enabled)),
                o.enabled,
            ));
        }
        if o.enabled && count <= 1 {
            row.detail.push_str(" · Last active display");
        }
        if o.enabled && !o.primary && o.mirror_source.is_empty() {
            row = row.control(Control::new("Make primary", action(Edit::Primary)));
        }
        s = s.row(row.for_display(o.id()));
        if !o.enabled {
            continue;
        }
        if let Some(mode) = o.selected_mode() {
            let mut row = Row::new("Resolution", format!("{} × {}", mode.width, mode.height))
                .present_as(RowPresentation::Combo);
            let recommended_index = o.recommended_resolution_index();
            for (idx, (w, h)) in o.resolutions().into_iter().enumerate() {
                let recommended = recommended_index == Some(idx);
                row = row.control(Control::radio(
                    format!(
                        "{w} × {h}{}",
                        if recommended { " · Recommended" } else { "" }
                    ),
                    action(Edit::Resolution(w, h)),
                    (w, h) == (mode.width, mode.height),
                ));
            }
            s = s.row(row.for_display(o.id()));
            let mut row = Row::new(
                "Refresh rate",
                format!("{:.2} Hz", f64::from(mode.refresh_milli_hz) / 1000.),
            )
            .present_as(RowPresentation::Combo);
            for idx in o.refresh_modes() {
                let mode = &o.physical.modes[idx];
                row = row.control(Control::radio(
                    format!("{:.2} Hz", f64::from(mode.refresh_milli_hz) / 1000.),
                    action(Edit::Refresh(idx)),
                    idx == o.mode_index,
                ));
            }
            s = s.row(row.for_display(o.id()));
        }
        if ca & SCALE != 0 {
            let mut row =
                Row::new("Scale", scale_label(o.scale120)).present_as(RowPresentation::Combo);
            for v in scale_choices(o) {
                row = row.control(Control::radio(
                    format!(
                        "{}{}",
                        scale_label(v),
                        if v == o.physical.recommended_scale120 {
                            " · Recommended"
                        } else {
                            ""
                        }
                    ),
                    action(Edit::Scale(v)),
                    o.scale120 == v,
                ));
            }
            s = s.row(row.for_display(o.id()));
        }
        if ca & ROTATION != 0 {
            let mut row = Row::new("Orientation", "").present_as(RowPresentation::Segments);
            for (v, label) in [(0, "Normal"), (1, "Left"), (2, "Inverted"), (3, "Right")] {
                row = row.control(Control::radio(
                    label,
                    action(Edit::Rotation(v)),
                    o.rotation == v,
                ));
            }
            s = s.row(row.for_display(o.id()));
        }
        if !o.primary && o.mirror_source.is_empty() && count > 1 {
            let mut row = Row::new(
                "Placement",
                format!("X {} · Y {}", o.position.0, o.position.1),
            )
            .present_as(RowPresentation::Placement);
            for (side, label) in [
                (Side::Left, "Left of primary"),
                (Side::Right, "Right of primary"),
                (Side::Above, "Above primary"),
                (Side::Below, "Below primary"),
            ] {
                row = row.control(Control::new(label, action(Edit::Position(side))));
            }
            s = s.row(row.for_display(o.id()));
        }
        if count > 1 && (ca & SOFTWARE_MIRROR != 0 || !o.mirror_source.is_empty()) {
            let mut row = Row::new(
                "Mirroring",
                if o.mirror_source.is_empty() {
                    "Extended".to_owned()
                } else {
                    let source = m
                        .rows()
                        .iter()
                        .position(|src| src.id() == o.mirror_source)
                        .map(|index| format!("{} · {}", index + 1, display_name(&m, index)))
                        .unwrap_or_else(|| "Unavailable".into());
                    format!("Mirrored from {source}")
                },
            );
            row = row.control(Control::radio(
                "Extend",
                action(Edit::Mirror(None)),
                o.mirror_source.is_empty(),
            ));
            if ca & SOFTWARE_MIRROR != 0 {
                for (j, src) in m
                    .rows()
                    .iter()
                    .enumerate()
                    .filter(|(j, src)| *j != i && eligible_mirror_source(src))
                {
                    row = row.control(Control::radio(
                        format!("Mirror {} · {}", j + 1, display_name(&m, j)),
                        action(Edit::Mirror(Some(src.id().to_owned()))),
                        o.mirror_source == src.id(),
                    ));
                }
            }
            s = s.row(row.for_display(o.id()));
        }
    }
    s
}
fn unavailable(note: impl Into<String>) -> Snapshot {
    Snapshot::note(note).row(
        Row::new("Displays", "No current configuration available.")
            .control(Control::new("Refresh", Action::RefreshDisplay)),
    )
}
pub(super) fn create(page: Page, ev: &Rc<EventLoop>) -> Option<Rc<dyn Source>> {
    (page == Page::Display).then(|| Rc::new(Display::new(ev)) as Rc<dyn Source>)
}
struct Display {
    remote: Remote<State>,
    preview: RefCell<Option<Preview>>,
    brightness: Brightness,
    ddc: ddc::MonitorBrightness,
    night_light: night_light::NightLight,
}
impl Display {
    fn new(ev: &Rc<EventLoop>) -> Self {
        Self {
            remote: Remote::with_transport(
                ev,
                SERVICE,
                PATH,
                |bus, owner| {
                    async_io::block_on(DisplayClient::new(bus.clone(), owner).state())
                        .map_err(|e| safe_text(e.message, 300))
                },
                |bus, owner| {
                    async_io::block_on(DisplayClient::new(bus.clone(), owner).changes())
                        .map_err(|e| safe_text(e.message, 300))
                },
            ),
            preview: RefCell::new(None),
            brightness: Brightness::new(ev),
            ddc: ddc::MonitorBrightness::default(),
            night_light: night_light::NightLight::new(ev),
        }
    }
    fn client(&self, owner: &str) -> Result<DisplayClient, String> {
        Ok(DisplayClient::new(
            self.remote.exact_bus(owner)?.clone(),
            owner,
        ))
    }
    fn reconcile(&self, owner: &str, s: &State) {
        if self.preview.borrow().as_ref().is_some_and(|p| {
            // A replaced owner or a valid current state can retire an
            // owned preview. An unavailable state from the same owner
            // is not proof of rollback; preserve only the old exact
            // token (never offer actions against unavailable state).
            p.target.owner != owner || (s.available() && !p.matches(owner, s))
        }) {
            self.preview.replace(None);
        }
    }
}
impl Source for Display {
    fn snapshot(&self) -> Snapshot {
        match self.remote.observe(false) {
            Ok((owner, s)) => {
                self.reconcile(&owner, &s);
                let owned = self.preview.borrow();
                let mut snapshot = observed_snapshot(&owner, &s, owned.as_ref());
                self.ddc.append(&mut snapshot, &owner, &s, owned.is_none());
                self.night_light
                    .append(&mut snapshot, &owner, &s, owned.is_none());
                if s.preview_token.is_empty() {
                    self.brightness
                        .append(snapshot, self.preview.borrow().is_none())
                } else {
                    // Do not introduce another adjustment while the actual
                    // display-mode preview is awaiting confirmation.
                    snapshot
                }
            }
            Err(e) => {
                self.ddc.clear();
                self.night_light.invalidate();
                let snapshot = unavailable(e).row(night_light::unavailable());
                self.brightness
                    .append(snapshot, self.preview.borrow().is_none())
            }
        }
    }
    fn request(&self, action: Action, gate: &RequestGate<'_>) -> Result<String, String> {
        if action == Action::RefreshDisplay {
            // Refresh the independent hardware observation even when the
            // compositor display configuration is not currently available.
            self.ddc.clear();
            self.brightness.refresh();
            self.remote.observe(true)?;
            self.night_light.invalidate();
            return Ok("Display configuration refreshed.".into());
        }
        match action {
            Action::NightLight {
                target,
                expected,
                change,
            } => self.night_light_request(target, expected, change, gate),
            Action::MonitorBrightness { target, id, change } => {
                self.ddc_request(target, &id, change, gate)
            }
            Action::Brightness {
                expected,
                target: Some(percent),
            } => {
                // A fresh compositor observation, not its signal cache,
                // is required before adjusting brightness. An independent
                // backlight remains available when mode state genuinely is
                // unavailable, unless this page has an unresolved own
                // preview. This is a conservative preflight, not a claim
                // of atomic exclusion between independent system services.
                if let Ok((owner, state)) = self.remote.observe(true) {
                    self.reconcile(&owner, &state);
                    if !state.preview_token.is_empty() {
                        return Err("Wait for the current display preview to finish.".into());
                    }
                }
                if self.preview.borrow().is_some() {
                    return Err("The earlier display preview is unresolved. Refresh before adjusting brightness.".into());
                }
                self.brightness.set(&expected, percent, gate)
            }
            Action::Display { target, id, edit } => {
                let state = self.remote.fresh(&target.owner)?;
                self.reconcile(&target.owner, &state);
                if !target.matches(&target.owner, &state) || !state.preview_token.is_empty() {
                    return Err("Display state changed. Review the current configuration.".into());
                }
                let mut m = model(&state);
                if !edit.apply(&id, &state, &mut m) {
                    return Err("This display change is unavailable or no longer needed.".into());
                }
                let mut client = self.client(&target.owner)?;
                gate.require_open()?;
                let op = async_io::block_on(client.apply(
                    &state,
                    &m.requests(),
                    m.primary(),
                    &m.placements(),
                    &m.mirror_groups(),
                    true,
                ))
                .map_err(|e| safe_text(e.message, 300));
                let after = self.remote.fresh(&target.owner);
                let op = op?;
                if !succeeded(&op) {
                    return Err(failure(op));
                }
                let after = after?;
                let p=Preview::claim(&target.owner,&state,&op,&after).ok_or("Preview was not confirmed as belonging to this request; it will not be kept automatically.")?;
                self.preview.replace(Some(p));
                Ok(
                    "Preview applied. Keep the changes or let the compositor roll them back."
                        .into(),
                )
            }
            Action::DisplayPreview {
                target,
                token,
                keep,
            } => {
                let state = self.remote.fresh(&target.owner)?;
                self.reconcile(&target.owner, &state);
                if !self.preview.borrow().as_ref().is_some_and(|p| {
                    p.target == target && p.token == token && p.matches(&target.owner, &state)
                }) {
                    return Err("This display preview has expired or is no longer ours.".into());
                }
                if keep && now_ms() >= state.preview_deadline_ms {
                    return Err("Display preview expired; the compositor will revert it.".into());
                }
                let client = self.client(&target.owner)?;
                gate.require_open()?;
                let op = if keep {
                    async_io::block_on(client.confirm_with_result(&token))
                } else {
                    async_io::block_on(client.revert_with_result(&token))
                }
                .map_err(|e| safe_text(e.message, 300))?;
                let after = self.remote.fresh(&target.owner)?;
                self.reconcile(&target.owner, &after);
                if !succeeded(&op) {
                    return Err(failure(op));
                }
                if !after.preview_token.is_empty()
                    || after.instance_id != target.instance
                    || !op.visible_in(&after)
                {
                    return Err("Final display configuration was not confirmed.".into());
                }
                Ok(if keep {
                    "Display configuration kept."
                } else {
                    "Previous display configuration restored."
                }
                .into())
            }
            _ => Err("Unsupported display action.".into()),
        }
    }
}
impl Drop for Display {
    fn drop(&mut self) {
        // The preview is already bounded by the service timer. Revert only
        // the exact preview this page created when closing the page; never
        // guess another token or a replacement service.
        if let Some(p) = self.preview.get_mut().take() {
            if let Ok(client) = self.client(&p.target.owner) {
                let _ = async_io::block_on(async {
                    futures_lite::future::or(
                        async {
                            let _ = client.revert_with_result(&p.token).await;
                        },
                        async {
                            async_io::Timer::after(std::time::Duration::from_secs(2)).await;
                        },
                    )
                    .await
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    pub(super) fn two_displays() -> State {
        use lawn_clients::display::{LogicalDisplay, Mode, PhysicalDisplay, Placement};
        let physical = |id: &str, capabilities| PhysicalDisplay {
            session_id: id.into(),
            persistent_key: id.into(),
            port_key: id.into(),
            edid_key: String::new(),
            connector_name: id.into(),
            device_path: String::new(),
            base_connector_key: String::new(),
            path_topology: vec![],
            make: String::new(),
            model: "Test display".into(),
            physical_width_mm: 0,
            physical_height_mm: 0,
            connection_type: 2,
            capabilities,
            recommended_scale120: 120,
            modes: vec![
                Mode {
                    width: 1920,
                    height: 1080,
                    refresh_milli_hz: 60000,
                    current: true,
                    ..Default::default()
                },
                Mode {
                    width: 1280,
                    height: 720,
                    refresh_milli_hz: 60000,
                    ..Default::default()
                },
            ],
        };
        let logical = |id: &str, x: i32| LogicalDisplay {
            id: id.into(),
            wayland_name: id.into(),
            destinations: vec![id.into()],
            x,
            y: 0,
            width: 1920,
            height: 1080,
            work_x: x,
            work_y: 0,
            work_width: 1920,
            work_height: 1080,
            scale120: 120,
            rotation: 0,
            primary: x == 0,
        };
        State {
            instance_id: "test".into(),
            topology_generation: 1,
            applied_revision: 1,
            physical: vec![
                physical("A", SCALE | ROTATION | SOFTWARE_MIRROR),
                physical("B", 0),
            ],
            logical: vec![logical("A", 0), logical("B", 1920)],
            placements: vec![Placement {
                display_id: "B".into(),
                parent_id: "A".into(),
                edge: 1,
                offset: 0,
            }],
            ..Default::default()
        }
    }
    #[test]
    fn actual_framework_model_enforces_bounds_and_caps() {
        let s = two_displays();
        let mut m = model(&s);
        assert!(!Edit::Scale(150).apply("B", &s, &mut m));
        assert!(!Edit::Rotation(1).apply("B", &s, &mut m));
        assert!(!Edit::Resolution(640, 480).apply("A", &s, &mut m));
        assert!(Edit::Scale(150).apply("A", &s, &mut m));
        assert_eq!(m.requests()[0].scale120, 150);
        assert!(Edit::Resolution(1280, 720).apply("A", &s, &mut m));
        assert_eq!(m.requests()[0].mode.width, 1280);
        assert!(Edit::Enabled(false).apply("B", &s, &mut m));
        assert!(!Edit::Enabled(false).apply("A", &s, &mut m));
    }
    #[test]
    fn only_matching_operation_revision_claims_preview() {
        let before = State {
            instance_id: "instance".into(),
            topology_generation: 3,
            applied_revision: 7,
            ..Default::default()
        };
        let mut after = before.clone();
        after.applied_revision = 8;
        after.preview_token = "preview".into();
        after.preview_deadline_ms = 12000;
        let op = Operation {
            succeeded: true,
            generation: 3,
            revision: 8,
            token: "operation".into(),
            ..Default::default()
        };
        let p = Preview::claim(":1.1", &before, &op, &after).unwrap();
        assert_eq!(p.token, "preview");
        assert!(p.matches(":1.1", &after));
        assert!(!p.matches(":1.2", &after));
        after.applied_revision = 9;
        assert!(Preview::claim(":1.1", &before, &op, &after).is_none());
        assert!(!p.matches(":1.1", &after));
    }
    #[test]
    fn foreign_preview_never_offers_keep_or_revert() {
        let s = State {
            instance_id: "instance".into(),
            preview_token: "foreign".into(),
            preview_deadline_ms: 12000,
            ..Default::default()
        };
        let shot = observed_snapshot(":1.1", &s, None);
        assert!(
            shot.rows
                .iter()
                .flat_map(|r| r.controls.iter())
                .all(|c| !matches!(c.action, Action::DisplayPreview { .. }))
        );
    }
}
