// SPDX-License-Identifier: GPL-3.0-only
use crate::{
    address::Address,
    packet::Flow,
    process::{Decision, Kind},
    Error, Result,
};
use std::{
    collections::HashMap,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    time::Instant,
};

/// Windows reports each transport and address family separately. Query flows
/// have already normalized IPv4-mapped addresses to the IPv4 family.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct SocketTables(pub u8);
impl SocketTables {
    pub const ALL: Self = Self(0b1111);

    pub fn for_flow(flow: Flow) -> Self {
        Self::table(flow.protocol, flow.local.ip.is_ipv6())
    }

    pub fn table(protocol: u8, ipv6: bool) -> Self {
        match (protocol, ipv6) {
            (6, false) => Self(1),
            (6, true) => Self(2),
            (17, false) => Self(4),
            (17, true) => Self(8),
            _ => unreachable!("only TCP and UDP have ownership queries"),
        }
    }

    pub fn contains(self, other: Self) -> bool {
        self.0 & other.0 == other.0
    }

    pub fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }
}

pub fn merge(mut first: Decision, second: Decision) -> Decision {
    if first == second {
        // Equal policy decisions need not identify one particular socket.
        first.udp_bound = 0;
        return first;
    }
    Decision::new(
        if matches!(first.kind, Kind::Selected | Kind::Ambiguous)
            || matches!(second.kind, Kind::Selected | Kind::Ambiguous)
        {
            Kind::Ambiguous
        } else if first.kind == Kind::Unresolved || second.kind == Kind::Unresolved {
            Kind::Unresolved
        } else {
            Kind::Unselected
        },
    )
}
#[derive(Clone, Debug)]
pub struct OwnerRow {
    pub local: Address,
    pub udp_bound: u64,
    pub port: u16,
    pub remote: Option<Address>,
    pub remote_port: u16,
    pub pid: u32,
    pub module: Option<String>,
    pub state: u32,
}
// A single bit set covers the union of ports requested across protocols and
// families. Keep every listener, wildcard, remote tuple and conflicting PID
// on those ports. The full tuple still determines ownership.
pub(crate) struct SocketPorts([u64; 1024]);
impl SocketPorts {
    pub fn empty() -> Box<Self> {
        Box::new(Self([0; 1024]))
    }
    pub fn add(&mut self, port: u16) {
        self.0[usize::from(port / 64)] |= 1 << (port % 64);
    }
    pub fn contains(&self, port: u16) -> bool {
        self.0[usize::from(port / 64)] & (1 << (port % 64)) != 0
    }
}

pub struct AttributionSnapshot {
    tcp: HashMap<Flow, Decision>,
    udp: HashMap<(Address, u16), Decision>,
    pub read_at: u64,
    pub(crate) started: Instant,
    pub(crate) ports: Option<Box<SocketPorts>>,
}
impl AttributionSnapshot {
    pub fn new(
        tcp: &[OwnerRow],
        udp: &[OwnerRow],
        mut decide: impl FnMut(u32, Option<&str>) -> Result<Decision>,
        read_at: u64,
    ) -> Result<Self> {
        let listeners: Vec<_> = tcp.iter().filter(|r| r.state == 2).collect();
        let mut tcp_index: HashMap<Flow, Decision> = HashMap::new();
        for row in tcp.iter().filter(|r| r.state != 2) {
            let flow = Flow {
                protocol: 6,
                local: row.local,
                local_port: row.port,
                remote: row
                    .remote
                    .ok_or_else(|| Error::invalid("Missing TCP owner remote address."))?,
                remote_port: row.remote_port,
            };
            let decision = if matches!(row.state, 4 | 5 | 8)
                && listeners.iter().any(|l| {
                    l.pid == row.pid && l.port == row.port && matches_address(l.local, row.local)
                }) {
                Decision::new(Kind::Unselected)
            } else {
                decide(row.pid, row.module.as_deref())?
            };
            tcp_index
                .entry(flow)
                .and_modify(|old| *old = merge(old.clone(), decision.clone()))
                .or_insert(decision);
        }
        let mut udp_index: HashMap<(Address, u16), Decision> = HashMap::new();
        for row in udp {
            let mut decision = decide(row.pid, row.module.as_deref())?;
            decision.udp_bound = row.udp_bound;
            udp_index
                .entry((row.local, row.port))
                .and_modify(|old| *old = merge(old.clone(), decision.clone()))
                .or_insert(decision);
        }
        Ok(Self {
            tcp: tcp_index,
            udp: udp_index,
            read_at,
            started: Instant::now(),
            ports: None,
        })
    }
    pub fn is_fresh(&self, now: u64, requested: Option<Instant>) -> bool {
        requested.is_none_or(|at| self.started > at) && now.saturating_sub(self.read_at) <= 500
    }
    pub(crate) fn covers(&self, port: u16) -> bool {
        self.ports.as_ref().is_none_or(|ports| ports.contains(port))
    }
    /// Presence is separate from identity. An unresolved local socket cannot be
    /// assigned to a translated client.
    pub fn find(&self, flow: Flow) -> Option<Decision> {
        // An omitted port cannot prove local absence for NAT attribution.
        if !self.covers(flow.local_port) {
            return Some(Decision::new(Kind::Unresolved));
        }
        if flow.protocol == 6 {
            return self.tcp.get(&flow).cloned();
        }
        let exact = self.udp.get(&(flow.local, flow.local_port)).cloned();
        let any = Address {
            ip: if flow.local.ip.is_ipv6() {
                IpAddr::V6(Ipv6Addr::UNSPECIFIED)
            } else {
                IpAddr::V4(Ipv4Addr::UNSPECIFIED)
            },
            scope: 0,
        };
        let wildcard = self.udp.get(&(any, flow.local_port)).cloned();
        match (exact, wildcard) {
            (None, b) => b,
            (a, None) => a,
            (Some(a), Some(b)) => Some(merge(a, b)),
        }
    }
}

fn matches_address(socket: Address, packet: Address) -> bool {
    socket.ip.is_ipv6() == packet.ip.is_ipv6()
        && (socket.ip.is_unspecified() && socket.scope == 0
            || socket == packet
            || packet.ip.is_ipv6() && packet.scope != 0 && socket.ip == packet.ip)
}
