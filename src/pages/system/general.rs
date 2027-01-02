//! System services and standard user preferences. No desktop shell settings
//! are synthesized, and opening a page never starts an update/enrollment.
use super::{
    Action, Control, Row, Snapshot, safe_text,
    worker::{Owner, RequestGate, Source},
};
use crate::navigation::Page;
use lawn_clients::{
    accounts::{self, AccountsManager, UserAccount},
    packagekit::{self, Availability, Updates, UpdatesState},
    timedate::{self, TimeDate},
};
use lawn_toolkit::base::{
    application_registry::ApplicationRegistry, dbus::Connection, dbus_types::VariantMap,
    desktop_entry::DesktopEntry, event_loop::EventLoop, paths,
};
use std::{
    cell::{Cell, RefCell},
    collections::{BTreeMap, BTreeSet},
    fs::{File, OpenOptions},
    io::Read,
    os::{
        fd::{AsRawFd, FromRawFd},
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, OpenOptionsExt},
        },
    },
    path::{Component, Path, PathBuf},
    rc::Rc,
    time::Duration,
};

pub(super) fn create(page: Page, ev: &Rc<EventLoop>) -> Option<Rc<dyn Source>> {
    match page {
        Page::Dock => Some(Rc::new(super::dock_desktop::DockDesktop::new(xdg_home(
            "XDG_CONFIG_HOME",
            ".config",
        )))),
        Page::Datetime => Some(Rc::new(DateTime::new(ev))),
        Page::Accounts => Some(Rc::new(Accounts::new(ev))),
        Page::Softwareupdate => Some(Rc::new(Packages::new(ev))),
        Page::Defaultapps => Some(Rc::new(DefaultApps::new(ev))),
        Page::About => Some(Rc::new(StaticPage(about()))),
        Page::Language => Some(Rc::new(StaticPage(language()))),
        Page::Licenses => Some(Rc::new(StaticPage(licenses()))),
        _ => None,
    }
}
fn changed() -> String {
    "System state changed or this operation is no longer available.".into()
}
fn value<T: TryFrom<lawn_toolkit::base::dbus_types::Variant>>(
    p: &VariantMap,
    k: &str,
) -> Option<T> {
    T::try_from(p.get(k)?.try_clone().ok()?).ok()
}
fn small_file(path: impl AsRef<Path>, max: u64) -> Option<String> {
    let mut text = String::new();
    let n = File::open(path)
        .ok()?
        .take(max + 1)
        .read_to_string(&mut text)
        .ok()?;
    (n as u64 <= max).then_some(text)
}
fn known_zone(zone: &str) -> bool {
    if zone.is_empty()
        || zone.len() > 128
        || zone.split('/').any(|part| {
            part.is_empty()
                || matches!(part, "." | "..")
                || !part
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_+-".contains(&b))
        })
    {
        return false;
    }
    if matches!(zone, "UTC" | "Etc/UTC" | "GMT") {
        return Path::new("/usr/share/zoneinfo").join(zone).is_file();
    }
    [
        "/usr/share/zoneinfo/zone1970.tab",
        "/usr/share/zoneinfo/zone.tab",
    ]
    .iter()
    .filter_map(|p| small_file(p, 1024 * 1024))
    .any(|data| {
        data.lines()
            .filter(|l| !l.starts_with('#'))
            .filter_map(|l| l.split('\t').nth(2))
            .any(|name| name == zone)
    })
}

struct DateTime {
    ev: Rc<EventLoop>,
    bus: Option<Connection>,
    owner: Owner,
    observed_owner: RefCell<String>,
    model: RefCell<Rc<TimeDate>>,
}
impl DateTime {
    fn new(ev: &Rc<EventLoop>) -> Self {
        let bus = Connection::system().ok();
        Self {
            owner: Owner::new(ev, bus.clone(), timedate::SERVICE),
            model: RefCell::new(TimeDate::new(ev, bus.clone())),
            ev: ev.clone(),
            bus,
            observed_owner: RefCell::default(),
        }
    }
    fn model(&self, owner: &str) -> Rc<TimeDate> {
        if self.observed_owner.borrow().as_str() != owner {
            self.observed_owner.replace(owner.to_owned());
            self.model
                .replace(TimeDate::new(&self.ev, self.bus.clone()));
        }
        self.model.borrow().clone()
    }
}
impl Source for DateTime {
    fn snapshot(&self) -> Snapshot {
        let Some(owner) = self.owner.current() else {
            return Snapshot::note(
                "System time service unavailable. Desktop clock formatting is not managed here.",
            );
        };
        let m = self.model(&owner);
        if !m.is_available() {
            return Snapshot::note("timedate1 did not return system time properties.");
        }
        let mut ntp = Row::new(
            "Automatic time synchronization",
            if m.can_ntp() {
                if m.ntp() { "Enabled" } else { "Disabled" }
            } else {
                "Not supported by the system time service"
            },
        );
        if m.can_ntp() {
            ntp = ntp.control(Control::new(
                if m.ntp() {
                    "Disable automatic time"
                } else {
                    "Enable automatic time"
                },
                Action::Ntp {
                    owner: owner.clone(),
                    enabled: !m.ntp(),
                },
            ).confirm("Change automatic time synchronization for this system? Normal authorization may be required."));
        }
        let zone = m.timezone();
        let mut time_zone = Row::new(
            "System time zone",
            if zone.is_empty() {
                "Not reported".into()
            } else {
                safe_text(zone, 128)
            },
        );
        time_zone = time_zone.control(Control::new(
            "Set time zone",
            Action::Zone {
                owner,
                zone: String::new(),
            },
        ).confirm("Change the system time zone to the entered value? Normal authorization may be required."));
        Snapshot::note("Changes use the system time service and its normal authorization prompt. Desktop clock formatting is not managed here.")
            .row(ntp)
            .row(Row::new("Clock synchronized", if m.ntp_synchronized() { "Yes" } else { "No" }))
            .row(time_zone)
            .row(Row::new("Hardware clock", if m.local_rtc() { "Local time" } else { "UTC" }))
    }
    fn request(&self, action: Action, gate: &RequestGate<'_>) -> Result<String, String> {
        let owner = match &action {
            Action::Ntp { owner, .. } | Action::Zone { owner, .. } => owner,
            _ => return Err(changed()),
        };
        let bus = self.owner.exact(owner)?;
        let mut proxy = bus.proxy(owner, timedate::PATH, timedate::INTERFACE);
        proxy.set_interactive_authorization_allowed(true);
        proxy.set_timeout(Duration::from_secs(120));
        let old = async_io::block_on(proxy.get_all())
            .map_err(|_| "System service request failed or authorization was denied.")?;
        match action {
            Action::Ntp { owner, enabled } => {
                if value::<bool>(&old, "CanNTP") != Some(true)
                    || value::<bool>(&old, "NTP") != Some(!enabled)
                {
                    return Err(changed());
                }
                self.owner.exact(&owner)?;
                gate.require_open()?;
                let _: () = proxy
                    .call_blocking("SetNTP", &(enabled, true))
                    .map_err(|_| "System service request failed or authorization was denied.")?;
                self.owner.exact(&owner)?;
                let actual =
                    bool::try_from(async_io::block_on(proxy.get_property("NTP")).map_err(
                        |_| "System service request failed or authorization was denied.",
                    )?)
                    .map_err(|_| "System time synchronization readback unavailable.")?;
                Ok(format!(
                    "System time service reports automatic time synchronization {}.",
                    if actual { "enabled" } else { "disabled" }
                ))
            }
            Action::Zone { owner, zone } => {
                if !known_zone(&zone) || value::<String>(&old, "Timezone").is_none() {
                    return Err("Enter a time zone from the installed IANA zone list (for example Europe/Paris).".into());
                }
                self.owner.exact(&owner)?;
                gate.require_open()?;
                let _: () = proxy
                    .call_blocking("SetTimezone", &(&zone, true))
                    .map_err(|_| "System service request failed or authorization was denied.")?;
                self.owner.exact(&owner)?;
                let actual =
                    String::try_from(async_io::block_on(proxy.get_property("Timezone")).map_err(
                        |_| "System service request failed or authorization was denied.",
                    )?)
                    .map_err(|_| "System time zone readback unavailable.")?;
                Ok(format!(
                    "System time service reports {}.",
                    safe_text(actual, 128)
                ))
            }
            _ => Err(changed()),
        }
    }
}

struct Accounts {
    ev: Rc<EventLoop>,
    bus: Option<Connection>,
    owner: Owner,
    observed_owner: RefCell<String>,
    manager: RefCell<Rc<AccountsManager>>,
    current: RefCell<Rc<UserAccount>>,
}
impl Accounts {
    fn new(ev: &Rc<EventLoop>) -> Self {
        let bus = Connection::system().ok();
        Self {
            owner: Owner::new(ev, bus.clone(), accounts::SERVICE),
            manager: RefCell::new(AccountsManager::new(ev, bus.clone())),
            current: RefCell::new(UserAccount::current(ev, bus.clone())),
            ev: ev.clone(),
            bus,
            observed_owner: RefCell::default(),
        }
    }
    fn refresh_owner(&self, owner: &str) {
        if self.observed_owner.borrow().as_str() != owner {
            self.observed_owner.replace(owner.to_owned());
            self.manager
                .replace(AccountsManager::new(&self.ev, self.bus.clone()));
            self.current
                .replace(UserAccount::current(&self.ev, self.bus.clone()));
        }
    }
}
impl Source for Accounts {
    fn snapshot(&self) -> Snapshot {
        let Some(owner) = self.owner.current() else {
            return Snapshot::note("AccountsService is unavailable.");
        };
        self.refresh_owner(&owner);
        let manager = self.manager.borrow();
        let current = self.current.borrow();
        let uid = unsafe { libc::getuid() } as u64;
        let mut models = manager.accounts();
        if !models
            .iter()
            .any(|u| u.object_path() == current.object_path())
        {
            models.push(current.clone());
        }
        let mut s = Snapshot::note(
            "AccountsService cached users. Change the current local account's display name; password, login, privilege, and account deletion changes are not offered.",
        );
        if !manager.is_loaded() {
            s = s.row(Row::new(
                "Accounts",
                "Waiting for the service's cached user list.",
            ));
        }
        models.sort_by_key(|u| (u.user_id() as u64 != uid, u.user_name()));
        for u in models {
            let login = u.user_name();
            // A UserAccount starts with an inferred UID and empty properties
            // until the real response. Do not display an invented account.
            if login.is_empty() || u.is_system_account() {
                continue;
            }
            let name = u.real_name();
            let own = u.user_id() as u64 == uid;
            let mut row = Row::new(
                if own {
                    "Current account".into()
                } else {
                    safe_text(&login, 160)
                },
                if name.is_empty() {
                    safe_text(&login, 160)
                } else {
                    format!("{} ({})", safe_text(&name, 160), safe_text(&login, 160))
                },
            );
            if own && u.is_local_account() {
                row = row.control(Control::new(
                    "Change display name",
                    Action::AccountRealName {
                        owner: owner.clone(),
                        path: u.object_path().to_owned(),
                        uid,
                        login,
                        name: String::new(),
                    },
                ));
            }
            s = s.row(row);
        }
        if s.rows.is_empty() {
            s = s.row(Row::new("Accounts", "No user information was returned."));
        }
        s
    }
    fn request(&self, action: Action, gate: &RequestGate<'_>) -> Result<String, String> {
        let Action::AccountRealName {
            owner,
            path,
            uid,
            login,
            name,
        } = action
        else {
            return Err(changed());
        };
        if uid == 0
            || uid != unsafe { libc::getuid() } as u64
            || name.is_empty()
            || name.chars().count() > 128
            || name.chars().any(char::is_control)
            || path != format!("/org/freedesktop/Accounts/User{uid}")
        {
            return Err(
                "Only a normal display name for the current local account is supported.".into(),
            );
        }
        let bus = self.owner.exact(&owner)?;
        let mut proxy = bus.proxy(&owner, &path, accounts::USER_INTERFACE);
        proxy.set_timeout(Duration::from_secs(120));
        proxy.set_interactive_authorization_allowed(true);
        let before = async_io::block_on(proxy.get_all())
            .map_err(|_| "System service request failed or authorization was denied.")?;
        if value::<u64>(&before, "Uid") != Some(uid)
            || value::<String>(&before, "UserName").as_deref() != Some(login.as_str())
            || value::<bool>(&before, "LocalAccount") != Some(true)
            || value::<bool>(&before, "SystemAccount") != Some(false)
        {
            return Err(changed());
        }
        self.owner.exact(&owner)?;
        gate.require_open()?;
        let _: () = proxy
            .call_blocking("SetRealName", &(&name,))
            .map_err(|_| "System service request failed or authorization was denied.")?;
        self.owner.exact(&owner)?;
        let readback = async_io::block_on(proxy.get_all())
            .map_err(|_| "System service request failed or authorization was denied.")?;
        if value::<u64>(&readback, "Uid") != Some(uid)
            || value::<String>(&readback, "UserName").as_deref() != Some(login.as_str())
        {
            return Err("The account changed before readback; result unverified.".into());
        }
        let actual =
            value::<String>(&readback, "RealName").ok_or("Display-name readback unavailable.")?;
        Ok(format!(
            "AccountsService reports display name: {}.",
            safe_text(actual, 160)
        ))
    }
}

fn package_label(raw: &str, version: bool) -> String {
    if !raw.is_empty()
        && raw.len() <= 160
        && raw
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._+-~".contains(&b) || (version && b == b':'))
    {
        raw.to_owned()
    } else if version {
        "Version not reported".into()
    } else {
        "Unrecognized package name".into()
    }
}
struct Packages {
    owner: Owner,
    availability: Rc<Cell<Option<bool>>>,
    _probe: Rc<Availability>,
    updates: Rc<Updates>,
}
impl Packages {
    fn new(ev: &Rc<EventLoop>) -> Self {
        let bus = Connection::system().ok();
        let availability = Rc::new(Cell::new(None));
        let result = availability.clone();
        let probe = Availability::new(ev, bus.clone(), move |available| {
            result.set(Some(available))
        });
        Self {
            owner: Owner::new(ev, bus.clone(), packagekit::SERVICE),
            availability,
            _probe: probe,
            updates: Updates::new(ev, bus),
        }
    }
}
impl Source for Packages {
    fn snapshot(&self) -> Snapshot {
        let owner = self.owner.current();
        let available = self.availability.get();
        if available != Some(true) && owner.is_none() {
            return Snapshot::note(if available == Some(false) {
                "No PackageKit update backend is available. Use the distribution's normal updater."
            } else {
                "Checking whether PackageKit is available (no update transaction started)…"
            });
        }
        let state = self.updates.state();
        let text = match state {
            UpdatesState::Unknown => "No update check has been requested.".into(),
            UpdatesState::Checking => "Checking for updates…".into(),
            UpdatesState::UpToDate => {
                "The last PackageKit transaction reported no available updates.".into()
            }
            UpdatesState::Available => format!(
                "PackageKit reported {} available package updates.",
                self.updates.packages().len()
            ),
            UpdatesState::Updating => "PackageKit reports an update transaction.".into(),
            UpdatesState::Error => "PackageKit update check failed or was not authorized.".into(),
        };
        let mut row = Row::new("System updates", text);
        if !self.updates.is_busy() {
            row = row.control(Control::new("Check for updates", Action::PackageCheck));
        }
        let mut s=Snapshot::note("Checking for updates is explicit. Installing or cancelling transactions is not offered in this release; use the distribution's normal updater. No automatic refresh, download, or install is configured here.").row(row);
        if state == UpdatesState::Available {
            let packages = self.updates.packages();
            for p in packages.iter().take(100) {
                // Never show a raw package ID, repository URL, or error
                // message, which may include credentials.
                s = s.row(Row::new(
                    package_label(p.name(), false),
                    package_label(p.version(), true),
                ));
            }
            if packages.len() > 100 {
                s = s.row(Row::new(
                    "Additional packages",
                    format!(
                        "{} more packages reported by PackageKit.",
                        packages.len() - 100
                    ),
                ));
            }
        }
        s
    }
    fn request(&self, action: Action, gate: &RequestGate<'_>) -> Result<String, String> {
        match action {
            Action::PackageCheck
                if !self.updates.is_busy()
                    && (self.availability.get() == Some(true)
                        || self.owner.current().is_some()) =>
            {
                gate.require_open()?;
                self.updates.check(true);
                Ok("Update check requested from PackageKit.".into())
            }
            _ => Err(changed()),
        }
    }
}

const MIMES: &[(&str, &str)] = &[
    ("Web browser (HTTP)", "x-scheme-handler/http"),
    ("Web browser (HTTPS)", "x-scheme-handler/https"),
    ("Email links", "x-scheme-handler/mailto"),
    ("File manager", "inode/directory"),
    ("Text files", "text/plain"),
    ("PDF documents", "application/pdf"),
    ("PNG images", "image/png"),
    ("JPEG images", "image/jpeg"),
];
fn desktop_names() -> Vec<String> {
    let mut seen = BTreeSet::new();
    std::env::var("XDG_CURRENT_DESKTOP")
        .unwrap_or_default()
        .split(':')
        .take(32)
        .filter(|s| {
            !s.is_empty()
                && s.len() <= 64
                && s.bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
        })
        .filter(|s| seen.insert(s.to_ascii_lowercase()))
        .map(str::to_owned)
        .collect()
}
fn absolute_xdg(path: &Path) -> bool {
    path.is_absolute()
        && !path
            .components()
            .any(|part| matches!(part, Component::ParentDir | Component::CurDir))
}
fn current_home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|p| absolute_xdg(p) && p != Path::new("/"))
        .or_else(|| {
            let p = paths::home();
            (absolute_xdg(p) && p != Path::new("/")).then(|| p.to_owned())
        })
}
fn xdg_home(variable: &str, suffix: &str) -> Option<PathBuf> {
    std::env::var_os(variable)
        .map(PathBuf::from)
        .filter(|p| absolute_xdg(p))
        .or_else(|| current_home().map(|p| p.join(suffix)))
}
fn xdg_dirs(value: Option<&std::ffi::OsStr>, fallback: &[&str]) -> Vec<PathBuf> {
    let mut seen = BTreeSet::new();
    let result = value
        .into_iter()
        .flat_map(std::env::split_paths)
        .filter(|p| absolute_xdg(p) && seen.insert(p.clone()))
        .collect::<Vec<_>>();
    if result.is_empty() {
        fallback.iter().map(|p| PathBuf::from(*p)).collect()
    } else {
        result
    }
}
#[derive(Clone)]
struct XdgPaths {
    config: Vec<PathBuf>,
    applications: Vec<PathBuf>,
}
impl XdgPaths {
    fn current() -> Self {
        let config = xdg_home("XDG_CONFIG_HOME", ".config")
            .into_iter()
            .chain(xdg_dirs(
                std::env::var_os("XDG_CONFIG_DIRS").as_deref(),
                &["/etc/xdg"],
            ))
            .collect::<Vec<_>>();
        let applications = xdg_home("XDG_DATA_HOME", ".local/share")
            .into_iter()
            .chain(xdg_dirs(
                std::env::var_os("XDG_DATA_DIRS").as_deref(),
                &["/usr/local/share", "/usr/share"],
            ))
            .map(|p| p.join("applications"))
            .collect::<Vec<_>>();
        Self {
            config,
            applications,
        }
    }
}
// Read only regular bounded files; reject final symlinks and special files
// using O_PATH before opening data. Reopen exactly the already classified
// descriptor through the held genuine procfs descriptor directory, never by
// resolving the mutable XDG file pathname a second time.
fn mime_preferences(path: &Path) -> Option<String> {
    let pinned = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open(path)
        .ok()?;
    let before = pinned.metadata().ok()?;
    if !before.file_type().is_file() || before.len() > 1024 * 1024 {
        return None;
    }
    let fd_dir = OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_PATH | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC)
        .open("/proc/self/fd")
        .ok()?;
    let mut stat = std::mem::MaybeUninit::<libc::statfs>::uninit();
    // SAFETY: fd_dir stays live and the kernel writes one valid statfs on success.
    if unsafe { libc::fstatfs(fd_dir.as_raw_fd(), stat.as_mut_ptr()) } != 0 {
        return None;
    }
    // Linux PROC_SUPER_MAGIC; no other filesystem supplies the reopen route.
    if unsafe { stat.assume_init() }.f_type as u64 != 0x9fa0 {
        return None;
    }
    let name = std::ffi::CString::new(pinned.as_raw_fd().to_string()).ok()?;
    // SAFETY: fd_dir is a held procfs directory, name is one descriptor
    // number and pinned is retained. openat returns a new owned descriptor.
    let raw = unsafe {
        libc::openat(
            fd_dir.as_raw_fd(),
            name.as_ptr(),
            libc::O_RDONLY | libc::O_NONBLOCK | libc::O_CLOEXEC,
        )
    };
    if raw < 0 {
        return None;
    }
    let mut f = unsafe { File::from_raw_fd(raw) };
    let same = |m: &std::fs::Metadata| {
        m.file_type().is_file()
            && m.dev() == before.dev()
            && m.ino() == before.ino()
            && m.len() == before.len()
            && m.mtime() == before.mtime()
            && m.mtime_nsec() == before.mtime_nsec()
            && m.ctime() == before.ctime()
            && m.ctime_nsec() == before.ctime_nsec()
    };
    if !same(&f.metadata().ok()?) {
        return None;
    }
    let mut text = String::new();
    let n = (&mut f)
        .take(1024 * 1024 + 1)
        .read_to_string(&mut text)
        .ok()?;
    (n <= 1024 * 1024
        && n as u64 == before.len()
        && same(&f.metadata().ok()?)
        && same(&pinned.metadata().ok()?))
    .then_some(text)
}

fn mime_ids(text: &str, group: &str, mime: &str) -> Vec<String> {
    let mut section = "";
    for line in text.lines() {
        let line = line.trim();
        if let Some(value) = line.strip_prefix('[').and_then(|s| s.strip_suffix(']')) {
            section = value;
        } else if section == group
            && !line.starts_with('#')
            && let Some((key, values)) = line.split_once('=')
            && key.trim() == mime
        {
            return values
                .split(';')
                .map(str::trim)
                .filter(|s| standard_id(s))
                .take(4096)
                .map(str::to_owned)
                .collect();
        }
    }
    Vec::new()
}
#[derive(Clone)]
struct MimeList {
    path: PathBuf,
    generic: bool,
    layer: usize,
}
fn mime_lists(desktops: &[String], directories: &[PathBuf]) -> Vec<MimeList> {
    let mut result = Vec::<MimeList>::new();
    for (layer, dir) in directories.iter().enumerate() {
        if !dir.is_absolute() {
            continue;
        }
        for (p, generic) in desktops
            .iter()
            .map(|d| {
                (
                    dir.join(format!("{}-mimeapps.list", d.to_ascii_lowercase())),
                    false,
                )
            })
            .chain(std::iter::once((dir.join("mimeapps.list"), true)))
        {
            if !result.iter().any(|old| old.path == p) {
                result.push(MimeList {
                    path: p,
                    generic,
                    layer,
                });
            }
        }
    }
    result
}
fn standard_id(id: &str) -> bool {
    id.strip_suffix(".desktop").is_some_and(|s| {
        !s.is_empty()
            && s.len() <= 240
            && s.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
            && !s.starts_with('.')
    })
}
fn executable(path: &Path) -> bool {
    if !path.is_absolute() || !std::fs::metadata(path).is_ok_and(|m| m.is_file()) {
        return false;
    }
    let Ok(name) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    unsafe { libc::access(name.as_ptr(), libc::X_OK) == 0 }
}
fn try_exec_available(program: &str) -> bool {
    if program.is_empty() {
        return true;
    }
    if program.contains('/') {
        return executable(Path::new(program));
    }
    std::env::var_os("PATH")
        .into_iter()
        .flat_map(|raw| std::env::split_paths(&raw).collect::<Vec<_>>())
        .filter(|p| p.is_absolute())
        .any(|dir| executable(&dir.join(program)))
}
fn installed(entry: &DesktopEntry) -> bool {
    !entry.bundle
        && entry.entry_type == "Application"
        && !entry.hidden
        && (!entry.exec.is_empty() || entry.dbus_activatable)
        && standard_id(&format!("{}.desktop", entry.id))
        && Path::new(&entry.path).is_absolute()
        && try_exec_available(&entry.try_exec)
}
fn visible(entry: &DesktopEntry, desktops: &[String]) -> bool {
    installed(entry)
        && !entry.terminal
        && !entry.no_display
        && (entry.only_show_in.is_empty()
            || entry
                .only_show_in
                .iter()
                .any(|name| desktops.iter().any(|d| d == name)))
        && !entry
            .not_show_in
            .iter()
            .any(|name| desktops.iter().any(|d| d == name))
}
struct Choices {
    default: Option<(String, String)>,
    visible: Vec<(String, String)>,
}
// A lower application-directory list cannot alter the association of a
// higher-priority desktop file. Defaults may refer to any valid installed ID.
fn association_allowed(
    id: &str,
    declared: bool,
    origin: usize,
    rules: &[(usize, BTreeMap<String, bool>)],
) -> bool {
    rules
        .iter()
        .filter(|(layer, _)| *layer <= origin)
        .find_map(|(_, map)| map.get(id).copied())
        .unwrap_or(declared)
}
fn choices(registry: &ApplicationRegistry, mime: &str, xdg: &XdgPaths) -> Choices {
    let desktops = desktop_names();
    let directories = xdg
        .config
        .iter()
        .cloned()
        .chain(xdg.applications.iter().cloned())
        .collect::<Vec<_>>();
    let lists = mime_lists(&desktops, &directories)
        .into_iter()
        .filter_map(|list| mime_preferences(&list.path).map(|text| (list, text)))
        .collect::<Vec<_>>();
    let mut rules = Vec::<(usize, BTreeMap<String, bool>)>::new();
    for (list, text) in &lists {
        if !list.generic {
            continue;
        }
        let mut association = BTreeMap::new();
        for id in mime_ids(text, "Added Associations", mime) {
            association.insert(id, true);
        }
        for id in mime_ids(text, "Removed Associations", mime) {
            association.insert(id, false);
        }
        rules.push((list.layer, association));
    }
    let mut entries = registry
        .entries()
        .into_iter()
        .filter(|e| installed(e))
        .filter_map(|e| {
            let file = Path::new(&e.path);
            let origin = xdg
                .applications
                .iter()
                .position(|dir| file.starts_with(dir))?
                + xdg.config.len();
            let id = format!("{}.desktop", e.id);
            let declared = e.mime_types.iter().any(|t| t == mime);
            association_allowed(&id, declared, origin, &rules).then(|| (id, e))
        })
        .collect::<Vec<_>>();
    entries.sort_by(|(a_id, a), (b_id, b)| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then(a_id.cmp(b_id))
    });
    entries.dedup_by(|(a, _), (b, _)| a == b);
    let default = lists
        .iter()
        .flat_map(|(_, text)| mime_ids(text, "Default Applications", mime))
        .find_map(|id| {
            entries
                .iter()
                .find(|(installed, _)| *installed == id)
                .map(|(id, e)| (id.clone(), safe_text(&e.name, 160)))
        });
    let visible = entries
        .into_iter()
        .filter(|(_, entry)| visible(entry, &desktops))
        .map(|(id, e)| (id, safe_text(&e.name, 160)))
        .collect();
    Choices { default, visible }
}
struct DefaultApps {
    registry: Rc<ApplicationRegistry>,
    xdg: XdgPaths,
}
impl DefaultApps {
    fn new(ev: &Rc<EventLoop>) -> Self {
        // Use actual XDG_DATA_* roots instead of Toolkit's fixed desktop
        // paths. No bundles, no desktop shell or generic writer.
        let xdg = XdgPaths::current();
        Self {
            registry: ApplicationRegistry::create(ev, xdg.applications.clone(), vec![]),
            xdg,
        }
    }
}
impl Source for DefaultApps {
    fn snapshot(&self) -> Snapshot {
        if self.registry.is_loading() {
            return Snapshot::note("Reading installed XDG desktop entries…");
        }
        let mut s = Snapshot::note(
            "Read-only preferences from current XDG_CONFIG_*, XDG_DATA_* and XDG_CURRENT_DESKTOP search order. Settings shows the first eligible explicit default for the exact MIME type from regular readable standard lists; desktop fallback, aliases, and inferred defaults are not claimed. Changing default applications is not available in this release.",
        );
        for &(title, mime) in MIMES {
            let choices = choices(&self.registry, mime, &self.xdg);
            let detail = choices
                .default
                .as_ref()
                .map(|(id, name)| format!("Explicit preference: {name} ({id})"))
                .unwrap_or_else(|| {
                    "No eligible explicit preference for this exact MIME type was found.".into()
                });
            s = s.row(Row::new(title, detail));
            let mut alternatives = choices
                .visible
                .iter()
                .filter(|(id, _)| choices.default.as_ref().is_none_or(|(old, _)| old != id));
            let shown = alternatives
                .by_ref()
                .take(12)
                .map(|(id, name)| format!("{name} ({id})"))
                .collect::<Vec<_>>();
            if !shown.is_empty() {
                let suffix = if alternatives.next().is_some() {
                    " plus other installed applications"
                } else {
                    ""
                };
                s = s.row(Row::new(
                    "Visible associated applications",
                    format!("{}{}", shown.join(" · "), suffix),
                ));
            }
        }
        s
    }
    fn request(&self, _: Action, _: &RequestGate<'_>) -> Result<String, String> {
        Err(changed())
    }
}

struct StaticPage(Snapshot);
impl Source for StaticPage {
    fn snapshot(&self) -> Snapshot {
        self.0.clone()
    }
    fn request(&self, _: Action, _: &RequestGate<'_>) -> Result<String, String> {
        Err(changed())
    }
}
fn reported(s: Option<String>) -> String {
    s.map(|s| safe_text(s.trim(), 300))
        .filter(|s| !s.is_empty())
        .unwrap_or("Not reported".into())
}
fn os_release_value(data: &str, key: &str) -> Option<String> {
    let raw = data.lines().find_map(|line| {
        let (left, right) = line.split_once('=')?;
        (left == key).then_some(right.trim())
    })?;
    let wrapped = if raw.starts_with('"') && raw.ends_with('"') && raw.len() >= 2 {
        &raw[1..raw.len() - 1]
    } else if raw.starts_with('\'') && raw.ends_with('\'') && raw.len() >= 2 {
        &raw[1..raw.len() - 1]
    } else {
        raw
    };
    // os-release is data, not a shell script. No evaluation is performed.
    Some(wrapped.to_owned())
}
fn about() -> Snapshot {
    let os = small_file("/etc/os-release", 128 * 1024)
        .or_else(|| small_file("/usr/lib/os-release", 128 * 1024));
    let pretty = os
        .as_deref()
        .and_then(|s| os_release_value(s, "PRETTY_NAME").or_else(|| os_release_value(s, "NAME")));
    let cpu = small_file("/proc/cpuinfo", 4 * 1024 * 1024).and_then(|data| {
        data.lines().find_map(|line| {
            let (key, value) = line.split_once(':')?;
            matches!(key.trim(), "model name" | "Hardware").then(|| value.trim().to_owned())
        })
    });
    let ram = small_file("/proc/meminfo", 128 * 1024).and_then(|data| {
        let kib = data
            .lines()
            .find_map(|line| line.strip_prefix("MemTotal:"))?
            .split_whitespace()
            .next()?
            .parse::<u64>()
            .ok()?;
        Some(format!(
            "{:.1} GiB (kernel MemTotal)",
            kib as f64 / (1024. * 1024.)
        ))
    });
    Snapshot::note("Information reported by the current system, not a simulated desktop profile.")
        .row(Row::new("Operating system", reported(pretty)))
        .row(Row::new(
            "Kernel",
            reported(small_file("/proc/sys/kernel/osrelease", 4096)),
        ))
        .row(Row::new("Architecture", std::env::consts::ARCH))
        .row(Row::new("CPU", reported(cpu)))
        .row(Row::new(
            "Available logical CPUs",
            reported(
                std::thread::available_parallelism()
                    .ok()
                    .map(|v| v.get().to_string()),
            ),
        ))
        .row(Row::new("Memory", reported(ram)))
        .row(Row::new(
            "Host name",
            reported(small_file("/proc/sys/kernel/hostname", 4096)),
        ))
        .row(Row::new(
            "Hardware model",
            reported(small_file("/sys/class/dmi/id/product_name", 4096)),
        ))
}
fn language() -> Snapshot {
    let mut s = Snapshot::note(
        "Locale environment inherited by this process. Changing the desktop/session language is not implemented; no system or desktop language file is written.",
    );
    for key in [
        "LANG",
        "LANGUAGE",
        "LC_ALL",
        "LC_CTYPE",
        "LC_TIME",
        "LC_NUMERIC",
        "LC_MESSAGES",
    ] {
        s = s.row(Row::new(key, reported(std::env::var(key).ok())));
    }
    s
}
fn licenses() -> Snapshot {
    Snapshot::note("Lawn Settings uses Lawn Framework and Lawn Toolkit. The code is distributed under BSD-3-Clause.")
        .row(Row::new("BSD-3-Clause license", include_str!("../../../LICENSE")))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn package_labels_do_not_reveal_repository_urls_or_credentials() {
        assert_eq!(package_label("linux-firmware", false), "linux-firmware");
        assert_eq!(package_label("2:1.0-1", true), "2:1.0-1");
        assert_eq!(
            package_label("https://user:secret@repo", true),
            "Version not reported"
        );
    }
    #[test]
    fn xdg_dirs_accept_only_absolute_entries_in_actual_order() {
        use std::ffi::OsStr;
        assert_eq!(
            xdg_dirs(
                Some(OsStr::new("relative:/etc/a:/etc/b:/etc/a")),
                &["/fallback"]
            ),
            vec![PathBuf::from("/etc/a"), PathBuf::from("/etc/b")]
        );
        assert_eq!(
            xdg_dirs(Some(OsStr::new("relative:../other")), &["/fallback"]),
            vec![PathBuf::from("/fallback")]
        );
    }
    #[test]
    fn mime_read_uses_exact_group_and_standard_ids() {
        let data = "[Added Associations]\ntext/plain=one.desktop;/tmp/path.desktop;two.desktop;\n[Default Applications]\ntext/plain=two.desktop;\n";
        assert_eq!(
            mime_ids(data, "Added Associations", "text/plain"),
            vec!["one.desktop", "two.desktop"]
        );
        assert_eq!(
            mime_ids(data, "Default Applications", "text/plain"),
            vec!["two.desktop"]
        );
    }
    #[test]
    fn actual_desktop_id_is_a_standard_filename_not_a_bundle_path() {
        assert!(standard_id("org.example.Viewer.desktop"));
        assert!(standard_id("nested-viewer.desktop"));
        for malformed in [
            "",
            "/tmp/viewer.desktop",
            "dir/viewer.desktop",
            "../viewer.desktop",
            ".desktop",
            "a.desktop;other.desktop",
            "x\n.desktop",
        ] {
            assert!(!standard_id(malformed));
        }
    }
    #[test]
    fn xdg_precedence_includes_desktop_specific_then_generic() {
        let dirs = vec![
            PathBuf::from("/user/config"),
            PathBuf::from("/etc/xdg"),
            PathBuf::from("/user/apps"),
            PathBuf::from("/usr/share/applications"),
        ];
        let lists = mime_lists(&["Lawn".into(), "GNOME".into()], &dirs);
        assert_eq!(lists.len(), 12);
        assert_eq!(
            lists[0].path,
            PathBuf::from("/user/config/lawn-mimeapps.list")
        );
        assert!(!lists[0].generic);
        assert_eq!(
            lists[1].path,
            PathBuf::from("/user/config/gnome-mimeapps.list")
        );
        assert_eq!(lists[2].path, PathBuf::from("/user/config/mimeapps.list"));
        assert!(lists[2].generic);
        assert_eq!(lists[3].layer, 1);
    }
    #[test]
    fn association_changes_do_not_override_a_higher_precedence_desktop_file() {
        let name = "viewer.desktop";
        let low = vec![(3, BTreeMap::from([(name.into(), false)]))];
        assert!(association_allowed(name, true, 2, &low));
        assert!(!association_allowed(name, true, 3, &low));
        let higher = vec![
            (0, BTreeMap::from([(name.into(), true)])),
            (3, BTreeMap::from([(name.into(), false)])),
        ];
        assert!(association_allowed(name, false, 3, &higher));
        let remove = vec![
            (0, BTreeMap::from([(name.into(), false)])),
            (3, BTreeMap::from([(name.into(), true)])),
        ];
        assert!(!association_allowed(name, true, 3, &remove));
    }
    #[test]
    fn os_release_is_not_evaluated() {
        assert_eq!(
            os_release_value("PRETTY_NAME=\"Lawn OS\"\n", "PRETTY_NAME").as_deref(),
            Some("Lawn OS")
        );
        assert_eq!(
            os_release_value("NAME=$(danger)", "NAME").as_deref(),
            Some("$(danger)")
        );
    }
}
