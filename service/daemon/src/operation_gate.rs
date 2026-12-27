//! Admission for work competing with subscription maintenance. The kernel still
//! serializes routing mutations; this gate drains background work before a
//! foreground command takes that lock. Reservations live as long as the work,
//! including an asynchronous outbound-test job, never as long as a UI timer.
use crate::lifecycle::Operation;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Condvar, Mutex,
};
use std::time::Duration;
use wayrill_protocol::{ApiError, CommandKind, Result};

#[derive(Default)]
struct State {
    foreground: usize,
    background: Option<Activity>,
}
struct Activity {
    stop: Arc<AtomicBool>,
    routing: bool,
}
#[derive(Clone, Default)]
pub(crate) struct Gate(Arc<Inner>);
#[derive(Default)]
struct Inner {
    state: Mutex<State>,
    wake: Condvar,
}
pub(crate) struct Foreground(Arc<Inner>);
pub(crate) struct Background {
    inner: Arc<Inner>,
    pub(crate) stop: Arc<AtomicBool>,
}
impl Gate {
    pub(crate) fn foreground(&self, shutdown: &AtomicBool) -> Result<Foreground> {
        let mut state = self.0.state.lock().unwrap();
        state.foreground += 1;
        let reservation = Foreground(self.0.clone());
        if let Some(active) = &state.background {
            active.stop.store(true, Ordering::Release);
        }
        while state.background.as_ref().is_some_and(|a| a.routing)
            && !shutdown.load(Ordering::Acquire)
        {
            state = self
                .0
                .wake
                .wait_timeout(state, Duration::from_millis(100))
                .unwrap()
                .0;
        }
        drop(state);
        if shutdown.load(Ordering::Acquire) {
            return Err(ApiError::new(
                "SERVICE_STOPPING",
                "The service is shutting down.",
            ));
        }
        Ok(reservation)
    }
    pub(crate) fn background(&self) -> Option<Background> {
        let mut state = self.0.state.lock().unwrap();
        if state.foreground != 0 || state.background.is_some() {
            return None;
        }
        let stop = Arc::new(AtomicBool::new(false));
        state.background = Some(Activity {
            stop: stop.clone(),
            routing: true,
        });
        Some(Background {
            inner: self.0.clone(),
            stop,
        })
    }
}
impl Background {
    // Retain cancellation across batches, even if a foreground command starts
    // and finishes entirely while the subscription actor is saving results.
    pub(crate) fn bookkeeping(&self) {
        self.inner
            .state
            .lock()
            .unwrap()
            .background
            .as_mut()
            .unwrap()
            .routing = false;
        self.inner.wake.notify_all();
    }

    pub(crate) fn network<T>(&self, run: impl FnOnce() -> T) -> Option<T> {
        {
            let mut state = self.inner.state.lock().unwrap();
            if state.foreground != 0 || self.stop.load(Ordering::Acquire) {
                return None;
            }
            state.background.as_mut().unwrap().routing = true;
        }
        let result = run();
        self.bookkeeping();
        Some(result)
    }
}
impl Drop for Foreground {
    fn drop(&mut self) {
        self.0.state.lock().unwrap().foreground -= 1;
        self.0.wake.notify_all();
    }
}
impl Drop for Background {
    fn drop(&mut self) {
        self.inner.state.lock().unwrap().background = None;
        self.inner.wake.notify_all();
    }
}

#[derive(Clone, Copy)]
pub(crate) enum Execution {
    Inline,
    Foreground,
    Routing(Operation),
    Probe,
    Diagnostic,
}

/// Keep admission, progress and the lifetime of the reservation together.
/// The original name is still needed by the individual protocol handlers.
#[derive(Clone, Copy)]
pub(crate) struct Command<'a> {
    pub method: &'a str,
    pub kind: CommandKind,
    pub execution: Execution,
}

impl<'a> From<&'a str> for Command<'a> {
    fn from(method: &'a str) -> Self {
        use CommandKind::*;
        let kind = CommandKind::from(method);
        let execution = match kind {
            ApplyAndStart | RefreshOutbounds | RebuildRouting => {
                Execution::Routing(Operation::Apply)
            }
            Start => Execution::Routing(Operation::Start),
            Restart => Execution::Routing(Operation::Restart),
            Stop | StopForUpgrade => Execution::Routing(Operation::Stop),
            StartProbe => Execution::Probe,
            StartDiagnostic => Execution::Diagnostic,
            Validate | Apply | SetProtection | SetStartup | UpdateResources | ChangeSharing
            | RepairSharing | SetAdapter | RemoveAdapter => Execution::Foreground,
            ConfigureResources | SetCaptureScope | ChangeCapture | Other => Execution::Inline,
        };
        Self {
            method,
            kind,
            execution,
        }
    }
}

impl Command<'_> {
    pub fn independent_of_sharing(self) -> bool {
        self.kind == CommandKind::Other && !self.method.starts_with("tun.")
    }

    pub fn requires_foreground(self) -> bool {
        !matches!(self.execution, Execution::Inline)
    }

    pub fn waits_for_recovery(self) -> bool {
        use CommandKind::*;
        matches!(
            self.kind,
            Apply | ApplyAndStart | RefreshOutbounds | RepairSharing | Start | Restart
        )
    }

    pub fn blocked_during_upgrade(self) -> bool {
        use CommandKind::*;
        self.requires_foreground() && !matches!(self.kind, Stop | StopForUpgrade | RebuildRouting)
    }

    pub fn requires_idle_resources(self) -> bool {
        use CommandKind::*;
        matches!(
            self.kind,
            Validate
                | Apply
                | ApplyAndStart
                | RefreshOutbounds
                | RebuildRouting
                | Start
                | Restart
                | SetStartup
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{sync::mpsc, thread};

    #[test]
    fn upgrade_blocks_probes_and_repairs_but_keeps_recovery_controls_available() {
        let repair = Command::from("tun.sharing.repair");
        assert!(repair.waits_for_recovery() && repair.blocked_during_upgrade());
        for method in [
            "outbounds.testPlanStart",
            "timezone.probeStart",
            "companion.timezoneStart",
        ] {
            let probe = Command::from(method);
            assert!(matches!(probe.execution, Execution::Probe));
            assert!(probe.blocked_during_upgrade());
        }
        for method in ["core.stop", "core.stopForUpgrade", "config.rebuildRouting"] {
            let control = Command::from(method);
            assert!(control.requires_foreground());
            assert!(!control.waits_for_recovery() && !control.blocked_during_upgrade());
        }
    }
    #[test]
    fn foreground_drains_background_and_reserves_the_lane_until_completion() {
        let gate = Gate::default();
        let background = gate.background().unwrap();
        let other = gate.clone();
        let (started, wait) = mpsc::channel();
        let (release, released) = mpsc::channel();
        let command = thread::spawn(move || {
            let _reservation = other.foreground(&AtomicBool::new(false)).unwrap();
            started.send(()).unwrap();
            released.recv().unwrap();
        });
        let deadline = std::time::Instant::now() + Duration::from_secs(2);
        while !background.stop.load(Ordering::Acquire) {
            assert!(
                std::time::Instant::now() < deadline,
                "foreground did not request cancellation"
            );
            thread::yield_now();
        }
        assert!(wait.try_recv().is_err());
        drop(background);
        wait.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(gate.background().is_none());
        release.send(()).unwrap();
        command.join().unwrap();
        assert!(gate.background().is_some());
    }
    #[test]
    fn foreground_drains_the_network_but_not_subscription_bookkeeping() {
        let gate = Gate::default();
        let work = gate.background().unwrap();
        work.bookkeeping();
        let (admitted, ready) = mpsc::channel();
        let waiter = work
            .network(|| {
                let gate = gate.clone();
                let waiter = thread::spawn(move || {
                    let _command = gate.foreground(&AtomicBool::new(false)).unwrap();
                    admitted.send(()).unwrap();
                });
                let deadline = std::time::Instant::now() + Duration::from_secs(2);
                while !work.stop.load(Ordering::Acquire) {
                    assert!(std::time::Instant::now() < deadline);
                    thread::yield_now();
                }
                assert!(ready.try_recv().is_err());
                waiter
            })
            .unwrap();
        ready.recv_timeout(Duration::from_secs(2)).unwrap();
        waiter.join().unwrap();
        assert!(work.network(|| ()).is_none(), "cancelled scan resumed");
        drop(work);
        assert!(gate.background().is_some());
    }
    #[test]
    fn nested_foreground_reservations_and_shutdown_release_the_lane() {
        let gate = Gate::default();
        let first = gate.foreground(&AtomicBool::new(false)).unwrap();
        let second = gate.foreground(&AtomicBool::new(false)).unwrap();
        drop(first);
        assert!(gate.background().is_none());
        drop(second);
        assert!(gate.foreground(&AtomicBool::new(true)).is_err());
        assert!(gate.background().is_some());
    }
}
