// SPDX-License-Identifier: BSD-3-Clause
//! Read-only diagram of the compositor's actual logical outputs.
//! Selection is local UI state, not a display action or a placement draft.
use super::{Target, display_name, now_ms};
use crate::style;
use gpui::{App, Div, FontWeight, div, prelude::*, px};
use lawn_clients::display::{OutputModel, State};
use lawn_toolkit::ui::{
    base_theme::tokens,
    controls::{Button, radio},
};
use std::{collections::BTreeSet, rc::Rc};

#[derive(Clone, PartialEq, Eq)]
struct Monitor {
    id: String,
    label: String,
    connector: String,
    primary: bool,
    enabled: bool,
}

impl Monitor {
    fn description(&self, n: usize) -> String {
        let mut label = format!("{n}. {}", self.label);
        if !self.connector.is_empty() && self.connector != self.label {
            label.push_str(&format!(" · {}", self.connector));
        }
        if self.primary {
            label.push_str(" · Primary");
        }
        label.push_str(if self.enabled {
            " · Enabled"
        } else {
            " · Disabled"
        });
        label
    }
}

#[derive(Clone, PartialEq, Eq)]
struct Logical {
    /// Indices into this snapshot's physical monitor list. The first is the
    /// compositor's logical source; mirrors share the same rectangle.
    monitors: Vec<usize>,
    x: i32,
    y: i32,
    width: i32,
    height: i32,
    primary: bool,
}

/// Exact reported preview lifetime and epoch deadline. Token remains
/// private identity for UI retirement; not a new authority or request.
#[derive(Clone, PartialEq, Eq)]
pub(in crate::pages::system) struct PreviewClock {
    target: Target,
    token: String,
    deadline_ms: u64,
    owned: bool,
}
impl PreviewClock {
    pub(in crate::pages::system) fn owned(&self) -> bool {
        self.owned
    }

    pub(in crate::pages::system) fn remaining_ms(&self) -> Option<u64> {
        (self.deadline_ms != 0).then(|| self.deadline_ms.saturating_sub(now_ms()))
    }
    pub(in crate::pages::system) fn same_deadline(&self, old: &Self) -> bool {
        self.target.owner == old.target.owner
            && self.target.instance == old.target.instance
            && self.target.generation == old.target.generation
            && self.token == old.token
            && self.deadline_ms == old.deadline_ms
    }
    pub(in crate::pages::system) fn owns(&self, target: &Target, token: &str) -> bool {
        self.owned && &self.target == target && self.token == token
    }
    fn same_period(&self, old: &Self) -> bool {
        self.same_deadline(old) && self.owned == old.owned
    }
}
#[derive(Clone, PartialEq, Eq)]
pub(in crate::pages::system) struct Arrangement {
    target: Target,
    preview: Option<PreviewClock>,
    monitors: Vec<Monitor>,
    logical: Option<Vec<Logical>>,
}

impl Arrangement {
    pub(super) fn new(owner: &str, state: &State, model: &OutputModel, own_preview: bool) -> Self {
        let monitors = model
            .rows()
            .iter()
            .enumerate()
            .map(|(i, row)| Monitor {
                id: row.id().into(),
                label: display_name(model, i),
                connector: super::safe_text(&row.physical.connector_name, 64),
                enabled: row.enabled,
                primary: row.primary,
            })
            .collect::<Vec<_>>();
        let logical = Self::logical(state, &monitors);
        let target = Target::new(owner, state);
        let preview = (!state.preview_token.is_empty()).then(|| PreviewClock {
            target: target.clone(),
            token: state.preview_token.clone(),
            deadline_ms: state.preview_deadline_ms,
            owned: own_preview,
        });
        Self {
            target,
            preview,
            monitors,
            logical,
        }
    }

    fn logical(state: &State, monitors: &[Monitor]) -> Option<Vec<Logical>> {
        // An unusable geometry observation cannot be approximated from
        // modes or connector labels. Keep the real selector even then.
        let mut seen = BTreeSet::new();
        let mut logical = Vec::new();
        for group in &state.logical {
            if group.width <= 0 || group.height <= 0 || group.destinations.is_empty() {
                return None;
            }
            let mut ids = Vec::new();
            for id in &group.destinations {
                let i = monitors
                    .iter()
                    .position(|monitor| monitor.id == *id && monitor.enabled)?;
                if !seen.insert(i) {
                    return None;
                }
                ids.push(i);
            }
            logical.push(Logical {
                monitors: ids,
                x: group.x,
                y: group.y,
                width: group.width,
                height: group.height,
                primary: group.primary,
            });
        }
        let enabled = monitors.iter().filter(|monitor| monitor.enabled).count();
        (seen.len() == enabled).then_some(logical)
    }

    /// Keep a choice across mode changes of this exact topology, never
    /// across a daemon restart or output topology replacement.
    pub(in crate::pages::system) fn selection(
        &self,
        previous: Option<&Self>,
        selected: Option<&str>,
    ) -> Option<String> {
        if previous.is_some_and(|old| {
            old.target.owner == self.target.owner
                && old.target.instance == self.target.instance
                && old.target.generation == self.target.generation
        }) && let Some(selected) = selected.filter(|id| self.contains(id))
        {
            return Some(selected.into());
        }
        self.monitors
            .iter()
            .find(|m| m.primary && m.enabled)
            .or_else(|| self.monitors.iter().find(|m| m.enabled))
            .or_else(|| self.monitors.first())
            .map(|m| m.id.clone())
    }

    pub(in crate::pages::system) fn contains(&self, id: &str) -> bool {
        self.monitors.iter().any(|m| m.id == id)
    }

    pub(in crate::pages::system) fn preview_active(&self) -> bool {
        self.preview.is_some()
    }

    pub(in crate::pages::system) fn preview_clock(&self) -> Option<&PreviewClock> {
        self.preview.as_ref()
    }

    pub(in crate::pages::system) fn new_preview(&self, previous: Option<&Self>) -> bool {
        self.preview_clock().is_some_and(|current| {
            previous
                .and_then(Self::preview_clock)
                .is_none_or(|old| !current.same_period(old))
        })
    }

    fn element_key(&self, kind: &str, ids: &[&str]) -> String {
        // Physical identity, not list position or translated label. The
        // exact owner/topology change also retires the old focus key.
        format!(
            "display-{kind}:{:?}:{:?}:{}:{ids:?}",
            self.target.owner, self.target.instance, self.target.generation
        )
    }

    pub(in crate::pages::system) fn render(
        &self,
        selected: Option<&str>,
        column: f32,
        selectable: bool,
        select: Rc<dyn Fn(&str, &mut App)>,
        cx: &App,
    ) -> Div {
        let t = tokens(cx);
        let colors = t.colors;
        let mut surface = style::panel(cx)
            .p(t.spacing.lg)
            .gap(t.spacing.md)
            .child(style::section_title(cx, "Arrangement"));
        if self.monitors.is_empty() {
            return surface.child("No connected displays.");
        }

        // A single uniform factor preserves portrait/landscape aspect,
        // relative offsets, negative coordinates and mixed logical scales.
        // The surrounding Settings column reserves space for its scrollbar.
        let width = (column - 2. * f32::from(t.spacing.lg) - 20.).max(0.);
        const HEIGHT: f32 = 196.;
        let diagram = self
            .logical
            .as_ref()
            .and_then(|logical| Fit::new(logical, width, HEIGHT).map(|fit| (logical, fit)));
        if let Some((logical, fit)) = diagram {
            let mut canvas = div()
                .relative()
                .w(px(width))
                .h(px(HEIGHT))
                .overflow_hidden()
                .rounded(t.radius.md)
                .bg(colors.muted);
            for group in logical {
                let selected_monitor = group
                    .monitors
                    .iter()
                    .find(|&&n| selected == Some(self.monitors[n].id.as_str()))
                    .copied();
                let highlighted = selected_monitor.is_some();
                // A mirror tile selects its logical source unless one of
                // its physical destinations is already selected.
                let index = selected_monitor.unwrap_or(group.monitors[0]);
                let id = self.monitors[index].id.clone();
                let numbers = group
                    .monitors
                    .iter()
                    .map(|n| (n + 1).to_string())
                    .collect::<Vec<_>>()
                    .join(" / ");
                let title = format!(
                    "{}{numbers}{}",
                    if highlighted { "✓ " } else { "" },
                    if group.primary { " · Primary" } else { "" }
                );
                let mut label = group
                    .monitors
                    .iter()
                    .map(|&n| self.monitors[n].description(n + 1))
                    .collect::<Vec<_>>()
                    .join(", ");
                if highlighted {
                    label.push_str(" · Selected");
                }
                let [x, y, w, h] = fit.rect(group);
                let ids = group
                    .monitors
                    .iter()
                    .map(|&n| self.monitors[n].id.as_str())
                    .collect::<Vec<_>>();
                let key = self.element_key("map", &ids);
                let choose = select.clone();
                canvas = canvas.child(
                    div()
                        .absolute()
                        .left(px(x))
                        .top(px(y))
                        .w(px(w))
                        .h(px(h))
                        .overflow_hidden()
                        .child(
                            Button::new(key)
                                .disabled(!selectable)
                                .accessibility_label(label)
                                .w_full()
                                .h_full()
                                .rounded(t.radius.sm)
                                .border(px(if highlighted { 2. } else { 1. }))
                                .border_color(if highlighted {
                                    colors.primary
                                } else {
                                    colors.muted_foreground
                                })
                                .bg(if highlighted {
                                    colors.secondary
                                } else {
                                    colors.surface
                                })
                                .text_color(colors.foreground)
                                .flex_col()
                                .items_center()
                                .justify_center()
                                .overflow_hidden()
                                .hover(move |s| s.bg(colors.accent))
                                .focus_visible(move |s| s.border_color(colors.ring))
                                .child(
                                    div()
                                        .font_weight(FontWeight::SEMIBOLD)
                                        .whitespace_nowrap()
                                        .text_ellipsis()
                                        .child(title),
                                )
                                .when(w >= 118. && h >= 55., |button| {
                                    button.child(
                                        div()
                                            .text_size(t.typography.sm.size)
                                            .whitespace_nowrap()
                                            .text_ellipsis()
                                            .child(format!("{} × {}", group.width, group.height)),
                                    )
                                })
                                .on_click(move |_, _, cx| choose(&id, cx)),
                        ),
                );
            }
            surface = surface
                .child(div().flex().justify_center().child(canvas))
                .child(
                    div()
                        .text_color(colors.muted_foreground)
                        .child("Shown in logical pixels. Mirrored displays share a tile."),
                );
        } else {
            surface = surface.child(
                div()
                    .text_color(colors.muted_foreground)
                    .child("No current logical layout to show."),
            );
        }

        // The stock radio controls also select disabled displays and
        // individual mirror destinations, including when a map tile is tiny.
        let mut list = div().flex().flex_col().gap(t.spacing.sm);
        for (i, monitor) in self.monitors.iter().enumerate() {
            let id = monitor.id.clone();
            let choose = select.clone();
            let checked = selected == Some(id.as_str());
            list = list.child(
                radio(
                    self.element_key("select", &[&monitor.id]),
                    monitor.description(i + 1),
                    checked,
                    !selectable,
                    cx,
                )
                .on_change(move |selected, _, _, cx| {
                    if selected {
                        choose(&id, cx);
                    }
                }),
            );
        }
        surface.child(list)
    }
}

/// Widen coordinates before taking the union, then compute one fit in f64.
/// A screenshot-sized diagram is evidence only of the supplied observation.
struct Fit {
    min_x: i64,
    min_y: i64,
    factor: f64,
    left: f64,
    top: f64,
}
impl Fit {
    fn new(logical: &[Logical], width: f32, height: f32) -> Option<Self> {
        const MARGIN: f64 = 10.;
        if logical.is_empty() || !width.is_finite() || !height.is_finite() {
            return None;
        }
        let min_x = logical.iter().map(|r| i64::from(r.x)).min()?;
        let min_y = logical.iter().map(|r| i64::from(r.y)).min()?;
        let max_x = logical
            .iter()
            .map(|r| i64::from(r.x) + i64::from(r.width))
            .max()?;
        let max_y = logical
            .iter()
            .map(|r| i64::from(r.y) + i64::from(r.height))
            .max()?;
        let full_w = (max_x - min_x) as f64;
        let full_h = (max_y - min_y) as f64;
        let w = f64::from(width);
        let h = f64::from(height);
        if full_w <= 0. || full_h <= 0. || w <= 2. * MARGIN || h <= 2. * MARGIN {
            return None;
        }
        let factor = ((w - 2. * MARGIN) / full_w).min((h - 2. * MARGIN) / full_h);
        Some(Self {
            min_x,
            min_y,
            factor,
            left: (w - full_w * factor) * 0.5,
            top: (h - full_h * factor) * 0.5,
        })
    }

    fn rect(&self, r: &Logical) -> [f32; 4] {
        [
            (self.left + (i64::from(r.x) - self.min_x) as f64 * self.factor) as f32,
            (self.top + (i64::from(r.y) - self.min_y) as f64 * self.factor) as f32,
            (f64::from(r.width) * self.factor) as f32,
            (f64::from(r.height) * self.factor) as f32,
        ]
    }
}
