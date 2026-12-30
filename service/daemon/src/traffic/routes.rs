//! Two cumulative payload counters per used rule. Neither the sample nor
//! the sparse activity response contains any individual connection data.
use super::{Instant, ACTIVITY_WINDOW, MIN_RATE_INTERVAL};
use serde::{Deserialize, Deserializer};
use serde_json::value::RawValue;
use std::collections::HashMap;

pub(super) type Totals = HashMap<String, [u64; 2]>;

pub(super) fn deserialize<'de, D: Deserializer<'de>>(input: D) -> Result<Option<Totals>, D::Error> {
    // The optional diagnostic must not invalidate the main counters. Parse
    // the borrowed JSON directly into fixed-size pairs, without allocating
    // a Value tree and a second map on every metrics tick.
    let raw = <&RawValue>::deserialize(input)?;
    let Ok(rows) = serde_json::from_str::<Totals>(raw.get()) else {
        return Ok(None);
    };
    // Allow a second set of shared IPv6 aliases and the implicit fallback.
    Ok((rows.len() <= 2 * wayrill_protocol::MAX_ROUTING_RULES + 1
        && rows
            .keys()
            .all(|tag| tag.is_empty() || (tag.starts_with("wrr-") && tag.len() <= 96)))
    .then_some(rows))
}

pub(super) struct Window {
    at: Instant,
    totals: Totals,
    rates: Option<Vec<(String, [f64; 2])>>,
}

impl Window {
    pub fn next(previous: Option<&Self>, totals: Totals, at: Instant) -> Self {
        let rates = previous.and_then(|prior| {
            let elapsed = at.checked_duration_since(prior.at)?;
            if !(MIN_RATE_INTERVAL..ACTIVITY_WINDOW).contains(&elapsed) {
                return None;
            }
            let seconds = elapsed.as_secs_f64();
            let mut active = Vec::new();
            for (tag, [up, down]) in &totals {
                // Xray omits untouched rules. No entry in a complete prior
                // sample means this rule carried its first bytes this interval.
                let [u, d] = prior.totals.get(tag).copied().unwrap_or_default();
                let bytes = [up.checked_sub(u)?, down.checked_sub(d)?];
                if bytes != [0, 0] {
                    active.push((tag.clone(), bytes.map(|n| n as f64 / seconds)));
                }
            }
            Some(active)
        });
        Self { at, totals, rates }
    }
    pub fn active(&self, now: Instant) -> Option<&[(String, [f64; 2])]> {
        if now.saturating_duration_since(self.at) >= ACTIVITY_WINDOW {
            return None;
        }
        self.rates.as_deref()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;
    #[test]
    fn continuous_transfers_and_first_bytes_survive_without_new_decisions() {
        let start = Instant::now();
        let tick = Duration::from_millis(2500);
        let samples = |bytes| Totals::from([("wrr-used".into(), bytes)]);
        let initial = Window::next(None, Totals::new(), start);
        assert!(initial.active(start).is_none());
        let first = Window::next(Some(&initial), samples([100, 500]), start + tick);
        assert_eq!(first.active(first.at).unwrap()[0].1, [40.0, 200.0]);
        let next = Window::next(Some(&first), samples([100, 1000]), first.at + tick);
        assert_eq!(next.active(next.at).unwrap()[0].1, [0.0, 200.0]);
        let idle = Window::next(Some(&next), samples([100, 1000]), next.at + tick);
        assert!(idle.active(idle.at).unwrap().is_empty());
        assert!(next.active(next.at + ACTIVITY_WINDOW).is_none());
        let late = Window::next(Some(&idle), samples([101, 4000]), idle.at + ACTIVITY_WINDOW);
        assert!(late.active(late.at).is_none());
    }
}
