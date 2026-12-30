// SPDX-License-Identifier: GPL-3.0-only
//! Authenticated loopback attribution for the private TUN core. This bridge
//! observes identities only: it never captures packets or modifies adapters.
#![deny(clippy::significant_drop_tightening)]

use crate::{
    address::Address,
    attribution::{AttributionSnapshot, SocketPorts, SocketTables},
    nat_sessions::{Index as NatIndex, Origin},
    native::{
        self,
        attribution_source::{inventory_retry, AttributionSource},
        clock,
    },
    packet::Flow,
    policy::{Selector, SharedPolicy},
    process::{ApplicationProof, Decision, Kind, ProcessKey},
    Error, Result,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr},
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, RwLock,
    },
    time::{Duration, Instant as ObservationTime},
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::{oneshot, watch, Notify, Semaphore},
    task::{JoinHandle, JoinSet},
    time::{timeout_at, Instant},
};
#[cfg(test)]
use windows_sys::Win32::Foundation::ERROR_BAD_LENGTH;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TunInput {
    predicates: Vec<Vec<Selector>>,
    masks: Vec<String>,
    #[serde(default)]
    nat_tag: Option<String>,
    #[serde(default)]
    ambiguous_mask: Option<String>,
    #[serde(default)]
    binding: Option<Binding>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Binding {
    port: u16,
    secret: String,
}
impl TunInput {
    fn policy(self) -> Result<(Arc<SharedPolicy>, String)> {
        if self.predicates.len() > 768
            || self.predicates.iter().map(Vec::len).sum::<usize>() > 4096
            || self
                .nat_tag
                .as_deref()
                .is_some_and(|tag| !matches!(tag, "wr-n" | "wayrill-runtime-nat"))
        {
            return Err(Error::invalid("Invalid TUN application scope."));
        }
        let digits = self.predicates.len().div_ceil(4).max(1);
        if let Some(mask) = &self.ambiguous_mask {
            if mask.len() < digits
                || mask.len() > 192
                || !mask
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                || self
                    .masks
                    .iter()
                    .any(|m| m.trim_start_matches('0') == mask.trim_start_matches('0'))
            {
                return Err(Error::invalid("Invalid ambiguous TUN identity profile."));
            }
        }
        let zero = "0".repeat(self.ambiguous_mask.as_ref().map_or(digits, String::len));
        let rules = SharedPolicy::new(&self.predicates, &self.masks)?;
        Ok((Arc::new(rules), zero))
    }
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct BridgeEndpoint {
    pub port: u16,
    pub secret: String,
    pub width: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub nat_tag: Option<String>,
}
#[derive(Default)]
enum Published {
    #[default]
    Starting,
    Observing(SocketTables, Arc<AttributionSnapshot>),
    Reconciling,
    Failed(Error),
}

#[derive(Default)]
struct Rejections {
    last: AtomicU64,
    pending: AtomicU64,
}
impl Rejections {
    fn record(&self, now: u64) -> Option<u64> {
        self.pending.fetch_add(1, Ordering::Relaxed);
        let last = self.last.load(Ordering::Relaxed);
        if (last == 0 || now.saturating_sub(last) >= 10_000)
            && self
                .last
                .compare_exchange(last, now.max(1), Ordering::Relaxed, Ordering::Relaxed)
                .is_ok()
        {
            Some(self.pending.swap(0, Ordering::Relaxed))
        } else {
            None
        }
    }
}

const INVENTORY_STALL_MS: u64 = 10_000;
const ACTIVE_INVENTORY_MS: u64 = 3_000;
const OWNERSHIP_TIMEOUT: Duration = Duration::from_millis(1400);

// Only a complete observation consumes an attempt. Other requests can wake
// the observer immediately while an unresolved lookup backs off.
struct ObservationWindow {
    arrived: ObservationTime,
    deadline: Instant,
    delay: Duration,
}
impl ObservationWindow {
    fn new() -> Self {
        Self {
            arrived: ObservationTime::now(),
            deadline: Instant::now() + OWNERSHIP_TIMEOUT,
            delay: Duration::ZERO,
        }
    }

    async fn next(
        &mut self,
        state: &State,
        flows: impl Iterator<Item = Flow> + Clone,
    ) -> Result<Option<Arc<AttributionSnapshot>>> {
        if !self.delay.is_zero() {
            tokio::time::sleep_until(self.deadline.min(Instant::now() + self.delay)).await;
        }
        let tables = flows.clone().fold(SocketTables::default(), |set, flow| {
            set.union(SocketTables::for_flow(flow))
        });
        // A Windows uptime tick can span a scan and a port rebind. Require
        // a new scan for each attempt, covering every requested table and port.
        let requested = ObservationTime::now();
        while Instant::now() < self.deadline {
            let ready = state.snapshot_ready.notified();
            if let Some(snapshot) = state.snapshot(tables)?.filter(|s| {
                s.is_fresh(clock::milliseconds(), Some(requested))
                    && flows.clone().all(|f| s.covers(f.local_port))
            }) {
                self.delay =
                    (self.delay * 2).clamp(Duration::from_millis(8), Duration::from_millis(80));
                return Ok(Some(snapshot));
            }
            state.request_ownership(flows.clone())?;
            let _ = timeout_at(self.deadline, ready).await;
        }
        Ok(None)
    }
}

#[derive(Default)]
struct InventoryProgress {
    completed: AtomicU64,
    requested: AtomicU64,
    usable: AtomicU64,
    stalled_demand: Mutex<Option<u64>>,
}
impl InventoryProgress {
    fn check(&self, now: u64) -> Result<()> {
        let completed = self.completed.load(Ordering::Acquire);
        let requested = self.requested.load(Ordering::Acquire);
        let usable = self.usable.load(Ordering::Acquire);
        let recent_demand = requested != 0 && now.saturating_sub(requested) <= ACTIVE_INVENTORY_MS;
        let mut since = self.stalled_demand.lock().unwrap();
        if !recent_demand || now.saturating_sub(usable) <= ACTIVE_INVENTORY_MS {
            *since = None;
        } else if now.saturating_sub(*since.get_or_insert(now)) >= INVENTORY_STALL_MS {
            return Err(Error::invalid(
                "TUN attribution has not published usable ownership data for active traffic.",
            ));
        }
        drop(since);
        if completed != 0 && now.saturating_sub(completed) >= INVENTORY_STALL_MS {
            return Err(Error::invalid(
                "TUN attribution inventory stopped making progress.",
            ));
        }
        Ok(())
    }
}

#[derive(Default)]
struct PendingRead {
    tables: SocketTables,
    ports: Option<Box<SocketPorts>>,
}

struct State {
    inventory: InventoryProgress,
    rejections: Rejections,
    ambiguous_mask: Option<String>,
    published: RwLock<Published>,
    changed: Arc<Notify>,
    ownership_changed: Notify,
    pending_read: Mutex<PendingRead>,
    snapshot_ready: Notify,
    secret: [u8; 32],
    zero: String,
    nat: RwLock<NatPublished>,
    nat_changed: Arc<Notify>,
}
#[derive(Default)]
struct NatPublished {
    started: Option<ObservationTime>,
    read_at: u64,
    index: Option<NatIndex>,
}
impl NatPublished {
    fn find(&self, flow: Flow, arrived: ObservationTime, now: u64) -> Result<Option<Origin>> {
        if self.started.is_none_or(|start| start <= arrived)
            || now.saturating_sub(self.read_at) > 500
        {
            return Ok(None);
        }
        self.index
            .as_ref()
            .map(|index| index.find(flow))
            .transpose()
            .map(Option::flatten)
    }
}
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Identity {
    mask: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    origin: Option<Origin>,
    #[serde(skip_serializing_if = "Option::is_none")]
    application_proof: Option<Arc<ApplicationProof>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    socket_owner: Option<SocketOwner>,
}

#[derive(Clone, Copy, Serialize)]
struct SocketOwner {
    pid: u32,
    started: i64,
    endpoint: u64,
}

#[derive(Clone)]
enum LocalOwnership {
    Verified(Identity),
    Absent,
    Ambiguous,
    Pending(&'static str),
}

#[derive(Serialize)]
struct BatchReply {
    index: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    identity: Option<Identity>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pending: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    reuse: bool,
}

// Verify every ordinary process generation, including unmatched ones: a PID
// reused after the ownership sample must not inherit an old default identity.
fn identity_for(
    decision: Decision,
    zero: &str,
    read_key: impl FnOnce(u32) -> Option<ProcessKey>,
) -> Option<Identity> {
    if !matches!(decision.kind, Kind::Selected | Kind::Unselected) {
        return None;
    }
    let socket_owner = if let Some(key) = decision.process {
        if read_key(key.pid) != Some(key) {
            return None;
        }
        Some(SocketOwner {
            pid: key.pid,
            started: key.started,
            endpoint: decision.udp_bound,
        })
    } else {
        None
    };
    match decision.kind {
        Kind::Unselected => Some(Identity {
            mask: zero.to_owned(),
            origin: None,
            application_proof: None,
            socket_owner,
        }),
        Kind::Selected if decision.process.is_some() => decision.mask.map(|mask| Identity {
            mask: format!("{mask:0>width$}", width = zero.len()),
            origin: None,
            application_proof: decision.application_proof,
            socket_owner,
        }),
        _ => None,
    }
}
impl State {
    fn snapshot(&self, needed: SocketTables) -> Result<Option<Arc<AttributionSnapshot>>> {
        let state = self
            .published
            .read()
            .map_err(|_| Error::invalid("TUN attribution state poisoned."))?;
        match &*state {
            // A table skipped on this pass cannot prove that a socket is
            // absent. In particular, it must never authorize a NAT lookup.
            Published::Observing(tables, snapshot) => {
                Ok(tables.contains(needed).then(|| snapshot.clone()))
            }
            Published::Starting | Published::Reconciling => Ok(None),
            Published::Failed(error) => Err(Error::invalid(format!(
                "TUN application attribution failed: {error}"
            ))),
        }
    }
    fn publish(&self, next: Published) -> Result<()> {
        let mut state = self
            .published
            .write()
            .map_err(|_| Error::invalid("TUN attribution state poisoned."))?;
        if let Published::Failed(error) = &*state {
            return Err(error.clone());
        }
        *state = next;
        drop(state);
        self.snapshot_ready.notify_waiters();
        Ok(())
    }
    fn fail(&self, error: Error) {
        let _ = self.publish(Published::Failed(error));
    }
    async fn find(&self, flow: Flow) -> Result<Identity> {
        let mut window = ObservationWindow::new();
        let mut reason = "no fresh ownership snapshot";
        while let Some(snapshot) = window.next(self, std::iter::once(flow)).await? {
            match self.local_ownership(&snapshot, flow, native::processes::read_key) {
                LocalOwnership::Verified(identity) => return Ok(identity),
                LocalOwnership::Ambiguous => {
                    return Err(Error::invalid("Ambiguous TUN flow ownership."));
                }
                LocalOwnership::Pending(waiting) => reason = waiting,
                LocalOwnership::Absent => {
                    reason = "socket absent from native ownership tables and NAT not proven";
                    if let Some(identity) =
                        self.forwarded(flow, window.arrived, clock::milliseconds())?
                    {
                        return Ok(identity);
                    }
                }
            }
        }
        Err(Error::invalid(format!(
            "TUN flow ownership could not be established: {reason}."
        )))
    }

    fn take_requests(&self) -> Result<PendingRead> {
        let mut pending = self
            .pending_read
            .lock()
            .map_err(|_| Error::invalid("TUN inventory request poisoned."))?;
        Ok(std::mem::take(&mut *pending))
    }

    fn request_ownership(&self, flows: impl Iterator<Item = Flow>) -> Result<()> {
        self.inventory
            .requested
            .fetch_max(clock::milliseconds(), Ordering::Release);
        // Take the table and port sets together. Never hold this lock during a scan.
        let mut pending = self
            .pending_read
            .lock()
            .map_err(|_| Error::invalid("TUN inventory request poisoned."))?;
        let wake = pending.tables == SocketTables::default();
        for flow in flows {
            pending.tables = pending.tables.union(SocketTables::for_flow(flow));
            pending
                .ports
                .get_or_insert_with(SocketPorts::empty)
                .add(flow.local_port);
        }
        drop(pending);
        if wake {
            self.ownership_changed.notify_one();
        }
        Ok(())
    }

    fn local_ownership(
        &self,
        snapshot: &AttributionSnapshot,
        flow: Flow,
        read_key: impl FnOnce(u32) -> Option<ProcessKey>,
    ) -> LocalOwnership {
        let Some(decision) = snapshot.find(flow) else {
            return LocalOwnership::Absent;
        };
        if decision.kind == Kind::Ambiguous {
            return match &self.ambiguous_mask {
                Some(mask) => LocalOwnership::Verified(Identity {
                    mask: mask.clone(),
                    origin: None,
                    application_proof: None,
                    socket_owner: None,
                }),
                None => LocalOwnership::Ambiguous,
            };
        }
        if decision.service_pending {
            return LocalOwnership::Pending("service identity unresolved");
        }
        if !matches!(decision.kind, Kind::Selected | Kind::Unselected) {
            return LocalOwnership::Pending("process identity or ancestry unresolved");
        }
        identity_for(decision, &self.zero, read_key)
            .map(LocalOwnership::Verified)
            .unwrap_or(LocalOwnership::Pending(
                "process generation changed or mask missing",
            ))
    }

    fn forwarded(
        &self,
        flow: Flow,
        arrived: ObservationTime,
        now: u64,
    ) -> Result<Option<Identity>> {
        // Only a fresh, complete NAT inventory may prove this translated tuple.
        let origin = self
            .nat
            .read()
            .map_err(|_| Error::invalid("NAT state poisoned."))?
            .find(flow, arrived, now)?;
        if let Some(origin) = origin {
            return Ok(Some(Identity {
                mask: self.zero.clone(),
                origin: Some(origin),
                application_proof: None,
                socket_owner: None,
            }));
        }
        self.nat_changed.notify_one();
        Ok(None)
    }

    async fn serve_batch(
        &self,
        mut flows: Vec<(usize, Flow)>,
        stream: &mut TcpStream,
        mode: BatchMode,
        proof: &RequestProof,
        reuse: bool,
    ) -> Result<bool> {
        let mut remaining = flows.len();
        let mut window = ObservationWindow::new();
        let mut encoded = Vec::new();
        let mut payload = Vec::new();
        let mut pending = Vec::with_capacity(flows.len());
        let mut reason = "no fresh ownership snapshot";
        while !flows.is_empty() {
            let Some(snapshot) = window.next(self, flows.iter().map(|(_, f)| *f)).await? else {
                let transport = if flows[0].1.protocol == 6 {
                    "TCP"
                } else {
                    "UDP"
                };
                self.log_rejection(format_args!(
                    "{transport} ownership timed out for {} remaining request(s), last observation: {reason}.",
                    flows.len()
                ));
                return Ok(false);
            };
            let now = clock::milliseconds();
            if mode == BatchMode::CheckClosed {
                // Only positive evidence of local absence can retire a
                // socket. An unread port, conflict or pending identity
                // always yields a decision and must be left alone.
                let closed: Vec<_> = flows
                    .iter()
                    .filter_map(|(i, flow)| snapshot.find(*flow).is_none().then_some(*i))
                    .collect();
                proof.append_response(&mut encoded, &serde_json::to_vec(&closed)?);
                stream.write_all(&encoded).await?;
                return Ok(false);
            }
            // All rows in this observation predate the generation check.
            // Reuse that check, never a routing decision, across sockets.
            // A retry takes a new snapshot and reopens the process.
            let mut generations = HashMap::new();
            let mut lookup = |flow| {
                self.local_ownership(&snapshot, flow, |pid| {
                    *generations
                        .entry(pid)
                        .or_insert_with(|| native::processes::read_key(pid))
                })
            };
            // UDP binds a local address. TCP ownership always includes
            // the remote endpoint even when two connections share a port.
            let mut local = HashMap::new();
            for (index, flow) in flows.drain(..) {
                let ownership = if flow.protocol == 17 {
                    local
                        .entry((flow.local, flow.local_port))
                        .or_insert_with(|| lookup(flow))
                        .clone()
                } else {
                    lookup(flow)
                };
                let identity = match ownership {
                    LocalOwnership::Verified(identity) => Some(identity),
                    LocalOwnership::Absent => {
                        let identity = self.forwarded(flow, window.arrived, now)?;
                        if identity.is_none() {
                            reason = "socket absent and NAT not proven";
                        }
                        identity
                    }
                    LocalOwnership::Pending(waiting) => {
                        reason = waiting;
                        None
                    }
                    LocalOwnership::Ambiguous => {
                        self.log_rejection("Ambiguous TUN flow ownership.");
                        continue;
                    }
                };
                if identity.is_none() && mode != BatchMode::FirstPass {
                    pending.push((index, flow));
                    continue;
                }
                // Only the last reply of a complete batch can grant another
                // request. This permission is covered by the response MAC.
                remaining -= 1;
                let mut reply = BatchReply {
                    index,
                    pending: identity.is_none(),
                    identity,
                    reuse: reuse && remaining == 0,
                };
                payload.clear();
                serde_json::to_writer(&mut payload, &reply)?;
                if payload.len() >= 4096 {
                    if let Some(identity) = &mut reply.identity {
                        identity.application_proof = None;
                        payload.clear();
                        serde_json::to_writer(&mut payload, &reply)?;
                    }
                }
                proof.append_response(&mut encoded, &payload);
            }
            if !encoded.is_empty() {
                stream.write_all(&encoded).await?;
                encoded.clear();
            }
            std::mem::swap(&mut flows, &mut pending);
        }
        Ok(reuse && remaining == 0)
    }

    fn log_rejection(&self, error: impl std::fmt::Display) {
        if let Some(count) = self.rejections.record(clock::milliseconds()) {
            eprintln!("TUN attribution rejected request ({count} since last report): {error}");
        }
    }
}

async fn wait_for_request(
    state: &State,
    stopping: &mut watch::Receiver<bool>,
    started: Instant,
) -> bool {
    let urgent = tokio::select! {
        biased;
        _ = stopping.changed() => return true,
        _ = state.ownership_changed.notified() => true,
        _ = state.changed.notified() => false,
        _ = tokio::time::sleep(Duration::from_secs(1)) => return false,
    };
    // ETW bursts are coalesced separately. Either transport can interrupt
    // an already pending maintenance delay.
    if !urgent {
        tokio::select! {
            biased;
            _ = stopping.changed() => return true,
            _ = state.ownership_changed.notified() => {},
            _ = tokio::time::sleep_until(started + Duration::from_millis(100)) => return false,
        }
    }
    false
}

enum InventoryRead {
    Maintenance,
    Ownership {
        tables: SocketTables,
        ports: Option<Box<SocketPorts>>,
        flush: bool,
    },
}

fn observe_inventory(
    state: &State,
    stopping: &mut watch::Receiver<bool>,
    runtime: &tokio::runtime::Handle,
    ready: &mut Option<oneshot::Sender<Result<()>>>,
    mut sample: impl FnMut(InventoryRead) -> Result<Option<AttributionSnapshot>>,
) -> Result<()> {
    let mut retries = 0;
    while !*stopping.borrow() {
        let started = Instant::now();
        let flush = ready.is_some() || retries != 0;
        let pending = state.take_requests()?;
        let tables = if flush {
            SocketTables::ALL
        } else {
            pending.tables
        };
        let read = if tables != SocketTables::default() {
            InventoryRead::Ownership {
                tables,
                ports: if flush { None } else { pending.ports },
                flush,
            }
        } else {
            InventoryRead::Maintenance
        };
        let sample = sample(read);
        let completed = clock::milliseconds();
        state
            .inventory
            .completed
            .store(completed, Ordering::Release);
        match sample {
            Ok(Some(snapshot)) => {
                if snapshot.is_fresh(completed, None) {
                    state.inventory.usable.store(completed, Ordering::Release);
                }
                state.publish(Published::Observing(tables, Arc::new(snapshot)))?;
                if retries != 0 {
                    eprintln!("TUN attribution inventory recovered.");
                    retries = 0;
                }
            }
            Ok(None) => {}
            Err(error) => {
                let Some(delay) = inventory_retry(&error, retries) else {
                    return Err(error);
                };
                if retries == 0 {
                    state.publish(Published::Reconciling)?;
                    eprintln!("TUN attribution inventory temporarily unavailable: {error}");
                }
                retries += 1;
                // Retry a full read. Request traffic cannot accelerate backoff.
                let stopped = runtime.block_on(async {
                    tokio::select! {
                        biased;
                        _ = stopping.changed() => true,
                        _ = tokio::time::sleep(delay) => false,
                    }
                });
                if stopped {
                    break;
                }
                continue;
            }
        }
        if let Some(ready) = ready.take() {
            if ready.send(Ok(())).is_err() {
                break;
            }
        }
        // Cheap, port-filtered reads need only a short coalescing window.
        // Preserve the duty-cycle limit for expensive tables and inventory work.
        let rest =
            (started.elapsed() * 2).clamp(Duration::from_millis(3), Duration::from_millis(25));
        let next = Instant::now() + rest;
        if runtime.block_on(wait_for_request(state, stopping, started)) {
            break;
        }
        if let Some(delay) = next.checked_duration_since(Instant::now()) {
            std::thread::sleep(delay);
        }
    }
    Ok(())
}

pub struct TunApplications {
    state: Arc<State>,
    endpoint: BridgeEndpoint,
    stop: watch::Sender<bool>,
    accept: Option<JoinHandle<Result<()>>>,
    refresh: Option<JoinHandle<Result<()>>>,
    nat_refresh: Option<JoinHandle<()>>,
    nat_cancellation: native::nat_sessions::Cancellation,
}
impl TunApplications {
    pub(crate) async fn start(
        mut input: TunInput,
        inventory: Arc<native::processes::SharedInventory>,
    ) -> Result<Self> {
        let binding = input.binding.take();
        let nat_tag = input.nat_tag.clone();
        let ambiguous_mask = input.ambiguous_mask.clone();
        let (rules, zero) = input.policy()?;
        let mut secret = [0; 32];
        let port = if let Some(binding) = binding {
            if binding.port == 0
                || binding.secret.len() != 64
                || !binding.secret.bytes().all(|byte| byte.is_ascii_hexdigit())
            {
                return Err(Error::invalid("Invalid retained TUN attribution binding."));
            }
            for (index, byte) in secret.iter_mut().enumerate() {
                *byte = u8::from_str_radix(&binding.secret[2 * index..2 * index + 2], 16)
                    .map_err(|_| Error::invalid("Invalid retained TUN attribution identity."))?;
            }
            binding.port
        } else {
            getrandom::fill(&mut secret).map_err(|error| {
                Error::invalid(format!("TUN attribution random source failed: {error}"))
            })?;
            0
        };
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port)).await?;
        let endpoint = BridgeEndpoint {
            port: listener.local_addr()?.port(),
            secret: secret.iter().map(|b| format!("{b:02x}")).collect(),
            width: zero.len(),
            nat_tag,
        };
        let state = Arc::new(State {
            inventory: InventoryProgress::default(),
            rejections: Rejections::default(),
            ambiguous_mask,
            published: RwLock::new(Published::default()),
            changed: Arc::new(Notify::new()),
            ownership_changed: Notify::new(),
            pending_read: Mutex::default(),
            snapshot_ready: Notify::new(),
            secret,
            zero,
            nat: RwLock::new(NatPublished::default()),
            nat_changed: Arc::new(Notify::new()),
        });
        let (stop, stopping) = watch::channel(false);
        let (ready, started) = oneshot::channel();
        let (worker_state, mut worker_stop) = (state.clone(), stopping.clone());
        let runtime = tokio::runtime::Handle::current();
        // One dedicated native refresh task keeps Windows process/table reads
        // away from async clients. Event bursts are coalesced to at most 10 Hz.
        let refresh = tokio::task::spawn_blocking(move || {
            // The native inventory thread has its own health clock and diagnostics identity.
            use windows_sys::Win32::System::Threading::{GetCurrentThread, SetThreadDescription};
            let thread_name: Vec<_> = "Wayrill TUN inventory".encode_utf16().chain([0]).collect();
            // SAFETY: current-thread pseudo-handle and a live NUL-terminated string.
            unsafe { SetThreadDescription(GetCurrentThread(), thread_name.as_ptr()) };
            let mut ready = Some(ready);
            let mut source = None;
            let run = || -> Result<()> {
                source = Some(AttributionSource::default());
                let source = source.as_mut().unwrap();
                source.start_tun(worker_state.changed.clone(), inventory)?;
                observe_inventory(
                    &worker_state,
                    &mut worker_stop,
                    &runtime,
                    &mut ready,
                    |read| match read {
                        InventoryRead::Maintenance => source.maintain_tun(&rules).map(|()| None),
                        InventoryRead::Ownership {
                            tables,
                            ports,
                            flush,
                        } => source
                            .read(Some(rules.clone()), &[], tables, ports, flush)
                            .map(Some),
                    },
                )
            };
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(run))
                .unwrap_or_else(|_| Err(Error::invalid("TUN attribution refresh panicked.")));
            if let Err(error) = &result {
                worker_state.fail(error.clone());
                if let Some(ready) = ready.take() {
                    let _ = ready.send(Err(error.clone()));
                }
            }
            // Runtime failure is published above. Retirement reports only a
            // failure to release resources, not the already-reported fault.
            source.as_mut().map_or(Ok(()), AttributionSource::close)
        });
        if let Err(error) = started
            .await
            .unwrap_or_else(|_| Err(Error::invalid("TUN attribution stopped during startup.")))
        {
            let _ = stop.send(true);
            let _ = refresh.await;
            return Err(error);
        }
        let server_state = state.clone();
        let nat_cancellation = native::nat_sessions::Cancellation::default();
        let (nat_state, mut nat_stop, nat_cancel) =
            (state.clone(), stopping.clone(), nat_cancellation.clone());
        let nat_runtime = tokio::runtime::Handle::current();
        let nat_refresh = tokio::task::spawn_blocking(move || {
            let mut reader = None;
            let mut last_read = 0;
            loop {
                if nat_runtime.block_on(async {
                    tokio::select! {
                        _=nat_stop.changed()=>true,
                        _=nat_state.nat_changed.notified()=>false,
                    }
                }) {
                    break;
                }
                let wait = 100u64.saturating_sub(clock::milliseconds().saturating_sub(last_read));
                if wait > 0
                    && nat_runtime.block_on(async {
                        tokio::select! {
                            _=nat_stop.changed()=>true,
                            _=tokio::time::sleep(Duration::from_millis(wait))=>false,
                        }
                    })
                {
                    break;
                }
                if *nat_stop.borrow() {
                    break;
                }
                let started = ObservationTime::now();
                let result = (|| -> Result<NatIndex> {
                    if reader.is_none() {
                        reader = Some(native::nat_sessions::Reader::new(nat_cancel.clone())?);
                    }
                    reader.as_mut().unwrap().read()
                })();
                if result.is_err() {
                    reader = None;
                }
                last_read = clock::milliseconds();
                if let Ok(mut state) = nat_state.nat.write() {
                    *state = NatPublished {
                        started: Some(started),
                        read_at: last_read,
                        index: result.ok(),
                    };
                }
            }
        });
        let accept =
            tokio::spawn(async move { accept_loop(listener, server_state, stopping).await });
        Ok(Self {
            state,
            endpoint,
            stop,
            accept: Some(accept),
            refresh: Some(refresh),
            nat_refresh: Some(nat_refresh),
            nat_cancellation,
        })
    }
    pub fn endpoint(&self) -> &BridgeEndpoint {
        &self.endpoint
    }
    pub fn check_health(&self) -> Result<()> {
        // Preserve the actual native error before the generic ended-task check.
        self.state.snapshot(SocketTables::default())?;
        if self.accept.as_ref().is_some_and(|task| task.is_finished())
            || self.refresh.as_ref().is_some_and(|task| task.is_finished())
            || self
                .nat_refresh
                .as_ref()
                .is_some_and(|task| task.is_finished())
        {
            return Err(Error::invalid(
                "TUN attribution background task ended unexpectedly.",
            ));
        }
        self.state.inventory.check(clock::milliseconds())
    }
    pub async fn close(&mut self) -> Result<()> {
        let _ = self.stop.send(true);
        self.nat_cancellation.cancel();
        let accept = match self.accept.take() {
            Some(task) => task
                .await
                .map_err(|_| Error::invalid("TUN bridge listener panicked."))
                .and_then(|r| r),
            None => Ok(()),
        };
        let refresh = match self.refresh.take() {
            Some(task) => task
                .await
                .map_err(|_| Error::invalid("TUN attribution refresh panicked."))
                .and_then(|r| r),
            None => Ok(()),
        };
        let nat = match self.nat_refresh.take() {
            Some(mut task) => loop {
                tokio::select! {
                    result=&mut task=>break result.map_err(|_|Error::invalid("NAT refresh panicked.")),
                    // Cancellation can race entry into a COM call. Retry until the
                    // registered reader exits; no COM object leaves its apartment.
                    _=tokio::time::sleep(Duration::from_millis(50))=>self.nat_cancellation.cancel(),
                }
            },
            None => Ok(()),
        };
        accept?;
        refresh?;
        nat
    }
}
impl Drop for TunApplications {
    fn drop(&mut self) {
        let _ = self.stop.send(true);
        self.nat_cancellation.cancel();
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Query {
    network: String,
    source: String,
    source_port: u16,
    destination: String,
    destination_port: u16,
    #[serde(default)]
    include_application_proof: bool,
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum BatchMode {
    FirstPass,
    Retry,
    CheckClosed,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Batch {
    #[serde(default)]
    reuse: bool,
    #[serde(default)]
    udp: Vec<(String, u16, String, u16)>,
    #[serde(default)]
    tcp: Vec<(String, u16, String, u16)>,
    #[serde(default, rename = "firstPass")]
    first_pass: bool,
    #[serde(default, rename = "checkClosed")]
    check_closed: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ResolverQuery {
    listener: std::net::SocketAddr,
    tcp: bool,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum Request {
    Single(Query),
    Batch(Batch),
    Resolver(ResolverQuery),
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct AuthenticatedRequest {
    nonce: String,
    payload: String,
    auth: String,
}

const AUTHENTICATION_KEY_DOMAIN: &[u8] = b"wayrill-tun-attribution-key-v1\0";
const REQUEST_AUTH_DOMAIN: &[u8] = b"wayrill-tun-attribution-request-v1\0";
const RESPONSE_AUTH_DOMAIN: &[u8] = b"wayrill-tun-attribution-response-v1\0";

fn hmac_sha256(secret: &[u8; 32], domain: &[u8], fields: &[&[u8]]) -> [u8; 32] {
    const BLOCK_SIZE: usize = 64;
    let mut inner_pad = [0x36; BLOCK_SIZE];
    let mut outer_pad = [0x5c; BLOCK_SIZE];
    for (index, byte) in secret.iter().enumerate() {
        inner_pad[index] ^= byte;
        outer_pad[index] ^= byte;
    }
    let mut digest = Sha256::new();
    digest.update(inner_pad);
    digest.update(domain);
    for field in fields {
        digest.update(*field);
    }
    let inner = digest.finalize();
    let mut digest = Sha256::new();
    digest.update(outer_pad);
    digest.update(inner);
    let output = digest.finalize();
    let mut result = [0; 32];
    result.copy_from_slice(&output);
    result
}

fn decode_hex_32(value: &str) -> Option<[u8; 32]> {
    let bytes: &[u8; 64] = value.as_bytes().try_into().ok()?;
    if !bytes.iter().all(u8::is_ascii_hexdigit) {
        return None;
    }
    let digit = |byte: u8| {
        if byte.is_ascii_digit() {
            byte - b'0'
        } else {
            byte.to_ascii_lowercase() - b'a' + 10
        }
    };
    Some(std::array::from_fn(|i| {
        (digit(bytes[2 * i]) << 4) | digit(bytes[2 * i + 1])
    }))
}

fn constant_time_eq(left: &[u8; 32], right: &[u8; 32]) -> bool {
    left.iter()
        .zip(right)
        .fold(0u8, |difference, (left, right)| difference | (left ^ right))
        == 0
}

struct RequestProof {
    key: [u8; 32],
    nonce: [u8; 32],
    request_auth: [u8; 32],
}

impl RequestProof {
    async fn reply(&self, stream: &mut TcpStream, payload: &[u8]) -> Result<()> {
        let mut authenticated = Vec::with_capacity(payload.len() + 96);
        self.append_response(&mut authenticated, payload);
        stream.write_all(&authenticated).await?;
        Ok(())
    }

    fn append_response(&self, output: &mut Vec<u8>, payload: &[u8]) {
        let auth = hmac_sha256(
            &self.key,
            RESPONSE_AUTH_DOMAIN,
            &[&self.nonce, &self.request_auth, payload],
        );
        output.extend_from_slice(b"{\"payload\":");
        output.extend_from_slice(payload);
        output.extend_from_slice(b",\"auth\":\"");
        const HEX: &[u8; 16] = b"0123456789abcdef";
        output.reserve(auth.len() * 2 + 3);
        for byte in auth {
            output.push(HEX[usize::from(byte >> 4)]);
            output.push(HEX[usize::from(byte & 15)]);
        }
        output.extend_from_slice(b"\"}\n");
    }
}

fn query_flow(
    protocol: u8,
    source: &str,
    source_port: u16,
    target: &str,
    target_port: u16,
) -> Result<Flow> {
    if source_port == 0 || target_port == 0 {
        return Err(Error::invalid("Invalid TUN query port."));
    }
    Ok(Flow {
        protocol,
        local: address(source).ok_or_else(|| Error::invalid("Invalid TUN source address."))?,
        local_port: source_port,
        remote: address(target)
            .ok_or_else(|| Error::invalid("Invalid TUN destination address."))?,
        remote_port: target_port,
    })
}

fn address(value: &str) -> Option<Address> {
    let (text, scope) = match value.rsplit_once('%') {
        Some((ip, scope)) => (ip, scope.parse::<u32>().ok()?),
        None => (value, 0),
    };
    let ip = text.parse::<IpAddr>().ok()?;
    match ip {
        IpAddr::V4(_) if value.contains('%') => None,
        IpAddr::V6(ip) => Some(Address {
            ip: ip
                .to_ipv4_mapped()
                .map(IpAddr::V4)
                .unwrap_or(IpAddr::V6(ip)),
            scope: if ip.to_ipv4_mapped().is_some() {
                0
            } else {
                scope
            },
        }),
        _ => Some(Address { ip, scope }),
    }
}
const REQUEST_SLOTS: usize = 32;
const AUTHENTICATION_SLOTS: usize = REQUEST_SLOTS * 2;
const AUTHENTICATION_TIMEOUT: Duration = Duration::from_millis(250);
const REQUEST_TIMEOUT: Duration = Duration::from_millis(1800);

const IDLE_TIMEOUT: Duration = Duration::from_secs(10);

// Idle workers must never hold an authentication or a lookup permit.
struct BridgeLimits {
    authenticating: Semaphore,
    requests: Semaphore,
    idle: Semaphore,
}

async fn authenticate(
    stream: &mut BufReader<TcpStream>,
    key: [u8; 32],
) -> Result<(Request, RequestProof)> {
    let mut bytes = Vec::with_capacity(1024);
    // Limit one frame, not the lifetime of the connection.
    stream
        .take(128 * 1024)
        .read_until(b'\n', &mut bytes)
        .await?;
    if bytes.last() != Some(&b'\n') {
        return Err(Error::invalid("Incomplete or oversized TUN query."));
    }
    let envelope = serde_json::from_slice::<AuthenticatedRequest>(&bytes)?;
    let nonce =
        decode_hex_32(&envelope.nonce).ok_or_else(|| Error::invalid("Invalid TUN query nonce."))?;
    let request_auth = decode_hex_32(&envelope.auth)
        .ok_or_else(|| Error::invalid("Invalid TUN query authentication."))?;
    let expected = hmac_sha256(
        &key,
        REQUEST_AUTH_DOMAIN,
        &[&nonce, envelope.payload.as_bytes()],
    );
    if !constant_time_eq(&request_auth, &expected) {
        return Err(Error::invalid("Invalid TUN query authentication."));
    }
    let request = serde_json::from_str::<Request>(&envelope.payload)?;
    match &request {
        Request::Single(_) | Request::Resolver(_) if envelope.payload.len() > 1024 => {
            return Err(Error::invalid("TUN query exceeds capacity."));
        }
        Request::Batch(batch)
            if batch.check_closed && (batch.first_pass || !batch.tcp.is_empty()) =>
        {
            return Err(Error::invalid(
                "Only local UDP bindings can be checked for closure.",
            ));
        }
        Request::Batch(batch)
            if !matches!(
                (batch.udp.len(), batch.tcp.len()),
                (1..=512, 0) | (0, 1..=512)
            ) =>
        {
            return Err(Error::invalid(
                "Expected a single protocol and 1 to 512 ownership queries.",
            ));
        }
        _ => {}
    }
    Ok((
        request,
        RequestProof {
            key,
            nonce,
            request_auth,
        },
    ))
}

async fn serve_request(
    stream: &mut TcpStream,
    state: &State,
    request: Request,
    proof: RequestProof,
    allow_reuse: bool,
) -> Result<bool> {
    let query = match request {
        Request::Single(query) => query,
        Request::Resolver(query) => {
            let key = tokio::task::spawn_blocking(move || {
                native::owners::resolver_owner(query.listener, query.tcp)
            })
            .await
            .map_err(|_| Error::invalid("Resolver ownership lookup failed."))??;
            let response = serde_json::to_vec(&key.map(|key| SocketOwner {
                pid: key.pid,
                started: key.started,
                endpoint: 0,
            }))?;
            proof.reply(stream, &response).await?;
            return Ok(false);
        }
        Request::Batch(batch) => {
            let (protocol, entries) = if batch.tcp.is_empty() {
                (17, batch.udp)
            } else {
                (6, batch.tcp)
            };
            let count = entries.len();
            let flows: Vec<_> = entries
                .into_iter()
                .enumerate()
                .filter_map(|(index, (source, port, target, target_port))| {
                    query_flow(protocol, &source, port, &target, target_port)
                        .ok()
                        .map(|flow| (index, flow))
                })
                .collect();
            let mode = if batch.check_closed {
                BatchMode::CheckClosed
            } else if batch.first_pass {
                BatchMode::FirstPass
            } else {
                BatchMode::Retry
            };
            let reuse = allow_reuse && batch.reuse && flows.len() == count;
            return state.serve_batch(flows, stream, mode, &proof, reuse).await;
        }
    };
    let protocol = match query.network.as_str() {
        "tcp" => 6,
        "udp" => 17,
        _ => return Err(Error::invalid("Invalid TUN query protocol.")),
    };
    let flow = query_flow(
        protocol,
        &query.source,
        query.source_port,
        &query.destination,
        query.destination_port,
    )?;
    let mut result = state.find(flow).await.inspect_err(|error| {
        // Only authenticated, valid ownership requests reach this point.
        // Bound repeated reports; never log the secret or destinations.
        state.log_rejection(error);
    })?;
    if !query.include_application_proof {
        result.application_proof = None;
        result.socket_owner = None;
    }
    let mut response = serde_json::to_vec(&result)?;
    // Keep diagnostics within both the private reply and Xray log readers.
    // Oversized evidence must never prevent dispatch.
    if response.len() >= 4096 {
        result.application_proof = None;
        response = serde_json::to_vec(&result)?;
    }
    proof.reply(stream, &response).await?;
    Ok(false)
}

async fn serve(
    stream: TcpStream,
    state: Arc<State>,
    key: [u8; 32],
    limits: Arc<BridgeLimits>,
    mut arrived: Instant,
) {
    let mut reader = BufReader::new(stream);
    loop {
        // A connection authenticates no future requests. Each batch starts
        // its own deadline and obtains a fresh observation in serve_batch.
        let authenticate_frame = async {
            let admission = limits.authenticating.acquire().await.ok()?;
            let (query, proof) = authenticate(&mut reader, key).await.ok()?;
            Some((admission, query, proof))
        };
        let Ok(Some((admission, request, proof))) =
            timeout_at(arrived + AUTHENTICATION_TIMEOUT, authenticate_frame).await
        else {
            return;
        };
        // Reserve space before promising reuse. A busy bridge can still
        // serve a one-shot batch without retaining another idle socket.
        let idle = limits.idle.try_acquire().ok();
        let process = async {
            let Ok(_slot) = limits.requests.acquire().await else {
                return false;
            };
            drop(admission);
            serve_request(reader.get_mut(), &state, request, proof, idle.is_some())
                .await
                .unwrap_or(false)
        };
        if !matches!(
            timeout_at(arrived + REQUEST_TIMEOUT, process).await,
            Ok(true)
        ) {
            return;
        }
        match tokio::time::timeout(IDLE_TIMEOUT, reader.fill_buf()).await {
            Ok(Ok(bytes)) if !bytes.is_empty() => arrived = Instant::now(),
            _ => return,
        }
    }
}

async fn accept_loop(
    listener: TcpListener,
    state: Arc<State>,
    mut stopping: watch::Receiver<bool>,
) -> Result<()> {
    if *stopping.borrow() {
        return Ok(());
    }
    let key = hmac_sha256(&state.secret, AUTHENTICATION_KEY_DOMAIN, &[]);
    let limits = Arc::new(BridgeLimits {
        authenticating: Semaphore::new(AUTHENTICATION_SLOTS),
        requests: Semaphore::new(REQUEST_SLOTS),
        idle: Semaphore::new(REQUEST_SLOTS),
    });
    let mut clients = JoinSet::new();
    let result = async {
        loop {
            let (stream, _) = tokio::select! {
                biased;
                _ = stopping.changed() => break,
                Some(result) = clients.join_next() => {
                    result.map_err(|_| Error::invalid("TUN bridge client panicked."))?;
                    continue;
                },
                result = listener.accept(), if clients.len() < AUTHENTICATION_SLOTS + 2 * REQUEST_SLOTS => result?,
            };
            clients.spawn(serve(stream, state.clone(), key, limits.clone(), Instant::now()));
        }
        Ok::<_, Error>(())
    }
    .await;
    if let Err(error) = &result {
        state.fail(error.clone());
    }
    clients.shutdown().await;
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(value: &[u8]) -> String {
        value.iter().map(|byte| format!("{byte:02x}")).collect()
    }

    #[test]
    fn watchdog_distinguishes_idle_inventory_from_failure_under_demand() {
        let inventory = InventoryProgress::default();
        inventory.completed.store(20_000, Ordering::Release);
        assert!(inventory.check(20_000).is_ok());
        assert!(inventory.check(30_000).is_err());

        for now in [31_000, 35_000, 39_000] {
            inventory.completed.store(now, Ordering::Release);
            inventory.requested.store(now, Ordering::Release);
            assert!(inventory.check(now).is_ok());
        }
        inventory.completed.store(41_000, Ordering::Release);
        inventory.requested.store(41_000, Ordering::Release);
        assert!(inventory.check(41_000).is_err());
        inventory.usable.store(41_000, Ordering::Release);
        assert!(inventory.check(41_000).is_ok());
    }

    #[tokio::test]
    async fn a_failed_idle_read_withdraws_ownership_until_a_full_retry_succeeds() {
        let state = lifecycle_state();
        let (ready, started) = oneshot::channel();
        let (retrying, retry_started) = oneshot::channel();
        let (resume, resumed) = std::sync::mpsc::channel();
        let (stop, mut stopping) = watch::channel(false);
        let worker_state = state.clone();
        let runtime = tokio::runtime::Handle::current();
        let worker = tokio::task::spawn_blocking(move || {
            let snapshot = || {
                AttributionSnapshot::new(&[], &[], |_, _| unreachable!(), clock::milliseconds())
                    .map(Some)
            };
            let mut retrying = Some(retrying);
            let mut reads = 0;
            observe_inventory(
                &worker_state,
                &mut stopping,
                &runtime,
                &mut Some(ready),
                |read| {
                    reads += 1;
                    match reads {
                        1 => {
                            assert!(matches!(
                                read,
                                InventoryRead::Ownership {
                                    tables: SocketTables::ALL,
                                    ports: None,
                                    flush: true
                                }
                            ));
                            snapshot()
                        }
                        2 => {
                            assert!(matches!(read, InventoryRead::Maintenance));
                            Err(Error(
                                "Native inventory changed".into(),
                                Some(ERROR_BAD_LENGTH as i32),
                            ))
                        }
                        3 => {
                            assert!(matches!(
                                read,
                                InventoryRead::Ownership {
                                    tables: SocketTables::ALL,
                                    ports: None,
                                    flush: true
                                }
                            ));
                            retrying.take().unwrap().send(()).unwrap();
                            resumed.recv_timeout(Duration::from_secs(2)).unwrap();
                            snapshot()
                        }
                        _ => Ok(None),
                    }
                },
            )
        });
        started.await.unwrap().unwrap();
        let old = state.snapshot(SocketTables::ALL).unwrap().unwrap();
        state.changed.notify_one();
        tokio::time::timeout(Duration::from_secs(2), retry_started)
            .await
            .unwrap()
            .unwrap();
        assert!(state.snapshot(SocketTables::ALL).unwrap().is_none());
        resume.send(()).unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            loop {
                let ready = state.snapshot_ready.notified();
                if let Some(current) = state.snapshot(SocketTables::ALL).unwrap() {
                    assert!(!Arc::ptr_eq(&old, &current));
                    break;
                }
                ready.await;
            }
        })
        .await
        .unwrap();
        stop.send(true).unwrap();
        worker.await.unwrap().unwrap();
    }

    #[test]
    fn both_matched_and_unmatched_tun_identities_verify_the_process_generation() {
        let key = ProcessKey {
            pid: 100,
            started: 1000,
        };
        let mut decision = Decision::new(Kind::Unselected);
        decision.process = Some(key);
        assert_eq!(
            identity_for(decision.clone(), "0", |_| Some(key))
                .unwrap()
                .mask,
            "0"
        );
        assert!(identity_for(decision.clone(), "0", |_| Some(ProcessKey {
            pid: 100,
            started: 1100
        }))
        .is_none());
        assert!(identity_for(decision.clone(), "0", |_| None).is_none());
        decision.kind = Kind::Selected;
        decision.mask = Some(Arc::from("1"));
        assert_eq!(
            identity_for(decision.clone(), "0", |_| Some(key))
                .unwrap()
                .mask,
            "1"
        );
        assert!(identity_for(decision, "0", |_| None).is_none());
        assert!(
            identity_for(Decision::new(Kind::Unresolved), "0", |_| panic!(
                "must not query an unresolved process"
            ))
            .is_none()
        );
        let accepted = Decision::new(Kind::Unselected);
        assert_eq!(
            identity_for(accepted, "0", |_| panic!(
                "accepted/kernel traffic has no process key"
            ))
            .unwrap()
            .mask,
            "0"
        );
    }

    #[tokio::test]
    async fn only_explicit_ambiguity_can_return_the_reserved_identity() {
        let flow = Flow {
            protocol: 17,
            local: address("10.90.0.1").unwrap(),
            local_port: 50500,
            remote: address("203.0.113.5").unwrap(),
            remote_port: 443,
        };
        let rows = [1, 2].map(|pid| crate::attribution::OwnerRow {
            local: flow.local,
            port: flow.local_port,
            remote: None,
            remote_port: 0,
            pid,
            module: None,
            udp_bound: 0,
            state: 0,
        });
        let snapshot = || {
            Arc::new(
                AttributionSnapshot::new(
                    &[],
                    &rows,
                    |pid, _| {
                        Ok(Decision::new(if pid == 1 {
                            Kind::Selected
                        } else {
                            Kind::Unselected
                        }))
                    },
                    clock::milliseconds(),
                )
                .unwrap(),
            )
        };
        assert_eq!(snapshot().find(flow).unwrap().kind, Kind::Ambiguous);
        let mut state = lifecycle_state();
        // A second query must wait for its own observation even on the same clock tick.
        let lookup = |state: Arc<State>| async move {
            let (result, ()) = tokio::join!(state.find(flow), async {
                state.ownership_changed.notified().await;
                state.take_requests().unwrap();
                state
                    .publish(Published::Observing(SocketTables::ALL, snapshot()))
                    .unwrap();
            });
            result
        };
        assert!(lookup(state.clone())
            .await
            .err()
            .unwrap()
            .to_string()
            .contains("Ambiguous TUN flow ownership"));
        Arc::get_mut(&mut state).unwrap().ambiguous_mask = Some("2".into());
        let identity = lookup(state.clone()).await.unwrap();
        assert_eq!(identity.mask, "2");
        assert!(identity.origin.is_none());
        state.fail(Error::invalid("observer failed"));
        assert!(state
            .find(flow)
            .await
            .err()
            .unwrap()
            .to_string()
            .contains("observer failed"));
    }
    #[test]
    fn ambiguity_identity_cannot_collide_or_exceed_the_private_core_width() {
        let input = || serde_json::json!({"predicates":[],"masks":["0"]});
        for mask in ["", "0", "00", "G", "f;", &"1".repeat(193)] {
            let mut value = input();
            value["ambiguousMask"] = serde_json::json!(mask);
            assert!(
                serde_json::from_value::<TunInput>(value)
                    .unwrap()
                    .policy()
                    .is_err(),
                "{mask}"
            );
        }
        let mut value = input();
        value["ambiguousMask"] = serde_json::json!("1");
        let (_, zero) = serde_json::from_value::<TunInput>(value)
            .unwrap()
            .policy()
            .unwrap();
        assert_eq!(zero, "0");
    }
    #[test]
    fn rejection_reports_are_bounded_and_count_suppressed_failures() {
        let reports = Rejections::default();
        assert_eq!(reports.record(100), Some(1));
        assert_eq!(reports.record(101), None);
        assert_eq!(reports.record(10_099), None);
        assert_eq!(reports.record(10_100), Some(3));
        assert_eq!(reports.record(10_101), None);
    }
    #[test]
    fn nat_requires_a_successful_complete_inventory_started_after_arrival() {
        let flow = Flow {
            protocol: 6,
            local: address("10.90.0.1").unwrap(),
            local_port: 50000,
            remote: address("203.0.113.1").unwrap(),
            remote_port: 443,
        };
        let arrived = ObservationTime::now();
        let started = arrived + Duration::from_millis(1);
        let mut published = NatPublished {
            started: Some(started),
            read_at: 150,
            index: Some(
                NatIndex::new([crate::nat_sessions::Session {
                    external: flow,
                    source: address("172.30.1.2").unwrap(),
                    source_port: 53000,
                    identity: "test/lease".into(),
                }])
                .unwrap(),
            ),
        };
        assert_eq!(
            published.find(flow, arrived, 200).unwrap().unwrap().source,
            "172.30.1.2"
        );
        assert!(published.find(flow, started, 200).unwrap().is_none());
        assert!(published.find(flow, arrived, 651).unwrap().is_none());
        published.index = None;
        assert!(published.find(flow, arrived, 200).unwrap().is_none());
    }
    #[test]
    fn unresolved_local_socket_is_not_a_forwarded_client() {
        let local = address("10.90.0.1").unwrap();
        let remote = address("203.0.113.1").unwrap();
        let flow = Flow {
            protocol: 6,
            local,
            local_port: 50000,
            remote,
            remote_port: 443,
        };
        let row = crate::attribution::OwnerRow {
            local,
            port: 50000,
            remote: Some(remote),
            remote_port: 443,
            pid: 123,
            module: None,
            udp_bound: 0,
            state: 5,
        };
        let empty = AttributionSnapshot::new(&[], &[], |_, _| unreachable!(), 100).unwrap();
        let local = AttributionSnapshot::new(
            &[row],
            &[],
            |_, _| Ok(crate::process::Decision::new(Kind::Unresolved)),
            100,
        )
        .unwrap();
        assert!(empty.find(flow).is_none());
        assert_eq!(local.find(flow).unwrap().kind, Kind::Unresolved);
    }
    #[tokio::test]
    async fn skipped_owner_table_cannot_send_local_traffic_to_nat() {
        let state = lifecycle_state();
        let flow = query_flow(6, "::ffff:10.90.0.1", 50000, "203.0.113.1", 443).unwrap();
        let now = clock::milliseconds() + 2000;
        *state.nat.write().unwrap() = NatPublished {
            started: Some(ObservationTime::now() + Duration::from_secs(2)),
            read_at: now,
            index: Some(
                NatIndex::new([crate::nat_sessions::Session {
                    external: flow,
                    source: address("172.30.1.2").unwrap(),
                    source_port: 53000,
                    identity: "test/lease".into(),
                }])
                .unwrap(),
            ),
        };
        let empty =
            Arc::new(AttributionSnapshot::new(&[], &[], |_, _| unreachable!(), now).unwrap());
        let other = SocketTables::table(6, true).union(SocketTables::table(17, false));
        state
            .publish(Published::Observing(other, empty.clone()))
            .unwrap();
        let lookup = state.find(flow);
        tokio::pin!(lookup);
        tokio::select! {
            _ = state.ownership_changed.notified() => {},
            _ = &mut lookup => panic!("unread TCP/IPv4 table treated as empty"),
        }
        let needed = state.take_requests().unwrap().tables;
        assert!(needed == SocketTables::table(6, false));
        let mut partial = AttributionSnapshot::new(&[], &[], |_, _| unreachable!(), now).unwrap();
        let mut ports = SocketPorts::empty();
        ports.add(flow.local_port - 1);
        partial.ports = Some(ports);
        state
            .publish(Published::Observing(needed, Arc::new(partial)))
            .unwrap();
        tokio::select! {
            _ = state.ownership_changed.notified() => {},
            _ = &mut lookup => panic!("unread port treated as absent"),
        }
        assert!(state
            .take_requests()
            .unwrap()
            .ports
            .unwrap()
            .contains(flow.local_port));
        let complete = AttributionSnapshot::new(&[], &[], |_, _| unreachable!(), now).unwrap();
        state
            .publish(Published::Observing(needed, Arc::new(complete)))
            .unwrap();
        assert_eq!(lookup.await.unwrap().origin.unwrap().source, "172.30.1.2");
    }

    #[tokio::test]
    async fn failed_listener_is_unhealthy_even_with_a_cached_snapshot() {
        let (stop, stopping) = watch::channel(false);
        let state = lifecycle_state();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let accept = tokio::spawn(accept_loop(listener, state.clone(), stopping));
        let mut app = TunApplications {
            state,
            endpoint: BridgeEndpoint {
                port: 0,
                secret: String::new(),
                width: 1,
                nat_tag: None,
            },
            stop,
            accept: Some(accept),
            refresh: None,
            nat_refresh: None,
            nat_cancellation: Default::default(),
        };
        app.accept.as_ref().unwrap().abort();
        while !app.accept.as_ref().unwrap().is_finished() {
            tokio::task::yield_now().await;
        }
        assert!(app.check_health().is_err());
        assert!(app.close().await.is_err());
    }
    #[test]
    fn authentication_and_scoped_mapped_addresses_are_strict() {
        assert_eq!(decode_hex_32(&"11".repeat(32)), Some([0x11; 32]));
        assert_eq!(decode_hex_32(&"aB".repeat(32)), Some([0xab; 32]));
        assert!(decode_hex_32(&"1".repeat(63)).is_none());
        assert!(decode_hex_32(&"1".repeat(65)).is_none());
        assert!(decode_hex_32(&"gg".repeat(32)).is_none());
        assert!(decode_hex_32("").is_none());
        let secret = [0x11; 32];
        let authentication_key = hmac_sha256(&secret, AUTHENTICATION_KEY_DOMAIN, &[]);
        let nonce = [0x22; 32];
        let payload = br#"{"network":"tcp"}"#;
        let proof = hmac_sha256(&authentication_key, REQUEST_AUTH_DOMAIN, &[&nonce, payload]);
        assert!(constant_time_eq(
            &proof,
            &hmac_sha256(&authentication_key, REQUEST_AUTH_DOMAIN, &[&nonce, payload])
        ));
        assert!(!constant_time_eq(
            &proof,
            &hmac_sha256(
                &authentication_key,
                REQUEST_AUTH_DOMAIN,
                &[&nonce, br#"{"network":"udp"}"#]
            )
        ));
        assert_eq!(
            address("::ffff:127.2.3.4").unwrap().ip,
            "127.2.3.4".parse::<IpAddr>().unwrap()
        );
        assert_eq!(address("fe80::1%12").unwrap().scope, 12);
        assert!(address("host.example").is_none());
        assert!(address("127.0.0.1%12").is_none());
    }
    fn lifecycle_state() -> Arc<State> {
        Arc::new(State {
            inventory: InventoryProgress::default(),
            rejections: Rejections::default(),
            ambiguous_mask: None,
            published: RwLock::new(Published::default()),
            changed: Arc::new(Notify::new()),
            ownership_changed: Notify::new(),
            pending_read: Mutex::default(),
            snapshot_ready: Notify::new(),
            secret: [0; 32],
            zero: "0".into(),
            nat: RwLock::new(NatPublished::default()),
            nat_changed: Arc::new(Notify::new()),
        })
    }

    #[tokio::test]
    async fn udp_batch_uses_fresh_bindings_and_sends_verified_peers_ahead_of_an_unresolved_one() {
        for mode in [
            BatchMode::FirstPass,
            BatchMode::Retry,
            BatchMode::CheckClosed,
        ] {
            check_mixed_batch(17, mode).await;
        }
    }

    #[tokio::test]
    async fn tcp_batch_cannot_share_an_owner_across_destinations_on_the_same_local_port() {
        check_mixed_batch(6, BatchMode::FirstPass).await;
    }

    fn owner_snapshot(protocol: u8, bind_port: u16, read_at: u64) -> Arc<AttributionSnapshot> {
        use crate::attribution::OwnerRow;
        let local = address("127.0.0.1").unwrap();
        let key = native::processes::read_key(std::process::id()).unwrap();
        let tcp = protocol == 6;
        let rows = [OwnerRow {
            local,
            port: bind_port,
            remote: address("192.0.2.1"),
            remote_port: 53,
            pid: key.pid,
            module: None,
            udp_bound: 1234567,
            state: 5,
        }];
        Arc::new(
            AttributionSnapshot::new(
                if tcp { &rows } else { &[] },
                if tcp { &[] } else { &rows },
                |_, _| {
                    let mut decision = Decision::new(Kind::Unselected);
                    decision.process = Some(key);
                    Ok(decision)
                },
                read_at,
            )
            .unwrap(),
        )
    }

    #[tokio::test]
    async fn reused_connection_rechecks_authentication_and_socket_ownership() {
        let state = lifecycle_state();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let mut client = BufReader::new(
            TcpStream::connect(listener.local_addr().unwrap())
                .await
                .unwrap(),
        );
        let (stop, stopping) = watch::channel(false);
        let server = tokio::spawn(accept_loop(listener, state.clone(), stopping));
        let key = hmac_sha256(&state.secret, AUTHENTICATION_KEY_DOMAIN, &[]);
        let payload =
            r#"{"firstPass":true,"reuse":true,"udp":[["127.0.0.1",12002,"192.0.2.1",53]]}"#;
        let frame = |nonce: u8, sign_with: &[u8; 32]| {
            let auth = hmac_sha256(
                sign_with,
                REQUEST_AUTH_DOMAIN,
                &[&[nonce; 32], payload.as_bytes()],
            );
            let signed =
                serde_json::json!({"nonce":hex(&[nonce;32]),"payload":payload,"auth":hex(&auth)});
            format!("{signed}\n")
        };

        for (nonce, port) in [(1, 12002), (2, 12003)] {
            client
                .get_mut()
                .write_all(frame(nonce, &key).as_bytes())
                .await
                .unwrap();
            tokio::time::timeout(Duration::from_secs(1), state.ownership_changed.notified())
                .await
                .unwrap();
            let request = state.take_requests().unwrap();
            state
                .publish(Published::Observing(
                    request.tables,
                    owner_snapshot(17, port, clock::milliseconds() + 1),
                ))
                .unwrap();
            let mut line = String::new();
            tokio::time::timeout(Duration::from_secs(1), client.read_line(&mut line))
                .await
                .unwrap()
                .unwrap();
            let response: serde_json::Value = serde_json::from_str(&line).unwrap();
            let reply = &response["payload"];
            assert_eq!(reply["reuse"], true);
            if nonce == 1 {
                assert_eq!(reply["identity"]["socketOwner"]["pid"], std::process::id());
            } else {
                assert_eq!(
                    reply,
                    &serde_json::json!({"index":0,"pending":true,"reuse":true})
                );
            }
        }
        client
            .get_mut()
            .write_all(frame(3, &[1; 32]).as_bytes())
            .await
            .unwrap();
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(1), client.read(&mut [0]))
                .await
                .unwrap()
                .unwrap(),
            0
        );
        assert!(state.take_requests().unwrap().tables == SocketTables::default());
        stop.send(true).unwrap();
        server.await.unwrap().unwrap();
    }

    async fn check_mixed_batch(protocol: u8, mode: BatchMode) {
        let first_pass = mode == BatchMode::FirstPass;
        let state = lifecycle_state();
        let tcp = protocol == 6;
        let key = native::processes::read_key(std::process::id()).unwrap();
        state
            .publish(Published::Observing(
                SocketTables::ALL,
                owner_snapshot(protocol, 12001, 0),
            ))
            .unwrap();
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let mut client = TcpStream::connect(listener.local_addr().unwrap())
            .await
            .unwrap();
        let (stop, stopping) = watch::channel(false);
        let server = tokio::spawn(accept_loop(listener, state.clone(), stopping));
        let payload = serde_json::json!({
            "firstPass": first_pass,
            "checkClosed": mode == BatchMode::CheckClosed,
            (if tcp {"tcp"} else {"udp"}): [
                ["127.0.0.1", 0, "192.0.2.1", 53],
                ["::1", 12001, "2001:db8::1", 53],
                ["127.0.0.1", 12002, "192.0.2.1", 53],
                ["127.0.0.1", 12002, "192.0.2.2", 443]
            ]
        })
        .to_string();
        let nonce = [0x22; 32];
        let authentication_key = hmac_sha256(&[0; 32], AUTHENTICATION_KEY_DOMAIN, &[]);
        let request_auth = hmac_sha256(
            &authentication_key,
            REQUEST_AUTH_DOMAIN,
            &[&nonce, payload.as_bytes()],
        );
        let request = serde_json::json!({
            "nonce": hex(&nonce),
            "payload": payload,
            "auth": hex(&request_auth),
        });
        let frame = format!("{request}\n");
        let (first, rest) = frame.as_bytes().split_at(frame.len() / 2);
        client.write_all(first).await.unwrap();
        tokio::task::yield_now().await;
        client.write_all(rest).await.unwrap();
        tokio::time::timeout(Duration::from_secs(1), state.ownership_changed.notified())
            .await
            .unwrap();
        let request = state.take_requests().unwrap();
        let requested = request.tables;
        let ports = request.ports.unwrap();
        assert!(ports.contains(12001) && ports.contains(12002) && !ports.contains(12003));
        assert!(
            requested
                == SocketTables::table(protocol, false).union(SocketTables::table(protocol, true))
        );
        // A concurrent scan can publish the right address families but only
        // some of our ports. It cannot finish a first pass or prove closure.
        let mut partial = owner_snapshot(protocol, 12002, clock::milliseconds());
        let mut subset = SocketPorts::empty();
        subset.add(12002);
        Arc::get_mut(&mut partial).unwrap().ports = Some(subset);
        state
            .publish(Published::Observing(requested, partial))
            .unwrap();
        tokio::time::timeout(Duration::from_secs(1), state.ownership_changed.notified())
            .await
            .expect("the missing port must be observed in the same pass");
        assert!(state
            .take_requests()
            .unwrap()
            .ports
            .unwrap()
            .contains(12001));
        state
            .publish(Published::Observing(
                requested,
                owner_snapshot(protocol, 12002, clock::milliseconds() + 1),
            ))
            .unwrap();
        // The fixture knows every valid reply. Check the authenticated wire
        // bytes directly, bounding each read by the expected frame size.
        let mut expect_reply = async |payload: &str| {
            let auth = hex(&hmac_sha256(
                &authentication_key,
                RESPONSE_AUTH_DOMAIN,
                &[&nonce, &request_auth, payload.as_bytes()],
            ));
            let expected = format!("{{\"payload\":{payload},\"auth\":\"{auth}\"}}\n");
            let mut actual = vec![0; expected.len()];
            tokio::time::timeout(Duration::from_millis(500), client.read_exact(&mut actual))
                .await
                .expect("verified replies must not wait for an unresolved owner")
                .unwrap();
            assert_eq!(actual, expected.as_bytes());
        };
        if mode == BatchMode::CheckClosed {
            expect_reply("[1]").await;
        } else {
            if first_pass {
                expect_reply(r#"{"index":1,"pending":true}"#).await;
            }
            let endpoint = if tcp { 0 } else { 1234567 };
            let owner = format!(
                r#"{{"pid":{},"started":{},"endpoint":{endpoint}}}"#,
                key.pid, key.started
            );
            let identity = format!(r#"{{"mask":"0","socketOwner":{owner}}}"#);
            expect_reply(&format!(r#"{{"index":2,"identity":{identity}}}"#)).await;
            if tcp {
                expect_reply(r#"{"index":3,"pending":true}"#).await;
            } else {
                expect_reply(&format!(r#"{{"index":3,"identity":{identity}}}"#)).await;
            }
        }
        if mode != BatchMode::Retry {
            let count = tokio::time::timeout(Duration::from_secs(1), client.read(&mut [0]))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(count, 0, "unexpected trailing batch response");
        }
        stop.send(true).unwrap();
        server.await.unwrap().unwrap();
    }
    #[tokio::test]
    async fn reported_runtime_fault_does_not_become_a_retirement_failure() {
        let (stop, _) = watch::channel(false);
        let state = lifecycle_state();
        state.fail(Error::invalid("Original observer fault"));
        let mut app = TunApplications {
            state,
            endpoint: BridgeEndpoint {
                port: 0,
                secret: String::new(),
                width: 1,
                nat_tag: None,
            },
            stop,
            accept: None,
            refresh: Some(tokio::spawn(async { Ok(()) })),
            nat_refresh: None,
            nat_cancellation: Default::default(),
        };
        assert!(app
            .check_health()
            .unwrap_err()
            .to_string()
            .contains("Original observer fault"));
        app.close().await.unwrap();
        app.close().await.unwrap();
    }

    #[tokio::test]
    async fn cleanup_error_is_not_hidden_by_an_earlier_runtime_fault() {
        let (stop, _) = watch::channel(false);
        let state = lifecycle_state();
        state.fail(Error::invalid("Original observer fault"));
        let mut app = TunApplications {
            state,
            endpoint: BridgeEndpoint {
                port: 0,
                secret: String::new(),
                width: 1,
                nat_tag: None,
            },
            stop,
            accept: None,
            refresh: Some(tokio::spawn(async {
                Err(Error::invalid("Observer release failed"))
            })),
            nat_refresh: None,
            nat_cancellation: Default::default(),
        };
        assert!(app
            .close()
            .await
            .unwrap_err()
            .to_string()
            .contains("Observer release failed"));
    }
    #[tokio::test]
    async fn terminated_nat_task_is_unhealthy_and_is_joined() {
        let (stop, _) = watch::channel(false);
        let mut app = TunApplications {
            state: lifecycle_state(),
            endpoint: BridgeEndpoint {
                port: 0,
                secret: String::new(),
                width: 1,
                nat_tag: None,
            },
            stop,
            accept: None,
            refresh: None,
            nat_refresh: Some(tokio::spawn(async { panic!("injected NAT failure") })),
            nat_cancellation: Default::default(),
        };
        while !app.nat_refresh.as_ref().unwrap().is_finished() {
            tokio::task::yield_now().await;
        }
        assert!(app.check_health().is_err());
        assert!(app.close().await.is_err());
        assert!(app.close().await.is_ok());
    }
    #[tokio::test]
    async fn already_stopped_listener_releases_its_socket() {
        let (_stop, stopping) = watch::channel(true);
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::time::timeout(
            Duration::from_millis(300),
            accept_loop(listener, lifecycle_state(), stopping),
        )
        .await
        .unwrap()
        .unwrap();
        let _replacement = TcpListener::bind(address).await.unwrap();
    }
    #[tokio::test]
    async fn stop_drains_connected_attribution_clients() {
        let state = lifecycle_state();
        let (stop, stopping) = watch::channel(false);
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(accept_loop(listener, state, stopping));
        let mut clients = Vec::new();
        for _ in 0..32 {
            clients.push(TcpStream::connect(address).await.unwrap());
        }
        tokio::task::yield_now().await;
        stop.send(true).unwrap();
        tokio::time::timeout(Duration::from_secs(1), task)
            .await
            .unwrap()
            .unwrap()
            .unwrap();
        for mut client in clients {
            let mut b = [0];
            assert!(!matches!(
                tokio::time::timeout(Duration::from_millis(300), client.read(&mut b)).await,
                Err(_) | Ok(Ok(1..))
            ));
        }
        let _replacement = TcpListener::bind(address).await.unwrap();
    }
}
