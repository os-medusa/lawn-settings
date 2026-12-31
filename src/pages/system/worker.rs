//! One active page owner loop. Client Rc objects never cross threads.
use super::{Action, Snapshot, display, general, hardware, keyboard, pointer, safe_text};
use crate::navigation::Page;
use async_channel::{Receiver, Sender};
use futures_lite::StreamExt;
use lawn_toolkit::base::{
    dbus::{Connection, NameWatch, Proxy, SignalStream, Slot},
    dbus_types::VariantMap,
    event_loop::{EventLoop, LoopHandle},
};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

pub(super) trait Source {
    fn snapshot(&self) -> Snapshot;
    fn request(&self, action: Action, gate: &RequestGate<'_>) -> Result<String, String>;
}

/// Checked after blocking preflight, at the actual mutation submission.
/// Closing the page never schedules another operation; an already submitted
/// service request may finish after the view closes.
pub(super) struct RequestGate<'a> {
    stopped: &'a AtomicBool,
}
impl RequestGate<'_> {
    pub(super) fn require_open(&self) -> Result<(), String> {
        if self.stopped.load(Ordering::Acquire) {
            return Err("Settings page closed; request not submitted.".into());
        }
        // The desktop process is not a privileged settings helper.
        let ordinary = unsafe {
            libc::getuid() != 0
                && libc::getuid() == libc::geteuid()
                && libc::getgid() == libc::getegid()
        };
        if !ordinary {
            return Err("Run Settings as the ordinary desktop user.".into());
        }
        Ok(())
    }
}

pub(super) struct Observation {
    pub(super) revision: u64,
    pub(super) completed_request: Option<u64>,
    pub(super) snapshot: Snapshot,
}
struct Request {
    revision: u64,
    id: u64,
    action: Action,
}
pub(super) struct Worker {
    pub(super) updates: Receiver<Observation>,
    commands: Sender<Request>,
    handle: Arc<Mutex<Option<LoopHandle>>>,
    stopped: Arc<AtomicBool>,
}
impl Worker {
    #[cfg(all(test, feature = "visual-capture"))]
    pub(super) fn fixture() -> Self {
        let (_, updates) = async_channel::bounded(1);
        let (commands, _) = async_channel::bounded(1);
        Self {
            updates,
            commands,
            handle: Arc::new(Mutex::new(None)),
            stopped: Arc::new(AtomicBool::new(true)),
        }
    }
    pub(super) fn start(page: Page) -> Self {
        let (out, updates) = async_channel::bounded(1);
        let (commands, inbox) = async_channel::bounded::<Request>(1);
        let handle = Arc::new(Mutex::new(None::<LoopHandle>));
        let stopped = Arc::new(AtomicBool::new(false));
        let (thread_handle, thread_stopped) = (handle.clone(), stopped.clone());
        let error_out = out.clone();
        if let Err(_) = std::thread::Builder::new()
            .name("lawn-settings-page".into())
            .spawn(move || {
                let ev = match EventLoop::new() {
                    Ok(ev) => ev,
                    Err(_) => {
                        let _ = out.force_send(Observation {
                            revision: 1,
                            completed_request: None,
                            snapshot: Snapshot::note("Settings event loop unavailable."),
                        });
                        return;
                    }
                };
                if let Ok(mut guard) = thread_handle.lock() {
                    *guard = Some(ev.handle());
                }
                if thread_stopped.load(Ordering::Acquire) {
                    return;
                }
                let source = hardware::create(page, &ev)
                    .or_else(|| general::create(page, &ev))
                    .or_else(|| pointer::create(page, &ev))
                    .or_else(|| keyboard::create(page, &ev))
                    .or_else(|| display::create(page, &ev));
                let Some(source) = source else {
                    let _ = out.force_send(Observation {
                        revision: 1,
                        completed_request: None,
                        snapshot: Snapshot::note("No supported system service for this page."),
                    });
                    return;
                };
                if thread_stopped.load(Ordering::Acquire) {
                    return;
                }
                let revision = Cell::new(0u64);
                let last = RefCell::new(None::<Snapshot>);
                let message = RefCell::new(String::new());
                let completed_request = Cell::new(None::<u64>);
                let local_stop = thread_stopped.clone();
                let publish = out.clone();
                let hook = ev.add_prepare_hook(move |ev| {
                    if local_stop.load(Ordering::Acquire) || publish.is_closed() {
                        ev.quit(0);
                        return;
                    }
                    // Every action is checked against both the actually offered
                    // current snapshot revision and a fresh current client model.
                    if let Ok(req) = inbox.try_recv() {
                        if local_stop.load(Ordering::Acquire) {
                            ev.quit(0);
                            return;
                        }
                        let fresh = source.snapshot();
                        let still_current = req.revision == revision.get()
                            && last.borrow().as_ref() == Some(&fresh)
                            && fresh.offered(&req.action);
                        let result = if still_current {
                            let gate = RequestGate {
                                stopped: &local_stop,
                            };
                            gate.require_open()
                                .and_then(|_| source.request(req.action, &gate))
                        } else {
                            Err(
                                "System state changed. Review the current controls and try again."
                                    .into(),
                            )
                        };
                        message.replace(safe_text(result.unwrap_or_else(|e| e), 480));
                        completed_request.set(Some(req.id));
                        // Consume at most one request per published revision.
                        revision.set(revision.get().wrapping_add(1));
                        last.replace(None);
                    }
                    if local_stop.load(Ordering::Acquire) {
                        ev.quit(0);
                        return;
                    }
                    let observed = source.snapshot();
                    let changed = last.borrow().as_ref() != Some(&observed);
                    if changed {
                        // Preserve the last action result across later actual
                        // model changes so bounded latest-value delivery cannot
                        // erase an error before the UI has seen it.
                        last.replace(Some(observed.clone()));
                        revision.set(revision.get().wrapping_add(1));
                        let mut displayed = observed;
                        let action_message = message.borrow().clone();
                        if !action_message.is_empty() {
                            if !displayed.note.is_empty() {
                                displayed.note.push('\n');
                            }
                            displayed.note.push_str("Last request: ");
                            displayed.note.push_str(&action_message);
                        }
                        let _ = publish.force_send(Observation {
                            revision: revision.get(),
                            completed_request: completed_request.get(),
                            snapshot: displayed,
                        });
                    }
                });
                if !thread_stopped.load(Ordering::Acquire) {
                    if ev.run().is_err() {
                        let _ = out.force_send(Observation {
                            revision: 0,
                            completed_request: None,
                            snapshot: Snapshot::note("Settings service loop stopped."),
                        });
                    }
                }
                ev.remove_prepare_hook(hook);
                if let Ok(mut guard) = thread_handle.lock() {
                    *guard = None;
                }
            })
        {
            let _ = error_out.force_send(Observation {
                revision: 1,
                completed_request: None,
                snapshot: Snapshot::note("Cannot start settings worker."),
            });
        }
        Self {
            updates,
            commands,
            handle,
            stopped,
        }
    }
    pub(super) fn request(&self, revision: u64, id: u64, action: Action) -> Result<(), String> {
        if self.stopped.load(Ordering::Acquire) {
            return Err("Settings page closed.".into());
        }
        let handle = self
            .handle
            .lock()
            .map_err(|_| "Settings worker unavailable.")?
            .clone()
            .ok_or("Settings service is still loading or unavailable.")?;
        self.commands
            .try_send(Request {
                revision,
                id,
                action,
            })
            .map_err(|_| "Settings worker busy; no new request queued.")?;
        if !handle.post(|_| {}) {
            return Err("Settings worker stopped; operation unverified.".into());
        }
        Ok(())
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        self.stopped.store(true, Ordering::Release);
        self.commands.close();
        if let Ok(guard) = self.handle.lock() {
            if let Some(handle) = guard.as_ref() {
                let _ = handle.post(|ev| ev.quit(0));
            }
        }
    }
}

/// Observes a real service owner with the shared Toolkit D-Bus backend;
/// exact owner is refreshed immediately before a write. No fallback to
/// an unrelated service or cached owner after a service replacement.
pub(super) struct Owner {
    bus: Option<Connection>,
    service: &'static str,
    value: Arc<Mutex<String>>,
    _watch: Option<NameWatch>,
}
impl Owner {
    pub(super) fn new(ev: &Rc<EventLoop>, bus: Option<Connection>, service: &'static str) -> Self {
        let value = Arc::new(Mutex::new(String::new()));
        let watch = bus.as_ref().and_then(|b| {
            let owner = value.clone();
            let wake = ev.handle();
            async_io::block_on(b.watch_name(service, move |name| {
                if let Ok(mut v) = owner.lock() {
                    *v = name.to_owned();
                }
                let _ = wake.post(|_| {});
            }))
            .ok()
        });
        Self {
            bus,
            service,
            value,
            _watch: watch,
        }
    }
    pub(super) fn current(&self) -> Option<String> {
        self.value
            .lock()
            .ok()
            .filter(|v| v.starts_with(':'))
            .map(|v| v.clone())
    }
    pub(super) fn exact(&self, expected: &str) -> Result<&Connection, String> {
        let bus = self.bus.as_ref().ok_or("System D-Bus unavailable.")?;
        if self.current().as_deref() != Some(expected) {
            return Err("Service owner changed.".into());
        }
        let proxy = bus.proxy(
            "org.freedesktop.DBus",
            "/org/freedesktop/DBus",
            "org.freedesktop.DBus",
        );
        let owner: String = proxy
            .call_blocking("GetNameOwner", &(self.service,))
            .map_err(|_| "Service owner unavailable.")?;
        if owner != expected {
            return Err("Service owner changed.".into());
        }
        Ok(bus)
    }
}

/// An observed, typed preference service on the session bus. Install the
/// exact-owner signal match before reading; invalidate cached state on owner
/// replacement, and re-check the unique owner before requests.
type RemoteRead<T> = dyn Fn(&Connection, &str) -> Result<T, String>;
type RemoteSignals = dyn Fn(&Connection, &str) -> Result<SignalStream<'static>, String>;
pub(super) struct Remote<T> {
    owner: Owner,
    service: &'static str,
    path: &'static str,
    ev: Rc<EventLoop>,
    read: Box<RemoteRead<T>>,
    signals: Box<RemoteSignals>,
    dirty: Arc<AtomicBool>,
    state: RefCell<Option<RemoteState<T>>>,
}
struct RemoteState<T> {
    owner: String,
    observed: Result<T, String>,
    watch: Option<RemoteWatch>,
}
struct RemoteWatch {
    _slot: Slot,
    alive: Arc<AtomicBool>,
}
impl<T: Clone + 'static> Remote<T> {
    pub(super) fn new(
        ev: &Rc<EventLoop>,
        service: &'static str,
        path: &'static str,
        decode: impl Fn(&VariantMap) -> Result<T, String> + 'static,
    ) -> Self {
        Self::with_transport(
            ev,
            service,
            path,
            move |bus, owner| {
                let props =
                    async_io::block_on(Self::make_proxy(bus, owner, path, service).get_all())
                        .map_err(|_| "Cannot read compositor preferences.")?;
                decode(&props)
            },
            move |bus, owner| {
                async_io::block_on(Self::make_proxy(bus, owner, path, service).signals(None))
                    .map_err(|_| "Cannot watch compositor preferences.".into())
            },
        )
    }
    pub(super) fn with_transport(
        ev: &Rc<EventLoop>,
        service: &'static str,
        path: &'static str,
        read: impl Fn(&Connection, &str) -> Result<T, String> + 'static,
        signals: impl Fn(&Connection, &str) -> Result<SignalStream<'static>, String> + 'static,
    ) -> Self {
        Self {
            owner: Owner::new(ev, Connection::session().ok(), service),
            service,
            path,
            ev: ev.clone(),
            read: Box::new(read),
            signals: Box::new(signals),
            dirty: Arc::new(AtomicBool::new(true)),
            state: RefCell::new(None),
        }
    }
    fn make_proxy(bus: &Connection, owner: &str, path: &str, service: &str) -> Proxy {
        let mut p = bus.proxy(owner, path, service);
        p.set_timeout(Duration::from_secs(3));
        p
    }
    pub(super) fn exact_bus(&self, owner: &str) -> Result<&Connection, String> {
        self.owner.exact(owner)
    }
    pub(super) fn proxy(&self, owner: &str) -> Result<Proxy, String> {
        Ok(Self::make_proxy(
            self.exact_bus(owner)?,
            owner,
            self.path,
            self.service,
        ))
    }
    fn read(&self, owner: &str) -> Result<T, String> {
        let value = (self.read)(self.exact_bus(owner)?, owner)?;
        self.exact_bus(owner)?;
        Ok(value)
    }
    pub(super) fn fresh(&self, owner: &str) -> Result<T, String> {
        let result = self.read(owner);
        if let Some(state) = self
            .state
            .borrow_mut()
            .as_mut()
            .filter(|s| s.owner == owner)
        {
            state.observed = result.clone();
        }
        result
    }
    fn subscribe(&self, owner: &str) -> Result<RemoteWatch, String> {
        let bus = self.owner.exact(owner)?;
        let mut stream = (self.signals)(bus, owner)?;
        let dirty = self.dirty.clone();
        let wake = self.ev.handle();
        let alive = Arc::new(AtomicBool::new(true));
        let running = alive.clone();
        let slot = bus.spawn(async move {
            while let Some(msg) = stream.next().await {
                if msg
                    .header()
                    .member()
                    .is_some_and(|m| m.as_str().ends_with("Changed"))
                {
                    dirty.store(true, Ordering::Release);
                    let _ = wake.post(|_| {});
                }
            }
            running.store(false, Ordering::Release);
            dirty.store(true, Ordering::Release);
            let _ = wake.post(|_| {});
        });
        Ok(RemoteWatch { _slot: slot, alive })
    }
    pub(super) fn observe(&self, force: bool) -> Result<(String, T), String> {
        let Some(owner) = self.owner.current() else {
            self.state.replace(None);
            return Err("Native Lawn compositor service unavailable.".into());
        };
        let replaced = self
            .state
            .borrow()
            .as_ref()
            .is_none_or(|s| s.owner != owner);
        if replaced {
            self.state.replace(None);
            self.dirty.store(true, Ordering::Release);
        }
        if force {
            self.dirty.store(true, Ordering::Release);
        }
        if self.dirty.swap(false, Ordering::AcqRel) {
            let need_watch = self.state.borrow().as_ref().is_none_or(|s| {
                s.watch
                    .as_ref()
                    .is_none_or(|w| !w.alive.load(Ordering::Acquire))
            });
            if need_watch {
                let (observed, watch) = match self.subscribe(&owner) {
                    Ok(watch) => (self.read(&owner), Some(watch)),
                    Err(e) => (Err(e), None),
                };
                self.state.replace(Some(RemoteState {
                    owner: owner.clone(),
                    observed,
                    watch,
                }));
            } else {
                let _ = self.fresh(&owner);
            }
        }
        self.state
            .borrow()
            .as_ref()
            .filter(|s| s.owner == owner)
            .ok_or("Compositor preferences unavailable.".to_owned())?
            .observed
            .clone()
            .map(|v| (owner, v))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn closed_page_gate_rejects_even_before_credentials() {
        let stopped = AtomicBool::new(true);
        assert!(RequestGate { stopped: &stopped }.require_open().is_err());
    }
}
