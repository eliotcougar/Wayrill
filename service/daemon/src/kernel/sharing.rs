//! Only the reply stream leaves the controller. The keeper retains its adapter
//! and journal while Windows responds. Stop and runtime faults can still record
//! intent and arm protection before the exchange completes.
use super::*;
use crate::tun::SharingExchange;
use std::sync::{mpsc, Condvar, Mutex, MutexGuard, OnceLock};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Operation {
    Poll,
    Inspect,
    Health,
    Repair,
}

#[derive(Default)]
struct Completion {
    wake: Condvar,
    result: OnceLock<Result<Value>>,
}

pub(super) struct Handoff {
    operation: Operation,
    completion: Arc<Completion>,
    pub(super) stop: Option<(Stop, mpsc::Sender<Result<Value>>)>,
    pub(super) fault: Option<(Fault, ApiError)>,
}
impl Handoff {
    fn read_only(&self) -> bool {
        self.operation != Operation::Repair && self.stop.is_none() && self.fault.is_none()
    }
}
pub(super) struct Stop {
    intent: Result<()>,
    sharing: SharingExit,
}

fn receive(reply: mpsc::Receiver<Result<Value>>) -> Result<Value> {
    reply.recv().map_err(|_| {
        ApiError::new(
            "SERVICE_FAULT",
            "The sharing operation ended without a response.",
        )
    })?
}

impl Kernel {
    pub(crate) fn dispatch(
        kernel: &Mutex<Self>,
        mut state: MutexGuard<'_, Self>,
        command: Command<'_>,
        input: Value,
        reservation: Option<Foreground>,
        admission: Option<&crate::operation_receipts::Admission>,
    ) -> Result<Value> {
        let operation = match command.method {
            "tun.sharing.get" => Some(Operation::Inspect),
            "tun.sharing.health" => Some(Operation::Health),
            "tun.sharing.repair" => Some(Operation::Repair),
            _ => None,
        };
        if matches!(operation, Some(Operation::Inspect | Operation::Health)) {
            let _: Empty = params(input.clone())?;
        }
        while let Some(pending) = &state.sharing {
            if !pending.read_only() {
                break;
            }
            // Serialize competing keeper requests as before, without blocking
            // independent commands, Stop, or the controller's monitor.
            if command.kind == CommandKind::Stop || command.independent_of_sharing() {
                break;
            }
            let same = operation == Some(pending.operation);
            let completion = pending.completion.clone();
            state = completion
                .wake
                .wait_while(state, |_| completion.result.get().is_none())
                .map_err(|_| ApiError::new("SERVICE_FAULT", "Sharing handoff failed."))?;
            let result = completion.result.get().expect("completed handoff");
            if same
                || result
                    .as_ref()
                    .is_err_and(|error| error.code == "ICS_SUPERSEDED")
            {
                return result.clone();
            }
            if crate::STOPPING.load(std::sync::atomic::Ordering::SeqCst) {
                return Err(ApiError::new(
                    "SERVICE_STOPPING",
                    "The service is shutting down.",
                ));
            }
        }
        // Stop can supersede a queued routing ticket while the lock is released.
        if let Some(admission) = admission {
            admission.begin()?;
        }
        if let Some(operation) = operation {
            state.admit_command(command)?;
            let exchange = match operation {
                Operation::Poll => unreachable!("only the monitor polls the keeper"),
                Operation::Inspect => state.tun.begin_inspection()?,
                Operation::Health => SharingExchange::Keeper(state.tun.begin_health(None)?),
                Operation::Repair => {
                    if state.core.is_none() || state.core_state != CoreState::Running {
                        return Err(ApiError::new(
                            "ICS_INACTIVE",
                            "Repair requires a running ICS TUN.",
                        ));
                    }
                    SharingExchange::Keeper(state.tun.begin_health(Some(params(input)?))?)
                }
            };
            return Self::exchange(kernel, state, operation, exchange);
        }
        if command.kind == CommandKind::Stop && state.sharing.is_some() {
            state.admit_command(command)?;
            let stop = state.request_stop(params(input)?)?;
            let (send, reply) = mpsc::channel();
            state.sharing.as_mut().unwrap().stop = Some((stop, send));
            state.begin_progress(crate::lifecycle::Operation::Stop);
            drop(state);
            return receive(reply);
        }
        state.handle_command(command, input, reservation)
    }

    // An ordinary keeper poll must not randomly reject a subscription commit.
    // Check cancellation while waiting so foreground commands can drain it.
    pub(crate) fn for_subscription(
        kernel: &Mutex<Self>,
        check: impl Fn() -> Result<()>,
    ) -> Result<MutexGuard<'_, Self>> {
        let mut state = crate::lock_state(kernel)?;
        while let Some(pending) = &state.sharing {
            check()?;
            if !pending.read_only() {
                return Err(ApiError::new(
                    "ICS_BUSY",
                    "An Internet sharing operation is still in progress.",
                ));
            }
            let completion = pending.completion.clone();
            state = completion
                .wake
                .wait_timeout(state, Duration::from_millis(100))
                .map_err(|_| ApiError::new("SERVICE_FAULT", "Sharing handoff failed."))?
                .0;
        }
        check()?;
        Ok(state)
    }

    pub(crate) fn needs_sharing_poll(&self) -> bool {
        self.tun.has_keeper()
            && self.sharing.is_none()
            && self.retiring_for.is_none()
            && self.monitors_runtime()
    }

    pub(crate) fn poll_sharing(kernel: &Mutex<Self>) -> Result<()> {
        let mut state = crate::lock_state(kernel)?;
        if crate::STOPPING.load(std::sync::atomic::Ordering::SeqCst) || !state.needs_sharing_poll()
        {
            return Ok(());
        }
        match state.tun.begin_sharing_poll() {
            Ok(exchange) => {
                // The handoff handles a failed poll as a runtime fault.
                let _ = Self::exchange(kernel, state, Operation::Poll, exchange);
            }
            Err(error) => state.fail_runtime(Fault::Tun, error),
        }
        Ok(())
    }

    fn exchange(
        kernel: &Mutex<Self>,
        mut state: MutexGuard<'_, Self>,
        operation: Operation,
        exchange: SharingExchange,
    ) -> Result<Value> {
        state.sharing = Some(Handoff {
            operation,
            completion: Arc::default(),
            stop: None,
            fault: None,
        });
        let events = state.events.clone();
        drop(state);
        crate::activity::with_events(events, || {
            let (mut state, result) = match exchange {
                SharingExchange::Keeper(exchange) => {
                    let observation = exchange.wait();
                    let mut state = crate::lock_state(kernel)?;
                    let result = state.tun.finish_sharing(observation);
                    (state, result)
                }
                SharingExchange::Windows(root) => {
                    let snapshot = crate::tun::sharing::read_snapshot(&root);
                    let state = crate::lock_state(kernel)?;
                    let result = snapshot.and_then(|s| state.tun.finish_inspection(&s));
                    (state, result)
                }
            };
            state.finish_sharing(result)
        })
    }

    fn finish_sharing(&mut self, result: Result<Value>) -> Result<Value> {
        let pending = self.sharing.take().expect("exclusive sharing handoff");
        if pending.operation == Operation::Repair {
            self.changed("tun.sharing.changed");
        }
        let result = if let Some((stop, reply)) = pending.stop {
            let stopped = self.finish_stop(stop);
            self.end_progress();
            let _ = reply.send(stopped.map(|()| self.snapshot()));
            Err(ApiError::new(
                "ICS_SUPERSEDED",
                "Stop superseded the sharing operation.",
            ))
        } else if let Some((fault, error)) = pending.fault {
            self.fail_runtime(fault, error.clone());
            Err(error)
        } else {
            if pending.operation == Operation::Poll {
                if let Err(error) = &result {
                    self.fail_runtime(Fault::Tun, error.clone());
                }
            }
            result
        };
        let _ = pending.completion.result.set(result.clone());
        pending.completion.wake.notify_all();
        result
    }

    pub(crate) fn drain_sharing(kernel: &Mutex<Self>) -> MutexGuard<'_, Self> {
        let mut state = kernel
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while let Some(pending) = &state.sharing {
            if kernel.is_poisoned() {
                break;
            }
            let completion = pending.completion.clone();
            state = completion
                .wake
                .wait(state)
                .unwrap_or_else(std::sync::PoisonError::into_inner);
        }
        state
    }

    pub(super) fn request_stop(&mut self, p: StopInput) -> Result<Stop> {
        self.events.receipts.stop_pending_routing();
        self.subscriptions.stop_replacements();
        if crate::upgrade::pending(&self.profile_path) {
            storage::remove(&crate::upgrade::path(&self.profile_path))?;
            self.upgrade_retry_at = None;
        }
        let intent = self.recovery.stop();
        self.retiring_for = None;
        self.network.cancel();
        let sharing = if p.disable_sharing
            || self
                .profile
                .as_ref()
                .and_then(|p| p.capture.as_ref())
                .is_some_and(|p| p.sharing_disabled)
        {
            SharingExit::Disable
        } else {
            SharingExit::Native
        };
        Ok(Stop { intent, sharing })
    }

    pub(super) fn finish_stop(&mut self, Stop { intent, sharing }: Stop) -> Result<()> {
        let retirement = self
            .tun
            .request_sharing_handback(sharing)
            .and_then(|()| self.stop_core_with_sharing(sharing));
        let mut cleanup = Cleanup::default();
        cleanup.record("cancel automatic recovery", intent);
        // Normal retirement releases protection itself. An explicit Stop
        // can also cancel the installer's hold, once retirement is proven.
        if retirement.is_ok() && self.protection.upgrading() {
            cleanup.record("release app protection", self.protection.release());
        }
        cleanup.record("explicit routing stop", retirement);
        let result = cleanup.finish();
        if let Err(error) = &result {
            self.recovery
                .retirement_failed(error.clone(), Instant::now());
        }
        result
    }
}
