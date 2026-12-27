//! Sharing repair keeps its foreground permit but waits for Windows without
//! holding the kernel. The same keeper owns the adapter until its reply is
//! reconciled. Stop can cancel recovery immediately and join that handoff.
use super::*;
use std::sync::{mpsc, Condvar, Mutex, MutexGuard};

#[derive(Default)]
pub(super) struct Repair {
    drained: Arc<Condvar>,
    pub(super) stop: Option<(Stop, mpsc::Sender<Result<Value>>)>,
    pub(super) fault: Option<(Fault, ApiError)>,
}
pub(super) struct Stop {
    intent: Result<()>,
    sharing: SharingExit,
}

impl Kernel {
    pub(crate) fn dispatch(
        kernel: &Mutex<Self>,
        mut state: MutexGuard<'_, Self>,
        command: Command<'_>,
        input: Value,
        reservation: Option<Foreground>,
    ) -> Result<Value> {
        if command.kind == CommandKind::RepairSharing {
            state.admit_command(command)?;
            if state.core.is_none() || state.core_state != CoreState::Running {
                return Err(ApiError::new(
                    "ICS_INACTIVE",
                    "Repair requires a running ICS TUN.",
                ));
            }
            let exchange = state.tun.begin_repair(params(input)?)?;
            state.repair = Some(Repair::default());
            let events = state.events.clone();
            drop(state);
            return crate::activity::with_events(events, || {
                let observation = exchange.wait();
                let mut state = crate::lock_state(kernel)?;
                let result = state.tun.finish_repair(observation);
                let repair = state.repair.take().expect("exclusive sharing repair");
                repair.drained.notify_all();
                state.changed("tun.sharing.changed");
                if let Some((stop, reply)) = repair.stop {
                    let stopped = state.finish_stop(stop);
                    state.end_progress();
                    let _ = reply.send(stopped.map(|()| state.snapshot()));
                    return result.and(Err(ApiError::new(
                        "ICS_SUPERSEDED",
                        "Stop superseded Internet sharing repair.",
                    )));
                }
                if let Some((fault, error)) = repair.fault {
                    state.fail_runtime(fault, error.clone());
                    return Err(error);
                }
                result
            });
        }
        if command.kind == CommandKind::Stop && state.repair.is_some() {
            state.admit_command(command)?;
            let stop = state.request_stop(params(input)?)?;
            let (send, reply) = mpsc::channel();
            state.repair.as_mut().unwrap().stop = Some((stop, send));
            state.begin_progress(crate::lifecycle::Operation::Stop);
            drop(state);
            return reply.recv().map_err(|_| {
                ApiError::new(
                    "SERVICE_FAULT",
                    "Sharing handoff ended before Stop completed.",
                )
            })?;
        }
        state.handle_command(command, input, reservation)
    }

    pub(crate) fn drain_repair(kernel: &Mutex<Self>) -> MutexGuard<'_, Self> {
        let mut state = kernel
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        while let Some(repair) = &state.repair {
            if kernel.is_poisoned() {
                break;
            }
            state = repair
                .drained
                .clone()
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
