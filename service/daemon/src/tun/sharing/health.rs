//! Only the live keeper can diagnose or recycle its Windows sharing pair.
//! A successful repair verifies the path's configuration, not Internet access.
use super::{error, handoff, same_private, Manager};
use crate::tun::{
    alias, configuration::CaptureRoute, forwarding, guid_luid, interface_error, luid_id,
    sharing_guard, Adapter, Adapters, Interface,
};
use serde::Serialize;
use serde_json::{json, Value};
use std::net::Ipv4Addr;
use wayrill_protocol::Result;
use windows_service::{
    service::ServiceAccess,
    service_manager::{ServiceManager, ServiceManagerAccess},
};
use windows_sys::Win32::NetworkManagement::Ndis::IfOperStatusUp;

// The only LAN subnet accepted by sharing::topology.
const GATEWAY: Ipv4Addr = Ipv4Addr::new(192, 168, 137, 1);

fn listeners() -> Option<(bool, bool)> {
    // An unrelated local DNS proxy or DHCP server can also hold these ports.
    let scm = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT).ok()?;
    let status = scm
        .open_service("SharedAccess", ServiceAccess::QUERY_STATUS)
        .ok()?
        .query_status()
        .ok()?;
    match status.process_id {
        Some(pid) if pid != 0 => crate::sockets::sharing_listeners(pid, GATEWAY).ok(),
        _ => Some((false, false)),
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Link {
    name: String,
    connected: bool,
    forwarding: bool,
    received: u64,
    sent: u64,
    #[serde(skip)]
    luid: u64,
}

impl Link {
    fn read(id: &str) -> Result<Self> {
        let luid = guid_luid(id)?;
        let row = Interface::Luid(luid)
            .link()
            .map_err(|code| interface_error("Read sharing adapter counters", code))?;
        Ok(Self {
            name: alias(&luid)?,
            connected: row.OperStatus == IfOperStatusUp,
            forwarding: forwarding::ipv4_enabled(id)?,
            received: row.InUcastPkts,
            sent: row.OutUcastPkts,
            luid: luid_id(luid),
        })
    }
}

pub(in crate::tun) struct Health {
    lan: Link,
    tunnel: Link,
    route: bool,
    guard: bool,
    gateway: Option<bool>,
    dhcp: Option<bool>,
    dns: Option<bool>,
}

impl Health {
    // A missing route alone can be fixed without cycling either Windows role.
    // An explicit reconnect is still available if devices remain offline.
    pub(in crate::tun) fn route_only(&self) -> bool {
        !self.route
            && self.guard
            && self.lan.connected
            && self.tunnel.connected
            && self.lan.forwarding
            && self.tunnel.forwarding
            && self.gateway == Some(true)
            && self.dhcp == Some(true)
            && self.dns == Some(true)
    }

    pub(in crate::tun) fn require_forwarding(&self) -> Result<()> {
        if self.guard && self.route && self.tunnel.forwarding && self.lan.forwarding {
            Ok(())
        } else {
            Err(error(
                "ICS_REPAIR_FAILED",
                "Windows did not restore protected IPv4 forwarding. Sharing remains suspended for recovery.",
            ))
        }
    }

    pub(in crate::tun) fn report(&self, session: &str) -> Value {
        json!({
            "session": session, "lan": self.lan, "tunnel": self.tunnel,
            "route": self.route, "guard": self.guard, "gateway": self.gateway,
            "dhcp": self.dhcp, "dns": self.dns, "routeOnly": self.route_only(),
        })
    }
}

impl Manager {
    pub(in crate::tun) fn health(&mut self, adapter: &Adapter, paused: bool) -> Result<Health> {
        let snapshot = self.read()?;
        let j = self
            .journal
            .as_ref()
            .ok_or_else(|| error("ICS_INACTIVE", "No active sharing session."))?;
        if j.owned_public != adapter.guid
            || !adapter.identity_ready()?
            || !j.owns_handoff(&snapshot)
            || !same_private(&j.private, &j.checkpoint.private)
            || !sharing_guard::protects(self.data(), &j.private.id, &j.owned_public)?
        {
            return Err(error(
                "ICS_CONFLICT",
                "Windows sharing changed. Review the sharing pair and adapter settings before retrying.",
            ));
        }
        let lan = Link::read(&j.private.id)?;
        let tunnel = Link::read(&adapter.guid)?;
        let policy = if paused {
            sharing_guard::Policy::Paused
        } else {
            sharing_guard::Policy::Forward {
                ipv4: tunnel.luid,
                ipv6: j.ipv6_target(self.data())?,
            }
        };
        let guard = policy.verified(lan.luid)?;
        let route = CaptureRoute::sharing().present(adapter)?;
        // Endpoint presence is a hint, not proof of a valid lease or DNS answer.
        // Windows can still be starting the listeners when the roles settle.
        let listeners = if paused { None } else { listeners() };
        let gateway = if paused {
            None
        } else {
            Adapters::read(0).ok().map(|adapters| {
                adapters.iter().any(|a| {
                    luid_id(a.row().Luid) == lan.luid
                        && a.preferred().any(|prefix| prefix == (GATEWAY.into(), 24))
                })
            })
        };
        Ok(Health {
            lan,
            tunnel,
            guard,
            route,
            gateway,
            dhcp: listeners.map(|p| p.0),
            dns: listeners.map(|p| p.1),
        })
    }

    // The caller holds the sharing mutation lock and has installed the ingress
    // block. Preserve the original public adapter and Stop intent throughout.
    pub(in crate::tun) fn rebind(&mut self, adapter: &Adapter, before: &Health) -> Result<()> {
        // Verify the block on the LAN we actually inspected. Each role change
        // independently checks the expected Windows pair and private settings.
        if !sharing_guard::Policy::Paused.verified(before.lan.luid)? {
            return Err(error(
                "ICS_REPAIR_FAILED",
                "Could not verify the temporary sharing protection filters.",
            ));
        }
        let j = self
            .journal
            .as_ref()
            .ok_or_else(|| error("ICS_INACTIVE", "No active sharing session."))?;
        for change in handoff(&j.owned_public, &j.owned_public, &j.private.id) {
            self.set(&change.id, change.role)?;
        }
        CaptureRoute::sharing().restore_missing(adapter)?;
        self.health(adapter, true)?.require_forwarding()?;
        // Recheck the IPv6 leases before releasing ingress protection.
        self.poll()?;
        Ok(())
    }
}
