// SPDX-License-Identifier: BSD-3-Clause
//! Selection, not launcher activation. The worker reads real session-bus
//! registrations once on entry or explicit refresh, never starts either UI.
use super::{
    Action, Control, Row, Snapshot,
    worker::{RequestGate, Source},
};
use lawn_launcher_selection::{self as prefs, Variant};
use lawn_toolkit::base::dbus::Connection;
use std::cell::RefCell;

struct Observed {
    saved: Result<Option<Variant>, String>,
    available: Result<[bool; 2], String>,
}
impl Observed {
    fn read() -> Self {
        let saved = prefs::read().map_err(|e| e.to_string());
        let available = Connection::session()
            .map_err(|e| e.to_string())
            .and_then(|bus| {
                async_io::block_on(prefs::bus::registered(bus.native())).map_err(|e| e.to_string())
            });
        Self { saved, available }
    }
}

pub(super) struct Launcher(RefCell<Observed>);
impl Launcher {
    pub(super) fn new() -> Self {
        Self(RefCell::new(Observed::read()))
    }
    fn refresh(&self) {
        self.0.replace(Observed::read());
    }
}
impl Source for Launcher {
    fn snapshot(&self) -> Snapshot {
        let state = self.0.borrow();
        let mut page = Snapshot::note(
            "Choose the application launcher opened by Lawn Dock. Your pinned applications and launcher layout are not changed.",
        );
        let current = match &state.saved {
            Ok(Some(p)) => format!("{} (selected)", p.title()),
            Ok(None) => format!("{} (default)", Variant::default().title()),
            Err(_) => "Cannot read the saved selection. Repair the launcher selection file before changing it.".to_string(),
        };
        page = page.row(
            Row::new("Application launcher", current)
                .control(Control::new("Refresh", Action::RefreshLaunchers)),
        );
        for (idx, provider) in Variant::ALL.into_iter().enumerate() {
            let registered = state.available.as_ref().ok().map(|a| a[idx]);
            let info = match registered {
                Some(true) => "Available on the session bus.",
                Some(false) => "Not registered. Install the Lawn Launcher package and refresh.",
                None => "Session bus unavailable; registration could not be checked.",
            };
            let kind = if provider == Variant::Classic {
                "Window with categories"
            } else {
                "Fullscreen application grid"
            };
            let mut row = Row::new(provider.title(), format!("{kind}. {info}"));
            if registered == Some(true) && matches!(state.saved, Ok(p) if p != Some(provider)) {
                row = row.control(Control::new(
                    "Use this launcher",
                    Action::SelectLauncher(provider),
                ));
            }
            page = page.row(row);
        }
        page
    }
    fn request(&self, action: Action, gate: &RequestGate<'_>) -> Result<String, String> {
        if action == Action::RefreshLaunchers {
            self.refresh();
            return Ok("Launcher registrations refreshed.".into());
        }
        let Action::SelectLauncher(provider) = action else {
            return Err("Unsupported action.".into());
        };
        let expected = self.0.borrow().saved.clone()?;
        self.refresh();
        {
            let state = self.0.borrow();
            if state.saved.as_ref() != Ok(&expected) {
                return Err(
                    "Selection changed or is unreadable. Review the current launcher.".into(),
                );
            }
            let idx = Variant::ALL.iter().position(|v| *v == provider).unwrap();
            if !state.available.as_ref().is_ok_and(|a| a[idx]) {
                return Err("This launcher is no longer registered.".into());
            }
        }
        gate.require_open()?;
        let result = prefs::select(expected, provider);
        self.refresh();
        result.map_err(|e| format!("Cannot save launcher selection: {e}"))?;
        if self.0.borrow().saved.as_ref() != Ok(&Some(provider)) {
            return Err(
                "The saved launcher selection changed. Refresh to see the current choice.".into(),
            );
        }
        Ok(format!(
            "{} will open on the next Dock launcher click.",
            provider.title()
        ))
    }
}
