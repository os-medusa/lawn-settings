// SPDX-License-Identifier: BSD-3-Clause
//! The Dock owns its configuration and atomic writer. Settings uses its
//! ordinary-user CLI instead of maintaining a second TOML implementation.
use std::{
    io,
    process::{Command, Stdio},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Material {
    Glass,
    Frosted,
    Solid,
}
impl Material {
    pub(super) const ALL: [Self; 3] = [Self::Glass, Self::Frosted, Self::Solid];
    pub(super) fn title(self) -> &'static str {
        match self {
            Self::Glass => "Glass",
            Self::Frosted => "Frosted glass",
            Self::Solid => "Solid",
        }
    }
    fn name(self) -> &'static str {
        match self {
            Self::Glass => "glass",
            Self::Frosted => "frosted",
            Self::Solid => "solid",
        }
    }
    fn parse(output: &[u8]) -> Result<Self, String> {
        match output {
            b"glass\n" => Ok(Self::Glass),
            b"frosted\n" => Ok(Self::Frosted),
            b"solid\n" => Ok(Self::Solid),
            _ => Err("Lawn Dock returned an unknown material.".into()),
        }
    }
}

fn command() -> Command {
    let mut command = Command::new("lawn-dock");
    command.env_remove("WAYLAND_SOCKET");
    command
}

fn unavailable(error: io::Error) -> String {
    if error.kind() == io::ErrorKind::NotFound {
        "Lawn Dock is not installed.".into()
    } else {
        "Cannot run Lawn Dock.".into()
    }
}

fn read_with(command: &mut Command) -> Result<Material, String> {
    let output = command
        .arg("--material")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .output()
        .map_err(unavailable)?;
    if !output.status.success() {
        return Err(
            "Cannot read the Dock material. Check the Dock version and preferences.".into(),
        );
    }
    Material::parse(&output.stdout)
}

fn write_with(command: &mut Command, material: Material) -> Result<(), String> {
    let status = command
        .args(["--material", material.name()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .map_err(unavailable)?;
    if !status.success() {
        return Err("Cannot save the Dock material.".into());
    }
    Ok(())
}

pub(super) fn read() -> Result<Material, String> {
    read_with(&mut command())
}
pub(super) fn write(material: Material) -> Result<(), String> {
    write_with(&mut command(), material)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_only_the_documented_cli_response() {
        for material in Material::ALL {
            assert_eq!(
                Material::parse(format!("{}\n", material.name()).as_bytes()),
                Ok(material)
            );
        }
        for invalid in [
            b"".as_slice(),
            b"Glass\n",
            b"glass\nextra\n",
            b"solid",
            b"unknown\n",
        ] {
            assert!(Material::parse(invalid).is_err());
        }
    }

    #[test]
    #[ignore = "requires the published Lawn Dock CLI; uses a disposable XDG config"]
    fn published_dock_cli_round_trip() {
        let executable = std::env::var_os("LAWN_DOCK_TEST_BIN").expect("exact Dock binary");
        let config =
            std::env::temp_dir().join(format!("lawn-settings-dock-{}", std::process::id()));
        std::fs::create_dir_all(config.join("medusium")).unwrap();
        let path = config.join("medusium/ru.medusium.lawn.Dock.toml");
        let initial = "# preserved\npinned = [\"fixture.desktop\"]\n[dock]\nglass_tint = 0.25\n";
        std::fs::write(&path, initial).unwrap();
        let command = || {
            let mut command = Command::new(&executable);
            command
                .env("XDG_CONFIG_HOME", &config)
                .env_remove("WAYLAND_SOCKET");
            command
        };
        assert_eq!(read_with(&mut command()), Ok(Material::Glass));
        for preset in [Material::Frosted, Material::Solid, Material::Glass] {
            write_with(&mut command(), preset).unwrap();
            assert_eq!(read_with(&mut command()), Ok(preset));
            assert!(std::fs::read_to_string(&path).unwrap().contains(initial));
        }
        std::fs::remove_dir_all(config).unwrap();
    }
}
