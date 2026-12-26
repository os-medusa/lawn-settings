// SPDX-License-Identifier: BSD-3-Clause
use crate::navigation::Page;

#[derive(Debug, Eq, PartialEq)]
pub(crate) enum Command {
    Open(Page),
    Help,
    Version,
}

/// Stable legacy module names, but no legacy process identity or D-Bus
/// forwarding. Invalid/unknown/conflicting switches fail before GUI setup.
pub(crate) fn parse(args: impl IntoIterator<Item = String>) -> Result<Command, &'static str> {
    let mut args = args.into_iter();
    let Some(first) = args.next() else {
        return Ok(Command::Open(Page::General));
    };
    let command = match first.as_str() {
        "-h" | "--help" => Command::Help,
        "-v" | "--version" => Command::Version,
        "-m" | "--module" => {
            let value = args.next().ok_or("A module name is required")?;
            Command::Open(Page::parse(&value).ok_or("Unknown settings module")?)
        }
        flag if flag.starts_with("--module=") || flag.starts_with("-m=") => {
            let (_, value) = flag.split_once('=').ok_or("A module name is required")?;
            Command::Open(Page::parse(value).ok_or("Unknown settings module")?)
        }
        _ => return Err("Unknown option; see --help"),
    };
    if args.next().is_some() {
        return Err("Unexpected additional arguments");
    }
    Ok(command)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn command(args: &[&str]) -> Result<Command, &'static str> {
        parse(args.iter().map(|a| (*a).to_owned()))
    }
    #[test]
    fn stable_module_cli() {
        assert_eq!(command(&[]), Ok(Command::Open(Page::General)));
        assert_eq!(command(&["-m", "wlan"]), Ok(Command::Open(Page::Wlan)));
        assert_eq!(
            command(&["--module", "background"]),
            Ok(Command::Open(Page::Background))
        );
        assert_eq!(
            command(&["--module=keyboardlayout"]),
            Ok(Command::Open(Page::Keyboardlayout))
        );
        assert_eq!(command(&["-m=vpn"]), Ok(Command::Open(Page::Vpn)));
        assert_eq!(command(&["--help"]), Ok(Command::Help));
        assert_eq!(command(&["--version"]), Ok(Command::Version));
    }
    #[test]
    fn rejects_unsupported_or_conflicting_options() {
        for args in [
            vec!["-m"],
            vec!["-m", ""],
            vec!["-m", "../wlan"],
            vec!["-m", "wlan", "--module", "power"],
            vec!["--module="],
            vec!["--join-wifi", "something"],
            vec!["--mock-network"],
            vec!["--help", "--version"],
        ] {
            assert!(command(&args).is_err());
        }
    }
}
