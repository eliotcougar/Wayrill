//! One HTTP/1.0 response from the authenticated metrics bridge. Xray can
//! leave the virtual stream open after the response, so EOF is never required.
use super::{is_resolver_id, resolvers::Samples as ResolverCounts, Sample};
use serde::{
    de::{value::MapAccessDeserializer, MapAccess, Visitor},
    Deserialize, Deserializer,
};
use serde_json::Value;
use std::{
    collections::BTreeMap,
    io::{self, ErrorKind},
    time::Instant,
};
use wayrill_protocol::MAX_METRICS_RESPONSE;

const HEADER_LIMIT: usize = 64 * 1024; // Includes the terminating CRLF pair.

// Serde also accepts positional arrays for named structs. Xray counters
// must use keys: [42, 7] cannot establish which direction is the upload.
struct Object<T>(T);

impl<'de, T: Deserialize<'de>> Deserialize<'de> for Object<T> {
    fn deserialize<D: Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        struct Fields<T>(std::marker::PhantomData<T>);

        impl<'de, T: Deserialize<'de>> Visitor<'de> for Fields<T> {
            type Value = Object<T>;

            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a metrics object")
            }

            fn visit_map<M: MapAccess<'de>>(self, fields: M) -> Result<Self::Value, M::Error> {
                T::deserialize(MapAccessDeserializer::new(fields)).map(Object)
            }
        }

        input.deserialize_map(Fields(std::marker::PhantomData))
    }
}

#[derive(Default, Clone, Copy)]
pub(super) struct Directions {
    pub uplink: Option<u64>,
    pub downlink: Option<u64>,
}

impl<'de> Deserialize<'de> for Directions {
    fn deserialize<D: Deserializer<'de>>(input: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Row {
            uplink: Option<u64>,
            downlink: Option<u64>,
        }
        let Object(Row { uplink, downlink }) = Object::deserialize(input)?;
        Ok(Self { uplink, downlink })
    }
}

#[derive(Default, Deserialize)]
pub(crate) struct Counters {
    pub(super) inbound: BTreeMap<String, Directions>,
    pub(super) outbound: BTreeMap<String, Directions>,
    #[serde(default, deserialize_with = "resolver_counts")]
    pub(super) resolver: Option<ResolverCounts>,
    #[serde(default, deserialize_with = "super::pressure::deserialize")]
    pub(super) pressure: super::pressure::Pressure,
    #[serde(skip)]
    pub(super) requested_at: Option<Instant>,
}

// Optional diagnostics cannot invalidate an otherwise usable traffic sample.
fn resolver_counts<'de, D: Deserializer<'de>>(
    input: D,
) -> Result<Option<ResolverCounts>, D::Error> {
    let Value::Object(servers) = Value::deserialize(input)? else {
        return Ok(None);
    };
    Ok((servers.len() <= 1024).then(|| {
        servers
            .into_iter()
            .filter_map(|(id, row)| {
                if !is_resolver_id(&id) || !row.is_object() {
                    return None;
                }
                Some((id, serde_json::from_value(row).ok()?))
            })
            .collect()
    }))
}

#[derive(Deserialize)]
struct Document {
    stats: Object<Counters>,
    #[serde(
        default,
        rename = "routeTraffic",
        deserialize_with = "super::routes::deserialize"
    )]
    routes: Option<super::routes::Totals>,
    #[serde(default)]
    observatory: Value,
    #[serde(default, rename = "fakeDns")]
    fake_dns: Value,
}

pub(super) fn read(mut receive: impl FnMut(&mut [u8]) -> io::Result<usize>) -> io::Result<Sample> {
    let mut buf = [0; 8192];
    let mut response = Vec::new();
    let mut more = |response: &mut Vec<u8>| -> io::Result<()> {
        let remaining = MAX_METRICS_RESPONSE - response.len();
        if remaining == 0 {
            return Err(ErrorKind::InvalidData.into());
        }
        let limit = remaining.min(buf.len());
        let n = receive(&mut buf[..limit])?;
        if n == 0 {
            return Err(ErrorKind::UnexpectedEof.into());
        }
        response.extend_from_slice(&buf[..n]);
        Ok(())
    };

    let start = loop {
        // Only the final three bytes can begin a delimiter split across reads.
        let offset = response.len().saturating_sub(3);
        more(&mut response)?;
        let header = &response[..response.len().min(HEADER_LIMIT)];
        if let Some(end) = header[offset..].windows(4).position(|w| w == b"\r\n\r\n") {
            break offset + end + 4;
        }
        if response.len() >= HEADER_LIMIT {
            return Err(ErrorKind::InvalidData.into());
        }
    };
    if let Some(length) = content_length(&response[..start - 4])? {
        if length > MAX_METRICS_RESPONSE - start {
            return Err(ErrorKind::InvalidData.into());
        }
        let end = start + length;
        while response.len() < end {
            more(&mut response)?;
        }
        if response.len() != end {
            return Err(ErrorKind::InvalidData.into());
        }
    } else {
        let mut frame = JsonFrame::default();
        let mut offset = start;
        while !frame.complete(&response[offset..])? {
            offset = response.len();
            more(&mut response)?;
        }
    }

    // Preserve receipt time even if parsing or the lifecycle coordinator is slow.
    let observed_at = Instant::now();
    let timestamp_ms = super::timestamp_ms();
    let Object(doc): Object<Document> =
        serde_json::from_slice(&response[start..]).map_err(|_| ErrorKind::InvalidData)?;
    Ok(Sample {
        routes: doc.routes,
        counters: doc.stats.0,
        observatory: crate::observation::sanitize(&doc.observatory),
        fake_dns: crate::fakedns::Usage::from_metrics(&doc.fake_dns),
        observed_at,
        timestamp_ms,
    })
}

fn content_length(header: &[u8]) -> io::Result<Option<usize>> {
    let mut lines = std::str::from_utf8(header)
        .map_err(|_| ErrorKind::InvalidData)?
        .split("\r\n");
    let line = lines.next().unwrap_or_default();
    if line.contains(['\r', '\n']) {
        return Err(ErrorKind::InvalidData.into());
    }
    let mut status = line.split_ascii_whitespace();
    if !matches!(status.next(), Some("HTTP/1.0" | "HTTP/1.1")) || status.next() != Some("200") {
        return Err(ErrorKind::InvalidData.into());
    }
    let mut length = None;
    for line in lines {
        let (name, value) = line.split_once(':').ok_or(ErrorKind::InvalidData)?;
        if name.is_empty()
            || name.bytes().any(|b| !b.is_ascii_graphic())
            || name.eq_ignore_ascii_case("transfer-encoding")
            || value.contains(['\r', '\n'])
        {
            return Err(ErrorKind::InvalidData.into());
        }
        if name.eq_ignore_ascii_case("content-length") {
            let digits = value.trim_matches([' ', '\t']);
            if !digits.bytes().all(|b| b.is_ascii_digit()) {
                return Err(ErrorKind::InvalidData.into());
            }
            let n = digits.parse().map_err(|_| ErrorKind::InvalidData)?;
            if length.is_some_and(|old| old != n) {
                return Err(ErrorKind::InvalidData.into());
            }
            length = Some(n);
        }
    }
    Ok(length)
}

// Only locate the end of the outer object. Serde validates the complete document.
#[derive(Default)]
struct JsonFrame {
    depth: usize,
    quoted: bool,
    escaped: bool,
}

impl JsonFrame {
    fn complete(&mut self, chunk: &[u8]) -> io::Result<bool> {
        for &byte in chunk {
            if self.depth == 0 {
                if byte.is_ascii_whitespace() {
                    continue;
                }
                if byte != b'{' {
                    return Err(ErrorKind::InvalidData.into());
                }
                self.depth = 1;
            } else if self.quoted {
                if self.escaped {
                    self.escaped = false;
                } else if byte == b'\\' {
                    self.escaped = true;
                } else if byte == b'"' {
                    self.quoted = false;
                }
            } else {
                match byte {
                    b'"' => self.quoted = true,
                    b'{' | b'[' => self.depth += 1,
                    b'}' | b']' => {
                        self.depth -= 1;
                        if self.depth == 0 {
                            return Ok(true);
                        }
                    }
                    _ => {}
                }
            }
        }
        Ok(false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::io::Read;

    const BODY: &str = r#"{"stats":{"inbound":{},"outbound":{}}}"#;

    fn decode(mut bytes: &[u8], chunk: usize) -> io::Result<Sample> {
        read(|buf| {
            let n = chunk.min(buf.len());
            bytes.read(&mut buf[..n])
        })
    }

    #[test]
    fn accepts_every_split_without_eof_and_only_keeps_bounded_telemetry() {
        let id = "wra-AAAAAAAAAAAAAAAAAAAAAA";
        let body = json!({
            "cmdline": ["private"],
            "routeTraffic": {"wrr-test": [u64::MAX, 42], "": [17, 0]},
            "stats": {
                "user": {"private": {}},
                "inbound": {"client": {"uplink": u64::MAX, "downlink": null}},
                "outbound": {"name [ } \" \\ \u{1F917}": {"downlink": 456}},
                "resolver": {id: {"attempts": 17}, "private": {"attempts": 42}},
                "pressure": {"host":{"udpPending":8,"malformed":"x"},"private":{"secret":1}}
            },
            "observatory": {"proxy":{"alive":true,"delay":150,"reason":"private"}},
            "fakeDns": [{"ipPool":"198.18.0.0/15","capacity":128,"used":7}]
        })
        .to_string();
        for length in [String::new(), format!("Content-Length: {}\r\n", body.len())] {
            let wire = format!("HTTP/1.0 200 OK\r\n{length}\r\n{body}");
            let bytes = wire.as_bytes();
            for split in 1..bytes.len() {
                let mut pieces = [&bytes[..split], &bytes[split..]].into_iter();
                let sample = read(|buf| {
                    let piece = pieces.next().expect("must not wait for EOF");
                    buf[..piece.len()].copy_from_slice(piece);
                    Ok(piece.len())
                })
                .unwrap();
                let routes = sample.routes.unwrap();
                assert_eq!(routes["wrr-test"], [u64::MAX, 42]);
                assert_eq!(routes[""], [17, 0]);
                let stats = sample.counters;
                assert_eq!(stats.inbound["client"].uplink, Some(u64::MAX));
                assert_eq!(stats.inbound["client"].downlink, None);
                assert_eq!(
                    stats.outbound["name [ } \" \\ \u{1F917}"].downlink,
                    Some(456)
                );
                let resolvers = stats.resolver.unwrap();
                assert_eq!(resolvers.len(), 1);
                assert_eq!(resolvers[id].attempts, 17);
                assert_eq!(json!(stats.pressure), json!({"host":{"udpPending":8}}));
                assert_eq!(
                    sample.observatory,
                    json!({"proxy":{"alive":true,"delay":150}})
                );
                assert_eq!(serde_json::to_value(sample.fake_dns).unwrap()["used"], 7);
            }
        }
    }

    #[test]
    fn bad_optional_diagnostics_do_not_invalidate_traffic() {
        let data = b"HTTP/1.1 200 OK\r\n\r\n\
            {\"stats\":{\"inbound\":{},\"outbound\":{},\"resolver\":[]},\
            \"routeTraffic\":{\"wrr-bad\":[1,null]},\"observatory\":false,\"fakeDns\":[{\"capacity\":0}]}";
        let sample = decode(data, 1).unwrap();
        assert!(sample.counters.resolver.is_none());
        assert!(sample.routes.is_none());
        assert!(sample.observatory.is_null());
        assert!(sample.fake_dns.is_none());
    }

    #[test]
    fn applies_the_same_header_and_response_limits_across_reads() {
        let start = "HTTP/1.0 200 OK\r\nX-Pad: ";
        for size in [HEADER_LIMIT, HEADER_LIMIT + 1] {
            let padding = "x".repeat(size - start.len() - 4);
            let input = format!("{start}{padding}\r\n\r\n{BODY}");
            for chunk in [1, 4095, 8192] {
                assert_eq!(
                    decode(input.as_bytes(), chunk).is_ok(),
                    size == HEADER_LIMIT
                );
            }
        }
        let mut bytes = b"HTTP/1.0 200 OK\r\n\r\n".to_vec();
        bytes.resize(MAX_METRICS_RESPONSE - BODY.len(), b' ');
        bytes.extend_from_slice(BODY.as_bytes());
        assert!(decode(&bytes, 8192).is_ok());
        bytes.insert(HEADER_LIMIT, b' ');
        assert!(decode(&bytes, 8192).is_err());
    }

    #[test]
    fn rejects_bad_framing_and_invalid_counters_before_publication() {
        let length = BODY.len();
        for wire in [
            format!("HTTP/1.0 302 Found\r\n\r\n{BODY}"),
            format!("HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n{BODY}"),
            format!(
                "HTTP/1.0 200 OK\r\nContent-Length: {length}\r\nContent-Length: 4\r\n\r\n{BODY}"
            ),
            format!("HTTP/1.0 200 OK\r\nContent-Length: +{length}\r\n\r\n{BODY}"),
            format!(
                "HTTP/1.0 200 OK\r\nContent-Length: {}\r\n\r\n{BODY}",
                usize::MAX
            ),
            format!(
                "HTTP/1.0 200 OK\r\nContent-Length: {}\r\n\r\n{BODY}",
                length + 1
            ),
            format!(
                "HTTP/1.0 200 OK\r\nContent-Length: {}\r\n\r\n{BODY}",
                length - 1
            ),
            format!("HTTP/1.0 200 OK\r\n\r\n{}", &BODY[..length - 1]),
            "HTTP/1.0 200 OK\r\n\r\n{\"stats\":{\"outbound\":{}}}".into(),
        ] {
            for chunk in [1, 8192] {
                assert!(decode(wire.as_bytes(), chunk).is_err(), "{wire:?}");
            }
        }
        for body in [
            r#"[{"inbound":{},"outbound":{}},null,null]"#,
            r#"{"stats":[{},{},null]}"#,
            r#"{"stats":{"inbound":{"a":[42,7]},"outbound":{}}}"#,
            r#"{"stats":{"inbound":{"a":{"uplink":-1}},"outbound":{}}}"#,
            r#"{"stats":{"inbound":{},"outbound":{"a":{"uplink":"1"}}}}"#,
            r#"{"stats":{"inbound":{},"outbound":{"a":{"downlink":0.5}}}}"#,
            r#"{"stats":{"inbound":{"a":{"uplink":18446744073709551616}},"outbound":{}}}"#,
        ] {
            let wire = format!(
                "HTTP/1.0 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                body.len()
            );
            assert!(decode(wire.as_bytes(), 8192).is_err(), "{body}");
        }
    }
}
