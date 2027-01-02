# Lawn Settings

A native Rust 2024 settings application for Linux/Wayland, based on Lawn
Toolkit, Lawn Framework clients and GPUI Fast. The executable is
`lawn-settings`; application and desktop-entry ID:
`ru.medusium.lawn.Settings`.

The navigation follows the upstream Cutefish Settings taxonomy. Standard
system services are independent of any particular Lawn or Medusa desktop
shell. Desktop-specific pages remain navigation-only until real corresponding
interfaces are available; no simulated settings or fake switches are presented.

## Implemented source scope

- NetworkManager: Wi-Fi state/scan, supported saved profile connection and
  disconnection, private compatible Wi-Fi joins and Ethernet DHCP activation,
  account-private saved profile settings/forget, connect/disconnect existing
  VPN profiles, and compatible WPA2 private hotspots. Shared/unverified
  profile editing, new plugin-specific VPN sign-in/import, and proxy
  configuration are not implemented.
- BlueZ: available adapter state/power and connecting/disconnecting reported
  paired devices. PipeWire: available input/output volume, mute and default
  device selection. UPower: reported batteries, refresh and supported charge
  limit enable/disable. Power Profiles Daemon: reported profiles and selection.
- timedate1: NTP and time-zone settings through normal service authorization.
  AccountsService: read cached users and change the current local account's
  display name only; no password, privilege or account-deletion changes.
- Fingerprint, default apps, About, Language & Region, and licenses:
  read-only information. No biometric enrollment/removal or MIME default
  modifications. PackageKit offers an explicit check and update list; no
  installing, cancelling, automatic download or automatic update.
- Mouse and Touchpad: enabled controls, scrolling, acceleration, tapping and
  reported secondary-click support through the compositor's
  `ru.medusium.lawn.Mouse1` and `ru.medusium.lawn.Touchpad1` session services.
  Controls require the native Lawn services and reported device availability;
  Settings does not read or write Cutefish preferences.
- Keyboard: repeat delay/interval, ordered XKB layouts, active layout,
  switching shortcut and shortcut convention through `ru.medusium.lawn.Keyboard1`.
  Add/remove/reorder up to four layouts using compositor validation. Input method
  and custom shortcut editing are not implemented here yet.
- Display: native Lawn DisplayConfig1 via Framework, resolution and refresh,
  scale, orientation, enabled/primary output, placement and mirroring. The
  arrangement reflects the actual logical output geometry (including mirrors);
  select a physical display to see its controls. Changes
  require keeping the compositor-owned preview; unconfirmed changes roll back.
  The independent **Display backlight** adjusts a verified system backlight,
  not a guessed output. For an enabled external display, choose **Read
  brightness**: Settings offers a slider only if Framework identifies that
  monitor and reads a DDC/CI luminance value and maximum. **Apply** reads
  the actual value back. There is no DDC polling, software dimming, or
  brightness write during a mode preview. DDC/CI must be enabled on the
  monitor; the supported optional `ddcutil` provider (currently 3.0.2) and ordinary-user device access
  must be available. Night Light is a separate compositor-owned color policy:
  enable/disable, an approximate warmer/cooler target in kelvin, and an
  optional daily schedule in local time (including overnight). Change both
  schedule times in one draft and apply them together. Settings displays
  observed policy and eligible/requested outputs, not a measured screen color
  or a claim of scanout. No color effect is imposed by the Settings process;
  the compositor owns the policy and clock.
- General / Network categories and desktop-only sections keep their stable
  navigation identities. Appearance/fonts/icons/cursor, Dock/Hot Corners,
  Menu Bar, Wallpaper, Notifications, Privacy, Keyboard Shortcuts,
  Touchscreen and Proxy do not yet expose desktop settings.

These are implemented source capabilities, not a claim that every target
service, hardware combination, or actual Wayland rendering has been tested.
The initial integrated build/validation must qualify the exact source before
the first release.

## Build and package

Requires Rust with edition 2024 support, the usual GPUI Wayland development
dependencies, Mesa/Vulkan, and PipeWire development packages for native audio.
Access to the Lawn Toolkit and Lawn Framework main Git repositories is
required. Their source is not vendored. Cargo resolves their shared Toolkit
at the same upstream revision; no patched compositor-specific GPUI backend is
needed for an ordinary application window.

```sh
make build
./target/release/lawn-settings
./target/release/lawn-settings -m wlan
./target/release/lawn-settings --module datetime
```

Run `lawn-settings --help` for all stable module identifiers. The desktop
entry and BSD license are installed with the native executable by package staging, for example
`make install DESTDIR=/path/to/staging`. This does not install a legacy
`cutefish-settings` alias or change system desktop configuration.
Historical per-source SPDX notices are retained in [SOURCE-NOTICES.txt](SOURCE-NOTICES.txt),
with their original paths; the complete BSD license and package layout remain unchanged.
The existing Panel can migrate its executable path to `lawn-settings` and
continue using the stable module names in a separate integration change.
Network-join forwarding and mock-data switches are not supported.

## Continuous integration

The native CI job uses the standard Linux GitHub-hosted runner and the pinned
Rust 1.101.0 toolchain used by Lawn Panel. It checks exact dependency identities,
formatting, locked release compilation, pure tests and headless CLI/package
staging. It does not manipulate live Linux service state or establish actual
Wayland rendering or hardware validation.

CI on main and develop generates Cargo.lock from the current main branches
before compiling, verifies that its exact Toolkit, Framework and
LauncherSelection sources match Cargo.toml, and retains the resolved lock as
a build artifact. The lock is ignored in Git; the actual build and checks
use the same generated file. CI does not write Git branches or publish releases.

## Trust boundaries

There is no Qt dependency, new privileged settings daemon, raw shell-command
fallback, or automatic installation of policy rules. Implemented service
pages use the respective shared Lawn client and existing Linux service
authentication. The graphical app runs only with matching nonzero real
and effective user IDs; run as the logged-in ordinary user, not with sudo.
A missing service, refused request or unavailable device
must remain visibly distinct from success. The shell opens without any
desktop-specific service, using the platform's light/dark appearance. When
`org.cutefish.Services.Appearance` is present, its theme, accent, fonts and icon
selection are applied through Lawn Toolkit. If the service disappears,
Settings returns to the platform appearance. No service is required or started
by Settings to obtain a theme.
For optional legacy locale compatibility, the pinned Toolkit may read
`~/.config/cutefish/services.conf` and passively watch
`org.cutefish.Services.Language` when present. Neither is required to open
the shell; these compatibility reads do not configure the desktop. No
privileged action runs through a shell or arbitrary child environment.

The source retains the original BSD-3-Clause attribution for the upstream
navigation taxonomy at Cutefish Settings
`2b1163e93278c86ee4ae0370ab0e06dfc084d42d`. No upstream icon artwork is
copied. The selected Toolkit icon theme is respected instead of forcing Adwaita.
Toolkit provides its normal icon lookup and fallbacks; text navigation remains
usable when individual icons are missing.

### Dock & Desktop

The application launcher is owned by Lawn Shell; Settings offers no external
provider selection. The Dock material row reads the canonical Lawn preference
(or its normal default) through the headless Framework library. It reports
that Lawn Shell does not yet apply the selected material and offers no edit.
Refresh only re-reads that preference. No standalone Dock command or Launcher
service is used, and no configuration is written or migrated.

### Settings presentation

Pages compose Lawn Toolkit controls, icon lookup, scroll views and the active
desktop theme through `base_theme::tokens` (semantic colors, spacing,
radii and typography) and `ColorId::HeaderSeparator`. Settings does not
define its own color recipes. The app owns only its navigation taxonomy and page layout; it
does not initialize a separate styled GPUI component/theme system. On wider
windows the content column is capped; at compact widths larger fields wrap.
Service observations, confirmation and mutation remain owned by the existing
typed page workers.

An opt-in native GPUI visual fixture exercises General and Touchpad in
light/dark themes, a changed accent, and at the minimum window size without opening a D-Bus
service or changing the system:

```sh
LAWN_SETTINGS_CAPTURE_DIR=/tmp/lawn-settings-capture \
  cargo test --locked --features visual-capture --bin lawn-settings \
  visual_capture::capture_settings -- --ignored --exact
```

The test requires an available headless native renderer and Vulkan adapter;
it is not part of the default build. The normal Cargo dependency/feature
graph is unchanged.
