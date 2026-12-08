// SPDX-License-Identifier: GPL-3.0-only
use std::net::IpAddr;
#[derive(Clone, Debug)]
pub struct InterfaceInfo {
    pub id: String,
    pub name: String,
    pub description: String,
    pub status: u32,
    pub ipv4_index: u32,
    pub ipv6_index: u32,
    pub addresses: Vec<(IpAddr, u8)>,
}
pub(crate) fn guid(value: &str) -> Option<[u8; 16]> {
    let value = value
        .strip_prefix('{')
        .and_then(|v| v.strip_suffix('}'))
        .unwrap_or(value);
    if value.len() != 36
        || value.as_bytes().iter().enumerate().any(|(i, b)| {
            if [8, 13, 18, 23].contains(&i) {
                *b != b'-'
            } else {
                !b.is_ascii_hexdigit()
            }
        })
    {
        return None;
    }
    let digits: Vec<u8> = value.bytes().filter(|b| *b != b'-').collect();
    let mut output = [0; 16];
    for (i, pair) in digits.as_chunks::<2>().0.iter().enumerate() {
        let digit = |b: u8| {
            if b.is_ascii_digit() {
                b - b'0'
            } else {
                b.to_ascii_lowercase() - b'a' + 10
            }
        };
        output[i] = digit(pair[0]) * 16 + digit(pair[1]);
    }
    Some(output)
}
