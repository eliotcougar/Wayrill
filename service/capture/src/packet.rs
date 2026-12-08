// SPDX-License-Identifier: GPL-3.0-only
use crate::address::Address;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Flow {
    pub protocol: u8,
    pub local: Address,
    pub local_port: u16,
    pub remote: Address,
    pub remote_port: u16,
}
