//! A failed observer must never retire the TUN adapter or its capture routes.
//! Xray keeps rejecting new flows until the replacement proves their ownership
//! over the same authenticated loopback endpoint.
use crate::capture::Worker;
use serde_json::{json, Value};
use std::{
    path::PathBuf,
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

pub(super) struct Provider {
    stop: mpsc::Sender<()>,
    cancelled: Arc<AtomicBool>,
    state: Arc<Mutex<Option<ApiError>>>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Provider {
    pub(super) fn supervise(
        root: PathBuf,
        worker: Worker,
        mut input: Value,
        binding: Value,
    ) -> Result<Self> {
        input["binding"] = json!({"port":binding["port"],"secret":binding["secret"]});
        let (stop, wake) = mpsc::channel();
        let cancelled = Arc::new(AtomicBool::new(false));
        let state = Arc::new(Mutex::new(None));
        let signal = cancelled.clone();
        let status = state.clone();
        let thread = thread::Builder::new()
            .name("wayrill-tun-attribution".into())
            .spawn(move || {
                let mut worker = Some(worker);
                let mut retry = POLL;
                let mut healthy_since = Instant::now();
                let mut recovering = false;
                while matches!(wake.recv_timeout(if worker.is_some() { POLL } else { retry }), Err(mpsc::RecvTimeoutError::Timeout)) {
                    let failure = if let Some(active) = worker.as_mut() {
                        match active.call_until_stopped("applications.status", json!({}), &signal) {
                            Ok(reply) if reply["state"] == "running" => {
                                if healthy_since.elapsed() >= MAX_RETRY {
                                    retry = POLL;
                                }
                                continue;
                            }
                            Ok(_) => ApiError::new("TUN_ATTRIBUTION_FAILED", "The TUN observer stopped."),
                            Err(error) => error,
                        }
                    } else {
                        match Worker::spawn_attribution(&root).and_then(|mut candidate| {
                            let actual = candidate.call_until_stopped("applications.start", input.clone(), &signal)?;
                            if actual != binding {
                                candidate.abort();
                                return Err(ApiError::new(
                                    "TUN_ATTRIBUTION_FAILED",
                                    "The replacement observer did not retain its authenticated endpoint.",
                                ));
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
                            Err(error) => {
                                retry = (retry * 2).min(MAX_RETRY);
                                error
                            }
                        }
                    };
                    if signal.load(Ordering::Acquire) {
                        break;
                    }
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
                        old.abort();
                    }
                }
                if let Some(last) = worker {
                    last.stop_attribution();
                }
            })
            .map_err(|error| ApiError::io("Start TUN attribution supervisor", error))?;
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
