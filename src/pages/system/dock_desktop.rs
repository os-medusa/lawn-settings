// SPDX-License-Identifier: BSD-3-Clause
//! Read-only desktop preferences while Lawn Shell owns the actual components.
use super::{
    Action, Control, Row, Snapshot,
    worker::{RequestGate, Source},
};
use lawn_preferences::dock::{self, MaterialPreset};
use std::{
    cell::RefCell,
    path::{Path, PathBuf},
};

fn read(root: Option<&Path>) -> Result<MaterialPreset, String> {
    let root = root.ok_or("No ordinary Lawn configuration directory.")?;
    dock::read_material(root).map_err(|_| "Cannot read the Lawn Dock preference.".into())
}

fn material_title(material: MaterialPreset) -> &'static str {
    match material {
        MaterialPreset::Glass => "Glass",
        MaterialPreset::Frosted => "Frosted glass",
        MaterialPreset::Solid => "Solid",
    }
}

pub(super) struct DockDesktop {
    config_root: Option<PathBuf>,
    material: RefCell<Result<MaterialPreset, String>>,
}

impl DockDesktop {
    pub(super) fn new(config_root: Option<PathBuf>) -> Self {
        let material = RefCell::new(read(config_root.as_deref()));
        Self {
            config_root,
            material,
        }
    }
}

impl Source for DockDesktop {
    fn snapshot(&self) -> Snapshot {
        let material = match &*self.material.borrow() {
            Ok(current) => format!(
                "Preference or default: {}. Lawn Shell does not yet apply this material; editing is unavailable.",
                material_title(*current)
            ),
            Err(error) => format!("{error} Lawn Shell material editing is unavailable."),
        };
        Snapshot::note("Dock and Launcher are components of Lawn Shell.")
            .row(Row::new(
                "Application launcher",
                "The Lawn Shell application launcher is not yet available.",
            ))
            .row(
                Row::new("Dock material", material)
                    .control(Control::new("Refresh", Action::RefreshDock)),
            )
    }

    fn request(&self, action: Action, _gate: &RequestGate<'_>) -> Result<String, String> {
        if action != Action::RefreshDock {
            return Err("Unsupported action.".into());
        }
        let actual = read(self.config_root.as_deref());
        *self.material.borrow_mut() = actual.clone();
        actual?;
        Ok("Dock preference refreshed.".into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn application_launcher_and_material_have_no_write_controls() {
        for material in [
            Ok(MaterialPreset::Glass),
            Ok(MaterialPreset::Frosted),
            Ok(MaterialPreset::Solid),
            Err("Unavailable".into()),
        ] {
            let source = DockDesktop {
                config_root: None,
                material: RefCell::new(material),
            };
            let snapshot = source.snapshot();
            assert_eq!(snapshot.rows.len(), 2);
            assert!(snapshot.rows[0].controls.is_empty());
            assert!(snapshot.rows[0].detail.contains("not yet available"));
            assert!(snapshot.rows[1].detail.contains("unavailable"));
            let controls = &snapshot.rows[1].controls;
            assert_eq!(controls.len(), 1);
            assert!(snapshot.offered(&Action::RefreshDock));
            assert!(controls[0].action == Action::RefreshDock);
        }
        assert!(read(None).is_err());
    }

    #[test]
    fn reads_only_the_canonical_material_without_changing_the_document() {
        use std::{
            fs,
            io::Write,
            os::unix::fs::{DirBuilderExt, OpenOptionsExt},
        };
        let root = std::env::temp_dir().join(format!(
            "lawn-settings-dock-preference-{}",
            std::process::id()
        ));
        fs::DirBuilder::new().mode(0o700).create(&root).unwrap();
        let directory = root.join("medusium");
        fs::DirBuilder::new()
            .mode(0o700)
            .create(&directory)
            .unwrap();
        let path = directory.join("ru.medusium.lawn.Dock.toml");
        let original =
            "# user preference\npinned = [\"fixture.desktop\"]\n[dock]\nmaterial = \"frosted\"\n";
        fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .unwrap()
            .write_all(original.as_bytes())
            .unwrap();
        assert_eq!(read(Some(&root)), Ok(MaterialPreset::Frosted));
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        assert_eq!(fs::read_dir(&directory).unwrap().count(), 1);
        fs::write(&path, "[dock]\nmaterial = \"invalid\"\n").unwrap();
        assert!(read(Some(&root)).is_err());
        assert_eq!(
            fs::read_to_string(&path).unwrap(),
            "[dock]\nmaterial = \"invalid\"\n"
        );
        fs::remove_file(&path).unwrap();
        assert_eq!(read(Some(&root)), Ok(MaterialPreset::Glass));
        assert!(fs::read_dir(&directory).unwrap().next().is_none());
        fs::remove_dir(&directory).unwrap();
        fs::remove_dir(&root).unwrap();
    }
}
