//! Projection of one current compositor-owned Display preview into the
//! Settings window's modal. All decisions return to the existing worker;
//! neither a local press nor an elapsed timer dismisses the confirmation.
use super::{Control, SystemView, display::PreviewClock};
use crate::style;
use gpui::{App, Entity, FocusHandle, Window, div, prelude::*, px};
use lawn_toolkit::{
    components::{Dialog, DialogBackdrop, DialogDescription, DialogPopup, DialogTitle},
    ui::{base_theme::tokens, controls::button_with_state},
};

#[derive(Clone)]
pub(crate) struct DisplayConfirmation {
    clock: PreviewClock,
    revision: u64,
    seconds: Option<u64>,
    pending: bool,
    keep: Option<Control>,
    revert: Option<Control>,
    note: String,
}
impl DisplayConfirmation {
    pub(super) fn new(
        clock: PreviewClock,
        revision: u64,
        seconds: Option<u64>,
        pending: bool,
        keep: Option<Control>,
        revert: Option<Control>,
        note: String,
    ) -> Self {
        Self {
            clock,
            revision,
            seconds,
            pending,
            keep,
            revert,
            note,
        }
    }

    pub(crate) fn same_period(&self, other: &Self) -> bool {
        self.clock.same_deadline(&other.clock)
    }

    pub(crate) fn keep_enabled(&self) -> bool {
        !self.pending && self.keep.is_some() && self.seconds.is_some_and(|seconds| seconds > 0)
    }

    pub(crate) fn revert_enabled(&self) -> bool {
        !self.pending && self.revert.is_some()
    }

    pub(crate) fn element(
        &self,
        source: &Entity<SystemView>,
        host_focus: &FocusHandle,
        revert_focus: &FocusHandle,
        keep_focus: &FocusHandle,
        w: &Window,
        cx: &mut App,
    ) -> Dialog {
        let t = tokens(cx);
        let colors = t.colors;
        let spacing = t.spacing;
        let radius = t.radius;
        let seconds = match self.seconds {
            Some(seconds) if seconds > 0 => format!("{seconds} s remaining"),
            Some(_) => "Deadline reached · Awaiting compositor".into(),
            None => "Awaiting compositor deadline".into(),
        };
        let status = if self.pending {
            "Request pending. Waiting for the compositor.".to_owned()
        } else {
            seconds
        };
        let keep_enabled = self.keep_enabled();
        let revert_enabled = self.revert_enabled();
        let revision = self.revision;
        // Never recycle a pressed/keyboard state across different offered
        // snapshots. The private preview token is not part of element IDs.
        let revert_id = format!("display-dialog:{:?}:{revision}:revert", source.entity_id());
        let keep_id = format!("display-dialog:{:?}:{revision}:keep", source.entity_id());
        let weak = source.downgrade();
        let revert = self.revert.clone().filter(|_| revert_enabled);
        let request_revert = move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
            if let Some(control) = &revert {
                let _ = weak.update(cx, |view, cx| view.activate(revision, control, cx));
            }
        };
        let escape = request_revert.clone();
        let weak = source.downgrade();
        let keep = self.keep.clone().filter(|_| keep_enabled);
        let request_keep = move |_: &gpui::ClickEvent, _: &mut Window, cx: &mut App| {
            if let Some(control) = &keep {
                let _ = weak.update(cx, |view, cx| view.activate(revision, control, cx));
            }
        };
        let width = (w.viewport_size().width - px(48.))
            .min(px(360.))
            .max(px(0.));
        let popup = DialogPopup::new()
            .w(width)
            .flex()
            .flex_col()
            .gap(spacing.lg)
            .p(spacing.xl)
            .bg(colors.surface)
            .rounded(radius.lg)
            .border_1()
            .border_color(colors.border)
            .shadow_lg()
            .child(DialogTitle::new().child(style::section_title(cx, "Keep these display changes?")))
            .child(DialogDescription::new().text_color(colors.muted_foreground)
                .child("Keep only if all displays are usable. Unconfirmed changes automatically roll back."))
            .child(div().font_weight(gpui::FontWeight::SEMIBOLD).text_color(colors.foreground).child(status))
            .when(!self.note.is_empty() && self.note.contains("Last request:"), |el| {
                el.child(div().id("display-dialog-result").max_h(px(88.)).overflow_y_scroll().text_color(colors.muted_foreground).child(self.note.clone()))
            })
            .child(div().flex().gap(spacing.md).justify_end().flex_wrap()
                .child(button_with_state(revert_id, "Revert", !revert_enabled, w, cx)
                    .min_w(px(96.)).track_focus(revert_focus).on_click(request_revert))
                .child(button_with_state(keep_id, "Keep changes", !keep_enabled, w, cx)
                    .min_w(px(112.)).track_focus(keep_focus).on_click(request_keep)));
        Dialog::new(cx)
            .focus_handle(host_focus.clone())
            .accessibility_label("Keep these display changes?")
            .close_on_backdrop_press(false)
            // Escape is the existing exact Revert action. Enter at the
            // dialog host is *not* an implicit Keep; only an explicit button
            // activation may send a decision. Never close on these callbacks.
            .on_cancel(move |event, window, cx| {
                escape(event, window, cx);
                false
            })
            .on_ok(|_, _, _| false)
            .backdrop(
                DialogBackdrop::new().absolute().size_full().child(
                    div()
                        .absolute()
                        .inset_0()
                        .bg(gpui::rgba(0x00000066))
                        .occlude(),
                ),
            )
            .popup(popup)
    }
}
