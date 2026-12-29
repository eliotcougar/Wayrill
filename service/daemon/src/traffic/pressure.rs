//! Priority counters have a shorter lifetime than traffic totals. Reset by
//! subtracting a raw sample, never by clearing live queues or subtracting
//! percentile summaries. Retain at most one baseline and one display sample.
use super::{timestamp_ms, Duration, Instant};
use serde::{Deserialize, Deserializer};
use serde_json::Value;
use std::collections::BTreeMap;

type Row = BTreeMap<String, u64>;
pub(super) type Pressure = BTreeMap<String, Row>;

#[derive(Default)]
pub(super) struct Window {
    baseline: Pressure,
    since_ms: u64,
    reset_after: Option<Instant>,
    pub sample: Pressure,
}

fn gauge(key: &str) -> bool {
    matches!(
        key,
        "priorityEnabled"
            | "uploadLimit"
            | "downloadLimit"
            | "identifying"
            | "udpPending"
            | "udpQueuedBytes"
    ) || key.ends_with("Active")
        || key.ends_with("Waiting")
        || key.ends_with("Backlog")
}

impl Window {
    pub fn begin(&mut self) {
        *self = Self {
            since_ms: timestamp_ms(),
            ..Self::default()
        };
    }

    pub fn reset(&mut self) {
        self.reset_after = Some(Instant::now());
        for row in self.sample.values_mut() {
            row.retain(|key, _| gauge(key));
        }
    }

    pub fn record(
        &mut self,
        raw: &Pressure,
        requested: Instant,
        timestamp: u64,
        interval: Option<Duration>,
    ) {
        if let Some(after) = self.reset_after {
            // A poll already in flight when the user clicked Reset can still
            // update traffic totals, but cannot establish the priority baseline.
            if requested < after
                || raw.is_empty()
                || self.sample.keys().any(|key| !raw.contains_key(key))
            {
                return;
            }
            self.baseline = raw.clone();
            self.since_ms = timestamp;
            self.reset_after = None;
        }
        let mut next = Pressure::new();
        for (scope, values) in raw {
            let Some(mut row) = summarize(values, self.baseline.get(scope)) else {
                continue;
            };
            if let Some((previous, elapsed)) = self.sample.get(scope).zip(interval) {
                add_rates(&mut row, previous, elapsed);
            }
            row.insert("sinceMs".into(), self.since_ms);
            next.insert(scope.clone(), row);
        }
        self.sample = next;
    }
}

fn add_rates(row: &mut Row, previous: &Row, elapsed: Duration) {
    for key in [
        "highUpload",
        "normalUpload",
        "backgroundUpload",
        "highDownload",
        "normalDownload",
        "backgroundDownload",
    ] {
        let Some((now, then)) = row.get(key).zip(previous.get(key)) else {
            continue;
        };
        if let Some(delta) = now.checked_sub(*then) {
            let Some(rate) = (u128::from(delta) * 1_000_000_000).checked_div(elapsed.as_nanos())
            else {
                continue;
            };
            if let Ok(value) = u64::try_from(rate) {
                row.insert(format!("{key}Rate"), value);
            }
        }
    }
}

// One lookup distribution plus queue, pacing and ten TCP stages per class.
// TCP reports a duration sum per stage and one DNS error count per class.
const TCP_STAGES: usize = 3 * 10;
const DISTRIBUTIONS: usize = 7 + TCP_STAGES;
const COUNTERS: usize = 58 + 3 + TCP_STAGES;
const MAX_BUCKETS: usize = 15;
const MAX_RAW: usize = COUNTERS + DISTRIBUTIONS * MAX_BUCKETS;
const MAX_SUMMARY: usize = COUNTERS + DISTRIBUTIONS * 2 + TCP_STAGES;

pub(super) fn deserialize<'de, D: Deserializer<'de>>(input: D) -> Result<Pressure, D::Error> {
    let Value::Object(mut raw) = Value::deserialize(input)? else {
        return Ok(Pressure::new());
    };
    let mut result = Pressure::new();
    for scope in ["host", "sharing"] {
        let Some(Value::Object(row)) = raw.remove(scope) else {
            continue;
        };
        if row.len() > MAX_RAW {
            continue;
        }
        let counters: Row = row
            .into_iter()
            .filter_map(|(key, value)| {
                let count = value.as_u64()?;
                (key.len() <= 32
                    && key.bytes().all(|b| b.is_ascii_alphanumeric())
                    && !key.ends_with("Rate")
                    && key != "sinceMs")
                    .then_some((key, count))
            })
            .collect();
        if !counters.is_empty() {
            result.insert(scope.into(), counters);
        }
    }
    Ok(result)
}

fn summarize(row: &Row, baseline: Option<&Row>) -> Option<Row> {
    let mut counters = Row::new();
    let mut groups = BTreeMap::<&str, Vec<(u32, u64)>>::new();
    for (key, &value) in row {
        let count = if gauge(key) {
            value
        } else {
            value.saturating_sub(baseline.and_then(|b| b.get(key)).copied().unwrap_or(0))
        };
        if let Some((name, suffix)) = key.split_once("Ms") {
            let bound = if suffix == "Overflow" {
                u32::MAX
            } else {
                let Ok(bound) = suffix.parse() else { continue };
                bound
            };
            groups.entry(name).or_default().push((bound, count));
        } else {
            counters.insert(key.clone(), count);
        }
    }
    if counters.len() > COUNTERS || groups.len() > DISTRIBUTIONS {
        return None;
    }
    for (name, mut buckets) in groups {
        let total: u128 = buckets.iter().map(|(_, n)| u128::from(*n)).sum();
        if total == 0 || name.len() + "P99Over".len() > 32 || buckets.len() > MAX_BUCKETS {
            continue;
        }
        if name.contains("Tcp") {
            counters.insert(format!("{name}Count"), u64::try_from(total).ok()?);
        }
        buckets.sort_unstable();
        for percentile in [95u8, 99] {
            let mut rank = (total * u128::from(percentile)).div_ceil(100);
            let mut previous = 0;
            for &(bound, count) in &buckets {
                if rank <= u128::from(count) {
                    let (kind, limit) = if bound == u32::MAX {
                        ("Over", previous)
                    } else {
                        ("Ms", bound)
                    };
                    counters.insert(format!("{name}P{percentile}{kind}"), u64::from(limit));
                    break;
                }
                rank -= u128::from(count);
                previous = bound;
            }
        }
    }
    (counters.len() <= MAX_SUMMARY).then_some(counters)
}

#[cfg(test)]
mod tests {
    use super::super::metrics::Counters;
    use super::*;
    use serde_json::json;

    #[test]
    fn priority_rates_require_two_consistent_measurements() {
        let old: Pressure =
            serde_json::from_value(json!({"host":{"highUpload":100,"normalDownload":92}})).unwrap();
        let new: Pressure = serde_json::from_value(
            json!({"host":{"highUpload":160,"normalDownload":5},"sharing":{"highUpload":90}}),
        )
        .unwrap();
        let mut window = Window::default();
        let now = Instant::now();
        window.record(&old, now, 1000, None);
        window.record(&new, now, 2500, Some(Duration::from_millis(1500)));
        assert_eq!(window.sample["host"]["highUploadRate"], 40);
        assert!(!window.sample["host"].contains_key("normalDownloadRate"));
        assert!(!window.sample["sharing"].contains_key("highUploadRate"));
        window.record(&new, now, 5000, None);
        assert!(!window.sample["host"].contains_key("highUploadRate"));
    }

    #[test]
    fn delay_ranks_follow_numeric_buckets_and_preserve_the_open_tail() {
        let sample: Counters = serde_json::from_value(json!({
            "inbound":{}, "outbound":{}, "pressure":{"host":{
                "lookupMs4":94, "lookupMs100":3, "lookupMs16":1, "lookupMs2000":0,
                "lookupMsOverflow":2, "lookups":101, "normalWaitMs4":0,
                "backgroundPaceMs32":4,
                "highTcpDialMs1":98, "highTcpDialMs200":2,
                "highTcpFailedMs10000":3, "backgroundTcpIdentifyMs500":8,
                "backgroundTcpIdentifyMsOverflow":1
            }}
        }))
        .unwrap();
        assert_eq!(
            json!(summarize(&sample.pressure["host"], None).unwrap()),
            json!({
                "lookups":101, "lookupP95Ms":16, "lookupP99Over":2000,
                "backgroundPaceP95Ms":32, "backgroundPaceP99Ms":32,
                "highTcpDialCount":100, "highTcpDialP95Ms":1, "highTcpDialP99Ms":200,
                "highTcpFailedCount":3, "highTcpFailedP95Ms":10000, "highTcpFailedP99Ms":10000,
                "backgroundTcpIdentifyCount":9, "backgroundTcpIdentifyP95Over":500,
                "backgroundTcpIdentifyP99Over":500
            })
        );
    }
}
