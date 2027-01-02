// SPDX-License-Identifier: BSD-3-Clause
//! Retained native Toolkit selectors for an exact displayed monitor row.
//! Toolkit callbacks change their own index first, so hold one explicit
//! activation and consume it from the existing GPUI notification lifecycle.
//! No callback derives an action from a label or a replacement row.
use super::{ControlKind, Row, RowPresentation, SystemView};
use gpui::{Context, Div, Entity, EntityId, Focusable, Subscription, Window, div, prelude::*, px};
use lawn_toolkit::ui::{
    base_theme::tokens,
    row_combo_box::RowComboBox,
    segmented_control::{SegmentedControl, Style},
};
use std::{cell::Cell, rc::Rc};

enum View {
    Combo(Entity<RowComboBox>),
    Segments(Entity<SegmentedControl>),
}

pub(super) struct CompactControl {
    view: View,
    _watch: Subscription,
    focus_watch: Option<(Subscription, Subscription)>,
}

impl CompactControl {
    pub(super) fn new(
        row_index: usize,
        row: &Row,
        revision: u64,
        enabled: bool,
        cx: &mut Context<SystemView>,
    ) -> Option<Self> {
        // An unknown or contradictory current value must not become the
        // first option by default. In this case retain the existing radios
        // and actual descriptive text.
        let mut checked = row
            .controls
            .iter()
            .enumerate()
            .filter_map(|(i, c)| matches!(c.kind, ControlKind::Radio(true)).then_some(i));
        let actual = checked.next()?;
        if checked.next().is_some()
            || !row
                .controls
                .iter()
                .all(|c| matches!(c.kind, ControlKind::Radio(_)))
        {
            return None;
        }
        let labels = row
            .controls
            .iter()
            .map(|c| c.label.clone())
            .collect::<Vec<_>>();
        let offers = row.controls.clone();
        let activation = Rc::new(Cell::new(None::<usize>));
        let (view, watch) = match row.presentation {
            RowPresentation::Combo => {
                let index = i32::try_from(actual).ok()?;
                let queued = activation.clone();
                let detail = row.detail.clone();
                let entity = cx.new(|_| {
                    let mut combo = RowComboBox::new(labels);
                    combo.set_current_index(index);
                    // Compact face shows the exact observed value; the
                    // menu retains every offered label/recommendation.
                    combo.set_display_text(Some(detail));
                    combo.set_enabled(enabled);
                    combo.on_activated = Some(Rc::new(move |requested| {
                        if let Ok(requested) = usize::try_from(requested)
                            && queued.get().is_none()
                        {
                            queued.set(Some(requested));
                        }
                    }));
                    combo
                });
                let watch = cx.observe(&entity, move |this, observed, cx| {
                    let Some(requested) = activation.take() else {
                        return;
                    };
                    if !this
                        .compact
                        .get(&row_index)
                        .is_some_and(|live| live.id() == observed.entity_id())
                    {
                        return;
                    }
                    observed.update(cx, |combo, cx| {
                        combo.set_current_index(index);
                        cx.notify();
                    });
                    if requested != actual
                        && let Some(offer) = offers.get(requested)
                    {
                        this.activate(revision, offer, cx);
                    }
                });
                (View::Combo(entity), watch)
            }
            RowPresentation::Segments => {
                let queued = activation.clone();
                let entity = cx.new(|_| {
                    let mut segments = SegmentedControl::new(labels, Style::Segmented);
                    segments.set_current_index(actual, false);
                    segments.set_enabled(enabled);
                    segments.on_current_changed = Some(Box::new(move |requested| {
                        if queued.get().is_none() {
                            queued.set(Some(requested));
                        }
                    }));
                    segments
                });
                let watch = cx.observe(&entity, move |this, observed, cx| {
                    let Some(requested) = activation.take() else {
                        return;
                    };
                    if !this
                        .compact
                        .get(&row_index)
                        .is_some_and(|live| live.id() == observed.entity_id())
                    {
                        return;
                    }
                    observed.update(cx, |segments, cx| {
                        segments.set_current_index(actual, false);
                        cx.notify();
                    });
                    if requested != actual
                        && let Some(offer) = offers.get(requested)
                    {
                        this.activate(revision, offer, cx);
                    }
                });
                (View::Segments(entity), watch)
            }
            _ => return None,
        };
        Some(Self {
            view,
            _watch: watch,
            focus_watch: None,
        })
    }

    fn id(&self) -> EntityId {
        match &self.view {
            View::Combo(entity) => entity.entity_id(),
            View::Segments(entity) => entity.entity_id(),
        }
    }

    pub(super) fn element(
        &mut self,
        width: f32,
        w: &mut Window,
        cx: &mut Context<SystemView>,
    ) -> Div {
        let (radius, colors) = {
            let t = tokens(cx);
            (t.radius.sm, t.colors)
        };
        match &self.view {
            View::Combo(entity) => {
                // RowComboBox owns its normal keyboard focus and popup.
                // Observe the same handle only to paint a visible outer
                // focus ring: do not register a second tab stop or popup.
                let handle = entity.focus_handle(cx);
                if self.focus_watch.is_none() {
                    let focus = cx.on_focus(&handle, w, |_, _, cx| cx.notify());
                    let blur = cx.on_blur(&handle, w, |_, _, cx| cx.notify());
                    self.focus_watch = Some((focus, blur));
                }
                div()
                    .flex_none()
                    .rounded(radius)
                    .border_1()
                    .border_color(if handle.is_focused(w) && w.last_input_was_keyboard() {
                        colors.ring
                    } else {
                        colors.surface
                    })
                    .child(entity.clone())
            }
            View::Segments(entity) => div()
                .w(px(width.max(0.)))
                .max_w_full()
                .child(entity.clone()),
        }
    }
}
