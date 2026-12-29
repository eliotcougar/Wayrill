use super::{is_resolver_id, timestamp_ms, Instant, ACTIVITY_WINDOW};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use wayrill_protocol::{ApiError, Result};

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq)]
pub(super) struct Counts {
    pub attempts: u64,
    #[serde(default)]
    pub cached: u64,
    #[serde(default)]
    pub replies: u64,
    #[serde(default)]
    pub micros: u64,
    #[serde(default)]
    pub failed: u64,
}

pub(super) type Samples = BTreeMap<String, Counts>;

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Request {
    pub instance_id: String,
    pub generation: u64,
    pub revision: u64,
    pub ids: Vec<String>,
}

enum Baseline {
    Pending(Instant),
    Active { since: u64, counts: Counts },
}

#[derive(Default)]
pub(super) struct Resolvers {
    latest: Option<Samples>,
    recent: BTreeMap<String, u64>,
    observed_at: Option<Instant>,
    started: u64,
    // A server can occur in several preferences. Resets only touch the
    // expanded slots of the selected node, never the glow deltas.
    baselines: BTreeMap<String, Baseline>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Row {
    since_ms: u64,
    cached: u64,
    replies: u64,
    micros: u64,
    failed: u64,
}

impl Resolvers {
    pub fn begin(&mut self) {
        *self = Self {
            started: timestamp_ms(),
            ..Self::default()
        };
    }
    pub fn invalidate(&mut self) {
        self.latest = None;
        self.recent.clear();
        self.observed_at = None;
    }
    pub fn record(
        &mut self,
        samples: Option<Samples>,
        now: Instant,
        requested: Instant,
        timestamp: u64,
    ) {
        self.recent.clear();
        if let Some(current) = &samples {
            if let Some(previous) = self.latest.as_ref().filter(|_| self.fresh(now)) {
                for (id, counts) in current {
                    if let Some(last) = previous.get(id) {
                        let delta = counts.attempts.saturating_sub(last.attempts);
                        if delta > 0 {
                            self.recent.insert(id.clone(), delta);
                        }
                    }
                }
            }
            for (id, baseline) in &mut self.baselines {
                if matches!(baseline, Baseline::Pending(after) if requested >= *after) {
                    if let Some(counts) = current.get(id) {
                        *baseline = Baseline::Active {
                            since: timestamp,
                            counts: *counts,
                        };
                    }
                }
            }
        }
        self.latest = samples;
        self.observed_at = Some(now);
    }
    fn fresh(&self, now: Instant) -> bool {
        self.observed_at
            .is_some_and(|at| now.saturating_duration_since(at) < ACTIVITY_WINDOW)
    }
    pub fn snapshot(&self, now: Instant) -> Value {
        if !self.fresh(now) {
            return json!([]);
        }
        json!(self
            .recent
            .iter()
            .map(|(id, attempts)| json!({"id":id,"attempts":attempts}))
            .collect::<Vec<_>>())
    }
    pub fn statistics(&mut self, ids: Vec<String>, reset: bool) -> Result<Value> {
        if ids.is_empty() || ids.len() > 1024 || !ids.iter().all(|id| is_resolver_id(id)) {
            return Err(ApiError::new(
                "INVALID_PARAMS",
                "Select the DNS servers in one node.",
            ));
        }
        let now = Instant::now();
        let current = self
            .latest
            .as_ref()
            .filter(|_| self.fresh(now))
            .ok_or_else(|| ApiError::new("UNAVAILABLE", "Waiting for current DNS measurements."))?;
        if !ids.iter().all(|id| current.contains_key(id)) {
            return Err(ApiError::new(
                "UNAVAILABLE",
                "DNS statistics are unavailable for this server list.",
            ));
        }
        if reset {
            for id in ids {
                self.baselines.insert(id, Baseline::Pending(now));
            }
            return Ok(json!({"pending":true}));
        }
        let mut rows = BTreeMap::new();
        for id in ids {
            let (since_ms, start) = match self.baselines.get(&id) {
                Some(Baseline::Pending(_)) => return Ok(json!({"pending":true})),
                Some(Baseline::Active { since, counts }) => (*since, *counts),
                None => (self.started, Counts::default()),
            };
            let sample = current[&id];
            rows.insert(
                id,
                Row {
                    since_ms,
                    cached: sample.cached.saturating_sub(start.cached),
                    replies: sample.replies.saturating_sub(start.replies),
                    micros: sample.micros.saturating_sub(start.micros),
                    failed: sample.failed.saturating_sub(start.failed),
                },
            );
        }
        Ok(json!({"pending":false,"rows":rows}))
    }
}

#[cfg(test)]
mod tests {
    use super::super::SAMPLE_INTERVAL;
    use super::*;

    #[test]
    fn resolver_activity_keeps_independent_baselines_and_expires() {
        let at = Instant::now();
        let preference = "wra-AAAAAAAAAAAAAAAAAAAAAA";
        let fallback = "wra-BBBBBBBBBBBBBBBBBBBBBB";
        let source = |a, b| {
            Some(BTreeMap::from([
                (
                    preference.into(),
                    Counts {
                        attempts: a,
                        ..Default::default()
                    },
                ),
                (
                    fallback.into(),
                    Counts {
                        attempts: b,
                        ..Default::default()
                    },
                ),
            ]))
        };
        let mut activity = Resolvers::default();
        activity.record(source(50, 25), at, at, 100);
        assert_eq!(activity.snapshot(at), json!([]));
        activity.record(source(52, 25), at + SAMPLE_INTERVAL, at, 100);
        assert_eq!(
            activity.snapshot(at + SAMPLE_INTERVAL),
            json!([{"id":preference,"attempts":2}])
        );
        activity.record(source(52, 26), at + SAMPLE_INTERVAL * 2, at, 100);
        assert_eq!(
            activity.snapshot(at + SAMPLE_INTERVAL * 2),
            json!([{"id":fallback,"attempts":1}])
        );
        assert_eq!(
            activity.snapshot(at + SAMPLE_INTERVAL * 2 + ACTIVITY_WINDOW),
            json!([])
        );
        let later = at + ACTIVITY_WINDOW + SAMPLE_INTERVAL * 3;
        activity.record(None, later, at, 100);
        activity.record(source(100, 27), later + SAMPLE_INTERVAL, at, 100);
        assert_eq!(activity.snapshot(later + SAMPLE_INTERVAL), json!([]));
    }
    #[test]
    fn reset_is_scoped_to_selected_slots_and_does_not_reset_activity() {
        let ids = [
            "wra-AAAAAAAAAAAAAAAAAAAAAA",
            "wra-BBBBBBBBBBBBBBBBBBBBBB",
            "wra-CCCCCCCCCCCCCCCCCCCCCC",
        ];
        let samples = |n| {
            Some(
                ids.iter()
                    .map(|id| {
                        (
                            id.to_string(),
                            Counts {
                                attempts: n + 3,
                                cached: 3,
                                replies: n,
                                failed: n / 2,
                                micros: n * 700,
                            },
                        )
                    })
                    .collect(),
            )
        };
        let group = || ids[..2].iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let mut stats = Resolvers::default();
        stats.begin();
        let first = Instant::now() - SAMPLE_INTERVAL;
        stats.record(samples(10), first, first, 100);
        assert!(stats
            .statistics(
                vec![ids[1].into(), "wra-DDDDDDDDDDDDDDDDDDDDDD".into()],
                true
            )
            .is_err());
        assert_eq!(stats.statistics(group(), false).unwrap()["pending"], false);
        assert_eq!(stats.statistics(group(), true).unwrap()["pending"], true);
        stats.record(samples(12), Instant::now(), first, 200);
        assert_eq!(stats.statistics(group(), false).unwrap()["pending"], true);
        let now = Instant::now();
        stats.record(samples(14), now, now, 300);
        stats.invalidate();
        stats.record(samples(16), now, now, 400);
        stats.record(samples(18), now, now, 500);
        for id in &ids[..2] {
            assert_eq!(
                stats.statistics(group(), false).unwrap()["rows"][*id],
                json!({"sinceMs":300,"replies":4,"cached":0,"failed":2,"micros":2800})
            );
        }
        assert_eq!(
            stats.statistics(vec![ids[2].into()], false).unwrap()["rows"][ids[2]]["replies"],
            18
        );
        assert_eq!(stats.snapshot(now)[0]["attempts"], 2);
        stats.begin();
        stats.record(samples(2), now, now, 600);
        assert_eq!(
            stats.statistics(group(), false).unwrap()["rows"][ids[0]]["replies"],
            2
        );
    }
}
