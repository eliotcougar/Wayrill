//! Configuration proofs and stale-family cleanup for an already owned vNIC.
use super::{
    address_prefix, interface_error, invalid, luid_id, network::ip, prefixes, routes_ready,
    Adapter, Adapters, Interface,
};
use crate::native::MibTable;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::BTreeSet,
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
};
use wayrill_protocol::{ApiError, Result};
use windows_sys::Win32::{Foundation::*, NetworkManagement::IpHelper::*, Networking::WinSock::*};
fn checked(code: u32, action: &str) -> Result<()> {
    if code == 0 || [ERROR_NOT_FOUND, ERROR_FILE_NOT_FOUND].contains(&code) {
        Ok(())
    } else {
        Err(ApiError::io(
            action,
            std::io::Error::from_raw_os_error(code as i32),
        ))
    }
}
fn configured_families(settings: &Value) -> Result<BTreeSet<u16>> {
    Ok(prefixes(settings, "gateway")?
        .into_iter()
        .chain(prefixes(settings, "autoSystemRoutingTable")?)
        .map(|(ip, _)| if ip.is_ipv4() { AF_INET } else { AF_INET6 })
        .collect())
}
fn expected_dns(settings: &Value) -> Result<BTreeSet<IpAddr>> {
    match settings.get("dns") {
        None => Ok(BTreeSet::new()),
        Some(value) => value
            .as_array()
            .ok_or_else(|| invalid("TUN DNS must be a list of IP addresses."))?
            .iter()
            .map(|value| {
                value
                    .as_str()
                    .and_then(|s| s.parse().ok())
                    .ok_or_else(|| invalid("Invalid TUN DNS address."))
            })
            .collect(),
    }
}
fn resolver_matches(mut actual: BTreeSet<IpAddr>, expected: &BTreeSet<IpAddr>) -> bool {
    // Windows publishes this complete legacy site-local trio after clearing
    // IPv6 NameServer. It is the native empty-list representation, not three
    // configured resolvers. Never hide a partial trio or an authored IPv6 list.
    let defaults: BTreeSet<IpAddr> = ["fec0:0:0:ffff::1", "fec0:0:0:ffff::2", "fec0:0:0:ffff::3"]
        .into_iter()
        .map(|ip| ip.parse().unwrap())
        .collect();
    if !expected.iter().any(IpAddr::is_ipv6) && defaults.is_subset(&actual) {
        actual.retain(|ip| !defaults.contains(ip));
    }
    &actual == expected
}
fn effective_mtu(settings: &Value) -> Option<u32> {
    // Pinned infra/conf/tun.go turns an omitted/zero MTU into 1500.
    let mtu = match settings.get("mtu") {
        None | Some(Value::Null) => 0,
        Some(value) => u32::try_from(value.as_u64()?).ok()?,
    };
    Some(if mtu == 0 { 1500 } else { mtu })
}
fn dns_ready(index: u32, expected: &BTreeSet<IpAddr>) -> Result<bool> {
    let mut luid = Default::default();
    // SAFETY: The index is scalar and luid is a writable output.
    let code = unsafe { ConvertInterfaceIndexToLuid(index, &mut luid) };
    if code != 0 {
        checked(code, "Identify owned TUN resolver")?;
        return Ok(false);
    }
    let adapters = Adapters::read(GAA_FLAG_SKIP_UNICAST)?;
    let Some(view) = adapters
        .iter()
        .find(|a| luid_id(a.row().Luid) == luid_id(luid))
    else {
        return Ok(false);
    };
    let actual: Option<BTreeSet<_>> = view.dns().collect();
    Ok(actual.is_some_and(|servers| resolver_matches(servers, expected)))
}
pub(super) fn ready(index: u32, settings: &Value) -> Result<bool> {
    prefixes(settings, "gateway")?;
    // Interface addresses retain host bits; route prefixes are network-masked.
    let gateways = settings["gateway"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|v| address_prefix(v.as_str().ok_or_else(|| invalid("Invalid TUN gateway."))?))
        .collect::<Result<BTreeSet<_>>>()?;
    let Some(mtu) = effective_mtu(settings) else {
        return Ok(false);
    };
    if gateways.is_empty() || !routes_ready(index, &prefixes(settings, "autoSystemRoutingTable")?)?
    {
        return Ok(false);
    }
    let table = match MibTable::addresses(AF_UNSPEC) {
        Ok(table) => table,
        Err(code) => {
            checked(code, "Read owned TUN addresses")?;
            return Ok(false);
        }
    };
    let addresses = table
        .rows()
        .iter()
        .filter(|r| r.InterfaceIndex == index)
        .filter_map(|r| Some((ip(&r.Address)?, r.OnLinkPrefixLength)))
        .collect::<BTreeSet<_>>();
    if !gateways.is_subset(&addresses) {
        return Ok(false);
    }
    for family in configured_families(settings)? {
        let row = match Interface::Index(index).ip(family) {
            Ok(row) => row,
            Err(ERROR_NOT_FOUND | ERROR_FILE_NOT_FOUND) => return Ok(false),
            Err(code) => return Err(interface_error("Read owned TUN MTU", code)),
        };
        if row.NlMtu != mtu {
            return Ok(false);
        }
    }
    dns_ready(index, &expected_dns(settings)?)
}
// Stored before capture can start, under the adapter's protected GUID/token
// record. Destination alone is not a Windows route key: the next hop matters.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct CaptureRoute {
    destination: IpAddr,
    prefix: u8,
    next_hop: IpAddr,
    metric: u32,
}
impl CaptureRoute {
    pub(super) fn sharing() -> Self {
        Self::on_link(Ipv4Addr::UNSPECIFIED.into(), 0, 4096)
    }

    fn current(mut current: MIB_IPFORWARD_ROW2) -> Result<Option<MIB_IPFORWARD_ROW2>> {
        // SAFETY: current holds a complete route key and is exclusively writable for the lookup.
        let code = unsafe { GetIpForwardEntry2(&mut current) };
        if matches!(code, ERROR_NOT_FOUND | ERROR_FILE_NOT_FOUND) {
            return Ok(None);
        }
        checked(code, "Inspect owned TUN capture route")?;
        Ok(Some(current))
    }

    // The sharing handoff can take seconds. Bind both the lookup and the
    // create to the opened Wintun device, never a potentially reused index.
    fn sharing_row(&self, adapter: &Adapter) -> MIB_IPFORWARD_ROW2 {
        let mut row = self.row(0);
        row.InterfaceLuid.Value = adapter.luid;
        row
    }

    pub(super) fn present(&self, adapter: &Adapter) -> Result<bool> {
        match Self::current(self.sharing_row(adapter))? {
            None => Ok(false),
            Some(row) if self.matches(&row) => Ok(true),
            Some(_) => Err(ApiError::new(
                "ICS_CONFLICT",
                "The sharing route was changed outside Wayrill. Its settings were preserved.",
            )),
        }
    }

    pub(super) fn restore_missing(&self, adapter: &Adapter) -> Result<()> {
        if !self.present(adapter)? {
            let row = self.sharing_row(adapter);
            // SAFETY: row is fully initialized for the verified, owned adapter. Create never
            // overwrites a route installed by another owner between the read and the write.
            let code = unsafe { CreateIpForwardEntry2(&row) };
            if code != ERROR_OBJECT_ALREADY_EXISTS && code != 0 {
                return Err(ApiError::io(
                    "Restore ICS route",
                    std::io::Error::from_raw_os_error(code as i32),
                ));
            }
            if !self.present(adapter)? {
                return Err(invalid("Windows did not retain the ICS route."));
            }
        }
        Ok(())
    }
    pub(super) fn valid(&self) -> bool {
        self.destination.is_ipv4() == self.next_hop.is_ipv4()
            && super::prefix(&format!("{}/{}", self.destination, self.prefix))
                .is_ok_and(|value| value == (self.destination, self.prefix))
    }
    pub(super) fn on_link(destination: IpAddr, prefix: u8, metric: u32) -> Self {
        Self {
            destination,
            prefix,
            next_hop: if destination.is_ipv4() {
                Ipv4Addr::UNSPECIFIED.into()
            } else {
                Ipv6Addr::UNSPECIFIED.into()
            },
            metric,
        }
    }
    pub(super) fn row(&self, index: u32) -> MIB_IPFORWARD_ROW2 {
        let mut row = MIB_IPFORWARD_ROW2::default();
        // SAFETY: The initializer receives one fully writable route structure.
        unsafe { InitializeIpForwardEntry(&mut row) };
        row.InterfaceIndex = index;
        row.Protocol = MIB_IPPROTO_NETMGMT;
        row.DestinationPrefix = IP_ADDRESS_PREFIX {
            Prefix: super::socket_address(self.destination),
            PrefixLength: self.prefix,
        };
        row.NextHop = super::socket_address(self.next_hop);
        row.Metric = self.metric;
        row
    }
    fn matches(&self, row: &MIB_IPFORWARD_ROW2) -> bool {
        ip(&row.DestinationPrefix.Prefix) == Some(self.destination)
            && row.DestinationPrefix.PrefixLength == self.prefix
            && ip(&row.NextHop) == Some(self.next_hop)
            && row.Metric == self.metric
            && row.Protocol == MIB_IPPROTO_NETMGMT
    }
}
pub(super) fn capture_routes(settings: &Value) -> Result<Vec<CaptureRoute>> {
    let peer = super::ipv4_peer(settings)?;
    let mut result = Vec::new();
    for (ip, prefix) in prefixes(settings, "autoSystemRoutingTable")? {
        // Older adapter workers first published an on-link row with metric
        // zero. Include it when recovering an interrupted upgrade.
        let initial = CaptureRoute::on_link(ip, prefix, 0);
        let mut final_route = initial.clone();
        final_route.metric = super::capture_route_metric(prefix);
        if let Some(peer) = peer.filter(|_| ip.is_ipv4()) {
            final_route.next_hop = peer.into();
        }
        if initial != final_route {
            result.push(initial);
        }
        result.push(final_route);
    }
    Ok(result)
}
pub(super) fn retire_routes(index: u32, routes: &[CaptureRoute]) -> Result<()> {
    for route in routes {
        let Some(current) = CaptureRoute::current(route.row(index))? else {
            continue;
        };
        // External metric/protocol changes, different next hops and routes on
        // other interfaces never become ours just because a prefix matches.
        if route.matches(&current) {
            checked(
                // SAFETY: The complete route key and ownership were verified against the retrieved
                // row.
                unsafe { DeleteIpForwardEntry2(&current) },
                "Retire owned TUN capture route",
            )?;
        }
    }
    Ok(())
}
pub(super) fn retire_capture_routes(index: u32, settings: &Value) -> Result<()> {
    retire_routes(index, &capture_routes(settings)?)
}
pub(super) fn retire_unused(index: u32, settings: &Value) -> Result<()> {
    // The upstream Windows setup only flushes populated IP families. Clear an
    // inactive family so switching from dual stack to IPv4 cannot leave stale
    // IPv6 capture active on a retained interface. Other interfaces are untouched.
    let families = configured_families(settings)?;
    for family in [AF_INET, AF_INET6] {
        if families.contains(&family) {
            continue;
        }
        match MibTable::routes(family) {
            Ok(table) => {
                for row in table.rows().iter().filter(|r| r.InterfaceIndex == index) {
                    checked(
                        // SAFETY: The snapshot retains the exact route key for this interface.
                        unsafe { DeleteIpForwardEntry2(row) },
                        "Remove stale owned TUN route",
                    )?;
                }
            }
            Err(code) => checked(code, "Read stale TUN routes")?,
        }
        match MibTable::addresses(family) {
            Ok(table) => {
                for row in table
                    .rows()
                    .iter()
                    .filter(|r| r.InterfaceIndex == index && r.PrefixOrigin == IpPrefixOriginManual)
                {
                    checked(
                        // SAFETY: The snapshot owns this address independently of the
                        // live table, so deletion cannot invalidate the borrowed row.
                        unsafe { DeleteUnicastIpAddressEntry(row) },
                        "Remove stale owned TUN address",
                    )?;
                }
            }
            Err(code) => checked(code, "Read stale TUN addresses")?,
        }
    }
    Ok(())
}
pub(super) fn reset_forwarding(index: u32) -> Result<()> {
    for family in [AF_INET, AF_INET6] {
        let mut row = match Interface::Index(index).ip(family) {
            Ok(row) => row,
            Err(ERROR_NOT_FOUND | ERROR_FILE_NOT_FOUND) => continue,
            Err(code) => return Err(interface_error("Read owned TUN forwarding", code)),
        };
        if row.ForwardingEnabled != 0 {
            row.ForwardingEnabled = 0;
            // Get can return a nonzero IPv4 SitePrefixLength, but Set requires
            // zero even for a read-modify-write of another field (netioapi).
            if family == AF_INET {
                row.SitePrefixLength = 0;
            }
            checked(
                // SAFETY: The live row came from the previous successful query and only forwarding
                // fields changed.
                unsafe { SetIpInterfaceEntry(&mut row) },
                "Reset owned TUN forwarding",
            )?;
        }
    }
    Ok(())
}
pub(super) fn active(index: u32, enabled: bool) -> Result<()> {
    checked(
        // SAFETY: The initialized index and administrative state are borrowed for the synchronous
        // update.
        unsafe {
            SetIfEntry(&MIB_IFROW {
                dwIndex: index,
                dwAdminStatus: if enabled { 1 } else { 2 },
                ..Default::default()
            })
        },
        "Set owned TUN capture state",
    )?;
    let row = Interface::Index(index)
        .link()
        .map_err(|code| interface_error("Verify owned TUN capture state", code))?;
    if row.AdminStatus != if enabled { 1 } else { 2 } {
        return Err(invalid(
            "Windows did not apply the owned TUN administrative state.",
        ));
    }
    Ok(())
}
#[cfg(test)]
mod tests {
    use super::super::socket_address;
    use super::*;
    use serde_json::json;
    #[test]
    fn readiness_resolves_the_pinned_core_mtu_default_without_populating_the_graph() {
        for value in [
            json!({}),
            json!({"mtu":null}),
            json!({"mtu":0}),
            json!({"mtu":1500}),
        ] {
            assert_eq!(effective_mtu(&value), Some(1500));
        }
        assert_eq!(effective_mtu(&json!({"mtu":1420})), Some(1420));
        for value in [
            json!({"mtu":-1}),
            json!({"mtu":1.5}),
            json!({"mtu":"1500"}),
            json!({"mtu":4294967296u64}),
        ] {
            assert_eq!(effective_mtu(&value), None);
        }
    }
    #[test]
    fn resolver_proof_uses_effective_ip_values_and_rejects_malformed_lists() {
        assert!(expected_dns(&json!({})).unwrap().is_empty());
        assert!(expected_dns(&json!({"dns":[]})).unwrap().is_empty());
        assert_eq!(
            expected_dns(&json!({"dns":["1.1.1.1","2001:0db8::1","2001:db8::1"]})).unwrap(),
            BTreeSet::from(["1.1.1.1".parse().unwrap(), "2001:db8::1".parse().unwrap()])
        );
        for value in [
            json!({"dns":null}),
            json!({"dns":"1.1.1.1"}),
            json!({"dns":["resolver.example"]}),
            json!({"dns":[1]}),
        ] {
            assert!(expected_dns(&value).is_err());
        }
    }
    #[test]
    fn native_empty_ipv6_dns_trio_does_not_hide_external_resolver_changes() {
        let trio: BTreeSet<IpAddr> = ["fec0:0:0:ffff::1", "fec0:0:0:ffff::2", "fec0:0:0:ffff::3"]
            .into_iter()
            .map(|ip| ip.parse().unwrap())
            .collect();
        assert!(resolver_matches(trio.clone(), &BTreeSet::new()));
        let expected = BTreeSet::from(["1.1.1.1".parse().unwrap()]);
        let mut actual = trio.clone();
        actual.extend(&expected);
        assert!(resolver_matches(actual.clone(), &expected));
        actual.insert("9.9.9.9".parse().unwrap());
        assert!(!resolver_matches(actual, &expected));
        assert!(!resolver_matches(
            BTreeSet::from(["fec0:0:0:ffff::1".parse().unwrap()]),
            &BTreeSet::new()
        ));
        assert!(resolver_matches(trio.clone(), &trio));
        let mut explicit = BTreeSet::from(["2001:db8::1".parse().unwrap()]);
        explicit.extend(&trio);
        assert!(!resolver_matches(
            explicit,
            &BTreeSet::from(["2001:db8::1".parse().unwrap()])
        ));
    }
    #[test]
    fn gateway_proof_retains_host_bits_in_both_families() {
        for (cidr, host, network, bits) in [
            ("10.90.0.1/24", "10.90.0.1", "10.90.0.0", 24),
            ("fd90::1/64", "fd90::1", "fd90::", 64),
        ] {
            assert_eq!(address_prefix(cidr).unwrap(), (host.parse().unwrap(), bits));
            assert_eq!(
                super::super::prefix(cidr).unwrap(),
                (network.parse().unwrap(), bits)
            );
        }
        for invalid in ["10.90.0.1/33", "fd90::1/129", "fd90::1", "wrong/24"] {
            assert!(address_prefix(invalid).is_err());
        }
    }
    #[test]
    fn capture_inventory_covers_worker_staging_and_exact_final_route_keys() {
        let settings = serde_json::json!({"gateway":["10.90.0.1/24","fd90::1/64"],
            "autoSystemRoutingTable":["198.51.100.8/32","2001:db8::8/128"]});
        let routes = capture_routes(&settings).unwrap();
        assert_eq!(routes.len(), 4);
        assert!(routes.iter().all(CaptureRoute::valid));
        let route = routes
            .iter()
            .find(|r| r.next_hop == "10.90.0.2".parse::<IpAddr>().unwrap())
            .unwrap();
        let mut row = route.row(12);
        assert!(route.matches(&row));
        row.Metric += 1;
        assert!(!route.matches(&row));
        row.Metric = route.metric;
        row.Protocol = MIB_IPPROTO_OTHER;
        assert!(!route.matches(&row));
        row.Protocol = MIB_IPPROTO_NETMGMT;
        row.NextHop = super::super::socket_address("10.90.0.3".parse().unwrap());
        assert!(!route.matches(&row));
        let mut invalid = route.clone();
        invalid.prefix = 33;
        assert!(!invalid.valid());
        invalid.prefix = 24; // unnormalized host bits are not an owned route
        assert!(!invalid.valid());
        invalid = route.clone();
        invalid.next_hop = "::".parse().unwrap();
        assert!(!invalid.valid());
    }
    #[test]
    fn scope_includes_address_and_route_families() {
        assert_eq!(
            configured_families(
                &json!({"gateway":["10.90.0.1/24"],"autoSystemRoutingTable":["::/1"]})
            )
            .unwrap(),
            BTreeSet::from([AF_INET, AF_INET6])
        );
        assert_eq!(
            configured_families(&json!({"gateway":["10.90.0.1/24"]})).unwrap(),
            BTreeSet::from([AF_INET])
        );
        for address in ["10.90.0.1".parse().unwrap(), "fd90::1".parse().unwrap()] {
            assert_eq!(ip(&socket_address(address)), Some(address));
        }
    }
}
