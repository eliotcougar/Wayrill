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
};

pub fn merge(first: Decision, second: Decision) -> Decision {
    if first == second {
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
    pub port: u16,
    pub remote: Option<Address>,
    pub remote_port: u16,
    pub pid: u32,
    pub module: Option<String>,
    pub state: u32,
}
pub struct AttributionSnapshot {
    tcp: HashMap<Flow, Decision>,
    udp: HashMap<(Address, u16), Decision>,
    pub read_at: u64,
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
            let decision = decide(row.pid, row.module.as_deref())?;
            udp_index
                .entry((row.local, row.port))
                .and_modify(|old| *old = merge(old.clone(), decision.clone()))
                .or_insert(decision);
        }
        Ok(Self {
            tcp: tcp_index,
            udp: udp_index,
            read_at,
        })
    }
    pub fn is_fresh(&self, now: u64, arrived: u64) -> bool {
        self.read_at >= arrived && now.saturating_sub(self.read_at) <= 500
    }
    /// Presence is separate from identity. An unresolved local socket cannot be
    /// assigned to a translated client.
    pub fn find(&self, flow: Flow) -> Option<Decision> {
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
