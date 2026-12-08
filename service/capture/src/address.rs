// SPDX-License-Identifier: GPL-3.0-only
use std::net::IpAddr;

/// IPv6 link scope is part of a flow's identity; IPv4 and IPv6-mapped addresses
/// retain their wire family. Value storage needs no per-packet address cache.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Address {
    pub ip: IpAddr,
    pub scope: u32,
}
