//! Query actual Windows listener owners. Binding a probe is not a UDP readiness
//! test: Go's wildcard dual-stack socket may coexist with an IPv4 probe bind.
use std::{
    collections::{BTreeMap, HashSet},
    mem::size_of,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, TcpListener, UdpSocket},
};
use wayrill_protocol::{ApiError, ListenerEndpoint, ListenerNetwork, Result};
use windows_sys::Win32::{
    Foundation::{ERROR_INSUFFICIENT_BUFFER, ERROR_NOT_SUPPORTED},
    NetworkManagement::IpHelper::*,
    Networking::WinSock::{AF_INET, AF_INET6},
};

// SOCKS5 domain names and RFC 1929 credentials carry one length octet.
fn socks_length(value: &str) -> std::io::Result<u8> {
    u8::try_from(value.len())
        .ok()
        .filter(|&n| n != 0)
        .ok_or_else(|| std::io::ErrorKind::InvalidInput.into())
}
pub(crate) fn socks_auth(user: &str, password: &str) -> std::io::Result<Vec<u8>> {
    let user_len = socks_length(user)?;
    let password_len = socks_length(password)?;
    let mut frame = Vec::with_capacity(3 + user.len() + password.len());
    frame.extend_from_slice(&[1, user_len]);
    frame.extend_from_slice(user.as_bytes());
    frame.push(password_len);
    frame.extend_from_slice(password.as_bytes());
    Ok(frame)
}

pub(crate) fn socks_domain(frame: &mut Vec<u8>, host: &str) -> std::io::Result<()> {
    frame.extend_from_slice(&[3, socks_length(host)?]);
    frame.extend_from_slice(host.as_bytes());
    Ok(())
}

/// Probe isolated sockets before retiring routing. Windows may reject or clamp
/// a size; Xray's config syntax test alone cannot detect either outcome.
pub fn validate_udp_buffers(config: &serde_json::Value) -> Result<()> {
    #[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
    enum Buffer {
        Send,
        Receive,
    }
    type Requests = BTreeMap<(bool, Buffer, i32), bool>;
    let mut requests = Requests::new();
    fn add(requests: &mut Requests, network: &str, option: Buffer, value: i32) {
        for (ipv6, family) in [(false, "udp4"), (true, "udp6")] {
            if family.starts_with(network) {
                *requests.entry((ipv6, option, value)).or_default() |= network == "udp6";
            }
        }
    }
    fn collect(value: &serde_json::Value, requests: &mut Requests) {
        if let Some(object) = value.as_object() {
            if let Some(options) = object.get("customSockopt").and_then(|v| v.as_array()) {
                for option in options {
                    let text = |key: &str| option[key].as_str().unwrap_or("");
                    if !["", "windows"].contains(&text("system"))
                        || text("level") != "65535"
                        || text("type") != "int"
                    {
                        continue;
                    }
                    let number = match text("opt") {
                        "4098" => Buffer::Receive,
                        "4097" => Buffer::Send,
                        _ => continue,
                    };
                    if let Ok(size) = text("value").parse::<i32>() {
                        add(requests, text("network"), number, size);
                    }
                }
            }
            for child in object.values() {
                collect(child, requests);
            }
        } else if let Some(array) = value.as_array() {
            for child in array {
                collect(child, requests);
            }
        }
    }
    collect(config, &mut requests);
    for (key, option) in [
        ("WAYRILL_UDP_LISTENER_RECEIVE_BYTES", Buffer::Receive),
        ("WAYRILL_UDP_LISTENER_SEND_BYTES", Buffer::Send),
    ] {
        if let Some(size) = config["env"][key]
            .as_str()
            .and_then(|v| v.parse::<i32>().ok())
            .filter(|v| *v > 0)
        {
            add(&mut requests, "udp", option, size);
        }
    }
    for ipv6 in [false, true] {
        if !requests.keys().any(|(family, _, _)| *family == ipv6) {
            continue;
        }
        let socket = match UdpSocket::bind(if ipv6 { "[::1]:0" } else { "127.0.0.1:0" }) {
            Ok(socket) => socket,
            Err(error)
                if ipv6
                    && matches!(error.raw_os_error(), Some(10043 | 10047 | 10049))
                    && !requests
                        .iter()
                        .any(|((family, _, _), required)| *family && *required) =>
            {
                continue
            }
            Err(error) => return Err(ApiError::io("Check Windows UDP buffer support", error)),
        };
        let socket = socket2::SockRef::from(&socket);
        for &(family, option, requested) in requests.keys() {
            if family != ipv6 {
                continue;
            }
            let name = match option {
                Buffer::Receive => "receive",
                Buffer::Send => "send",
            };
            let family = if ipv6 { "IPv6" } else { "IPv4" };
            let requested = usize::try_from(requested).map_err(|_| {
                ApiError::new(
                    "SOCKET_BUFFER_UNSUPPORTED",
                    format!("Invalid {family} UDP {name} buffer size: {requested}."),
                )
            })?;
            let accepted = match option {
                Buffer::Receive => socket.set_recv_buffer_size(requested).and_then(|_| socket.recv_buffer_size()),
                Buffer::Send => socket.set_send_buffer_size(requested).and_then(|_| socket.send_buffer_size()),
            }.map_err(|error| ApiError::new("SOCKET_BUFFER_UNSUPPORTED", format!("Windows rejected the {family} UDP {name} buffer of {requested} bytes: {error}")))?;
            if accepted < requested {
                return Err(ApiError::new("SOCKET_BUFFER_UNSUPPORTED", format!("Windows accepted only {accepted} bytes for the {family} UDP {name} buffer; {requested} bytes were requested.")));
            }
        }
    }
    Ok(())
}

/// A port may be free in Windows but already assigned in the runtime being
/// assembled. Keep selection separate from the eventual socket handoff.
pub(crate) fn reserve_loopback(config: &serde_json::Value) -> Result<TcpListener> {
    reserve_loopback_with(config, || TcpListener::bind(("127.0.0.1", 0)))
}
fn reserve_loopback_with(
    config: &serde_json::Value,
    mut bind: impl FnMut() -> std::io::Result<TcpListener>,
) -> Result<TcpListener> {
    let assigned = wayrill_protocol::listener_endpoints(config);
    for _ in 0..32 {
        let socket = bind().map_err(|e| ApiError::io("Reserve private loopback listener", e))?;
        let endpoint = ListenerEndpoint {
            address: socket
                .local_addr()
                .map_err(|e| ApiError::io("Read private loopback listener", e))?,
            network: ListenerNetwork::Tcp,
        };
        if !assigned.iter().any(|old| old.overlaps(endpoint)) {
            return Ok(socket);
        }
    }
    Err(ApiError::new(
        "PRIVATE_PORT_UNAVAILABLE",
        "Cannot allocate a distinct private listener for this configuration.",
    ))
}

pub struct OwnedEndpoint {
    pub endpoint: ListenerEndpoint,
    pub pid: u32,
}

// Windows returns a DWORD count followed by native rows. Read just the fields
// we use, without casting the buffer to structs or copying the whole table.
#[derive(Clone, Copy)]
struct OwnerTable {
    network: ListenerNetwork,
    family: u16,
    words: usize,
    address: usize,
    port: usize,
    pid: usize,
}

macro_rules! owner_table {
    ($network:ident, $family:ident, $table:ty, $row:ty, $address:ident) => {{
        use std::mem::offset_of;
        assert!(offset_of!($table, table) == 4);
        assert!(size_of::<$row>().is_multiple_of(4));
        assert!(offset_of!($row, $address).is_multiple_of(4));
        assert!(offset_of!($row, dwLocalPort).is_multiple_of(4));
        assert!(offset_of!($row, dwOwningPid).is_multiple_of(4));
        OwnerTable {
            network: ListenerNetwork::$network,
            family: $family,
            words: size_of::<$row>() / 4,
            address: offset_of!($row, $address) / 4,
            port: offset_of!($row, dwLocalPort) / 4,
            pid: offset_of!($row, dwOwningPid) / 4,
        }
    }};
}

const TCP4: OwnerTable = owner_table!(
    Tcp,
    AF_INET,
    MIB_TCPTABLE_OWNER_PID,
    MIB_TCPROW_OWNER_PID,
    dwLocalAddr
);
const TCP6: OwnerTable = owner_table!(
    Tcp,
    AF_INET6,
    MIB_TCP6TABLE_OWNER_PID,
    MIB_TCP6ROW_OWNER_PID,
    ucLocalAddr
);
const UDP4: OwnerTable = owner_table!(
    Udp,
    AF_INET,
    MIB_UDPTABLE_OWNER_PID,
    MIB_UDPROW_OWNER_PID,
    dwLocalAddr
);
const UDP6: OwnerTable = owner_table!(
    Udp,
    AF_INET6,
    MIB_UDP6TABLE_OWNER_PID,
    MIB_UDP6ROW_OWNER_PID,
    ucLocalAddr
);

impl OwnerTable {
    fn query(
        self,
        buffer: &mut Vec<u32>,
    ) -> Result<impl Iterator<Item = OwnedEndpoint> + Clone + '_> {
        // Reuse the previous query's allocation and skip a sizing call when it fits.
        let mut size = u32::try_from(std::mem::size_of_val(buffer.as_slice())).unwrap_or(u32::MAX);
        for _ in 0..4 {
            if size > 8 * 1024 * 1024 {
                return Err(ApiError::new(
                    "SOCKET_TABLE_FAILED",
                    "Windows socket table exceeds 8 MiB.",
                ));
            }
            buffer.resize((size as usize).div_ceil(4), 0);
            let data = if size == 0 {
                std::ptr::null_mut()
            } else {
                buffer.as_mut_ptr().cast()
            };
            let family = u32::from(self.family);
            // SAFETY: A null sizing query or at least size writable DWORD-aligned
            // bytes. Neither synchronous query retains the buffer or size pointer.
            let code = unsafe {
                match self.network {
                    ListenerNetwork::Tcp => GetExtendedTcpTable(
                        data,
                        &mut size,
                        0,
                        family,
                        TCP_TABLE_OWNER_PID_LISTENER,
                        0,
                    ),
                    ListenerNetwork::Udp => {
                        GetExtendedUdpTable(data, &mut size, 0, family, UDP_TABLE_OWNER_PID, 0)
                    }
                }
            };
            match code {
                0 => return self.decode(buffer, size as usize),
                ERROR_NOT_SUPPORTED => return self.decode(&[0], 4),
                ERROR_INSUFFICIENT_BUFFER => continue,
                code => {
                    return Err(ApiError::io(
                        "Read Windows listener table",
                        std::io::Error::from_raw_os_error(code as i32),
                    ))
                }
            }
        }
        Err(ApiError::new(
            "SOCKET_TABLE_FAILED",
            "Windows listener table kept changing.",
        ))
    }

    fn decode(
        self,
        buffer: &[u32],
        bytes: usize,
    ) -> Result<impl Iterator<Item = OwnedEndpoint> + Clone + '_> {
        if bytes < 4 || bytes > std::mem::size_of_val(buffer) {
            return Err(ApiError::new(
                "SOCKET_TABLE_FAILED",
                "Truncated listener table.",
            ));
        }
        if buffer[0] as usize > (bytes - 4) / (4 * self.words) {
            return Err(ApiError::new(
                "SOCKET_TABLE_FAILED",
                "Truncated listener rows.",
            ));
        }
        Ok(buffer[1..]
            .chunks_exact(self.words)
            .take(buffer[0] as usize)
            .map(move |row| {
                let ip = if self.family == AF_INET {
                    IpAddr::V4(Ipv4Addr::from(row[self.address].to_ne_bytes()))
                } else {
                    let mut octets = [0u8; 16];
                    for (chunk, word) in octets
                        .as_chunks_mut::<4>()
                        .0
                        .iter_mut()
                        .zip(&row[self.address..])
                    {
                        *chunk = word.to_ne_bytes();
                    }
                    IpAddr::V6(Ipv6Addr::from(octets))
                };
                // Only the low word is defined, in network byte order.
                let [hi, lo, _, _] = row[self.port].to_ne_bytes();
                OwnedEndpoint {
                    endpoint: ListenerEndpoint {
                        address: SocketAddr::new(ip, u16::from_be_bytes([hi, lo])),
                        network: self.network,
                    },
                    pid: row[self.pid],
                }
            }))
    }
}

pub(crate) fn sharing_listeners(pid: u32, gateway: Ipv4Addr) -> Result<(bool, bool)> {
    let mut dhcp = false;
    let mut dns = false;
    let mut buffer = Vec::new();
    for row in UDP4.query(&mut buffer)? {
        let address = row.endpoint.address;
        if row.pid == pid && (address.ip().is_unspecified() || address.ip() == IpAddr::V4(gateway))
        {
            dhcp |= address.port() == 67;
            dns |= address.port() == 53;
        }
    }
    Ok((dhcp, dns))
}

pub fn listeners() -> Result<Vec<OwnedEndpoint>> {
    let mut result = Vec::new();
    let mut buffer = Vec::new();
    for table in [TCP4, TCP6, UDP4, UDP6] {
        result.extend(table.query(&mut buffer)?);
    }
    Ok(result)
}

/// One observation of exact 127.0.0.1 listeners. Wildcards and other
/// loopback addresses do not establish ownership of the requested endpoint.
pub(crate) struct LoopbackListeners(HashSet<(u32, u16)>);

impl LoopbackListeners {
    pub fn read() -> Result<Self> {
        let mut buffer = Vec::new();
        let owners = TCP4
            .query(&mut buffer)?
            .filter_map(|row| {
                let addr = row.endpoint.address;
                (addr.ip() == Ipv4Addr::LOCALHOST).then_some((row.pid, addr.port()))
            })
            .collect();
        Ok(Self(owners))
    }

    pub fn owns(&self, pid: u32, ports: impl IntoIterator<Item = u16>) -> bool {
        ports.into_iter().all(|port| self.0.contains(&(pid, port)))
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn socks_fields_are_counted_in_octets_and_never_wrap() {
        let password = "é".repeat(127);
        let frame = super::socks_auth("u", &format!("{password}!")).unwrap();
        assert_eq!(&frame[..4], &[1, 1, b'u', 255]);
        assert_eq!(frame.len(), 259);
        assert!(super::socks_auth("u", &format!("{password}é")).is_err());
        assert!(super::socks_auth("", &password).is_err());
    }

    #[test]
    fn verifies_windows_udp_buffers_without_probing_other_platforms_or_tcp() {
        let config = serde_json::json!({"env":{"WAYRILL_UDP_LISTENER_RECEIVE_BYTES":"65536"},"outbounds":[{"streamSettings":{"sockopt":{"customSockopt":[
            {"system":"windows","network":"udp","level":"65535","opt":"4097","value":"131072","type":"int"},
            {"system":"linux","network":"udp","level":"65535","opt":"4098","value":"-1","type":"int"},
            {"system":"windows","network":"tcp","level":"65535","opt":"4098","value":"-1","type":"int"}
        ]}}}]});
        super::validate_udp_buffers(&config).unwrap();
    }
    #[test]
    fn private_ports_skip_configured_tcp_but_allow_independent_udp_ports() {
        let first = TcpListener::bind("127.0.0.1:0").unwrap();
        let first_address = first.local_addr().unwrap();
        let second = TcpListener::bind("127.0.0.1:0").unwrap();
        let second_address = second.local_addr().unwrap();
        let config = serde_json::json!({"inbounds":[
            {"listen":"::ffff:127.0.0.1","port":first_address.port(),"protocol":"socks"},
            {"listen":"127.0.0.1","port":second_address.port(),"protocol":"wireguard"}
        ]});
        let mut candidates = [first, second].into_iter();
        let chosen = reserve_loopback_with(&config, || Ok(candidates.next().unwrap())).unwrap();
        assert_eq!(chosen.local_addr().unwrap(), second_address);
        // Rejected candidates and the selected reservation have normal RAII ownership.
        TcpListener::bind(first_address).unwrap();
        assert!(TcpListener::bind(second_address).is_err());
        drop(chosen);
        TcpListener::bind(second_address).unwrap();
    }
    #[test]
    fn private_port_exhaustion_is_bounded_and_releases_rejected_sockets() {
        let sockets: Vec<_> = (0..32)
            .map(|_| TcpListener::bind("127.0.0.1:0").unwrap())
            .collect();
        let addresses: Vec<_> = sockets.iter().map(|s| s.local_addr().unwrap()).collect();
        let config = serde_json::json!({"inbounds": addresses.iter().map(|a|
            serde_json::json!({"listen":"0.0.0.0","port":a.port(),"protocol":"socks"})).collect::<Vec<_>>()});
        let mut candidates = sockets.into_iter();
        let error = reserve_loopback_with(&config, || Ok(candidates.next().unwrap())).unwrap_err();
        assert_eq!(error.code, "PRIVATE_PORT_UNAVAILABLE");
        assert!(candidates.next().is_none());
        for address in addresses {
            TcpListener::bind(address).unwrap();
        }
    }

    use super::*;
    #[test]
    fn finds_real_tcp_and_udp_owners() {
        for ip in [
            IpAddr::V4(Ipv4Addr::LOCALHOST),
            IpAddr::V6(Ipv6Addr::LOCALHOST),
        ] {
            let tcp = TcpListener::bind((ip, 0)).unwrap();
            let udp = UdpSocket::bind((ip, 0)).unwrap();
            if ip.is_ipv4() {
                let port = tcp.local_addr().unwrap().port();
                let snapshot = LoopbackListeners::read().unwrap();
                assert!(snapshot.owns(std::process::id(), [port]));
                assert!(!snapshot.owns(0, [port]));
                let later = TcpListener::bind((ip, 0)).unwrap();
                let ports = [port, later.local_addr().unwrap().port()];
                assert!(!snapshot.owns(std::process::id(), ports));
                assert!(LoopbackListeners::read()
                    .unwrap()
                    .owns(std::process::id(), ports));
            }
            let result = listeners().unwrap();
            for (address, network) in [
                (tcp.local_addr().unwrap(), ListenerNetwork::Tcp),
                (udp.local_addr().unwrap(), ListenerNetwork::Udp),
            ] {
                assert!(result.iter().any(|row| row.pid == std::process::id()
                    && row.endpoint.address == address
                    && row.endpoint.network == network));
                assert!(!result.iter().any(|row| row.pid == 0
                    && row.endpoint.address == address
                    && row.endpoint.network == network));
            }
        }
    }
    #[test]
    fn rejects_truncated_native_tables() {
        for table in [TCP4, TCP6, UDP4, UDP6] {
            let mut buffer = vec![0; 1 + table.words];
            let bytes = buffer.len() * 4;
            buffer[0] = 1;
            assert!(table.decode(&buffer, bytes - 1).is_err());
            assert!(table.decode(&buffer, bytes + 1).is_err());
            assert_eq!(table.decode(&buffer, bytes).unwrap().count(), 1);
            buffer[0] = u32::MAX;
            assert!(table.decode(&buffer, bytes).is_err());
            assert!(table.decode(&[], 0).is_err());
            assert_eq!(table.decode(&[0], 4).unwrap().count(), 0);
        }
    }
}
