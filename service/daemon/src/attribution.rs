//! One contained host helper. Routing owns observer recovery; timezone reads
//! have a separate pipe pair and never hold the routing command lock.
use crate::capture::{wait_worker, Worker};
use serde_json::{json, Value};
use std::{
    fs::File,
    io::{BufRead, BufReader, Read, Write},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc, Mutex, Weak,
    },
    thread,
    time::{Duration, Instant},
};
use wayrill_protocol::{ApiError, Result};

const SCAN_TIMEOUT: Duration = Duration::from_secs(15);
const SCAN_STALLED: Duration = Duration::from_secs(30);
pub(crate) const TIMEZONE_LANE_UNAVAILABLE: &str = "TIMEZONE_LANE_UNAVAILABLE";

fn unavailable() -> ApiError {
    ApiError::new(
        TIMEZONE_LANE_UNAVAILABLE,
        "The shared timezone channel is unavailable.",
    )
}

#[derive(Clone)]
pub(crate) struct Host(Arc<HostState>);

struct HostState {
    root: PathBuf,
    instance: Mutex<Weak<Instance>>,
}

impl Host {
    pub(crate) fn new(root: PathBuf) -> Self {
        Self(Arc::new(HostState {
            root,
            instance: Mutex::default(),
        }))
    }

    pub(crate) fn acquire(&self) -> Result<Arc<Instance>> {
        let mut current = self.0.instance.lock().unwrap();
        if let Some(instance) = current.upgrade().filter(|instance| instance.running()) {
            return Ok(instance);
        }
        let mut worker = Worker::spawn_attribution(&self.0.root)?;
        let timezone = match worker
            .timezone_pipes()
            .and_then(|(read, write)| TimezoneLane::new(read, write))
        {
            Ok(lane) => Some(lane),
            Err(error) => {
                // Some handles may already belong to the child, or the attach
                // reply may be uncertain. Replace it before publishing a lease.
                worker.abort();
                crate::diagnostics::log("timezone", "warning", &error.message);
                worker = Worker::spawn_attribution(&self.0.root)?;
                None
            }
        };
        let instance = Arc::new(Instance {
            routing: Mutex::new(Some(worker)),
            timezone,
        });
        *current = Arc::downgrade(&instance);
        Ok(instance)
    }

    pub(crate) fn spawn_timezone_fallback(&self) -> Result<Worker> {
        Worker::spawn_attribution(&self.0.root)
    }
}

pub(crate) struct Instance {
    routing: Mutex<Option<Worker>>,
    timezone: Option<TimezoneLane>,
}

impl Instance {
    pub(crate) fn running(&self) -> bool {
        // A concurrent routing command still owns the instance. In particular,
        // a timezone caller must never wait for observer startup or retirement.
        self.routing.try_lock().map_or(true, |mut worker| {
            worker.as_mut().is_some_and(Worker::running)
        })
    }

    pub(crate) fn route(&self, method: &str, data: Value, stop: &AtomicBool) -> Result<Value> {
        self.routing
            .lock()
            .unwrap()
            .as_mut()
            .ok_or_else(|| ApiError::new("CAPTURE_ERROR", "The attribution helper was retired."))?
            .call_until_stopped(method, data, stop)
    }

    pub(crate) fn retire(&self) {
        if let Some(worker) = self.routing.lock().unwrap().take() {
            worker.abort();
        }
    }

    pub(crate) fn stop_observer(&self) {
        let mut slot = self.routing.lock().unwrap();
        if let Some(worker) = slot.as_mut() {
            if let Err(error) = worker.stop_attribution() {
                crate::diagnostics::log("attribution", "warning", &error.message);
                slot.take().unwrap().abort();
            }
        }
    }

    pub(crate) fn scan_timezones(
        &self,
        owner: &str,
        catalog: bool,
        stop: &AtomicBool,
    ) -> Result<Value> {
        self.timezone
            .as_ref()
            .ok_or_else(unavailable)?
            .call(json!({"ownerSid":owner,"catalog":catalog}), stop)
    }
}

struct Scan {
    data: Value,
    reply: mpsc::Sender<Result<Value>>,
}

enum ScanState {
    Idle,
    Pending(Instant),
    Closed,
}

struct TimezoneLane {
    state: Arc<Mutex<ScanState>>,
    requests: mpsc::SyncSender<Scan>,
}

impl TimezoneLane {
    fn new(read: File, mut write: File) -> Result<Self> {
        let state = Arc::new(Mutex::new(ScanState::Idle));
        let complete = state.clone();
        let (requests, reader) = mpsc::sync_channel::<Scan>(1);
        thread::Builder::new()
            .name("wayrill-timezone-pipe".into())
            .spawn(move || {
                let mut read = BufReader::new(read);
                while let Ok(scan) = reader.recv() {
                    let exchange = timezone_exchange(&mut read, &mut write, scan.data);
                    let done = exchange.is_err();
                    *complete.lock().unwrap() = if done {
                        ScanState::Closed
                    } else {
                        ScanState::Idle
                    };
                    let _ = scan.reply.send(exchange.and_then(timezone_result));
                    if done {
                        break;
                    }
                }
            })
            .map_err(|error| ApiError::io("Start timezone pipe", error))?;
        Ok(Self { state, requests })
    }

    fn call(&self, data: Value, stop: &AtomicBool) -> Result<Value> {
        if stop.load(Ordering::Acquire) {
            return Err(ApiError::new(
                "CANCELLED",
                "Timezone discovery is stopping.",
            ));
        }
        let (reply, result) = mpsc::channel();
        {
            let mut state = self.state.lock().unwrap();
            match *state {
                ScanState::Idle => {}
                ScanState::Pending(since) if since.elapsed() < SCAN_STALLED => {
                    return Err(ApiError::new(
                        "BUSY",
                        "The previous timezone scan is still running.",
                    ));
                }
                ScanState::Pending(_) | ScanState::Closed => return Err(unavailable()),
            }
            if self.requests.try_send(Scan { data, reply }).is_err() {
                *state = ScanState::Closed;
                return Err(unavailable());
            }
            *state = ScanState::Pending(Instant::now());
        }
        // The exchange owns this request until its reply or EOF. A timeout
        // drops only this waiter, so a late reply cannot answer a later scan.
        wait_worker(
            &result,
            Instant::now() + SCAN_TIMEOUT,
            Some(stop),
            "The timezone scan did not respond.",
        )?
    }
}

fn timezone_exchange(
    read: &mut impl BufRead,
    write: &mut impl Write,
    data: Value,
) -> Result<Value> {
    let mut request = serde_json::to_vec(&json!({"id":1,"method":"timezone.scan","data":data}))
        .map_err(|error| ApiError::io("Encode timezone scan", error))?;
    request.push(b'\n');
    write
        .write_all(&request)
        .map_err(|error| ApiError::io("Write timezone scan", error))?;
    let limit = 4 * 1024 * 1024 + 1;
    let mut frame = Vec::new();
    read.take(limit)
        .read_until(b'\n', &mut frame)
        .map_err(|error| ApiError::io("Read timezone scan", error))?;
    if frame.last() != Some(&b'\n') {
        return Err(ApiError::new(
            "CAPTURE_ERROR",
            "Invalid timezone scan reply.",
        ));
    }
    let response: Value = serde_json::from_slice(&frame)
        .map_err(|error| ApiError::io("Decode timezone scan", error))?;
    if response["id"].as_u64() != Some(1) || !response["ok"].is_boolean() {
        return Err(ApiError::new(
            "CAPTURE_ERROR",
            "Unmatched timezone scan reply.",
        ));
    }
    Ok(response)
}

fn timezone_result(mut response: Value) -> Result<Value> {
    if response["ok"] == true {
        return Ok(response["result"].take());
    }
    Err(ApiError::new(
        "TIMEZONE_APPLICATION",
        response["error"]["message"]
            .as_str()
            .unwrap_or("The timezone scan failed."),
    ))
}
