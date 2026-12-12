//! A failed observer must never retire the TUN adapter or its capture routes.
//! Xray keeps rejecting new flows until the replacement proves their ownership
//! over the same authenticated loopback endpoint.
use crate::attribution::{Host, Instance};
use serde_json::{json, Value};
use std::{
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex,
    },
    thread,
    time::{Duration, Instant},
};
use wayrill_protocol::{ApiError, Result};

const POLL: Duration = Duration::from_secs(2);
const MAX_RETRY: Duration = Duration::from_secs(30);
const STABLE: Duration = Duration::from_secs(30);

pub(super) struct Provider {
    stop: mpsc::Sender<()>,
    cancelled: Arc<AtomicBool>,
    state: Arc<Mutex<Option<ApiError>>>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Provider {
    pub(super) fn supervise(
        host: Host,
        worker: Arc<Instance>,
        mut input: Value,
        binding: Value,
    ) -> Result<Self> {
        input["binding"] = json!({"port":binding["port"],"secret":binding["secret"]});
        let (stop, wake) = mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let state = Arc::new(Mutex::new(None));
        let signal = cancelled.clone();
        let status = state.clone();
        let cleanup = worker.clone();
        let thread = thread::Builder::new()
            .name("wayrill-tun-attribution".into())
            .spawn(move || {
                let mut worker = Some(worker);
                let mut retry = Duration::ZERO;
                let mut healthy_since = Instant::now();
                let mut recovering = false;
                while matches!(wake.recv_timeout(if worker.is_some() { POLL } else { retry }), Err(mpsc::RecvTimeoutError::Timeout)) {
                    let failure = if let Some(active) = worker.as_mut() {
                        match active.route("applications.status", json!({}), &signal) {
                            Ok(reply) if reply["state"] == "running" => {
                                if healthy_since.elapsed() >= STABLE {
                                    retry = Duration::ZERO;
                                }
                                continue;
                            }
                            Ok(_) => ApiError::new("TUN_ATTRIBUTION_FAILED", "The TUN observer stopped."),
                            Err(error) => error,
                        }
                    } else {
                        match host.acquire().and_then(|candidate| {
                            let result = candidate.route("applications.start", input.clone(), &signal)
                                .and_then(|actual| if actual == binding { Ok(()) } else {
                                    Err(ApiError::new("TUN_ATTRIBUTION_FAILED", "The replacement observer did not retain its authenticated endpoint."))
                                });
                            if let Err(error) = result {
                                candidate.stop_observer();
                                return Err(error);
                            }
                            Ok(candidate)
                        }) {
                            Ok(next) => {
                                worker = Some(next);
                                *status.lock().unwrap() = None;
                                healthy_since = Instant::now();
                                recovering = false;
                                crate::diagnostics::log("attribution", "info", "TUN attribution recovered on its existing capture routes.");
                                continue;
                            }
                            Err(error) => error,
                        }
                    };
                    if signal.load(Ordering::Acquire) {
                        break;
                    }
                    // A successful start alone does not prove stability. Count
                    // early exits and failed starts in the same retry sequence.
                    retry = (retry * 2).clamp(POLL, MAX_RETRY);
                    if !recovering {
                        crate::diagnostics::log("attribution", "warn", &format!(
                            "Rebuilding TUN attribution while capture stays in place: {}", failure.message
                        ));
                    }
                    recovering = true;
                    *status.lock().unwrap() = Some(failure);
                    if let Some(old) = worker.take() {
                        // A stale native reader may be stuck in a system call.
                        // Retire its whole job before starting a new observer.
                        old.retire();
                    }
                }
                if let Some(last) = worker {
                    last.stop_observer();
                }
            })
            .map_err(|error| {
                cleanup.stop_observer();
                ApiError::io("Start TUN attribution supervisor", error)
            })?;
        Ok(Self {
            stop,
            cancelled,
            state,
            thread: Some(thread),
        })
    }

    pub(super) fn status(&self) -> Value {
        let error = self.state.lock().unwrap();
        let state = if self
            .thread
            .as_ref()
            .is_none_or(|thread| thread.is_finished())
        {
            "failed"
        } else if error.is_some() {
            "recovering"
        } else {
            "running"
        };
        json!({"state":state,"lastError":*error})
    }
}

impl Drop for Provider {
    fn drop(&mut self) {
        self.cancelled.store(true, Ordering::Release);
        let _ = self.stop.send(());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}
