// SPDX-License-Identifier: BSD-3-Clause
//! The Dock & Desktop page selects preferences without starting either UI.
//! The Dock CLI owns its material; LauncherSelection owns its provider.
use super::{
    Action, Control, Row, Snapshot,
    dock_material::{self, Material},
    worker::{RequestGate, Source},
};
use lawn_launcher_selection::{self as prefs, Variant};
use lawn_toolkit::base::dbus::Connection;
use std::cell::RefCell;

struct Observed {
    saved: Result<Option<Variant>, String>,
    available: Result<[bool; 2], String>,
    material: Result<Material, String>,
}
impl Observed {
    fn read() -> Self {
        let saved = prefs::read().map_err(|e| e.to_string());
        let available = Connection::session()
            .map_err(|e| e.to_string())
            .and_then(|bus| {
                async_io::block_on(prefs::bus::registered(bus.native())).map_err(|e| e.to_string())
            });
        Self {
            saved,
            available,
            material: dock_material::read(),
        }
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
            "Choose the Dock material and the application launcher. Your pinned applications and launcher layout are not changed.",
        );
        let current = match &state.saved {
            Ok(Some(p)) => format!("{} (selected)", p.title()),
            Ok(None) => format!("{} (default)", Variant::default().title()),
            Err(_) => "Cannot read the saved selection. Repair the launcher selection file before changing it.".to_string(),
        };
        page = page.row(
            Row::new("Application launcher", current)
                .control(Control::new("Refresh", Action::RefreshDock)),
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
        let mut material = Row::new("Dock material", match &state.material {
            Ok(current) => format!("Saved: {}. Glass refracts the backdrop; frosted glass softens it; solid uses the system theme.", current.title()),
            Err(error) => error.clone(),
        }).control(Control::new("Refresh", Action::RefreshDock));
        if let Ok(current) = state.material.as_ref() {
            for selected in Material::ALL {
                material = material.control(Control::radio(
                    selected.title(),
                    Action::SelectDockMaterial {
                        expected: *current,
                        selected,
                    },
                    *current == selected,
                ));
            }
        }
        page.row(material)
    }
    fn request(&self, action: Action, gate: &RequestGate<'_>) -> Result<String, String> {
        if action == Action::RefreshDock {
            self.refresh();
            return Ok("Dock and launcher preferences refreshed.".into());
        }
        if let Action::SelectDockMaterial { expected, selected } = action {
            let actual = dock_material::read();
            self.0.borrow_mut().material = actual.clone();
            if actual? != expected {
                return Err("Dock material changed. Review the current choice.".into());
            }
            if selected == expected {
                return Ok("Dock material is already selected.".into());
            }
            gate.require_open()?;
            let result = dock_material::write(selected);
            let saved = dock_material::read();
            self.0.borrow_mut().material = saved.clone();
            result?;
            if saved? != selected {
                return Err("The saved Dock material changed. Review the current choice.".into());
            }
            return Ok(format!("{} saved as the Dock material.", selected.title()));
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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn dock_choices_follow_real_material_independently_of_launcher_bus() {
        let state = Observed {
            saved: Ok(None),
            available: Err("No session bus".into()),
            material: Ok(Material::Frosted),
        };
        let source = Launcher(RefCell::new(state));
        let snapshot = source.snapshot();
        let controls = &snapshot.rows.last().unwrap().controls;
        assert_eq!(
            controls
                .iter()
                .filter(|item| item.kind == super::super::ControlKind::Radio(true))
                .count(),
            1
        );
        assert!(
            controls
                .iter()
                .any(|item| item.kind == super::super::ControlKind::Radio(true)
                    && item.action
                        == Action::SelectDockMaterial {
                            expected: Material::Frosted,
                            selected: Material::Frosted
                        })
        );
        assert!(snapshot.offered(&Action::SelectDockMaterial {
            expected: Material::Frosted,
            selected: Material::Solid
        }));
        assert!(!snapshot.offered(&Action::SelectDockMaterial {
            expected: Material::Glass,
            selected: Material::Solid
        }));
        source.0.borrow_mut().material = Err("Lawn Dock is not installed.".into());
        let unavailable = source.snapshot();
        assert!(!unavailable.offered(&Action::SelectDockMaterial {
            expected: Material::Frosted,
            selected: Material::Solid
        }));
        assert!(unavailable.offered(&Action::RefreshDock));
    }
}
