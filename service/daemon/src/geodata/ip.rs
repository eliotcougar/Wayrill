//! Canonical prefixes for a single native GeoIP/CIDR selector. Negation applies
//! only to address families present in the set, like the pinned IPSet matcher.
use super::{check_stopped, invalid, Query};
use serde_json::{json, Value};
use std::{
    net::{IpAddr, Ipv4Addr, Ipv6Addr},
    sync::atomic::AtomicBool,
};
use wayrill_protocol::Result;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Prefix {
    address: u128,
    width: u32,
    bits: u32,
}
impl Prefix {
    pub(super) fn from_bytes(bytes: &[u8], bits: u64) -> Result<Self> {
        let (address, width) = match bytes.len() {
            4 => (u32::from_be_bytes(bytes.try_into().unwrap()) as u128, 32),
            16 => (u128::from_be_bytes(bytes.try_into().unwrap()), 128),
            _ => return Err(invalid("Invalid GeoIP address.")),
        };
        let bits = u32::try_from(bits)
            .ok()
            .filter(|&bits| bits <= width)
            .ok_or_else(|| invalid("Invalid GeoIP prefix."))?;
        Ok(Self {
            address,
            width,
            bits,
        })
    }
    pub(super) fn parse(text: &str) -> Result<Self> {
        let (address, bits) = text
            .split_once('/')
            .map_or((text, None), |(a, b)| (a, Some(b)));
        let ip: IpAddr = address
            .parse()
            .map_err(|_| invalid("Enter a valid IPv4/IPv6 address or CIDR."))?;
        let (address, width) = match ip {
            IpAddr::V4(ip) => (u32::from(ip) as u128, 32),
            IpAddr::V6(ip) => {
                if let Some(v4) = ip.to_ipv4_mapped() {
                    (u32::from(v4) as u128, 32)
                } else {
                    (u128::from(ip), 128)
                }
            }
        };
        let bits = match bits {
            None | Some("") => width,
            Some(b) => b
                .parse::<u32>()
                .map_err(|_| invalid("Invalid CIDR prefix length."))?,
        };
        if bits > width {
            return Err(invalid("CIDR prefix exceeds its address family."));
        }
        Ok(Self {
            address,
            width,
            bits,
        })
    }
    fn interval(self) -> (u128, u128) {
        let hosts = self.width - self.bits;
        let mask = if hosts == 128 {
            u128::MAX
        } else {
            (1u128 << hosts) - 1
        };
        let low = self.address & !mask;
        (low, low | mask)
    }
    fn display(self) -> String {
        let address = if self.width == 32 {
            Ipv4Addr::from(u32::try_from(self.address).expect("IPv4 prefix")).to_string()
        } else {
            Ipv6Addr::from(self.address).to_string()
        };
        format!("{address}/{}", self.bits)
    }
}
type Interval = (u128, u128);

// Keep IPv4 compact even on a machine browsing a multi-million-record DAT.
#[derive(Default)]
pub(super) struct Ranges {
    v4: Vec<(u32, u32)>,
    v6: Vec<Interval>,
}

fn merge<T: Copy + Ord + Into<u128>>(ranges: &mut Vec<(T, T)>, stop: &AtomicBool) -> Result<()> {
    check_stopped(stop)?;
    ranges.sort_unstable();
    let mut used = 0;
    for i in 0..ranges.len() {
        if i.is_multiple_of(1024) {
            check_stopped(stop)?;
        }
        let (low, high) = ranges[i];
        if used > 0 {
            let end = &mut ranges[used - 1].1;
            if low.into() <= (*end).into().saturating_add(1) {
                *end = high.max(*end);
                continue;
            }
        }
        ranges[used] = (low, high);
        used += 1;
    }
    ranges.truncate(used);
    Ok(())
}

impl Ranges {
    pub(super) fn prepare(
        prefixes: impl IntoIterator<Item = Result<Prefix>>,
        stop: &AtomicBool,
    ) -> Result<Self> {
        let mut ranges = Self::default();
        for (i, prefix) in prefixes.into_iter().enumerate() {
            if i.is_multiple_of(1024) {
                check_stopped(stop)?;
            }
            let prefix = prefix?;
            let (low, high) = prefix.interval();
            if prefix.width == 32 {
                ranges
                    .v4
                    .push((u32::try_from(low).unwrap(), u32::try_from(high).unwrap()));
            } else {
                ranges.v6.push((low, high));
            }
        }
        merge(&mut ranges.v4, stop)?;
        merge(&mut ranges.v6, stop)?;
        Ok(ranges)
    }
    pub(super) fn into_cache(mut self) -> Option<Self> {
        const MAX_BYTES: usize = 8 * 1024 * 1024;
        // Merging overlapping prefixes can leave a small result in a very
        // large allocation. Budget the merged set, then release unused space.
        if size_of_val(self.v4.as_slice()) + size_of_val(self.v6.as_slice()) > MAX_BYTES {
            return None;
        }
        self.v4.shrink_to_fit();
        self.v6.shrink_to_fit();
        Some(self)
    }
    pub(super) fn page(&self, q: &Query, stop: &AtomicBool) -> Result<Value> {
        check_stopped(stop)?;
        let v4 = self.v4.iter().map(|&(a, b)| (u128::from(a), u128::from(b)));
        let v6 = self.v6.iter().copied();
        let intervals = selected(v4, 32, q.inverse).chain(selected(v6, 128, q.inverse));
        let mut rows = Vec::new();
        let mut total = 0usize;
        let mut visited = 0usize;
        let needle = q.query.to_lowercase();
        for (width, mut low, high) in intervals {
            loop {
                if visited.is_multiple_of(1024) {
                    check_stopped(stop)?;
                }
                visited += 1;
                if visited > 4_000_000 {
                    return Err(invalid(
                        "The expression exceeds the preview limit of 4,000,000 ranges.",
                    ));
                }
                let span = high.checked_sub(low).and_then(|n| n.checked_add(1));
                let fit = span.map_or(128, |n| 127 - n.leading_zeros());
                let host = low.trailing_zeros().min(width).min(fit);
                let visible = total >= q.offset && rows.len() < q.limit;
                if !visible && needle.is_empty() {
                    total += 1;
                } else {
                    let value = Prefix {
                        address: low,
                        width,
                        bits: width - host,
                    }
                    .display();
                    if needle.is_empty() || value.contains(&needle) {
                        if visible {
                            rows.push(json!({"value":value,"preview":value}));
                        }
                        total += 1;
                    }
                }
                let Some(step) = 1u128.checked_shl(host) else {
                    break;
                };
                let Some(next) = low.checked_add(step) else {
                    break;
                };
                if next > high {
                    break;
                }
                low = next;
            }
        }
        Ok(
            json!({"ready":true,"total":total,"offset":q.offset,"limit":q.limit,"rows":rows,"group":null}),
        )
    }
}

// The complement is the gaps before, between and after the merged intervals.
// No records in a family means no match for that family even under negation.
fn selected(
    ranges: impl Iterator<Item = Interval>,
    width: u32,
    inverse: bool,
) -> impl Iterator<Item = (u32, u128, u128)> {
    let max = if width == 32 {
        u128::from(u32::MAX)
    } else {
        u128::MAX
    };
    let mut next = None;
    ranges.map(Some).chain([None]).filter_map(move |range| {
        if !inverse {
            return range.map(|(a, b)| (width, a, b));
        }
        if let Some((low, high)) = range {
            let start = next.unwrap_or(0);
            next = high.checked_add(1);
            (start < low).then(|| (width, start, low - 1))
        } else {
            next.filter(|&start| start <= max)
                .map(|start| (width, start, max))
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    fn preview(values: &[&str], inverse: bool) -> Value {
        let mut q = super::super::tests::query("geoip");
        q.inverse = inverse;
        let stop = AtomicBool::new(false);
        Ranges::prepare(values.iter().map(|s| Prefix::parse(s)), &stop)
            .unwrap()
            .page(&q, &stop)
            .unwrap()
    }
    #[test]
    fn overlapping_records_fit_the_cache_after_merging() {
        let stop = AtomicBool::new(false);
        let prefix = Prefix::parse("::/0").unwrap();
        let ranges = Ranges::prepare((0..=262_144).map(|_| Ok(prefix)), &stop).unwrap();
        let cached = ranges.into_cache().unwrap();
        assert_eq!(cached.v6, [(0, u128::MAX)]);
        assert!(cached.v6.capacity() * size_of::<Interval>() <= 8 * 1024 * 1024);
    }

    #[test]
    fn merges_masks_and_presents_the_actual_complement() {
        let p = preview(&["192.0.2.129/25", "192.0.2.1/25", "192.0.2.0/24"], false);
        assert_eq!(p["total"], 1);
        assert_eq!(p["rows"][0]["value"], "192.0.2.0/24");
        let p = preview(&["0.0.0.0/1"], true);
        assert_eq!(
            p["rows"],
            json!([{"value":"128.0.0.0/1","preview":"128.0.0.0/1"}])
        );
        assert_eq!(preview(&["0.0.0.0/0", "::/0"], true)["total"], 0);
        assert_eq!(preview(&["::/1"], true)["rows"][0]["value"], "8000::/1");
    }
    #[test]
    fn handles_boundaries_single_hosts_and_native_family_scope() {
        assert_eq!(preview(&["0.0.0.0"], true)["total"], 32);
        assert_eq!(preview(&["::"], true)["total"], 128);
        assert_eq!(
            preview(&["255.255.255.255"], false)["rows"][0]["value"],
            "255.255.255.255/32"
        );
        assert_eq!(
            preview(&["ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff"], false)["total"],
            1
        );
        assert!(Prefix::parse("1.2.3.4/33").is_err());
        assert!(Prefix::parse("::/129").is_err());
        assert!(Prefix::parse("::ffff:192.0.2.1/120").is_err());
    }
}
