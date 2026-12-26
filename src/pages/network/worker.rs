// SPDX-License-Identifier: BSD-3-Clause
//! NetworkManager's existing Lawn client and event loop, confined to one worker.
//! Only owned, secret-free display data crosses back to the GPUI thread.
use async_channel::{Receiver, Sender};
use lawn_clients::networkmanager::{
    ACCESS_POINT, ACTIVE, CONNECTION, Client, DEVICE, Settings, Snapshot, WIRELESS,
    actions::{Login, Scope, hotspot_profile, join_profile},
    connections,
    lifecycle::Activation,
    model::{Details, Model, Type},
    monitor::Monitor,
    vpn::Plugins,
    wifi::{self, Security},
};
use lawn_toolkit::base::{
    dbus::{Bus, Connection, zvariant::Str},
    dbus_types::{Array, OwnedObjectPath, Variant, VariantMap},
    event_loop::EventLoop,
};
use std::{
    cell::Cell,
    ffi::CStr,
    future::Future,
    pin::Pin,
    rc::Rc,
    time::{Duration, Instant},
};

type Outcome<T> = Result<T, &'static str>;

fn get<T: TryFrom<Variant>>(v: Option<&Variant>) -> Option<T> {
    T::try_from(v?.try_clone().ok()?).ok()
}
fn field<T: TryFrom<Variant>>(s: &Settings, group: &str, key: &str) -> Option<T> {
    get(s.get(group)?.get(key))
}
fn path(s: &str) -> Outcome<OwnedObjectPath> {
    OwnedObjectPath::try_from(s).map_err(|_| "The selected object is no longer available.")
}
fn any() -> OwnedObjectPath {
    OwnedObjectPath::try_from("/").expect("fixed root object")
}
fn nonempty_path(s: &str) -> Outcome<OwnedObjectPath> {
    if s.is_empty() || s == "/" {
        return Err("Select a connection first.");
    }
    path(s)
}
// Never display a daemon's free-form error text: some plugin errors contain
// configuration material. Only stable, locally selected messages reach the UI.
fn error(_: lawn_toolkit::base::dbus::Error) -> &'static str {
    "NetworkManager did not confirm the request. Check permissions and the observed connection state."
}

#[derive(Clone, PartialEq, Eq)]
enum Acl {
    DefaultShared,
    Shared,
    Restricted(Vec<String>),
}
impl Acl {
    fn shared(&self) -> bool {
        matches!(self, Self::DefaultShared | Self::Shared)
    }
    fn available_to(&self, user: Option<&str>) -> bool {
        self.shared()
            || user.is_some_and(|u| match self {
                Self::Restricted(list) => list.iter().any(|v| v == &format!("user:{u}:")),
                _ => false,
            })
    }
    fn private_to(&self, user: Option<&str>) -> bool {
        user.is_some_and(|u| match self {
            Self::Restricted(list) => list.as_slice() == [format!("user:{u}:")],
            _ => false,
        })
    }
}
#[derive(Clone, PartialEq, Eq)]
struct ProfileFacts {
    name: String,
    kind: Type,
    hotspot: bool,
    ty: String,
    acl: Acl,
    // Preserve presence as well as the typed value. Missing is NM's default.
    autoconnect: Option<bool>,
    vpn_service: Option<String>,
}
impl ProfileFacts {
    fn supports_autoconnect(&self) -> bool {
        !self.hotspot && self.ty != "vpn"
    }
}
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Profile {
    pub path: String,
    pub uuid: String,
    pub name: String,
    pub kind: Type,
    pub hotspot: bool,
    pub shared: Option<bool>,
    pub can_use: bool,
    pub can_edit: bool,
    facts: Option<ProfileFacts>,
    pub autoconnect: Option<bool>,
    pub active: Option<String>,
    pub state: u32,
    pub multiple: bool,
    pub can_activate: bool,
    pub status: String,
}
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Device {
    pub path: String,
    pub name: String,
    pub kind: Type,
    pub state: u32,
    pub active: Option<String>,
}
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Hotspot {
    pub device: String,
    pub replacement: Option<(String, String)>,
    pub supported: bool,
}
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Row {
    pub name: String,
    pub unique_name: String,
    pub kind: Type,
    pub ssid: Vec<u8>,
    pub uuid: String,
    pub device: String,
    pub interface: String,
    pub connection: String,
    pub access_point: String,
    pub signal: u8,
    pub security: Security,
    pub active_state: u32,
    pub details: Details,
}
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Data {
    pub owner: String,
    pub networking: Option<bool>,
    pub wireless: Option<bool>,
    pub wireless_hardware: Option<bool>,
    pub devices: Vec<Device>,
    pub rows: Vec<Row>,
    pub profiles: Vec<Profile>,
    pub unreadable_profiles: usize,
    pub hotspot: Hotspot,
    pub can_scan: bool,
    pub can_save: bool,
    pub can_mutate: bool,
    pub joinable: Vec<String>,
}

/// Never interpret an absent or malformed ActiveConnections/Connection
/// property as an empty list or an unrelated activation.
struct ActiveGraph(Vec<(OwnedObjectPath, OwnedObjectPath)>);
impl ActiveGraph {
    fn read(s: &Snapshot) -> Outcome<Self> {
        let paths = get::<Vec<OwnedObjectPath>>(s.manager("ActiveConnections"))
            .ok_or("NetworkManager activation inventory is unknown.")?;
        let mut entries = Vec::new();
        for active in paths {
            if active.as_str() == "/" || entries.iter().any(|(a, _)| a == &active) {
                return Err("NetworkManager activation inventory is inconsistent.");
            }
            let profile = get::<OwnedObjectPath>(s.property(active.as_str(), ACTIVE, "Connection"))
                .filter(|p| p.as_str() != "/")
                .ok_or("An active connection's saved profile is unknown.")?;
            entries.push((active, profile));
        }
        Ok(Self(entries))
    }
    fn for_profile(&self, p: &OwnedObjectPath) -> Vec<OwnedObjectPath> {
        self.0
            .iter()
            .filter(|(_, profile)| profile == p)
            .map(|(a, _)| a.clone())
            .collect()
    }
    fn contains(&self, a: &OwnedObjectPath) -> bool {
        self.0.iter().any(|(p, _)| p == a)
    }
}
fn active_state(s: &Snapshot, graph: &ActiveGraph, p: &OwnedObjectPath) -> Option<u32> {
    graph
        .contains(p)
        .then(|| get(s.property(p.as_str(), ACTIVE, "State")))
        .flatten()
}
fn device_active(
    s: &Snapshot,
    graph: &ActiveGraph,
    p: &OwnedObjectPath,
) -> Outcome<Option<String>> {
    let active = get::<OwnedObjectPath>(s.property(p.as_str(), DEVICE, "ActiveConnection"))
        .ok_or("The adapter's active connection is unknown.")?;
    if active.as_str() == "/" {
        return Ok(None);
    }
    let devices = get::<Vec<OwnedObjectPath>>(s.property(active.as_str(), ACTIVE, "Devices"))
        .ok_or("The selected activation's adapter is unknown.")?;
    if !graph.contains(&active) || !devices.contains(p) {
        return Err("The adapter's active connection is inconsistent.");
    }
    Ok(Some(active.to_string()))
}
fn stable_device_state(n: u32) -> bool {
    matches!(n, 30 | 100)
}
fn simple_profile(s: &Settings) -> bool {
    ["master", "controller"].iter().all(|k| {
        s.get("connection").is_some_and(|g| {
            g.get(*k)
                .is_none_or(|v| get::<String>(Some(v)).is_some_and(|v| v.is_empty()))
        })
    })
}
fn profile_kind(s: &Settings) -> Option<(Type, bool)> {
    if !simple_profile(s) {
        return None;
    }
    match field::<String>(s, "connection", "type")?.as_str() {
        "802-3-ethernet" => Some((Type::Wired, false)),
        "802-11-wireless" => {
            match optional_typed::<String>(s.get("802-11-wireless")?, "mode")?.as_deref() {
                Some("ap") if field::<String>(s, "ipv4", "method").as_deref() == Some("shared") => {
                    Some((Type::Wireless, true))
                }
                None | Some("") | Some("infrastructure") => Some((Type::Wireless, false)),
                _ => None,
            }
        }
        "vpn" | "wireguard" => Some((Type::Vpn, false)),
        _ => None,
    }
}
fn optional_typed<T: TryFrom<Variant>>(group: &VariantMap, key: &str) -> Option<Option<T>> {
    match group.get(key) {
        None => Some(None),
        Some(v) => get(Some(v)).map(Some),
    }
}
fn profile_facts(s: &Settings) -> Option<ProfileFacts> {
    let group = s.get("connection")?;
    let (kind, hotspot) = profile_kind(s)?;
    let ty = field::<String>(s, "connection", "type")?;
    let name = field::<String>(s, "connection", "id").filter(|n| !n.trim().is_empty())?;
    let acl = match optional_typed::<Vec<String>>(group, "permissions")? {
        None => Acl::DefaultShared,
        Some(v) if v.is_empty() => Acl::Shared,
        Some(v) => {
            // Only actual NM user ACL syntax; malformed or unknown principals
            // cannot authorize a private edit or new activation.
            if v.iter().any(|p| {
                p.strip_prefix("user:")
                    .and_then(|p| p.strip_suffix(':'))
                    .is_none_or(|p| p.is_empty() || p.contains([':', '\0']))
            }) {
                return None;
            }
            Acl::Restricted(v)
        }
    };
    let autoconnect = optional_typed::<bool>(group, "autoconnect")?;
    let vpn_service = if ty == "vpn" {
        Some(field::<String>(s, "vpn", "service-type").filter(|v| !v.is_empty())?)
    } else {
        None
    };
    Some(ProfileFacts {
        name,
        kind,
        hotspot,
        ty,
        acl,
        autoconnect,
        vpn_service,
    })
}
fn usable_hotspot(s: &Settings) -> bool {
    // Do not activate old open/WEP/ad-hoc hotspots via this page.
    field::<String>(s, "802-11-wireless-security", "key-mgmt").as_deref() == Some("wpa-psk")
        && field::<Vec<String>>(s, "802-11-wireless-security", "proto")
            .is_some_and(|p| p == ["rsn"])
        && ["pairwise", "group"].iter().all(|k| {
            field::<Vec<String>>(s, "802-11-wireless-security", k).is_some_and(|v| v == ["ccmp"])
        })
}
fn ordinary_user() -> bool {
    let uid = unsafe { libc::getuid() };
    uid != 0 && uid == unsafe { libc::geteuid() }
}
fn current_username() -> Option<String> {
    // Effective UID, not $USER. Never create a shared profile by silently
    // falling back when NSS cannot resolve the current user.
    let uid = unsafe { libc::getuid() };
    if !ordinary_user() {
        return None;
    }
    let mut buf = vec![0_u8; 16_384];
    loop {
        let mut data = std::mem::MaybeUninit::<libc::passwd>::uninit();
        let mut result = std::ptr::null_mut();
        // SAFETY: valid storage; returned string is copied before buffer drops.
        let rc = unsafe {
            libc::getpwuid_r(
                uid,
                data.as_mut_ptr(),
                buf.as_mut_ptr().cast(),
                buf.len(),
                &mut result,
            )
        };
        if rc == 0 {
            if result.is_null() {
                return None;
            }
            let record = unsafe { &*result };
            if record.pw_uid != uid || record.pw_name.is_null() {
                return None;
            }
            let name = unsafe { CStr::from_ptr(record.pw_name) }
                .to_str()
                .ok()?
                .to_owned();
            if name.is_empty() || name.contains([':', '\0']) {
                return None;
            }
            // NM's private profile ACL names a local user. Do not infer a
            // different local account from a remote NSS alias or from $USER.
            let local = std::fs::read_to_string("/etc/passwd").ok()?;
            let matches = local
                .lines()
                .filter_map(|l| {
                    let mut p = l.split(':');
                    let n = p.next()?;
                    let _ = p.next()?;
                    let id = p.next()?.parse::<u32>().ok()?;
                    (n == name || id == uid).then_some((n, id))
                })
                .collect::<Vec<_>>();
            return (matches.as_slice() == [(name.as_str(), uid)]).then_some(name);
        }
        if rc != libc::ERANGE || buf.len() >= 1024 * 1024 {
            return None;
        }
        buf.resize(buf.len() * 2, 0);
    }
}
fn hotspot(s: &Snapshot, graph: &ActiveGraph) -> Hotspot {
    let h = s.hotspot();
    let device = h
        .device
        .as_ref()
        .map(ToString::to_string)
        .unwrap_or_default();
    let current = h.device.as_ref().map(|d| device_active(s, graph, d));
    let valid_device = h
        .device
        .as_ref()
        .is_some_and(|d| stable_device_state(s.device_state(d)))
        && current.as_ref().is_some_and(Result::is_ok);
    let replacement = current.and_then(Result::ok).flatten().map(|a| {
        let id = get::<String>(s.property(&a, ACTIVE, "Id"))
            .unwrap_or_else(|| "current connection".into());
        (a, id)
    });
    let permitted = s
        .permissions
        .as_ref()
        .ok()
        .and_then(|m| m.get("org.freedesktop.NetworkManager.wifi.share.protected"))
        .is_some_and(|p| matches!(p.as_str(), "yes" | "auth"));
    Hotspot {
        device,
        replacement,
        supported: valid_device
            && h.allowed
            && permitted
            && h.capabilities & 0x68 == 0x68
            && s.profile_errors.is_empty(),
    }
}
fn data(s: &Snapshot, model: &mut Model, user: &Option<String>) -> Outcome<Data> {
    let graph = ActiveGraph::read(s)?;
    let plugins = Plugins::system();
    model.rebuild(s, "en", &plugins);
    let mut profiles = Vec::new();
    for (p, settings) in &s.profiles {
        let Some((kind, hot)) = profile_kind(settings) else {
            continue;
        };
        let Some(uuid) = field::<String>(settings, "connection", "uuid").filter(|u| !u.is_empty())
        else {
            continue;
        };
        let active = graph.for_profile(p);
        let row = model
            .rows()
            .iter()
            .find(|r| r.connection == p.as_str() && r.kind == kind);
        let can_activate = if hot {
            usable_hotspot(settings)
        } else {
            row.is_none_or(|r| r.can_activate)
        };
        let facts = profile_facts(settings);
        let shared = facts.as_ref().map(|f| f.acl.shared());
        let can_use = facts
            .as_ref()
            .is_some_and(|f| f.acl.available_to(user.as_deref()));
        let can_edit = facts
            .as_ref()
            .is_some_and(|f| f.acl.private_to(user.as_deref()))
            && own_permission(s);
        profiles.push(Profile {
            path: p.to_string(),
            uuid,
            name: field(settings, "connection", "id")
                .unwrap_or_else(|| "Unnamed connection".to_string()),
            kind,
            hotspot: hot,
            shared,
            can_use,
            can_edit,
            autoconnect: facts
                .as_ref()
                .filter(|f| f.supports_autoconnect())
                .map(|f| f.autoconnect.unwrap_or(true)),
            facts,
            active: (active.len() == 1).then(|| active[0].to_string()),
            state: if active.len() == 1 {
                active_state(s, &graph, &active[0]).unwrap_or(0)
            } else if active.is_empty() {
                4
            } else {
                0
            },
            multiple: active.len() > 1,
            can_activate,
            status: row.map(|r| r.status_message.clone()).unwrap_or_default(),
        });
    }
    profiles.sort_by(|a, b| a.name.cmp(&b.name).then(a.uuid.cmp(&b.uuid)));
    let mut devices = Vec::new();
    let device_paths = get::<Vec<OwnedObjectPath>>(s.manager("Devices"))
        .ok_or("NetworkManager adapter inventory is unknown.")?;
    for d in device_paths {
        if get::<bool>(s.property(d.as_str(), DEVICE, "Managed")) != Some(true) {
            continue;
        }
        let kind = match s.device_type(&d) {
            1 => Type::Wired,
            2 => Type::Wireless,
            _ => continue,
        };
        devices.push(Device {
            name: get(s.property(d.as_str(), DEVICE, "Interface")).unwrap_or_else(|| d.to_string()),
            state: s.device_state(&d),
            active: device_active(s, &graph, &d)?,
            path: d.to_string(),
            kind,
        });
    }
    let mut rows = Vec::new();
    for t in [Type::Wireless, Type::Wired, Type::Vpn] {
        for r in model.list(t, |a, b| a.cmp(b)) {
            // Project only fields actually displayed. In particular do not
            // copy VPN login names from the richer Framework row to the UI.
            rows.push(Row {
                name: r.name.clone(),
                unique_name: r.unique_name.clone(),
                kind: r.kind,
                ssid: if r.kind == Type::Wireless {
                    get::<Vec<u8>>(s.property(&r.access_point, ACCESS_POINT, "Ssid"))
                        .unwrap_or_default()
                } else {
                    Vec::new()
                },
                uuid: r.uuid.clone(),
                device: r.device.clone(),
                interface: r.interface.clone(),
                connection: r.connection.clone(),
                access_point: r.access_point.clone(),
                signal: r.signal,
                security: r.security,
                active_state: r.active_state,
                details: r.details.clone(),
            });
        }
    }
    // A remembered AP is useful as a label, not authority to activate a stale
    // object path. The UI only offers fresh APs, and execution rechecks again.
    rows.retain(|r| {
        r.kind != Type::Wireless
            || r.active_state != 4
            || path(&r.device)
                .ok()
                .zip(path(&r.access_point).ok())
                .is_some_and(|(d, a)| s.access_points(&d).contains(&a))
    });
    let joinable = rows
        .iter()
        .filter(|r| {
            r.kind == Type::Wireless
                && devices
                    .iter()
                    .any(|d| d.path == r.device && stable_device_state(d.state))
                && advertised_security(s, &r.device, &r.access_point, r.security)
        })
        .map(|r| r.access_point.clone())
        .collect();
    Ok(Data {
        owner: s.owner.clone(),
        networking: get(s.manager("NetworkingEnabled")),
        wireless: get(s.manager("WirelessEnabled")),
        wireless_hardware: get(s.manager("WirelessHardwareEnabled")),
        devices,
        rows,
        profiles,
        unreadable_profiles: s.profile_errors.len(),
        hotspot: hotspot(s, &graph),
        can_scan: !s.scan_devices(None).is_empty(),
        can_save: ordinary_user() && user.is_some() && own_permission(s),
        can_mutate: ordinary_user(),
        joinable,
    })
}

#[derive(Clone, PartialEq, Eq)]
pub(super) struct Identity {
    pub owner: String,
    pub profile: String,
    pub uuid: String,
    facts: Option<ProfileFacts>,
}
impl Identity {
    pub fn of(owner: &str, p: &Profile) -> Self {
        Self {
            owner: owner.into(),
            profile: p.path.clone(),
            uuid: p.uuid.clone(),
            facts: p.facts.clone(),
        }
    }
}
#[derive(Clone, PartialEq, Eq)]
pub(super) struct Replacement {
    pub active: String,
    pub identity: Identity,
    pub name: String,
    pub shared: bool,
}
impl Replacement {
    pub fn label(&self) -> String {
        if self.shared {
            format!("{} (all-users profile)", self.name)
        } else {
            format!("{} (restricted profile)", self.name)
        }
    }
}
#[derive(Clone)]
pub(super) struct Ap {
    pub owner: String,
    pub device: String,
    pub path: String,
    pub ssid: Vec<u8>,
    pub security: Security,
}
impl Ap {
    pub fn of(owner: &str, r: &Row) -> Self {
        Self {
            owner: owner.into(),
            device: r.device.clone(),
            path: r.access_point.clone(),
            ssid: r.ssid.clone(),
            security: r.security,
        }
    }
}
// Intentionally no Debug/Clone on commands containing credential material.
pub(super) enum Command {
    Scan {
        owner: String,
    },
    Wireless {
        owner: String,
        enabled: bool,
    },
    Activate {
        identity: Identity,
        device: Option<String>,
        replacement: Option<Replacement>,
    },
    Join {
        access: Ap,
        password: String,
        replacement: Option<Replacement>,
    },
    Disconnect {
        identity: Identity,
        active: String,
        device: Option<String>,
    },
    AutoConnect {
        identity: Identity,
        enabled: bool,
    },
    Forget {
        identity: Identity,
    },
    Hotspot {
        owner: String,
        device: String,
        replacement: Option<Replacement>,
        name: String,
        password: String,
    },
    Wired {
        owner: String,
        device: String,
        replacement: Option<Replacement>,
    },
}
impl Command {
    fn owner(&self) -> &str {
        match self {
            Self::Scan { owner }
            | Self::Wireless { owner, .. }
            | Self::Hotspot { owner, .. }
            | Self::Wired { owner, .. } => owner,
            Self::Activate { identity, .. }
            | Self::Disconnect { identity, .. }
            | Self::AutoConnect { identity, .. }
            | Self::Forget { identity } => &identity.owner,
            Self::Join { access, .. } => &access.owner,
        }
    }
}
pub(super) enum Event {
    Snapshot(Option<Data>),
    Notice(String),
    Finished(String),
}

pub(super) fn spawn(scan: bool) -> (Sender<Command>, Receiver<Event>) {
    let (tx, rx) = async_channel::bounded(1);
    let (out, events) = async_channel::bounded(16);
    let panic_out = out.clone();
    if std::thread::Builder::new()
        .name("lawn-settings-network".into())
        .spawn(move || {
            async_io::block_on(run(rx, out, scan));
        })
        .is_err()
    {
        let _ = panic_out.try_send(Event::Notice(
            "Could not start the networking worker.".into(),
        ));
    }
    (tx, events)
}

async fn run(rx: Receiver<Command>, out: Sender<Event>, scan: bool) {
    let Ok(ev) = EventLoop::new() else {
        let _ = out
            .send(Event::Notice(
                "Could not initialize the network event loop.".into(),
            ))
            .await;
        return;
    };
    let user = current_username();
    while !rx.is_closed() && !out.is_closed() {
        // One actual system connection is retained across the Monitor and all
        // fresh checks. Unique names have meaning only on that same bus.
        let session = async {
            let bus = Connection::open(Bus::System).await?;
            let monitor = Monitor::shared(&ev, bus.clone()).await?;
            Ok::<_, lawn_toolkit::base::dbus::Error>((bus, monitor))
        }
        .await;
        match session {
            Ok((bus, monitor)) => {
                // This receiver belongs to this actual bus forever. Unique
                // names can be reused on a different bus after reconnect.
                // Reopen the page for a new session; never reuse old commands.
                if !observe(&rx, &out, &ev, &bus, &monitor, &user, scan).await {
                    let _ = out
                        .send(Event::Notice(
                            "Network session ended. Reopen this settings page to reconnect.".into(),
                        ))
                        .await;
                }
                return;
            }
            Err(_) => {
                let _ = out.send(Event::Snapshot(None)).await;
                let _ = out
                    .send(Event::Notice(
                        "NetworkManager is unavailable. Waiting to reconnect.".into(),
                    ))
                    .await;
            }
        }
        async_io::Timer::after(Duration::from_secs(3)).await;
    }
}

async fn observe(
    rx: &Receiver<Command>,
    out: &Sender<Event>,
    ev: &Rc<EventLoop>,
    bus: &Connection,
    monitor: &Rc<Monitor>,
    user: &Option<String>,
    scan: bool,
) -> bool {
    let dirty = Rc::new(Cell::new(true));
    let changed = dirty.clone();
    let _changed = monitor.changed.connect(move |_| changed.set(true));
    let failed = Rc::new(Cell::new(false));
    let flag = failed.clone();
    let _failed = monitor.failed.connect(move |_| flag.set(true));
    let mut model = Model::default();
    let mut last: Option<Data> = None;
    let mut scan_owner = String::new();
    let mut last_refresh = Instant::now();
    let mut unavailable_reported = false;
    let mut pending: Option<Pending> = None;
    // After an independent post-ack observation, an in-flight Monitor fetch
    // from before the method reply cannot immediately replace that fresh view.
    let mut skip_monitor_snapshot = false;
    loop {
        if rx.is_closed() || out.is_closed() {
            return true;
        }
        if ev.dispatch().is_err() {
            let _ = out.send(Event::Snapshot(None)).await;
            if pending.take().is_some() {
                let _ = out
                    .send(Event::Finished(
                        "Network observation stopped. The request's outcome is unknown.".into(),
                    ))
                    .await;
            }
            return false;
        }
        if failed.replace(false) {
            last = None;
            model.clear();
            dirty.set(false);
            let _ = out.send(Event::Snapshot(None)).await;
            if pending.is_none() {
                let _ = out
                    .send(Event::Notice(
                        "Network state could not be refreshed. Waiting for NetworkManager.".into(),
                    ))
                    .await;
            }
        }
        if dirty.replace(false) {
            let current = monitor.snapshot();
            let owner = monitor.client().map(|c| c.owner().to_owned());
            if skip_monitor_snapshot
                && current
                    .as_ref()
                    .is_some_and(|s| Some(s.owner.as_str()) == owner.as_deref())
                && last
                    .as_ref()
                    .is_some_and(|s| Some(s.owner.as_str()) == owner.as_deref())
            {
                skip_monitor_snapshot = false;
            } else {
                skip_monitor_snapshot = false;
                let next = current
                    .as_ref()
                    .and_then(|s| data(s, &mut model, user).ok());
                if last != next {
                    let _ = out.send(Event::Snapshot(next.clone())).await;
                    last = next;
                }
                if let Some(s) = current.as_ref() {
                    unavailable_reported = false;
                    if last.is_none() && pending.is_none() {
                        let _=out.send(Event::Notice("NetworkManager returned incomplete activation or adapter data. Controls are unavailable.".into())).await;
                    }
                    if scan
                        && ordinary_user()
                        && scan_owner != s.owner
                        && last.is_some()
                        && !out.is_closed()
                        && !s.scan_devices(None).is_empty()
                    {
                        scan_owner = s.owner.clone();
                        monitor.request_scan(None);
                    }
                } else {
                    model.clear()
                }
            }
        }
        if monitor.client().is_none()
            && !unavailable_reported
            && last_refresh.elapsed() > Duration::from_secs(3)
        {
            unavailable_reported = true;
            if pending.is_none() {
                let _=out.send(Event::Notice("NetworkManager has no active service owner. Waiting for it to become available.".into())).await;
            }
        }
        if let Some(p) = pending.as_mut() {
            // Reject queued stale clicks while a real terminal result is pending.
            // They are never interpreted as a superseding request.
            while rx.try_recv().is_ok() {}
            let terminal = if monitor.client().is_none_or(|c| c.owner() != p.owner) {
                Some(Terminal::unknown(
                    "NetworkManager changed. The previous request's outcome is unknown.",
                ))
            } else {
                p.poll(bus).await
            };
            if let Some(terminal) = terminal {
                let next = terminal
                    .snapshot
                    .as_ref()
                    .and_then(|s| data(s, &mut model, user).ok());
                // Only an independently fresh same-client observation can
                // confirm a non-activation request, and it is published before
                // allowing the user to issue another request.
                if terminal.snapshot.is_some() {
                    last = next;
                    let _ = out.send(Event::Snapshot(last.clone())).await;
                    skip_monitor_snapshot = true;
                } else {
                    last = None;
                    let _ = out.send(Event::Snapshot(None)).await;
                }
                while rx.try_recv().is_ok() {}
                pending = None;
                monitor.refresh();
                last_refresh = Instant::now();
                let _ = out.send(Event::Finished(terminal.message.into())).await;
            }
        }
        if last_refresh.elapsed() >= Duration::from_secs(5) {
            monitor.refresh();
            last_refresh = Instant::now();
        }
        if pending.is_some() {
            // Keep the original operation and its watch; no second request.
            async_io::Timer::after(Duration::from_millis(100)).await;
            continue;
        }
        let cmd = futures_lite::future::or(async { rx.recv().await.ok() }, async {
            async_io::Timer::after(Duration::from_millis(100)).await;
            None
        })
        .await;
        if let Some(cmd) = cmd {
            if out.is_closed() {
                return true;
            }
            if last.as_ref().is_none_or(|s| s.owner != cmd.owner()) {
                let _ = out
                    .send(Event::Finished(
                        "Network state changed. Select the connection again.".into(),
                    ))
                    .await;
                continue;
            }
            let result = futures_lite::future::or(perform(bus, monitor, cmd, user, out), async {
                async_io::Timer::after(Duration::from_secs(150)).await;
                Err("The request's outcome is unknown. No automatic retry was attempted.")
            })
            .await;
            match result {
                Ok((msg, Some(p))) => {
                    pending = Some(p);
                    let _ = out.send(Event::Notice(msg.into())).await;
                }
                Ok((msg, None)) => {
                    let _ = out.send(Event::Finished(msg.into())).await;
                }
                Err(msg) => {
                    // A method failure may still have gone on the wire.
                    // Invalidate the old snapshot and reacquire observation.
                    last = None;
                    let _ = out.send(Event::Snapshot(None)).await;
                    let _ = out.send(Event::Finished(msg.into())).await;
                }
            }
            monitor.refresh();
            last_refresh = Instant::now();
        }
    }
}

enum ExpectedActivation {
    Existing {
        identity: Identity,
        device: Option<OwnedObjectPath>,
    },
    New {
        profile: OwnedObjectPath,
        proof: NewProfile,
    },
}
struct NewProfile {
    owner: String,
    facts: ProfileFacts,
    uuid: Option<String>,
    device: OwnedObjectPath,
    kind: NewKind,
}
enum NewKind {
    Wired {
        interface: String,
    },
    Wireless {
        ssid: Vec<u8>,
        mode: String,
        security: Option<WirelessSecurity>,
    },
}
#[derive(PartialEq, Eq)]
struct WirelessSecurity {
    key_mgmt: String,
    proto: Vec<String>,
    pairwise: Vec<String>,
    group: Vec<String>,
    // Exact mandatory PMF for SAE or OWE. WPA2 may default at NM.
    mandatory_pmf: Option<i32>,
}
fn wireless_security(s: &Settings) -> Option<Option<WirelessSecurity>> {
    if s.contains_key("802-1x") {
        return None;
    }
    let Some(sec) = s.get("802-11-wireless-security") else {
        return Some(None);
    };
    let key_mgmt = get::<String>(sec.get("key-mgmt"))?;
    let mandatory_pmf = if matches!(key_mgmt.as_str(), "sae" | "owe") {
        let pmf = get::<i32>(sec.get("pmf"))?;
        if pmf != 3 {
            return None;
        }
        Some(pmf)
    } else {
        None
    };
    if matches!(key_mgmt.as_str(), "wpa-psk" | "sae")
        && optional_typed::<u32>(sec, "psk-flags")?.unwrap_or(0) != 0
    {
        return None;
    }
    let proof = WirelessSecurity {
        key_mgmt,
        proto: get(sec.get("proto"))?,
        pairwise: get(sec.get("pairwise"))?,
        group: get(sec.get("group"))?,
        mandatory_pmf,
    };
    if !matches!(proof.key_mgmt.as_str(), "wpa-psk" | "sae" | "owe")
        || proof.proto != ["rsn"]
        || proof.pairwise != ["ccmp"]
        || proof.group != ["ccmp"]
    {
        return None;
    }
    Some(Some(proof))
}
impl NewProfile {
    fn from_requested(s: &Settings, user: &str, device: OwnedObjectPath) -> Outcome<Self> {
        let facts = profile_facts(s).ok_or("The new profile's type or scope is incomplete.")?;
        if !facts.acl.private_to(Some(user)) || facts.autoconnect != Some(false) {
            return Err(
                "The new profile is not an exact private profile with auto-connect disabled.",
            );
        }
        let kind = match facts.kind {
            Type::Wired => NewKind::Wired {
                interface: field::<String>(s, "connection", "interface-name")
                    .ok_or("The wired interface is unknown.")?,
            },
            Type::Wireless => NewKind::Wireless {
                ssid: field::<Vec<u8>>(s, "802-11-wireless", "ssid")
                    .ok_or("The requested network SSID is unknown.")?,
                mode: field::<String>(s, "802-11-wireless", "mode")
                    .ok_or("The requested Wi-Fi mode is unknown.")?,
                security: wireless_security(s)
                    .ok_or("The requested wireless security is incomplete.")?,
            },
            Type::Vpn => return Err("New VPN profile creation is not supported."),
        };
        Ok(Self {
            owner: user.into(),
            facts,
            uuid: field(s, "connection", "uuid"),
            device,
            kind,
        })
    }
    fn matches(&self, s: &Settings) -> bool {
        if profile_facts(s).as_ref() != Some(&self.facts)
            || self
                .uuid
                .as_ref()
                .is_some_and(|id| field::<String>(s, "connection", "uuid").as_ref() != Some(id))
        {
            return false;
        }
        match &self.kind {
            NewKind::Wired { interface } => {
                field::<String>(s, "connection", "interface-name").as_ref() == Some(interface)
                    && field::<String>(s, "ipv4", "method").as_deref() == Some("auto")
                    && field::<String>(s, "ipv6", "method").as_deref() == Some("auto")
            }
            NewKind::Wireless {
                ssid,
                mode,
                security,
            } => {
                field::<Vec<u8>>(s, "802-11-wireless", "ssid").as_ref() == Some(ssid)
                    && field::<String>(s, "802-11-wireless", "mode").as_ref() == Some(mode)
                    && wireless_security(s).as_ref() == Some(security)
                    && (!self.facts.hotspot
                        || (usable_hotspot(s)
                            && field::<String>(s, "ipv6", "method").as_deref() == Some("ignore")))
            }
        }
    }
}
impl ExpectedActivation {
    fn new_profile(
        before: &Snapshot,
        profile: OwnedObjectPath,
        proof: NewProfile,
    ) -> Outcome<Self> {
        if profile.as_str() == "/"
            || before.properties(profile.as_str(), CONNECTION).is_some()
            || before.profiles.contains_key(&profile)
            || before.profile_errors.contains_key(&profile)
        {
            return Err(
                "NetworkManager returned an unexpected profile path after the request. The outcome is unknown; no retry or cleanup was attempted.",
            );
        }
        Ok(Self::New { profile, proof })
    }
    fn matches(&self, s: &Snapshot, graph: &ActiveGraph, active: &OwnedObjectPath) -> bool {
        let (profile, device) = match self {
            Self::Existing { identity, device } => {
                let Ok((p, _)) = original_profile(s, identity) else {
                    return false;
                };
                if may_use(identity, current_username().as_deref()).is_err() {
                    return false;
                }
                (p, device.as_ref())
            }
            Self::New { profile, proof } => {
                let Some(settings) = s.profiles.get(profile) else {
                    return false;
                };
                if current_username().as_deref() != Some(proof.owner.as_str())
                    || !proof.matches(settings)
                {
                    return false;
                }
                let Some(uuid) =
                    field::<String>(settings, "connection", "uuid").filter(|v| !v.is_empty())
                else {
                    return false;
                };
                if s.profiles
                    .values()
                    .filter(|settings| {
                        field::<String>(settings, "connection", "uuid").as_ref() == Some(&uuid)
                    })
                    .count()
                    != 1
                {
                    return false;
                }
                (profile.clone(), Some(&proof.device))
            }
        };
        graph.for_profile(&profile).contains(active)
            && device.is_none_or(|d| {
                device_active(s, graph, d).ok().flatten().as_deref() == Some(active.as_str())
            })
    }
}
enum Wait {
    Up(ExpectedActivation),
    Down,
    Radio(bool),
    ProfileRemoved(Identity),
    Autoconnect { identity: Identity, enabled: bool },
}
type ActivationWatch = Pin<Box<dyn Future<Output = lawn_toolkit::base::dbus::Reply<Activation>>>>;
struct Pending {
    client: Client,
    owner: String,
    object: String,
    wait: Wait,
    deadline: Instant,
    next_poll: Instant,
    watch: Option<ActivationWatch>,
    activation: Option<Activation>,
}
struct Terminal {
    message: &'static str,
    snapshot: Option<Snapshot>,
}
impl Terminal {
    fn unknown(message: &'static str) -> Self {
        Self {
            message,
            snapshot: None,
        }
    }
}
impl Pending {
    fn new(c: &Client, object: impl Into<String>, wait: Wait) -> Self {
        Self {
            client: c.clone(),
            owner: c.owner().into(),
            object: object.into(),
            wait,
            deadline: Instant::now() + Duration::from_secs(120),
            next_poll: Instant::now(),
            watch: None,
            activation: None,
        }
    }
    fn activating(c: &Client, p: OwnedObjectPath, expected: ExpectedActivation) -> Outcome<Self> {
        if p.as_str() == "/" {
            return Err(
                "NetworkManager returned no valid activation after the request. The outcome is unknown.",
            );
        }
        let mut pending = Self::new(c, p.to_string(), Wait::Up(expected));
        let original = c.clone();
        pending.watch = Some(Box::pin(async move { original.activation(&p).await }));
        Ok(pending)
    }
    async fn poll(&mut self, bus: &Connection) -> Option<Terminal> {
        let now = Instant::now();
        if now >= self.deadline {
            return Some(Terminal::unknown(
                "The request did not reach a verified result. No retry or cleanup was attempted.",
            ));
        }
        if let Some(watch) = self.watch.as_mut() {
            let result = futures_lite::future::poll_once(watch.as_mut()).await?;
            self.watch = None;
            match result {
                Ok(result @ (Activation::Up | Activation::Failed | Activation::Removed)) => {
                    self.activation = Some(result)
                }
                Ok(Activation::Indeterminate) | Err(_) => {
                    return Some(Terminal::unknown(
                        "Activation could not be verified. No automatic retry or cleanup was attempted.",
                    ));
                }
            }
        }
        if now < self.next_poll {
            return None;
        }
        self.next_poll = now + Duration::from_secs(2);
        let remaining = self
            .deadline
            .saturating_duration_since(now)
            .min(Duration::from_secs(10));
        // Both the fresh read and owner verification are bounded. They are
        // issued AFTER the mutation method's acknowledgement on the actual
        // retained connection, not an already-running Monitor snapshot.
        let sample = futures_lite::future::or(
            async {
                let before = same_owner(bus, &self.owner).await.ok()?;
                if before.owner() != self.client.owner() {
                    return None;
                }
                let s = self.client.snapshot().await.ok()?;
                same_owner(bus, &self.owner).await.ok()?;
                Some(s)
            },
            async {
                async_io::Timer::after(remaining).await;
                None
            },
        )
        .await;
        let snapshot = sample?;
        if Instant::now() >= self.deadline {
            return Some(Terminal::unknown(
                "The request's outcome is unknown after the observation deadline.",
            ));
        }
        let graph = ActiveGraph::read(&snapshot).ok()?;
        let message = self.observed(&snapshot, &graph)?;
        Some(Terminal {
            message,
            snapshot: Some(snapshot),
        })
    }
    fn observed(&self, s: &Snapshot, graph: &ActiveGraph) -> Option<&'static str> {
        if s.owner != self.owner {
            return None;
        }
        match &self.wait {
            Wait::Up(expected) => {
                let p = path(&self.object).ok()?;
                match self.activation? {
                    Activation::Up if active_state(s, graph, &p) == Some(2) => {
                        if expected.matches(s, graph, &p) {
                            Some(
                                "NetworkManager reports the selected activation and profile active.",
                            )
                        } else {
                            Some(
                                "NetworkManager reported an active connection, but the selected or saved profile could not be verified. No retry or cleanup was attempted.",
                            )
                        }
                    }
                    Activation::Up
                        if !graph.contains(&p)
                            || matches!(active_state(s, graph, &p), Some(3 | 4)) =>
                    {
                        Some(
                            "The activation was reported active but is no longer active. The saved profile was not deleted.",
                        )
                    }
                    Activation::Failed => Some(
                        "NetworkManager reports that activation failed. A newly created profile may remain saved.",
                    ),
                    Activation::Removed => Some(
                        "The selected activation was removed before verification. A newly created profile may remain saved.",
                    ),
                    _ => None,
                }
            }
            Wait::Down => {
                let p = path(&self.object).ok()?;
                (!graph.contains(&p) || active_state(s, graph, &p) == Some(4))
                    .then_some("The selected activation is no longer active.")
            }
            Wait::Radio(on) => (get::<bool>(s.manager("WirelessEnabled")) == Some(*on))
                .then_some("Wi-Fi setting confirmed by NetworkManager."),
            Wait::ProfileRemoved(identity) => {
                let p = path(&identity.profile).ok()?;
                (s.properties(p.as_str(), CONNECTION).is_none()
                    && !s.profiles.contains_key(&p)
                    && s.profile_errors.is_empty()
                    && graph.for_profile(&p).is_empty()
                    && !s.profiles.values().any(|p| {
                        field::<String>(p, "connection", "uuid").as_ref() == Some(&identity.uuid)
                    }))
                .then_some("The selected saved profile is no longer present.")
            }
            Wait::Autoconnect { identity, enabled } => {
                let p = path(&identity.profile).ok()?;
                let profile = s.profiles.get(&p)?;
                let actual = profile_facts(profile)?;
                let mut expected = identity.facts.clone()?;
                expected.autoconnect = actual.autoconnect;
                (field::<String>(profile, "connection", "uuid").as_ref() == Some(&identity.uuid)
                    && actual == expected
                    && actual.autoconnect.unwrap_or(true) == *enabled)
                    .then_some("Automatic connection setting confirmed.")
            }
        }
    }
}
fn original_profile<'a>(s: &'a Snapshot, i: &Identity) -> Outcome<(OwnedObjectPath, &'a Settings)> {
    if s.owner != i.owner {
        return Err("NetworkManager changed. Select the connection again.");
    }
    let p = nonempty_path(&i.profile)?;
    let profile = s
        .profiles
        .get(&p)
        .ok_or("The saved connection cannot be read.")?;
    let facts =
        profile_facts(profile).ok_or("The saved profile's type, scope or settings are unknown.")?;
    if field::<String>(profile, "connection", "uuid").as_ref() != Some(&i.uuid)
        || i.facts.as_ref() != Some(&facts)
        || s.profiles
            .values()
            .filter(|p| field::<String>(p, "connection", "uuid").as_ref() == Some(&i.uuid))
            .count()
            != 1
    {
        return Err("The saved connection's identity, scope or settings changed. Review it again.");
    }
    Ok((p, profile))
}
fn may_use(i: &Identity, user: Option<&str>) -> Outcome<()> {
    let facts = i
        .facts
        .as_ref()
        .ok_or("The saved profile's scope is unknown.")?;
    if !facts.acl.available_to(user)
        || (!facts.acl.shared() && current_username().as_deref() != user)
    {
        return Err("This restricted profile is not known to belong to the current local account.");
    }
    Ok(())
}
fn may_edit(s: &Snapshot, i: &Identity, user: Option<&str>) -> Outcome<()> {
    let facts = i
        .facts
        .as_ref()
        .ok_or("The saved profile's scope is unknown.")?;
    if !facts.acl.private_to(user) || current_username().as_deref() != user || !own_permission(s) {
        return Err(
            "Only profiles restricted to your verified local account can be edited or forgotten here.",
        );
    }
    Ok(())
}
fn original_device(
    s: &Snapshot,
    graph: &ActiveGraph,
    d: &str,
    kind: Type,
    replacement: &Option<Replacement>,
    user: Option<&str>,
    saved_retry: bool,
) -> Outcome<OwnedObjectPath> {
    let p = nonempty_path(d)?;
    let dt = match kind {
        Type::Wired => 1,
        Type::Wireless => 2,
        _ => return Err("No suitable network adapter."),
    };
    let state = s.device_state(&p);
    let available = get::<Vec<OwnedObjectPath>>(s.manager("Devices"))
        .ok_or("NetworkManager adapter inventory is unknown.")?;
    if !available.contains(&p)
        || s.device_type(&p) != dt
        || !(stable_device_state(state) || (saved_retry && state == 120))
        || get::<bool>(s.property(d, DEVICE, "Managed")) != Some(true)
    {
        return Err("The selected adapter is unavailable, connecting or disconnecting.");
    }
    let current = device_active(s, graph, &p)?;
    if current.as_deref() != replacement.as_ref().map(|r| r.active.as_str())
        || (state == 100 && current.is_none())
        || (state != 100 && current.is_some())
    {
        return Err(
            "The adapter's active connection changed. Review the replacement and try again.",
        );
    }
    if let Some(r) = replacement {
        let (old, _) = original_profile(s, &r.identity)?;
        may_use(&r.identity, user)?;
        let active = nonempty_path(&r.active)?;
        if !graph.for_profile(&old).contains(&active)
            || active_state(s, graph, &active) != Some(2)
            || r.identity
                .facts
                .as_ref()
                .is_none_or(|f| f.name != r.name || f.acl.shared() != r.shared)
        {
            return Err("The connection to replace changed or is not stably activated.");
        }
    }
    Ok(p)
}
fn new_wifi_security(ty: Security, password: &str) -> bool {
    match ty {
        Security::Wpa2Psk => wifi::psk_valid(password),
        // SAE passwords cannot use a WPA-PSK 64-digit raw key.
        Security::Sae => matches!(password.len(), 8..=63),
        Security::None | Security::Owe => password.is_empty(),
        _ => false,
    }
}
fn private_save(profile: &mut Settings, user: &str) -> Outcome<()> {
    let c = profile.entry("connection".into()).or_default();
    if user.is_empty() || user.contains([':', '\0']) {
        return Err("The current user cannot be resolved for a private profile.");
    }
    let acl = Variant::try_from(Array::from(vec![format!("user:{user}:")]))
        .map_err(|_| "Could not encode the private connection permissions.")?;
    c.insert("permissions".into(), acl);
    c.insert("autoconnect".into(), false.into());
    if let Some(sec) = profile.get_mut("802-11-wireless-security") {
        // Explicit Connect & save action: the daemon stores the secret.
        // Lawn has no session secret agent, and never stores it itself.
        if sec.contains_key("psk") {
            sec.insert("psk-flags".into(), 0u32.into());
        }
    }
    Ok(())
}
fn advertised_security(s: &Snapshot, device: &str, ap: &str, ty: Security) -> bool {
    let Some(flags) = get::<u32>(s.property(ap, ACCESS_POINT, "Flags")) else {
        return false;
    };
    let Some(wpa) = get::<u32>(s.property(ap, ACCESS_POINT, "WpaFlags")) else {
        return false;
    };
    let Some(rsn) = get::<u32>(s.property(ap, ACCESS_POINT, "RsnFlags")) else {
        return false;
    };
    let Some(caps) = get::<u32>(s.property(device, WIRELESS, "WirelessCapabilities")) else {
        return false;
    };
    match ty {
        Security::None => flags & 1 == 0 && wpa == 0 && rsn == 0,
        Security::Wpa2Psk => flags & 1 != 0 && caps & 0x28 == 0x28 && rsn & 0x188 == 0x188,
        Security::Sae => flags & 1 != 0 && caps & 0x28 == 0x28 && rsn & 0x488 == 0x488,
        // OWE transition's open sibling (0x1000 by itself) is NOT encrypted.
        Security::Owe => caps & 0x28 == 0x28 && rsn & 0x888 == 0x888,
        _ => false,
    }
}
fn own_permission(s: &Snapshot) -> bool {
    s.permissions
        .as_ref()
        .ok()
        .and_then(|p| p.get("org.freedesktop.NetworkManager.settings.modify.own"))
        .is_some_and(|p| matches!(p.as_str(), "yes" | "auth"))
}
fn text(v: &str) -> Variant {
    Str::from(v.to_owned()).into()
}
fn fixed_wifi_settings(profile: &mut Settings, ssid: &[u8], security: Security) -> Outcome<()> {
    if ssid.is_empty() || ssid.len() > 32 || wifi::ssid_hidden(ssid) {
        return Err("A visible network must have a nonempty valid SSID.");
    }
    profile.insert(
        "802-11-wireless".into(),
        VariantMap::from([
            (
                "ssid".into(),
                Variant::try_from(Array::from(ssid.to_vec()))
                    .map_err(|_| "Could not encode the selected SSID.")?,
            ),
            ("mode".into(), text("infrastructure")),
        ]),
    );
    profile
        .entry("connection".into())
        .or_default()
        .insert("type".into(), text("802-11-wireless"));
    if security != Security::None {
        let sec = profile
            .entry("802-11-wireless-security".into())
            .or_default();
        let mgmt = match security {
            Security::Wpa2Psk => "wpa-psk",
            Security::Sae => "sae",
            Security::Owe => "owe",
            _ => return Err("New enrollment for this security mode is not supported."),
        };
        sec.insert("key-mgmt".into(), text(mgmt));
        sec.insert(
            "proto".into(),
            Variant::try_from(Array::from(vec!["rsn".to_owned()]))
                .map_err(|_| "Could not encode wireless security.")?,
        );
        for k in ["pairwise", "group"] {
            sec.insert(
                k.into(),
                Variant::try_from(Array::from(vec!["ccmp".to_owned()]))
                    .map_err(|_| "Could not encode wireless cipher.")?,
            );
        }
        if matches!(security, Security::Sae | Security::Owe) {
            sec.insert("pmf".into(), 3i32.into());
        }
    }
    Ok(())
}
async fn same_owner(bus: &Connection, expected: &str) -> Outcome<Client> {
    let now = Client::new(bus.clone()).await.map_err(error)?;
    if now.owner() != expected {
        return Err("NetworkManager changed. Select the connection again.");
    }
    Ok(now)
}
fn still_open(out: &Sender<Event>) -> Outcome<()> {
    if out.is_closed() {
        Err("The page closed before the request was sent.")
    } else {
        Ok(())
    }
}
async fn adjacent(bus: &Connection, c: &Client, out: &Sender<Event>) -> Outcome<()> {
    if !ordinary_user() {
        return Err("Network changes require an ordinary non-root desktop session.");
    }
    same_owner(bus, c.owner()).await?;
    still_open(out)
}
async fn perform(
    bus: &Connection,
    monitor: &Monitor,
    cmd: Command,
    user: &Option<String>,
    out: &Sender<Event>,
) -> Outcome<(&'static str, Option<Pending>)> {
    if !ordinary_user() {
        return Err("Network changes require an ordinary non-root desktop session.");
    }
    let c = same_owner(bus, cmd.owner()).await?;
    if c.owner() != cmd.owner() || monitor.client().is_none_or(|m| m.owner() != c.owner()) {
        return Err("NetworkManager changed. Select the connection again.");
    }
    let s = c.snapshot().await.map_err(error)?;
    let graph = ActiveGraph::read(&s)?;
    match cmd {
        Command::Scan { .. } => {
            if s.scan_devices(None).is_empty() {
                return Err("No Wi-Fi adapter is ready to scan.");
            }
            adjacent(bus, &c, out).await?;
            monitor.request_scan(None);
            Ok((
                "Scan requested. Results update as NetworkManager reports them.",
                None,
            ))
        }
        Command::Wireless { enabled, .. } => {
            if enabled && get::<bool>(s.manager("WirelessHardwareEnabled")) != Some(true) {
                return Err("Wi-Fi hardware is blocked or unavailable.");
            }
            adjacent(bus, &c, out).await?;
            c.set_wireless_enabled(enabled).await.map_err(error)?;
            Ok((
                "Wi-Fi change requested; waiting for confirmation.",
                Some(Pending::new(&c, "", Wait::Radio(enabled))),
            ))
        }
        Command::Activate {
            identity,
            device,
            replacement,
        } => {
            let (p, settings) = original_profile(&s, &identity)?;
            may_use(&identity, user.as_deref())?;
            if !graph.for_profile(&p).is_empty() {
                return Err("The selected profile already has an active or pending connection.");
            }
            let (kind, hot) = profile_kind(settings).ok_or("Unsupported connection type.")?;
            let d = if kind == Type::Vpn {
                let plugins = Plugins::system();
                let ty = field::<String>(settings, "connection", "type").unwrap_or_default();
                if ty != "wireguard" {
                    let service = field::<String>(settings, "vpn", "service-type")
                        .ok_or("VPN plugin is not specified.")?;
                    if !plugins.installed(&service) || plugins.short_name(&service) == "openconnect"
                    {
                        return Err("The VPN plugin or its sign-in method is not supported.");
                    }
                }
                any()
            } else {
                let d = original_device(
                    &s,
                    &graph,
                    device.as_deref().ok_or("Select an available adapter.")?,
                    kind,
                    &replacement,
                    user.as_deref(),
                    true,
                )?;
                let offered = get::<Vec<OwnedObjectPath>>(s.property(
                    d.as_str(),
                    DEVICE,
                    "AvailableConnections",
                ))
                .ok_or("Adapter connection availability is unknown.")?;
                if !offered.contains(&p) {
                    return Err(
                        "NetworkManager no longer offers this saved profile on the adapter.",
                    );
                }
                if hot {
                    let h = hotspot(&s, &graph);
                    if !h.supported || h.device != d.as_str() || !usable_hotspot(settings) {
                        return Err(
                            "This saved hotspot or adapter cannot be used securely by Lawn.",
                        );
                    }
                }
                d
            };
            adjacent(bus, &c, out).await?;
            let active = c.activate(&p, &d, &any()).await.map_err(error)?;
            let expected = ExpectedActivation::Existing {
                identity,
                device: (d.as_str() != "/").then_some(d),
            };
            Ok((
                "Activation requested; waiting for NetworkManager.",
                Some(Pending::activating(&c, active, expected)?),
            ))
        }
        Command::Join {
            access,
            password,
            replacement,
        } => {
            let d = original_device(
                &s,
                &graph,
                &access.device,
                Type::Wireless,
                &replacement,
                user.as_deref(),
                false,
            )?;
            let a = nonempty_path(&access.path)?;
            if !s.access_points(&d).contains(&a) {
                return Err("The access point is no longer in this scan. Scan again.");
            }
            let actual = s
                .wireless_network(&a, "en")
                .ok_or("The access point is unavailable.")?;
            let ssid = get::<Vec<u8>>(s.property(a.as_str(), ACCESS_POINT, "Ssid"))
                .ok_or("The network name could not be read.")?;
            if actual.device != d
                || ssid != access.ssid
                || actual.security != access.security
                || get::<u32>(s.property(a.as_str(), ACCESS_POINT, "Mode")) != Some(2)
                || !advertised_security(&s, d.as_str(), a.as_str(), actual.security)
                || !new_wifi_security(actual.security, &password)
            {
                return Err(
                    "The network or security settings changed, or the password is invalid.",
                );
            }
            let user = user
                .as_deref()
                .ok_or("A private NetworkManager profile requires a resolved current user.")?;
            if current_username().as_deref() != Some(user) || !own_permission(&s) {
                return Err(
                    "NetworkManager does not permit this local account to save a private profile.",
                );
            }
            let mut form = join_profile(
                &actual.name,
                actual.security,
                Login::Personal(&password),
                Scope::User(user),
            )
            .map_err(|_| "Unsupported network security or invalid password.")?;
            fixed_wifi_settings(&mut form, &ssid, actual.security)?;
            private_save(&mut form, user)?;
            // Exact SSID, AP and security: no DE-specific prompt or fallback.
            let proof = NewProfile::from_requested(&form, user, d.clone())?;
            adjacent(bus, &c, out).await?;
            let (profile, active) = c.add_and_activate(&form, &d, &a).await.map_err(error)?;
            let expected = ExpectedActivation::new_profile(&s, profile, proof)?;
            Ok((
                "Connection and private profile save requested; waiting for NetworkManager.",
                Some(Pending::activating(&c, active, expected)?),
            ))
        }
        Command::Disconnect {
            identity,
            active,
            device,
        } => {
            let a = nonempty_path(&active)?;
            let (p, _) = original_profile(&s, &identity)?;
            may_use(&identity, user.as_deref())?;
            if !graph.for_profile(&p).contains(&a) {
                return Err("The selected activation changed.");
            }
            if let Some(device) = device {
                let d = nonempty_path(&device)?;
                if get::<bool>(s.property(d.as_str(), DEVICE, "Managed")) != Some(true)
                    || device_active(&s, &graph, &d)?.as_deref() != Some(active.as_str())
                {
                    return Err("The selected adapter connection changed.");
                }
            }
            adjacent(bus, &c, out).await?;
            c.deactivate(&a).await.map_err(error)?;
            Ok((
                "Disconnect requested. A saved auto-connect profile may reconnect later.",
                Some(Pending::new(&c, active, Wait::Down)),
            ))
        }
        Command::AutoConnect { identity, enabled } => {
            let (p, _) = original_profile(&s, &identity)?;
            may_edit(&s, &identity, user.as_deref())?;
            // No generic autoconnect on classic plugin VPNs or hotspots.
            if identity
                .facts
                .as_ref()
                .is_none_or(|f| !f.supports_autoconnect())
            {
                return Err("Automatic connection is not provided for this profile type.");
            }
            let state = connections::ConnectionSettings::new(p);
            adjacent(bus, &c, out).await?;
            state
                .update(&c, &s, connections::Edit::AutoConnect(enabled))
                .await
                .map_err(error)?;
            Ok((
                "Save requested; waiting for NetworkManager.",
                Some(Pending::new(
                    &c,
                    "",
                    Wait::Autoconnect { identity, enabled },
                )),
            ))
        }
        Command::Forget { identity } => {
            let (p, _) = original_profile(&s, &identity)?;
            may_edit(&s, &identity, user.as_deref())?;
            if !graph.for_profile(&p).is_empty() {
                return Err("Disconnect this connection before forgetting it.");
            }
            adjacent(bus, &c, out).await?;
            c.remove_connection(&p).await.map_err(error)?;
            Ok((
                "Profile removal requested; waiting for NetworkManager.",
                Some(Pending::new(
                    &c,
                    p.to_string(),
                    Wait::ProfileRemoved(identity),
                )),
            ))
        }
        Command::Wired {
            device,
            replacement,
            ..
        } => {
            let d = original_device(
                &s,
                &graph,
                &device,
                Type::Wired,
                &replacement,
                user.as_deref(),
                false,
            )?;
            let offered =
                get::<Vec<OwnedObjectPath>>(s.property(d.as_str(), DEVICE, "AvailableConnections"))
                    .ok_or("Adapter connection availability is unknown.")?;
            if !offered.is_empty() {
                return Err("A saved connection is available for this adapter. Select it instead.");
            }
            let name = get::<String>(s.property(d.as_str(), DEVICE, "Interface"))
                .ok_or("The adapter interface is unknown.")?;
            let user = user
                .as_deref()
                .ok_or("A private NetworkManager profile requires a resolved current user.")?;
            if current_username().as_deref() != Some(user) || !own_permission(&s) {
                return Err(
                    "NetworkManager does not permit this local account to save a private profile.",
                );
            }
            let mut profile = Settings::from([
                (
                    "connection".into(),
                    VariantMap::from([
                        ("id".into(), text(&format!("Wired connection ({name})"))),
                        ("type".into(), text("802-3-ethernet")),
                        ("interface-name".into(), text(&name)),
                    ]),
                ),
                ("802-3-ethernet".into(), VariantMap::new()),
                (
                    "ipv4".into(),
                    VariantMap::from([("method".into(), text("auto"))]),
                ),
                (
                    "ipv6".into(),
                    VariantMap::from([("method".into(), text("auto"))]),
                ),
            ]);
            private_save(&mut profile, user)?;
            let proof = NewProfile::from_requested(&profile, user, d.clone())?;
            adjacent(bus, &c, out).await?;
            let (saved, active) = c
                .add_and_activate(&profile, &d, &any())
                .await
                .map_err(error)?;
            let expected = ExpectedActivation::new_profile(&s, saved, proof)?;
            Ok((
                "Private DHCP profile and activation requested; waiting for NetworkManager.",
                Some(Pending::activating(&c, active, expected)?),
            ))
        }
        Command::Hotspot {
            device,
            replacement,
            name,
            password,
            ..
        } => {
            let h = hotspot(&s, &graph);
            if !h.supported
                || h.device != device
                || h.replacement.as_ref().map(|x| x.0.as_str())
                    != replacement.as_ref().map(|r| r.active.as_str())
            {
                return Err("Hotspot availability or the connection to replace changed.");
            }
            let d = original_device(
                &s,
                &graph,
                &device,
                Type::Wireless,
                &replacement,
                user.as_deref(),
                false,
            )?;
            if name.trim().is_empty()
                || name.len() > 32
                || name.contains('\0')
                || !wifi::psk_valid(&password)
            {
                return Err("Provide a 1–32 byte network name and a valid WPA2 password.");
            }
            let user = user
                .as_deref()
                .ok_or("A private NetworkManager profile requires a resolved current user.")?;
            if current_username().as_deref() != Some(user) || !own_permission(&s) {
                return Err(
                    "NetworkManager does not permit this local account to save a private profile.",
                );
            }
            let caps = get::<u32>(s.property(d.as_str(), WIRELESS, "WirelessCapabilities"))
                .ok_or("Unknown hotspot capabilities.")?;
            if caps & 0x68 != 0x68 {
                return Err("The adapter does not report WPA2 access-point capability.");
            }
            let mut profile = hotspot_profile(&name, &password, caps);
            private_save(&mut profile, user)?;
            if !usable_hotspot(&profile) {
                return Err("Could not construct a protected WPA2 hotspot.");
            }
            // Create a new private profile; never overwrite an existing
            // hotspot selected by name or globally by the framework.
            let proof = NewProfile::from_requested(&profile, user, d.clone())?;
            adjacent(bus, &c, out).await?;
            let (saved, active) = c
                .add_and_activate(&profile, &d, &any())
                .await
                .map_err(error)?;
            let expected = ExpectedActivation::new_profile(&s, saved, proof)?;
            Ok((
                "Hotspot and private profile save requested; waiting for NetworkManager.",
                Some(Pending::activating(&c, active, expected)?),
            ))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lawn_clients::networkmanager::{MANAGER, SERVICE};
    fn object(v: &str) -> OwnedObjectPath {
        OwnedObjectPath::try_from(v).unwrap()
    }
    fn fixture() -> Snapshot {
        Snapshot {
            owner: ":1.10".into(),
            objects: Default::default(),
            profiles: Default::default(),
            profile_errors: Default::default(),
            permissions: Ok(Default::default()),
        }
    }
    fn props<'a>(s: &'a mut Snapshot, p: &str, interface: &str) -> &'a mut VariantMap {
        s.objects
            .entry(object(p))
            .or_default()
            .entry(interface.into())
            .or_default()
    }
    fn paths_fixture(p: &[&str]) -> Variant {
        Variant::try_from(Array::from(p.iter().map(|p| object(p)).collect::<Vec<_>>())).unwrap()
    }
    fn object_variant(p: &str) -> Variant {
        Variant::from(lawn_toolkit::base::dbus::zvariant::ObjectPath::try_from(p).unwrap())
    }
    #[test]
    fn missing_or_malformed_activity_is_not_absence() {
        let mut s = fixture();
        assert!(ActiveGraph::read(&s).is_err());
        props(&mut s, MANAGER, SERVICE).insert("ActiveConnections".into(), false.into());
        assert!(ActiveGraph::read(&s).is_err());
        props(&mut s, MANAGER, SERVICE)
            .insert("ActiveConnections".into(), paths_fixture(&["/active"]));
        assert!(ActiveGraph::read(&s).is_err());
        props(&mut s, "/active", ACTIVE).insert("Connection".into(), object_variant("/"));
        assert!(ActiveGraph::read(&s).is_err());
        props(&mut s, "/active", ACTIVE).insert("Connection".into(), object_variant("/profile"));
        let graph = ActiveGraph::read(&s).unwrap();
        assert_eq!(
            graph.for_profile(&object("/profile")),
            vec![object("/active")]
        );
        assert!(device_active(&s, &graph, &object("/dev")).is_err());
        props(&mut s, "/dev", DEVICE).insert("ActiveConnection".into(), false.into());
        assert!(device_active(&s, &graph, &object("/dev")).is_err());
        props(&mut s, "/dev", DEVICE).insert("ActiveConnection".into(), object_variant("/"));
        assert_eq!(device_active(&s, &graph, &object("/dev")).unwrap(), None);
        props(&mut s, "/dev", DEVICE).insert("ActiveConnection".into(), object_variant("/active"));
        assert!(device_active(&s, &graph, &object("/dev")).is_err());
        props(&mut s, "/active", ACTIVE).insert("Devices".into(), paths_fixture(&["/dev"]));
        assert_eq!(
            device_active(&s, &graph, &object("/dev")).unwrap(),
            Some("/active".into())
        );
        props(&mut s, MANAGER, SERVICE).insert(
            "ActiveConnections".into(),
            paths_fixture(&["/active", "/active"]),
        );
        assert!(ActiveGraph::read(&s).is_err());
        props(&mut s, MANAGER, SERVICE).insert("ActiveConnections".into(), paths_fixture(&[]));
        let graph = ActiveGraph::read(&s).unwrap();
        assert!(graph.for_profile(&object("/profile")).is_empty());
        assert!(device_active(&s, &graph, &object("/dev")).is_err());
    }
    fn wired_fixture() -> Settings {
        let mut p = Settings::from([(
            "connection".into(),
            VariantMap::from([
                ("id".into(), text("fixture")),
                ("type".into(), text("802-3-ethernet")),
                ("uuid".into(), text("fixture-uuid")),
            ]),
        )]);
        private_save(&mut p, "fixture-user").unwrap();
        p
    }
    #[test]
    fn reviewed_scope_and_profile_settings_are_exact() {
        let mut s = fixture();
        let p = wired_fixture();
        let id = Identity {
            owner: s.owner.clone(),
            profile: "/profile".into(),
            uuid: "fixture-uuid".into(),
            facts: profile_facts(&p),
        };
        assert!(
            id.facts
                .as_ref()
                .unwrap()
                .acl
                .private_to(Some("fixture-user"))
        );
        assert!(
            !id.facts
                .as_ref()
                .unwrap()
                .acl
                .private_to(Some("someone-else"))
        );
        s.profiles.insert(object("/profile"), p.clone());
        assert!(original_profile(&s, &id).is_ok());
        for (key, v) in [
            ("id", text("renamed")),
            ("type", text("wireguard")),
            ("autoconnect", true.into()),
            (
                "permissions",
                Variant::try_from(Array::from(Vec::<String>::new())).unwrap(),
            ),
            ("permissions", true.into()),
        ] {
            let mut changed = p.clone();
            changed.get_mut("connection").unwrap().insert(key.into(), v);
            s.profiles.insert(object("/profile"), changed);
            assert!(original_profile(&s, &id).is_err());
        }
        let mut p = p.clone();
        p.get_mut("connection").unwrap().remove("permissions");
        assert!(profile_facts(&p).unwrap().acl.shared());
        assert!(
            !profile_facts(&p)
                .unwrap()
                .acl
                .private_to(Some("fixture-user"))
        );
        p.get_mut("connection")
            .unwrap()
            .insert("type".into(), text("wireguard"));
        assert!(profile_facts(&p).unwrap().supports_autoconnect());
        p.get_mut("connection")
            .unwrap()
            .insert("type".into(), text("vpn"));
        p.insert(
            "vpn".into(),
            VariantMap::from([(
                "service-type".into(),
                text("org.freedesktop.NetworkManager.openvpn"),
            )]),
        );
        assert!(!profile_facts(&p).unwrap().supports_autoconnect());
    }
    #[test]
    fn selected_activation_requires_the_exact_profile_relationship() {
        let mut s = fixture();
        let mut p = wired_fixture();
        p.get_mut("connection").unwrap().remove("permissions");
        let id = Identity {
            owner: s.owner.clone(),
            profile: "/selected".into(),
            uuid: "fixture-uuid".into(),
            facts: profile_facts(&p),
        };
        s.profiles.insert(object("/selected"), p);
        let expected = ExpectedActivation::Existing {
            identity: id,
            device: None,
        };
        props(&mut s, MANAGER, SERVICE)
            .insert("ActiveConnections".into(), paths_fixture(&["/active"]));
        props(&mut s, "/active", ACTIVE).insert("Connection".into(), object_variant("/other"));
        let graph = ActiveGraph::read(&s).unwrap();
        assert!(!expected.matches(&s, &graph, &object("/active")));
        props(&mut s, "/active", ACTIVE).insert("Connection".into(), object_variant("/selected"));
        let graph = ActiveGraph::read(&s).unwrap();
        assert!(expected.matches(&s, &graph, &object("/active")));
        assert!(!expected.matches(&s, &graph, &object("/different_active")));
    }
    #[test]
    fn returned_profile_shape_must_match_the_exact_private_request() {
        let mut form = join_profile(
            "fixture",
            Security::Wpa2Psk,
            Login::Personal("fixture-password"),
            Scope::User("fixture-user"),
        )
        .unwrap();
        fixed_wifi_settings(&mut form, b"fixture", Security::Wpa2Psk).unwrap();
        private_save(&mut form, "fixture-user").unwrap();
        let proof = NewProfile::from_requested(&form, "fixture-user", object("/dev")).unwrap();
        assert!(proof.matches(&form));
        for (group, key, value) in [
            ("connection", "autoconnect", true.into()),
            (
                "connection",
                "permissions",
                Variant::try_from(Array::from(Vec::<String>::new())).unwrap(),
            ),
            (
                "802-11-wireless",
                "ssid",
                Variant::try_from(Array::from(b"other".to_vec())).unwrap(),
            ),
            ("802-11-wireless-security", "key-mgmt", text("none")),
            ("802-11-wireless-security", "psk-flags", 1u32.into()),
            (
                "802-11-wireless-security",
                "group",
                Variant::try_from(Array::from(vec!["tkip".to_owned()])).unwrap(),
            ),
        ] {
            let mut changed = form.clone();
            changed.get_mut(group).unwrap().insert(key.into(), value);
            assert!(!proof.matches(&changed));
        }
        let mut before = fixture();
        // A new-profile reply may not adopt a previously seen profile path.
        before.profiles.insert(object("/old"), form);
        assert!(ExpectedActivation::new_profile(&before, object("/old"), proof).is_err());
    }
    #[test]
    fn new_network_never_enrolls_enterprise_or_legacy_wep() {
        for t in [
            Security::WpaPsk,
            Security::WpaEap,
            Security::Wpa2Eap,
            Security::SuiteB192,
            Security::DynamicWep,
            Security::StaticWep,
            Security::Leap,
        ] {
            assert!(!new_wifi_security(t, "fixture-password"));
        }
        assert!(new_wifi_security(Security::Wpa2Psk, "fixture-password"));
        assert!(!new_wifi_security(Security::Wpa2Psk, "short"));
        assert!(new_wifi_security(Security::None, ""));
        assert!(!new_wifi_security(Security::Sae, &"a".repeat(64)));
    }
    #[test]
    fn new_profile_has_private_permissions_and_daemon_owned_secret() {
        let mut s = join_profile(
            "fixture",
            Security::Wpa2Psk,
            Login::Personal("fixture-password"),
            Scope::User("test-user"),
        )
        .unwrap();
        private_save(&mut s, "test-user").unwrap();
        assert_eq!(
            field::<Vec<String>>(&s, "connection", "permissions"),
            Some(vec!["user:test-user:".into()])
        );
        assert_eq!(
            field::<u32>(&s, "802-11-wireless-security", "psk-flags"),
            Some(0)
        );
        assert_eq!(field::<bool>(&s, "connection", "autoconnect"), Some(false));
    }
    #[test]
    fn hotspot_requires_protected_mode() {
        assert!(!usable_hotspot(&hotspot_profile("test", "", 0x60)));
        assert!(!usable_hotspot(&hotspot_profile(
            "test",
            "fixture-password",
            0x80
        )));
        assert!(usable_hotspot(&hotspot_profile(
            "test",
            "fixture-password",
            0x60
        )));
        let mut p = hotspot_profile("test", "fixture-password", 0x68);
        p.get_mut("802-11-wireless-security").unwrap().insert(
            "group".into(),
            Variant::try_from(Array::from(vec!["tkip".to_owned()])).unwrap(),
        );
        assert!(!usable_hotspot(&p));
    }
}
