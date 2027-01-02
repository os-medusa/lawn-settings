//! Settings presentation for the Framework's existing logind backlight client.
//! No connector inference, hardware writes, extra service or mode transaction.
use super::{Action, Control, Row, Snapshot, worker::RequestGate};
use lawn_clients::brightness::{
    BacklightClient, BacklightObservation, LegacyPresence, MAX_PERCENT, MIN_PERCENT,
    REFRESH_INTERVAL, legacy_presence,
};
use lawn_toolkit::base::{dbus::Connection, event_loop::EventLoop, timer::Timer};
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

type Observed = Result<(BacklightObservation, LegacyPresence), String>;

pub(super) struct Brightness {
    system: RefCell<Option<Connection>>,
    session: RefCell<Option<Connection>>,
    cached: RefCell<Option<Observed>>,
    dirty: Rc<Cell<bool>>,
    // Only the existing Display page worker owns this observation wake.
    // Actual read-only observation catches hardware-key changes even if
    // the kernel backlight driver does not supply a usable change signal.
    timer: Rc<Timer>,
}

impl Brightness {
    pub(super) fn new(ev: &Rc<EventLoop>) -> Self {
        let dirty = Rc::new(Cell::new(true));
        let timer = Timer::new(ev);
        let mark_dirty = dirty.clone();
        timer.on_timeout(move |_| mark_dirty.set(true));
        // Rearm only after an observation finishes. A slow/unavailable
        // provider must not produce a catch-up polling loop, and an active
        // display confirmation need not keep the backlight observer awake.
        timer.set_single_shot(true);
        timer.set_interval(REFRESH_INTERVAL);
        Self {
            system: RefCell::new(Connection::system().ok()),
            // Toolkit's Connection::session() shares the existing page
            // worker's connection; no new session transport/daemon.
            session: RefCell::new(Connection::session().ok()),
            cached: RefCell::new(None),
            dirty,
            timer,
        }
    }

    // Clones of the same page-owned transports. Do not start a second bus
    // owner or borrow a compositor identity from the global backlight.
    pub(super) fn buses(&self) -> Result<(Connection, Connection), String> {
        Ok((
            self.system
                .borrow()
                .clone()
                .ok_or("System service unavailable.")?,
            self.session
                .borrow()
                .clone()
                .ok_or("Session service unavailable.")?,
        ))
    }

    fn observe(&self, force: bool) -> Observed {
        if !force
            && !self.dirty.get()
            && let Some(current) = self.cached.borrow().as_ref()
        {
            return current.clone();
        }
        self.dirty.set(false);
        if force && self.system.borrow().is_none() {
            self.system.replace(Connection::system().ok());
        }
        if force && self.session.borrow().is_none() {
            self.session.replace(Connection::session().ok());
        }
        let bus = self.system.borrow().clone();
        let result = match bus {
            Some(bus) => async_io::block_on(BacklightClient::new(bus.native()).observe())
                .map_err(|error| error.to_string())
                .map(|actual| (actual, self.legacy_presence())),
            None => Err("System service unavailable.".into()),
        };
        self.cached.replace(Some(result.clone()));
        // Manual Refresh still works if the observation timer fails.
        let _ = self.timer.start();
        result
    }

    fn legacy_presence(&self) -> LegacyPresence {
        self.session
            .borrow()
            .as_ref()
            .map_or(LegacyPresence::Unknown, |bus| {
                async_io::block_on(legacy_presence(bus.native()))
            })
    }

    pub(super) fn refresh(&self) {
        let _ = self.observe(true);
    }

    pub(super) fn append(&self, mut snapshot: Snapshot, can_adjust: bool) -> Snapshot {
        // The shared client proves a single current adjustable hardware
        // backlight, never a selected output or external monitor mapping.
        // A failed/disconnected/ambiguous observation renders no slider.
        let row = match self.observe(false) {
            Ok((expected, LegacyPresence::Inactive)) if can_adjust => Row::new(
                "Display backlight",
                format!(
                    "Current {}% · Not linked to the selected monitor",
                    expected.percent()
                ),
            )
            .control(Control::range(Action::Brightness {
                expected,
                target: None,
            })),
            Ok((actual, LegacyPresence::Inactive)) => Row::new(
                "Display backlight",
                format!(
                    "{}% reported · Waiting for display preview state",
                    actual.percent()
                ),
            ),
            Ok((actual, LegacyPresence::Active)) => Row::new(
                "Display backlight",
                format!(
                    "{}% reported · Another brightness service is active",
                    actual.percent()
                ),
            ),
            Ok((actual, LegacyPresence::Unknown)) => Row::new(
                "Display backlight",
                format!(
                    "{}% reported · Cannot verify brightness service ownership",
                    actual.percent()
                ),
            ),
            Err(reason) => Row::new("Display backlight", format!("Unavailable · {reason}")),
        };
        // This global row is adjacent to the display summary, not grouped
        // with any selected monitor's mode, scaling or mirroring controls.
        snapshot.rows.insert(snapshot.rows.len().min(1), row);
        snapshot
    }

    pub(super) fn set(
        &self,
        expected: &BacklightObservation,
        percent: u8,
        gate: &RequestGate<'_>,
    ) -> Result<String, String> {
        if !(MIN_PERCENT..=MAX_PERCENT).contains(&percent) || percent == expected.percent() {
            return Err("Select a different supported brightness value.".into());
        }
        let bus = self
            .system
            .borrow()
            .clone()
            .ok_or("System service unavailable.")?;
        let session = self
            .session
            .borrow()
            .clone()
            .ok_or("Cannot verify brightness service ownership.")?;
        // The shared client revalidates the exact current session/device/raw
        // observation, checks the existing session-bus writer conflict,
        // and invokes the ordinary-user page gate immediately before the
        // existing logind operation. No guessed target or retry.
        let result = async_io::block_on(BacklightClient::new(bus.native()).set_percent(
            expected,
            session.native(),
            percent,
            || gate.require_open().is_ok(),
        ));
        match result {
            Ok(actual) => {
                let reported = actual.percent();
                self.cached
                    .replace(Some(Ok((actual, self.legacy_presence()))));
                self.dirty.set(false);
                let _ = self.timer.start();
                Ok(format!("Display backlight reports {reported}%."))
            }
            Err(error) => {
                // Failure or unverified outcome is not a successful write.
                // The next snapshot reads the provider again, not the draft.
                self.cached.replace(None);
                self.dirty.set(true);
                Err(format!("Brightness not confirmed: {error}"))
            }
        }
    }
}
