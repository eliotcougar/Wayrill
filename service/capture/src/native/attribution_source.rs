// SPDX-License-Identifier: GPL-3.0-only
use super::{
    clock, owners,
    process_events::ProcessEvents,
    processes::{ProcessSnapshot, SharedInventory},
    service_catalog,
};
use crate::{
    attribution::{AttributionSnapshot, SocketPorts, SocketTables},
    policy::SharedPolicy,
    process::{Decision, Kind, ProcessKey, ProcessTree},
    process_decisions::ProcessDecisions,
    services::ServiceSnapshot,
    Error, Result,
};
use std::{collections::HashSet, sync::Arc};
use tokio::sync::Notify;
use windows_sys::Win32::Foundation::{
    ERROR_BAD_LENGTH, ERROR_BUSY, ERROR_INSUFFICIENT_BUFFER, ERROR_RETRY,
};

const ACTIVE_PROCESS_READ_MS: u64 = 1000;
const NEW_OWNER_READ_MS: u64 = 50;
const MISSING_OWNER_READ_MS: u64 = 100;
const IDLE_TUN_PROCESS_READ_MS: u64 = 5000;

pub(crate) fn inventory_retry(error: &Error, attempt: usize) -> Option<std::time::Duration> {
    if !matches!(
        error.os_code().map(|code| code as u32),
        Some(ERROR_BAD_LENGTH | ERROR_BUSY | ERROR_INSUFFICIENT_BUFFER | ERROR_RETRY)
    ) {
        return None;
    }
    [100, 250, 500, 1000, 2000]
        .get(attempt)
        .map(|&milliseconds| std::time::Duration::from_millis(milliseconds))
}

pub struct AttributionSource {
    socket_buffer: Option<super::adapters::NativeBuffer>,
    processes: ProcessSnapshot,
    tree: ProcessTree,
    inventory: Option<Arc<SharedInventory>>,

    process_events: Option<ProcessEvents>,
    last_process_read: u64,
    process_interval_ms: u64,
    last_service_read: u64,

    read_packages: bool,
    services: Option<ServiceSnapshot>,
    service_names: Vec<String>,
}
impl Default for AttributionSource {
    fn default() -> Self {
        Self {
            socket_buffer: None,
            processes: ProcessSnapshot::default(),
            tree: ProcessTree::new(None, []),
            inventory: None,

            process_events: None,
            last_process_read: 0,
            process_interval_ms: ACTIVE_PROCESS_READ_MS,
            last_service_read: 0,

            read_packages: false,
            services: None,
            service_names: Vec::new(),
        }
    }
}
impl AttributionSource {
    pub(crate) fn start_tun(
        &mut self,
        changed: Arc<Notify>,
        inventory: Arc<SharedInventory>,
    ) -> Result<()> {
        if self.process_events.is_some() {
            return Err(Error::invalid("Attribution observation already active."));
        }
        super::observation::enable()?;
        self.process_events = Some(ProcessEvents::open(changed)?);
        self.inventory = Some(inventory);
        self.last_process_read = 0;
        Ok(())
    }
    /// Serial ownership construction. Callers publish only the completed immutable
    /// snapshot, and keep failed native refreshes from authorizing new flows.
    pub(crate) fn read(
        &mut self,
        rules: Option<Arc<SharedPolicy>>,
        excluded: &[ProcessKey],
        tables: SocketTables,
        ports: Option<Box<SocketPorts>>,
        flush: bool,
    ) -> Result<AttributionSnapshot> {
        let started = std::time::Instant::now();
        let read_at = clock::milliseconds();
        self.tree.set_rules(rules.clone(), excluded.iter().copied());
        self.refresh_processes(rules.as_deref(), read_at, flush, self.process_interval_ms)?;
        let sample = |source: &mut Self| {
            source
                .read_sockets(rules.as_deref(), tables, read_at, flush, ports.as_deref())
                .inspect_err(|_| source.last_service_read = 0)
        };
        let mut snapshot = sample(self)?;
        // A new process can own hundreds of destinations before its ETW start
        // arrives. Reconcile once for the entire scan, then re-read the sockets
        // so a new PID generation cannot inherit an earlier socket observation.
        if read_at.saturating_sub(self.last_process_read) >= self.process_interval_ms {
            self.refresh_processes(rules.as_deref(), read_at, false, self.process_interval_ms)?;
            snapshot = sample(self)?;
        }
        snapshot.started = started;
        snapshot.ports = ports;
        Ok(snapshot)
    }

    /// Drain process events and reconcile native identities without enumerating
    /// socket owners. TUN requests require ownership read after their arrival.
    pub fn maintain_tun(&mut self, rules: &SharedPolicy) -> Result<()> {
        // Give a large peer table's scratch space back when demand subsides.
        self.socket_buffer = None;
        // Keep draining ETW on the regular wakeup. Full inventories backstop
        // missing events and expiry; ownership requests still use the active cadence.
        self.refresh_processes(
            Some(rules),
            clock::milliseconds(),
            false,
            IDLE_TUN_PROCESS_READ_MS,
        )
    }

    fn refresh_processes(
        &mut self,
        rules: Option<&SharedPolicy>,
        read_at: u64,
        flush: bool,
        inventory_interval_ms: u64,
    ) -> Result<()> {
        let mut updates = Vec::new();
        let events = self
            .process_events
            .as_ref()
            .map(|events| events.drain(flush))
            .transpose()?;
        let reconcile = events.as_ref().is_some_and(|batch| batch.discontinuity);
        let has_packages = rules.is_some_and(|r| r.has_packages);
        let read_processes = self.process_events.is_none()
            || self.last_process_read == 0
            || read_at.saturating_sub(self.last_process_read) >= inventory_interval_ms
            || flush
            || reconcile
            || has_packages && !self.read_packages;
        if read_processes {
            let observed_at = std::time::Instant::now();
            let inventory = match self.processes.read(has_packages) {
                Ok(inventory) => inventory,
                Err(error) => {
                    // A partial read may already have updated retained handles.
                    // Rebuild the native cache on retry, but keep the ETW evidence
                    // that was drained before the failure.
                    self.processes = ProcessSnapshot::default();
                    self.last_process_read = 0;
                    self.last_service_read = 0;
                    if let Some(shared) = &self.inventory {
                        shared.clear();
                    }

                    if let Some(events) = events {
                        self.tree.ingest(events.items);
                    }
                    return Err(error);
                }
            };
            if let Some(shared) = &self.inventory {
                shared.publish(observed_at, &inventory);
            }
            updates.extend(inventory);
            self.last_process_read = read_at;
            self.process_interval_ms = ACTIVE_PROCESS_READ_MS;
            self.read_packages = has_packages;
        }
        if let Some(events) = events {
            updates.extend(events.items);
        }
        if reconcile {
            // Keep the original observation epoch and proven ancestry. Processes
            // with proven native identity/ancestry can recover without inventing
            // historical event times. Unknown ancestors still fail closed.
            self.last_service_read = 0;

            eprintln!("Process event loss reconciled with a fresh Windows process snapshot.");
        }
        // In the absence of events, the native inventory also maintains expiry.
        if read_processes || !updates.is_empty() {
            // A service can send traffic as soon as it starts. The old SCM
            // snapshot cannot tell us which services a new generation hosts.
            if self.last_service_read != 0
                && updates
                    .iter()
                    .any(|p| p.exited.is_none() && !self.tree.contains(p.key))
            {
                self.last_service_read = 0;
            }
            let started = if read_processes {
                HashSet::new()
            } else {
                // Prove fresh parent lifetimes without waiting for the next full
                // inventory, so new flows can use the verified ancestry sooner.
                updates
                    .iter()
                    .filter(|p| p.exited.is_none())
                    .flat_map(|p| [p.key.pid, p.parent_pid])
                    .filter(|pid| *pid > 4)
                    .collect::<HashSet<_>>()
            };
            self.tree.ingest(updates);
            if read_processes {
                self.processes.reconcile(&mut self.tree);
            } else {
                let observed_at = super::now_filetime();
                for pid in started {
                    if let Some(key) = self.processes.live_key(pid) {
                        self.tree.confirm_alive(key, observed_at);
                    }
                }
            }
            self.tree.refresh(super::now_filetime())?;
        }
        Ok(())
    }

    fn read_sockets(
        &mut self,
        rules: Option<&SharedPolicy>,
        tables: SocketTables,
        read_at: u64,
        flush: bool,
        ports: Option<&SocketPorts>,
    ) -> Result<AttributionSnapshot> {
        if let Some(rules) = rules.filter(|rule| !rule.service_names.is_empty()) {
            let names = &rules.service_names;
            if self.last_service_read == 0
                || read_at.saturating_sub(self.last_service_read) >= 1000
                || flush
                || &self.service_names != names
            {
                self.services = Some(ServiceSnapshot::new(
                    &service_catalog::read()?,
                    self.tree
                        .processes()
                        .filter(|p| self.tree.is_current(p.key)),
                    names,
                ));
                self.service_names.clone_from(names);
                self.last_service_read = read_at;
            }
        } else {
            self.services = None;
            self.service_names.clear();
            self.last_service_read = 0;
        }
        // Preserve the generations paired with the SCM read; rebinding cached
        // service PIDs to the latest process table would misidentify reused IDs.
        let services = self.services.as_ref();
        let mut decisions = ProcessDecisions::new(
            &self.tree,
            self.process_events.as_ref().map_or(0, |e| e.started),
            services,
        );
        let module_hosts = services.filter(|s| s.has_shared_selection());
        let (mut tcp, mut udp) = (Vec::new(), Vec::new());
        for (protocol, rows) in [(6, &mut tcp), (17, &mut udp)] {
            for six in [false, true] {
                if tables.contains(SocketTables::table(protocol, six)) {
                    rows.extend(owners::read(
                        &mut self.socket_buffer,
                        protocol,
                        six,
                        module_hosts,
                        ports,
                    )?);
                }
            }
        }
        AttributionSnapshot::new(
            &tcp,
            &udp,
            |pid, module| {
                if pid <= 4 {
                    Ok(Decision::new(Kind::Unselected))
                } else {
                    let decision = decisions.current(pid, module)?;
                    if ports.is_some()
                        && decision.kind == Kind::Unresolved
                        && !decision.service_pending
                    {
                        // An unseen PID suggests a launch. Inaccessible owners
                        // and incomplete ancestry keep the slower retry budget.
                        let interval = if self.processes.was_present(pid) {
                            MISSING_OWNER_READ_MS
                        } else {
                            NEW_OWNER_READ_MS
                        };
                        self.process_interval_ms = self.process_interval_ms.min(interval);
                    }
                    Ok(decision)
                }
            },
            read_at,
        )
    }
    pub fn close(&mut self) -> Result<()> {
        if let Some(inventory) = self.inventory.take() {
            inventory.clear();
        }
        let processes = self
            .process_events
            .take()
            .map(|mut p| p.close())
            .transpose();
        processes?;
        Ok(())
    }
}
impl Drop for AttributionSource {
    fn drop(&mut self) {
        let _ = self.close();
    }
}
