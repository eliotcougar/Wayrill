// SPDX-License-Identifier: GPL-3.0-only
use super::{adapters::NativeBuffer, from_win32};
use crate::{
    address::Address,
    attribution::{OwnerRow, SocketPorts},
    services::ServiceSnapshot,
    Error, Result,
};
use std::{
    ffi::c_void,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
};
use windows_sys::Win32::{
    Foundation::ERROR_INSUFFICIENT_BUFFER,
    NetworkManagement::IpHelper::{
        GetExtendedTcpTable, GetExtendedUdpTable, GetOwnerModuleFromTcp6Entry,
        GetOwnerModuleFromTcpEntry, GetOwnerModuleFromUdp6Entry, GetOwnerModuleFromUdpEntry,
        MIB_TCP6ROW_OWNER_MODULE, MIB_TCPROW_OWNER_MODULE, MIB_UDP6ROW_OWNER_MODULE,
        MIB_UDPROW_OWNER_MODULE,
    },
};

fn u32_at(bytes: &[u8], offset: usize) -> u32 {
    u32::from_ne_bytes(bytes[offset..offset + 4].try_into().unwrap())
}
fn ip_at(bytes: &[u8], offset: usize, six: bool, scope: usize) -> Address {
    if six {
        Address {
            ip: IpAddr::V6(Ipv6Addr::from(
                <[u8; 16]>::try_from(&bytes[offset..offset + 16]).unwrap(),
            )),
            scope: u32_at(bytes, scope),
        }
    } else {
        Address {
            ip: IpAddr::V4(Ipv4Addr::from(
                <[u8; 4]>::try_from(&bytes[offset..offset + 4]).unwrap(),
            )),
            scope: 0,
        }
    }
}
fn local_port(bytes: &[u8], tcp: bool, six: bool) -> u16 {
    let offset = if six {
        20
    } else if tcp {
        8
    } else {
        4
    };
    u16::from_be_bytes([bytes[offset], bytes[offset + 1]])
}
fn decode(bytes: &[u8], tcp: bool, six: bool) -> Result<OwnerRow> {
    let minimum = match (tcp, six) {
        (true, true) => 56,
        (true, false) => 24,
        (false, true) => 28,
        (false, false) => 12,
    };
    if bytes.len() < minimum {
        return Err(Error::invalid("Truncated IP owner row."));
    }
    let local_offset = if tcp && !six { 4 } else { 0 };
    let remote_offset = if six { 24 } else { 12 };
    let remote_port = if six { 44 } else { 16 };
    let pid_offset = if six {
        if tcp {
            52
        } else {
            24
        }
    } else if tcp {
        20
    } else {
        8
    };
    let pid = u32_at(bytes, pid_offset);
    if pid > i32::MAX as u32 {
        return Err(Error::invalid("IP owner process ID overflow."));
    }
    Ok(OwnerRow {
        local: ip_at(bytes, local_offset, six, 16),
        port: local_port(bytes, tcp, six),
        remote: tcp.then(|| ip_at(bytes, remote_offset, six, 40)),
        remote_port: if tcp {
            u16::from_be_bytes(bytes[remote_port..remote_port + 2].try_into().unwrap())
        } else {
            0
        },
        pid,
        udp_bound: 0,
        module: None,
        state: if tcp {
            u32_at(bytes, if six { 48 } else { 0 })
        } else {
            0
        },
    })
}
pub(super) fn read(
    scratch: &mut Option<NativeBuffer>,
    protocol: u8,
    six: bool,
    services: Option<&ServiceSnapshot>,
    ports: Option<&SocketPorts>,
) -> Result<Vec<OwnerRow>> {
    if !matches!(protocol, 6 | 17) {
        return Err(Error::invalid("Invalid owner table protocol."));
    }
    let tcp = protocol == 6;
    // The UDP module table also carries the bind FILETIME. A PID alone cannot
    // distinguish two successive sockets using the same local port.
    // A dedicated service host already has one unambiguous name. Only
    // shared hosts need the larger TCP owner-module rows.
    let module = !tcp || services.is_some();
    let class = match (tcp, module) {
        (true, true) => 8,
        (true, false) => 5,
        (false, _) => 2,
    };
    let family = if six { 23 } else { 2 };
    let query = |pointer: *mut c_void, length: &mut u32| {
        // SAFETY: native API writes to either a null sizing query or the exact
        // initialized caller buffer described by length; other arguments are fixed.
        unsafe {
            if tcp {
                GetExtendedTcpTable(pointer, length, 0, family, class, 0)
            } else {
                GetExtendedUdpTable(pointer, length, 0, family, class, 0)
            }
        }
    };
    let data = read_table(scratch, query)?;
    let capacity = data.len();
    let first = if module { 8 } else { 4 };
    let row_size = match (tcp, six, module) {
        (true, true, true) => std::mem::size_of::<MIB_TCP6ROW_OWNER_MODULE>(),
        (true, false, true) => std::mem::size_of::<MIB_TCPROW_OWNER_MODULE>(),
        (false, true, _) => std::mem::size_of::<MIB_UDP6ROW_OWNER_MODULE>(),
        (false, false, _) => std::mem::size_of::<MIB_UDPROW_OWNER_MODULE>(),
        (true, true, false) => 56,
        (true, false, false) => 24,
    };
    let count = u32_at(data, 0) as usize;
    if capacity < first || count > (capacity - first) / row_size {
        return Err(Error::invalid("Invalid IP owner table."));
    }
    let mut rows = if ports.is_some() {
        Vec::new()
    } else {
        Vec::with_capacity(count)
    };
    for i in 0..count {
        let offset = first + i * row_size;
        let record = &data[offset..offset + row_size];
        if ports.is_some_and(|set| !set.contains(local_port(record, tcp, six))) {
            continue;
        }
        let mut row = decode(record, tcp, six)?;
        if !tcp {
            let timestamp = offset
                + if six {
                    std::mem::offset_of!(MIB_UDP6ROW_OWNER_MODULE, liCreateTimestamp)
                } else {
                    std::mem::offset_of!(MIB_UDPROW_OWNER_MODULE, liCreateTimestamp)
                };
            row.udp_bound = u64::from_ne_bytes(data[timestamp..timestamp + 8].try_into().unwrap());
        }
        if module && services.is_some_and(|s| s.needs_module(row.pid)) {
            row.module = module_name(record, tcp, six);
        }
        rows.push(row);
    }
    Ok(rows)
}

// A loopback resolver may run as a service whose process the unprivileged
// routing core cannot open. Resolve only explicit loopback listeners here.
pub(crate) fn resolver_owner(
    address: SocketAddr,
    tcp: bool,
) -> Result<Option<crate::process::ProcessKey>> {
    if !address.ip().is_loopback() || address.port() == 0 {
        return Err(Error::invalid("Expected a loopback resolver endpoint."));
    }
    let mut ports = SocketPorts::empty();
    ports.add(address.port());
    let rows = read(
        &mut None,
        if tcp { 6 } else { 17 },
        address.is_ipv6(),
        None,
        Some(&ports),
    )?;
    Ok(listener_pid(&rows, address.ip(), tcp).and_then(super::processes::read_key))
}

// A wildcard bind can service the query too. If different processes could
// receive it, there is no proof of recursion and DNS must proceed normally.
fn listener_pid(rows: &[OwnerRow], ip: IpAddr, tcp: bool) -> Option<u32> {
    let mut candidates = rows.iter().filter(|row| {
        (!tcp || row.state == 2) && (row.local.ip == ip || row.local.ip.is_unspecified())
    });
    let pid = candidates.next()?.pid;
    (pid != 0 && candidates.all(|row| row.pid == pid)).then_some(pid)
}

// Reuse only the allocation, never ownership data. A steady-state scan needs
// one Windows call. On growth, leave headroom for concurrent socket creation.
fn read_table(
    scratch: &mut Option<NativeBuffer>,
    mut query: impl FnMut(*mut c_void, &mut u32) -> u32,
) -> Result<&[u8]> {
    const MAX: u32 = 32 * 1024 * 1024;
    let buffer = scratch.get_or_insert_with(|| NativeBuffer::new(64 * 1024));
    for _ in 0..4 {
        let capacity = u32::try_from(buffer.byte_capacity())
            .map_err(|_| Error::invalid("Invalid IP owner table capacity."))?;
        let pointer = buffer.as_mut_ptr();
        let mut written = capacity;
        let error = query(pointer.cast(), &mut written);
        if error == ERROR_INSUFFICIENT_BUFFER {
            if !(4..=MAX).contains(&written) || capacity >= MAX {
                return Err(Error::invalid("IP owner table exceeds its capacity."));
            }
            let next = (written + written / 2).max(capacity * 2).min(MAX);
            *buffer = NativeBuffer::new(next as usize);
            continue;
        }
        if error != 0 {
            return Err(from_win32(error));
        }
        if !(4..=capacity).contains(&written) {
            return Err(Error::invalid("Invalid IP owner table length."));
        }
        return buffer.bytes(pointer, written as usize);
    }
    Err(Error(
        "IP owner table changed repeatedly.".into(),
        Some(ERROR_INSUFFICIENT_BUFFER as i32),
    ))
}

fn module_name(row: &[u8], tcp: bool, six: bool) -> Option<String> {
    let query = |pointer: *mut c_void, length: &mut u32| {
        // SAFETY: row is the complete aligned native owner-module record from
        // GetExtended*Table. Size/layout is selected from those native types.
        unsafe {
            match (tcp, six) {
                (true, true) => {
                    GetOwnerModuleFromTcp6Entry(row.as_ptr().cast(), 0, pointer, length)
                }
                (true, false) => {
                    GetOwnerModuleFromTcpEntry(row.as_ptr().cast(), 0, pointer, length)
                }
                (false, true) => {
                    GetOwnerModuleFromUdp6Entry(row.as_ptr().cast(), 0, pointer, length)
                }
                (false, false) => {
                    GetOwnerModuleFromUdpEntry(row.as_ptr().cast(), 0, pointer, length)
                }
            }
        }
    };
    let mut length = 0;
    if query(std::ptr::null_mut(), &mut length) != ERROR_INSUFFICIENT_BUFFER
        || !(std::mem::size_of::<usize>()..=65536).contains(&(length as usize))
    {
        return None;
    }
    let mut buffer = NativeBuffer::new(length as usize);
    let pointer = buffer.as_mut_ptr();
    if query(pointer.cast(), &mut length) != 0 {
        return None;
    }
    let raw = buffer.bytes(pointer, std::mem::size_of::<usize>()).ok()?;
    let name = usize::from_ne_bytes(raw.try_into().ok()?) as *const u16;
    if name.is_null() {
        return None;
    }
    buffer.unicode(name).ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn resolver_listener_must_have_one_owner_on_the_requested_address() {
        let ip = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let mut exact = decode(&[0; 24], true, false).unwrap();
        exact.local.ip = ip;
        exact.pid = 7;
        exact.state = 2;
        let mut other = exact.clone();
        other.pid = 9;
        other.local.ip = "127.0.0.2".parse().unwrap();
        let mut rows = [exact, other];
        assert_eq!(listener_pid(&rows, ip, false), Some(7));
        rows[1].local.ip = IpAddr::V4(Ipv4Addr::UNSPECIFIED);
        assert_eq!(listener_pid(&rows, ip, false), None);
        assert_eq!(listener_pid(&rows, ip, true), None);
        rows[1].state = 5;
        assert_eq!(listener_pid(&rows, ip, true), Some(7));
        assert!(resolver_owner("192.0.2.1:53".parse().unwrap(), false).is_err());
    }

    #[test]
    fn growing_owner_table_has_headroom_and_retries_with_actual_capacity() {
        let mut calls = 0;
        let mut scratch = None;
        let table = read_table(&mut scratch, |pointer, size| {
            calls += 1;
            assert!(!pointer.is_null());
            if calls == 1 {
                assert!(*size >= 64 * 1024);
                *size = 70000;
                return ERROR_INSUFFICIENT_BUFFER;
            }
            assert!(*size >= 131072);
            *size = 70024;
            0
        })
        .unwrap();
        assert_eq!(table.len(), 70024);
        let old = table.as_ptr();
        let smaller = read_table(&mut scratch, |pointer, size| {
            calls += 1;
            assert_eq!(pointer.cast_const().cast::<u8>(), old);
            *size = 4;
            0
        })
        .unwrap();
        assert_eq!(smaller.len(), 4);
        assert_eq!(calls, 3);
    }
    #[test]
    fn owner_table_rejects_oversized_and_malformed_lengths() {
        assert!(read_table(&mut None, |_, size| {
            *size = 32 * 1024 * 1024 + 1;
            ERROR_INSUFFICIENT_BUFFER
        })
        .is_err());
        assert!(read_table(&mut None, |_, size| {
            *size = 100000;
            0
        })
        .is_err());
    }
    #[test]
    fn native_module_row_sizes_and_basic_offsets_are_preserved() {
        assert_eq!(std::mem::size_of::<MIB_TCPROW_OWNER_MODULE>(), 160);
        assert_eq!(std::mem::size_of::<MIB_TCP6ROW_OWNER_MODULE>(), 192);
        assert_eq!(std::mem::size_of::<MIB_UDPROW_OWNER_MODULE>(), 160);
        assert_eq!(std::mem::size_of::<MIB_UDP6ROW_OWNER_MODULE>(), 176);
        for tcp in [false, true] {
            for six in [false, true] {
                let length = match (tcp, six) {
                    (true, true) => 56,
                    (true, false) => 24,
                    (false, true) => 28,
                    (false, false) => 12,
                };
                let mut bytes = vec![0; length];
                let port = if six {
                    20
                } else if tcp {
                    8
                } else {
                    4
                };
                bytes[port..port + 2].copy_from_slice(&54321u16.to_be_bytes());
                bytes[length - 4..].copy_from_slice(&41u32.to_ne_bytes());
                let row = decode(&bytes, tcp, six).unwrap();
                assert_eq!(row.port, 54321);
                assert_eq!(row.pid, 41);
                assert_eq!(row.local.ip.is_ipv6(), six);
                assert!(decode(&bytes[..length - 1], tcp, six).is_err());
            }
        }
    }
}
