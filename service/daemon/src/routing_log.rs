//! Memory-only routing decisions. Collection never depends on an open UI or its pause state.
use crate::display_names::DisplayNames;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};
use wayrill_protocol::companion::{Browser, Window};
use wayrill_protocol::{ApiError, Result};

const CAPACITY: usize = 8192;
const BYTES: usize = 8 * 1024 * 1024;
const PAGE: usize = 1000;

#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Hop {
    pub filter_id: String,
    pub rule_id: Option<String>,
    pub rule: String,
    pub output_id: String,
    pub output: String,
}
fn printable(value: &str, max: usize) -> bool {
    !value.is_empty() && value.chars().count() <= max && !value.chars().any(char::is_control)
}
pub fn validate_metadata(names: &DisplayNames, config: &Value) -> Result<()> {
    let rules = config["routing"]["rules"].as_array();
    let trails = names.routing.values().chain(names.routing_default.iter());
    let predicates = names.routing_predicates.as_ref();
    if predicates.is_some_and(|map| {
        map.values()
            .any(|ids| ids.len() > 768 || ids.iter().any(|id| *id >= 768))
    }) || names
        .routing
        .keys()
        .chain(predicates.into_iter().flat_map(|map| map.keys()))
        .any(|key| {
            key.parse::<usize>()
                .ok()
                .is_none_or(|i| i.to_string() != *key || rules.is_none_or(|r| i >= r.len()))
        })
        || trails.clone().any(|trail| {
            trail.is_empty()
                || trail.len() > 128
                || trail.iter().any(|h| {
                    !printable(&h.filter_id, 160)
                        || !printable(&h.output_id, 160)
                        || !printable(&h.rule, 160)
                        || !printable(&h.output, 160)
                        || h.rule_id.as_ref().is_some_and(|id| !printable(id, 160))
                })
        })
        || serde_json::to_vec(&(&names.routing, &names.routing_default, predicates))
            .map_or(true, |b| b.len() > 4 * 1024 * 1024)
    {
        return Err(ApiError::new(
            "INVALID_PARAMS",
            "Invalid or oversized routing-log metadata.",
        ));
    }
    Ok(())
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Request {
    pub filter_id: String,
    pub since: Option<String>,
}
impl Request {
    pub fn validate(&self) -> Result<()> {
        if !printable(&self.filter_id, 160) {
            return Err(ApiError::new(
                "INVALID_PARAMS",
                "A routing filter ID is required.",
            ));
        }
        if self
            .since
            .as_ref()
            .is_some_and(|since| !printable(since, 160))
        {
            return Err(ApiError::new(
                "INVALID_PARAMS",
                "Invalid routing log cursor.",
            ));
        }
        Ok(())
    }
}
#[derive(Clone)]
struct Route {
    index: usize,
    trail: Arc<Vec<Hop>>,
    target: String,
    balanced: bool,
    weight: usize,
    shared: bool,
    application_predicates: Vec<usize>,
}
pub struct Session {
    generation: u64,
    revision: u64,
    routes: BTreeMap<String, Route>,
    filters: BTreeSet<String>,
    names: BTreeMap<String, String>,
    blocked: BTreeSet<String>,
}
impl Session {
    fn outbound_name<'a>(&'a self, tag: &'a str) -> &'a str {
        self.names.get(tag).map_or(tag, String::as_str)
    }

    pub fn include_shared_aliases(&mut self, aliases: &[(String, String)]) {
        for (alias, original) in aliases {
            if let Some(mut route) = self.routes.get(original).cloned() {
                // Shared IPv6 is routed by the host worker; its process/source
                // alone cannot distinguish it from this PC's traffic.
                route.shared = true;
                self.routes.insert(alias.clone(), route);
            }
        }
    }
}
pub fn enable(config: &mut Value) {
    if !config["log"].is_object() {
        config["log"] = json!({});
    }
    config["log"]["access"] = json!("none");
    config["log"]["error"] = json!("");
}
/// Compatibility for saved plans predating explicit predicate metadata.
fn application_predicates(rule: &Value) -> Option<Vec<usize>> {
    let users = rule["user"].as_array().filter(|users| users.len() == 1)?;
    let pattern = users[0]
        .as_str()?
        .strip_prefix("regexp:^wr-[")?
        .strip_suffix("]-[0-9a-f]{48}$")?;
    let mut required = Vec::new();
    for (nibble, class) in pattern.rsplit("][").enumerate() {
        if nibble >= 192 {
            return None;
        }
        if class == "0-9a-f" {
            continue;
        }
        let bits = class
            .chars()
            .try_fold(15, |bits, digit| Some(bits & digit.to_digit(16)?))?;
        let expected = (0..16)
            .filter(|n| n & bits == bits)
            .filter_map(|n| char::from_digit(n, 16));
        if bits == 0 || !class.chars().eq(expected) {
            return None;
        }
        required.extend(
            (0..4)
                .filter(|b| bits & (1 << b) != 0)
                .map(|b| nibble * 4 + b),
        );
    }
    Some(required)
}
/// Tag a clone before capture/TUN projection. Xray retains the tag on the matching worker rule.
pub fn instrument(
    config: &mut Value,
    names: &DisplayNames,
    generation: u64,
    revision: u64,
) -> Option<Session> {
    // Script routers choose their own outbound without field rules. Adding any
    // rule would make the original script configuration invalid in Xray.
    if config["routing"]["script"]
        .as_str()
        .is_some_and(|s| !s.is_empty())
    {
        return None;
    }
    let default = config["outbounds"][0]["tag"].as_str()?.to_string();
    let mut session = Session {
        generation,
        revision,
        routes: BTreeMap::new(),
        filters: BTreeSet::new(),
        names: names.outbound.clone(),
        blocked: config["outbounds"]
            .as_array()?
            .iter()
            .filter(|outbound| matches!(outbound["protocol"].as_str(), Some("blackhole" | "block")))
            .filter_map(|outbound| outbound["tag"].as_str().map(str::to_owned))
            .collect(),
    };
    if !config["routing"].is_object() {
        config["routing"] = json!({"rules":[]});
    }
    if !config["routing"]["rules"].is_array() {
        config["routing"]["rules"] = json!([]);
    }
    // The dispatcher reports a real implicit fallback with an empty tag.
    // Never append a catch-all, which would suppress Xray's DNS retry.
    let trail = names.routing_default.clone().unwrap_or_default();
    session
        .filters
        .extend(trail.iter().map(|h| h.filter_id.clone()));
    session.routes.insert(
        String::new(),
        Route {
            index: config["routing"]["rules"].as_array()?.len(),
            weight: serde_json::to_vec(&trail).map_or(0, |b| b.len()),
            trail: Arc::new(trail),
            target: default.clone(),
            balanced: false,
            shared: false,
            application_predicates: Vec::new(),
        },
    );
    let rules = config["routing"]["rules"].as_array_mut()?;
    let mut used_tags: BTreeSet<String> = rules
        .iter()
        .filter_map(|r| r["ruleTag"].as_str().map(str::to_owned))
        .collect();
    let empty_trail = Vec::new();
    for (index, rule) in rules.iter_mut().enumerate() {
        let key = index.to_string();
        let trail = names.routing.get(&key).unwrap_or(&empty_trail);
        let target = rule["outboundTag"]
            .as_str()
            .or_else(|| rule["balancerTag"].as_str())
            .unwrap_or(&default)
            .to_string();
        let base = format!(
            "wrr-{}",
            crate::tags::sequence(&[generation, revision, index as u64])
        );
        let mut tag = base.clone();
        let mut suffix = 0;
        while !used_tags.insert(tag.clone()) {
            suffix += 1;
            tag = format!("{base}-{suffix}");
        }
        rule["ruleTag"] = json!(tag);
        session
            .filters
            .extend(trail.iter().map(|h| h.filter_id.clone()));
        session.routes.insert(
            tag,
            Route {
                index,
                trail: Arc::new(trail.clone()),
                target,
                balanced: rule["balancerTag"].is_string(),
                weight: serde_json::to_vec(trail).map_or(0, |b| b.len()),
                shared: false,
                application_predicates: match &names.routing_predicates {
                    Some(map) => map.get(&key).cloned(),
                    None => application_predicates(rule),
                }
                .unwrap_or_default(),
            },
        );
    }
    Some(session)
}
#[derive(Clone, Deserialize, PartialEq, Eq, Serialize)]
#[serde(deny_unknown_fields)]
struct ProcessLabel {
    name: String,
    pid: u32,
}
impl ProcessLabel {
    fn valid(&self) -> bool {
        self.pid != 0 && printable(&self.name, 128) && !self.name.contains(['/', '\\'])
    }
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApplicationWitness {
    process: ProcessLabel,
    predicates: Vec<usize>,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ApplicationProof {
    owner: ProcessLabel,
    matches: Vec<ApplicationWitness>,
}
#[derive(Serialize)]
struct ApplicationMatch {
    owner: ProcessLabel,
    ancestors: Vec<ProcessLabel>,
}
fn application_match(required: &[usize], proof: ApplicationProof) -> Option<ApplicationMatch> {
    if required.is_empty() {
        return None;
    }
    let mut witnesses = BTreeMap::new();
    for entry in &proof.matches {
        for &predicate in &entry.predicates {
            if witnesses.insert(predicate, &entry.process).is_some() {
                return None;
            }
        }
    }
    let mut ancestors = Vec::new();
    for predicate in required {
        let witness = *witnesses.get(predicate)?;
        if !witness.valid() {
            return None;
        }
        if *witness != proof.owner && !ancestors.contains(witness) {
            ancestors.push(witness.clone());
        }
    }
    Some(ApplicationMatch {
        owner: proof.owner,
        ancestors,
    })
}
struct Row {
    rule_index: usize,
    observed_at: Instant,
    id: u64,
    generation: u64,
    timestamp: u64,
    revision: u64,
    destination: String,
    outbound: String,
    blocked: bool,
    balancer: Option<String>,
    trail: Arc<Vec<Hop>>,
    connection_id: Option<String>,
    transport: &'static str,
    source: &'static str,
    companion: Option<Destination>,
    application_match: Option<ApplicationMatch>,
    weight: usize,
}
impl Row {
    fn companion_path(&self) -> impl Iterator<Item = CompanionHop<'_>> {
        self.trail.iter().take(8).map(|hop| CompanionHop {
            filter_id: &hop.filter_id,
            rule_id: hop.rule_id.as_deref(),
            rule: &hop.rule,
            output: &hop.output,
        })
    }
}

#[derive(Serialize, PartialEq)]
#[serde(rename_all = "camelCase")]
struct CompanionHop<'a> {
    filter_id: &'a str,
    rule_id: Option<&'a str>,
    rule: &'a str,
    output: &'a str,
}

struct Destination {
    host: Arc<str>,
    port: u16,
    owner: Option<Browser>,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "camelCase")]
enum Evidence {
    Earlier,
    Destination,
    Browser,
}

impl Destination {
    fn evidence(
        &self,
        browser: Option<Browser>,
        window: &Window,
        observed: u64,
    ) -> Option<Evidence> {
        if !window.ports.is_empty() && !window.ports.contains(&self.port) {
            return None;
        }
        let attributed = browser.zip(self.owner);
        if attributed.is_some_and(|(caller, owner)| caller != owner) {
            return None;
        }
        // webRequest can precede a routing decision or reuse a connection.
        // Treat time as a ranking hint, never as proof of an individual request.
        if window.first_seen != 0
            && window.first_seen <= window.last_seen
            && !(window.first_seen.saturating_sub(5000)..=window.last_seen.saturating_add(15000))
                .contains(&observed)
        {
            return Some(Evidence::Earlier);
        }
        Some(if attributed.is_some() {
            Evidence::Browser
        } else {
            Evidence::Destination
        })
    }
}

type HostKey = (Arc<str>, Option<Browser>);

#[derive(Default)]
struct State {
    session: Option<Session>,
    previous_sessions: VecDeque<Session>,
    dropped: u64,
    collecting: bool,
    sequence: u64,
    expired_through: u64,
    bytes: usize,
    rows: VecDeque<Arc<Row>>,
    // Keep a browser's last decision across log churn and other apps' requests.
    // Shared clients must neither replace nor evict this Companion history.
    // Both stores have explicit row and byte bounds.
    known: BTreeMap<HostKey, Arc<Row>>,
    known_order: BTreeMap<u64, HostKey>,
    known_bytes: usize,
}
#[derive(Default)]
pub struct Log {
    state: Mutex<State>,
}
impl Log {
    pub fn begin(&self, session: Option<Session>) {
        let mut state = self.state.lock().unwrap();
        state.dropped = 0;
        state.previous_sessions.clear();
        state.collecting = session.is_some();
        state.session = session;
    }
    pub fn live(&self, session: Option<Session>) {
        let mut state = self.state.lock().unwrap();
        if let Some(previous) = state.session.take() {
            state.previous_sessions.push_back(previous);
        }
        while state.previous_sessions.len() > 8 {
            state.previous_sessions.pop_front();
        }
        state.collecting = session.is_some();
        state.session = session;
    }
    pub fn rollback_live(&self) {
        let mut state = self.state.lock().unwrap();
        if let Some(previous) = state.previous_sessions.pop_back() {
            if let Some(candidate) = state.session.replace(previous) {
                state.previous_sessions.push_back(candidate);
            }
        }
        state.collecting = state.session.is_some();
    }
    pub fn stop(&self) {
        self.state.lock().unwrap().collecting = false;
    }
    /// An in-place activation may advance the profile while retaining Xray's
    /// existing rule tags. Only subsequent observations belong to that revision.
    pub fn revision(&self, revision: u64) {
        let mut state = self.state.lock().unwrap();
        if !state.collecting {
            return;
        }
        if let Some(session) = &mut state.session {
            session.revision = revision;
        }
    }
    pub fn consume(&self, generation: u64, origin: u32, input: impl std::io::Read) {
        use std::io::{BufRead, BufReader, Read};
        let mut input = BufReader::new(input);
        let mut line = Vec::new();
        loop {
            line.clear();
            if input
                .by_ref()
                .take(65536)
                .read_until(b'\n', &mut line)
                .is_err()
                || !line.ends_with(b"\n")
            {
                break;
            }
            let Ok(record) = serde_json::from_slice::<WireDecision>(&line) else {
                continue;
            };
            if record.v != 1 {
                continue;
            }
            if record.dropped > 0 {
                let mut state = self.state.lock().unwrap();
                if state.collecting
                    && state
                        .session
                        .as_ref()
                        .is_some_and(|s| s.generation == generation)
                {
                    state.dropped = state.dropped.saturating_add(record.dropped);
                }
            }
            if let Some(decision) = record.decode() {
                self.record(generation, origin, "Xray", decision);
            }
        }
    }
    #[cfg(test)]
    fn ingest(&self, generation: u64, text: &str) -> bool {
        self.ingest_from(generation, 0, "Xray", text)
    }
    #[cfg(test)]
    fn ingest_from(&self, generation: u64, origin: u32, source: &'static str, text: &str) -> bool {
        let Ok(record) = serde_json::from_str::<WireDecision>(text) else {
            return false;
        };
        if let Some(decision) = record.decode() {
            self.record(generation, origin, source, decision);
        }
        true
    }
    fn record(&self, generation: u64, origin: u32, source: &'static str, decision: Decision<'_>) {
        let mut state = self.state.lock().unwrap();
        if !state.collecting {
            return;
        }
        let Some(session) = state
            .session
            .iter()
            .chain(state.previous_sessions.iter().rev())
            .find(|s| s.generation == generation && s.routes.contains_key(decision.tag))
        else {
            return;
        };
        let Some(route) = session.routes.get(decision.tag) else {
            return;
        };
        if decision.tag.is_empty() && decision.outbound != route.target {
            return;
        }
        let source = if decision.shared { "ICS TUN" } else { source };
        let outbound = session.outbound_name(decision.outbound).to_owned();
        let balancer = route
            .balanced
            .then(|| session.outbound_name(&route.target).to_owned());
        let proof = if matches!(source, "TUN" | "Xray") && !route.shared {
            decision
                .application_proof
                .and_then(|p| serde_json::from_str::<ApplicationProof>(p).ok())
                .filter(|proof| proof.owner.valid())
        } else {
            None
        };
        // The socket owner identifies the browser even if an earlier domain
        // rule won. An ancestor that satisfied a child rule is not the owner.
        let owner = proof
            .as_ref()
            .map(|proof| Browser::executable(&proof.owner.name));
        let application_match =
            proof.and_then(|proof| application_match(&route.application_predicates, proof));
        let application_bytes = if application_match.is_some() {
            decision.application_proof.map_or(0, str::len)
        } else {
            0
        };
        let companion = if route.shared || source == "ICS TUN" {
            None
        } else {
            decision
                .destination
                .rsplit_once(':')
                .and_then(|(host, port)| {
                    let port = port.parse::<u16>().ok()?;
                    let host = wayrill_protocol::companion::normalize_host(host).ok()?;
                    Some(Destination {
                        host: host.into(),
                        port,
                        owner,
                    })
                })
        };
        let weight = decision.destination.len()
            + companion.as_ref().map_or(0, |d| d.host.len())
            + outbound.len()
            + balancer.as_ref().map_or(0, String::len)
            + route.weight
            + application_bytes
            + 256;
        let row = Row {
            rule_index: route.index,
            observed_at: Instant::now(),
            id: state.sequence + 1,
            generation: session.generation,
            timestamp: crate::traffic::timestamp_ms(),
            revision: session.revision,
            destination: decision.destination.into(),
            outbound,
            blocked: session.blocked.contains(decision.outbound)
                || session.blocked.contains(&route.target),
            balancer,
            trail: route.trail.clone(),
            connection_id: decision
                .session_id
                .map(|id| format!("{generation}/{origin}/{id}")),
            transport: decision.transport,
            source,
            companion,
            application_match,
            weight,
        };
        state.sequence = row.id;
        state.bytes += weight;
        let row = Arc::new(row);
        // A delayed record from a retired route still belongs in the log, but
        // it must not displace the active route when the log rolls over.
        let active = state
            .session
            .as_ref()
            .is_some_and(|s| (s.generation, s.revision) == (row.generation, row.revision));
        if let Some(d) = row.companion.as_ref().filter(|_| active) {
            let key = (d.host.clone(), d.owner);
            if let Some(old) = state.known.insert(key.clone(), row.clone()) {
                state.known_bytes -= old.weight;
                state.known_order.remove(&old.id);
            }
            state.known_bytes += row.weight;
            state.known_order.insert(row.id, key);
            while state.known.len() > CAPACITY || state.known_bytes > BYTES {
                let Some((_, host)) = state.known_order.pop_first() else {
                    break;
                };
                if let Some(old) = state.known.remove(&host) {
                    state.known_bytes -= old.weight;
                }
            }
        }
        state.rows.push_back(row);
        while state.rows.len() > CAPACITY || state.bytes > BYTES {
            if let Some(old) = state.rows.pop_front() {
                state.expired_through = state.expired_through.max(old.id);
                state.bytes -= old.weight;
            } else {
                break;
            }
        }
    }
    /// Project only known active rule tags. Separate IPv6 aliases may
    /// contribute to the same logical graph path as the original rule.
    pub fn activity(&self, instance: &str, rates: Option<&[(String, [f64; 2])]>) -> Value {
        self.activity_at(instance, Instant::now(), rates)
    }
    fn activity_at(
        &self,
        instance: &str,
        now: Instant,
        rates: Option<&[(String, [f64; 2])]>,
    ) -> Value {
        let state = self.state.lock().unwrap();
        let session = state.session.as_ref();
        let mut matches = BTreeMap::<usize, usize>::new();
        if let Some(session) = session.filter(|_| state.collecting) {
            for row in state.rows.iter().rev().take_while(|row| {
                now.saturating_duration_since(row.observed_at) < Duration::from_secs(2)
            }) {
                if row.generation == session.generation && row.revision == session.revision {
                    *matches.entry(row.rule_index).or_default() += 1;
                }
            }
        }
        let rates = session.filter(|_| state.collecting).and_then(|session| {
            let mut by_rule = BTreeMap::<usize, [f64; 2]>::new();
            for (tag, [up, down]) in rates? {
                if let Some(route) = session.routes.get(tag) {
                    let row = by_rule.entry(route.index).or_default();
                    row[0] += up;
                    row[1] += down;
                }
            }
            Some(by_rule)
        });
        let generation = session.map(|s| s.generation);
        let revision = session.map(|s| s.revision);
        let collecting = state.collecting;
        drop(state);
        json!({"instanceId":instance,"generation":generation,
            "revision":revision,"state":if collecting {"collecting"} else {"stopped"},
            "rates":rates.map(|rows|rows.into_iter().map(|(index,[up,down])|json!({"index":index,"uploadPerSecond":up,"downloadPerSecond":down})).collect::<Vec<_>>()),
            "rules":matches.into_iter().map(|(index, matches)|json!({"index":index,"matches":matches})).collect::<Vec<_>>()})
    }
    #[cfg(test)]
    fn snapshot(&self, filter: &str, instance: &str) -> Value {
        self.page(filter, instance, None)
    }

    pub fn page(&self, filter: &str, instance: &str, since: Option<&str>) -> Value {
        let state = self.state.lock().unwrap();
        let after = since
            .and_then(|cursor| {
                cursor
                    .strip_prefix(instance)?
                    .strip_prefix(':')?
                    .parse::<u64>()
                    .ok()
            })
            .filter(|after| (state.expired_through..=state.sequence).contains(after));
        let sequence = state.sequence;
        let oldest = state.rows.front().map(|row| row.id);
        let session = state.session.as_ref();
        let configured = session.is_some_and(|s| s.filters.contains(filter));
        let generation = session.map(|s| s.generation);
        let revision = session.map(|s| s.revision);
        let status = if !configured {
            "unconfigured"
        } else if state.collecting {
            "collecting"
        } else {
            "stopped"
        };
        let dropped = state.dropped;
        let belongs = |row: &Row| row.trail.iter().position(|hop| hop.filter_id == filter);
        let rows: Vec<_> = state
            .rows
            .iter()
            .rev()
            .take_while(|row| after.is_none_or(|after| row.id > after))
            .filter_map(|row| Some((row.clone(), belongs(row)?)))
            .take(PAGE)
            .collect();
        drop(state);
        let rows: Vec<_> = rows.into_iter().rev().map(|(row, index)| {
            let hop = &row.trail[index];
            let mut item = json!({"id":row.id.to_string(),"timestampMs":row.timestamp,"revision":row.revision,"destination":row.destination,"outbound":row.outbound,"output":hop.output,"outputId":hop.output_id,"rule":hop.rule,"ruleId":hop.rule_id,"connectionId":row.connection_id,"transport":row.transport,"source":row.source});
            if let Some(balancer) = &row.balancer {
                item["balancer"] = json!(balancer);
            }
            if let Some(application) = &row.application_match {
                item["applicationMatch"] = json!(application);
            }
            Some(item)
        }).collect();
        json!({"instanceId":instance,"generation":generation,"revision":revision,"state":status,"capacity":PAGE,"dropped":dropped,"rows":rows,
            "cursor":format!("{instance}:{sequence}"),"reset":after.is_none(),"oldestRetainedId":oldest.map(|id| id.to_string())})
    }
    /// Host destination correlation, never proof about a browser tab or socket.
    /// Keep last known decisions in a bounded per-destination history, including Block.
    /// Each match carries its own revision/generation, even after Stop or activation.
    #[cfg(test)]
    fn companion(&self, hosts: &BTreeSet<String>, instance: &str, now: u64) -> Value {
        let queries = hosts
            .iter()
            .map(|host| (host.clone(), Window::default()))
            .collect();
        self.companion_routes(&queries, None, instance, now)
    }

    pub fn companion_routes(
        &self,
        hosts: &BTreeMap<String, Window>,
        browser: Option<Browser>,
        instance: &str,
        now: u64,
    ) -> Value {
        let state = self.state.lock().unwrap();
        let session = state.session.as_ref().map(|s| (s.generation, s.revision));
        let collecting = state.collecting;
        let mut rows: Vec<_> = state.rows.iter().rev().cloned().collect();
        for host in hosts.keys() {
            let retained = state
                .known
                .range((Arc::from(host.as_str()), None)..)
                .take_while(|((name, _), _)| name.as_ref() == host)
                .map(|(_, row)| row)
                .filter(|row| row.id <= state.expired_through);
            rows.extend(retained.cloned());
        }
        drop(state);

        // Filter before the three-path limit. Late decisions from an old
        // configuration cannot obscure observations of the current one.
        let clock = Instant::now();
        let mut ranked = Vec::new();
        for row in &rows {
            let Some(dest) = &row.companion else { continue };
            let Some(window) = hosts.get(dest.host.as_ref()) else {
                continue;
            };
            let observed = now.saturating_sub(wayrill_diagnostics::millis(
                clock.saturating_duration_since(row.observed_at),
            ));
            if let Some(evidence) = dest.evidence(browser, window, observed) {
                let epoch = (row.generation, row.revision);
                ranked.push(((Some(epoch) == session, epoch, evidence), row, dest));
            }
        }
        ranked.sort_unstable_by_key(|(rank, row, _)| std::cmp::Reverse((*rank, row.id)));

        #[derive(Default)]
        struct Matches<'a> {
            rank: Option<(bool, (u64, u64), Evidence)>,
            routes: Vec<(&'a Row, &'a str, bool, u16)>,
            values: Vec<Value>,
            truncated: bool,
        }
        let mut results: BTreeMap<_, _> = hosts
            .keys()
            .map(|s| (s.as_str(), Matches::default()))
            .collect();
        let mut bytes = 0;
        for (rank, row, dest) in ranked {
            let Some(matches) = results.get_mut(dest.host.as_ref()) else {
                continue;
            };
            if *matches.rank.get_or_insert(rank) != rank {
                continue;
            }
            let port = &dest.port;
            let (outbound, blocked) = (row.outbound.as_str(), row.blocked);
            if matches.routes.iter().any(|(other, name, block, p)| {
                *name == outbound
                    && p == port
                    && *block == blocked
                    && other.transport == row.transport
                    && (Arc::ptr_eq(&other.trail, &row.trail)
                        || other.companion_path().eq(row.companion_path()))
            }) {
                continue;
            }
            if matches.routes.len() == 3 {
                matches.truncated = true;
                continue;
            }
            let action = if blocked { "block" } else { "route" };
            let value = json!({"outbound":outbound,"port":port,"transport":row.transport,
                    "timestampMs":row.timestamp,"generation":row.generation,"revision":row.revision,
                    "action":action, "evidence":rank.2,
                    "source":row.source,"path":row.companion_path().collect::<Vec<_>>(),"pathTruncated":row.trail.len()>8});
            let size = serde_json::to_vec(&value).map_or(usize::MAX, |v| v.len());
            if size > 768 * 1024 - bytes {
                matches.truncated = true;
                continue;
            }
            bytes += size;
            matches.routes.push((row, outbound, blocked, *port));
            matches.values.push(value);
        }
        let hosts: Vec<_> = results.into_iter().map(|(host, matches)|
            json!({"host":host,"matches":matches.values,"truncated":matches.truncated})).collect();
        json!({"instanceId":instance,"generation":session.map(|s|s.0),"revision":session.map(|s|s.1),
            "state":if collecting {"collecting"} else if session.is_some() {"stopped"} else {"unconfigured"},
            "timestampMs":now,"capacity":CAPACITY,"hosts":hosts})
    }
}
#[derive(Deserialize, Default)]
#[serde(default)]
struct WireDecision {
    v: u8,
    rule: String,
    outbound: String,
    destination: String,
    network: String,
    connection: Option<u32>,
    proof: Option<String>,
    shared: bool,
    dropped: u64,
}
impl WireDecision {
    fn decode(&self) -> Option<Decision<'_>> {
        if (!self.rule.is_empty() && !printable(&self.rule, 128))
            || !printable(&self.outbound, 160)
            || !printable(&self.destination, 1024)
        {
            return None;
        }
        Some(Decision {
            tag: &self.rule,
            outbound: &self.outbound,
            destination: &self.destination,
            transport: match self.network.as_str() {
                "tcp" => "tcp",
                "udp" => "udp",
                _ => return None,
            },
            session_id: self.connection.filter(|id| *id != 0),
            shared: self.shared,
            application_proof: self.proof.as_deref().filter(|proof| proof.len() <= 4096),
        })
    }
}
struct Decision<'a> {
    tag: &'a str,
    outbound: &'a str,
    destination: &'a str,
    transport: &'static str,
    session_id: Option<u32>,
    application_proof: Option<&'a str>,
    shared: bool,
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn winning_route_shows_only_the_application_witnesses_it_required() {
        let log = Log::default();
        let mut applied = config();
        // Two predicates are required by the route (bits 0 and 2). Another
        // application selector also matched the socket but did not route it.
        applied["routing"]["rules"][0]["user"] = json!(["regexp:^wr-[57df]-[0-9a-f]{48}$"]);
        log.begin(instrument(&mut applied, &names(), 1, 7));
        let owner = json!({"name":"opera.exe","pid":3456});
        let codex = json!({"name":"ChatGPT.exe","pid":890});
        let proof = json!({"owner":owner,"matches":[
            {"process":owner,"predicates":[0]},
            {"process":{"name":"other.exe","pid":55},"predicates":[1]},
            {"process":codex,"predicates":[2]}
        ]});
        let with_proof = json!({"v":1,"rule":"wrr-AQcA","outbound":"direct","network":"tcp","destination":"example.org:443","proof":proof.to_string()}).to_string();
        assert!(log.ingest_from(1, 20, "TUN", &with_proof));
        let snapshot = log.snapshot("parent", "test");
        assert_eq!(snapshot["rows"][0]["destination"], "example.org:443");
        assert_eq!(
            snapshot["rows"][0]["applicationMatch"],
            json!({"owner":owner,"ancestors":[codex]})
        );
        assert!(!log
            .companion(&BTreeSet::from(["example.org".into()]), "test", 0)
            .to_string()
            .contains("opera.exe"));
        log.begin(instrument(&mut config(), &names(), 1, 7));
        assert!(log.ingest_from(1, 21, "TUN", &with_proof));
        assert!(log.snapshot("parent", "test")["rows"][1]["applicationMatch"].is_null());
        let mut explicit = names();
        explicit.routing_predicates = Some(BTreeMap::from([("0".into(), vec![0, 2])]));
        let mut plan = config();
        plan["routing"]["rules"][0]["user"] = json!(["regexp:updated-format"]);
        validate_metadata(&explicit, &plan).unwrap();
        log.begin(instrument(&mut plan, &explicit, 1, 7));
        let wire = with_proof;
        log.consume(1, 22, format!("{wire}\n").as_bytes());
        assert_eq!(
            log.snapshot("parent", "test")["rows"][2]["applicationMatch"],
            snapshot["rows"][0]["applicationMatch"]
        );
    }
    #[test]
    fn graph_activity_is_bounded_ephemeral_and_scoped_to_the_active_rules() {
        let log = Log::default();
        let mut config = config();
        config["routing"]["rules"]
            .as_array_mut()
            .unwrap()
            .push(json!({"domain":["domain:other.test"],"outboundTag":"direct"}));
        log.begin(instrument(&mut config.clone(), &names(), 1, 7));
        let first = line(1, "tcp:example.org:443", "direct");
        log.ingest(1, &first);
        let other = first.replace("wrr-AQcA", "wrr-AQcB").replace("345", "346");
        log.ingest(1, &other);
        let now = Instant::now();
        let expected = json!([{"index":0,"matches":1},{"index":1,"matches":1}]);
        assert_eq!(log.activity_at("test", now, None)["rules"], expected);
        // Reading is non-destructive, and no destinations or log contents escape.
        assert_eq!(log.activity_at("test", now, None)["rules"], expected);
        assert!(!log
            .activity_at("test", now, None)
            .to_string()
            .contains("example.org"));
        assert_eq!(
            log.activity_at("test", now + Duration::from_secs(3), None)["rules"],
            json!([])
        );
        log.live(instrument(&mut config.clone(), &names(), 1, 8));
        log.ingest(1, &first.replace("example.org", "late-old.test"));
        assert_eq!(log.activity("test", None)["rules"], json!([]));
        log.ingest(1, &first.replace("wrr-AQcA", "wrr-AQgA"));
        assert_eq!(
            log.activity("test", None)["rules"],
            json!([{"index":0,"matches":1}])
        );
        log.stop();
        assert_eq!(log.activity("test", None)["rules"], json!([]));
        log.begin(instrument(&mut config, &names(), 2, 8));
        assert_eq!(log.activity("test", None)["rules"], json!([]));
    }
    fn ip_retry_config() -> Value {
        json!({"log":{"loglevel":"info"},"dns":{"hosts":{"ip-retry.companion.test":"127.0.0.1"}},
            "inbounds":[{"tag":"browser","protocol":"http","listen":"127.0.0.1","port":28974}],
            "outbounds":[{"tag":"default-block","protocol":"blackhole"},{"tag":"ip-match","protocol":"freedom","settings":{"domainStrategy":"UseIP"}}],
            "routing":{"domainStrategy":"IPIfNonMatch","rules":[{"type":"field","ip":["127.0.0.1/32"],"outboundTag":"ip-match"}]}})
    }
    #[test]
    fn instrumentation_preserves_ip_retry_and_never_labels_an_explicit_rule_as_default() {
        for strategy in ["IPIfNonMatch", "ipifnonmatch", "IPIFNONMATCH"] {
            for with_default_metadata in [false, true] {
                let mut config = ip_retry_config();
                config["routing"]["domainStrategy"] = json!(strategy);
                let mut metadata = DisplayNames::default();
                if with_default_metadata {
                    metadata.routing_default = names().routing.get("0").cloned();
                }
                let session = instrument(&mut config, &metadata, 1, 7).unwrap();
                assert_eq!(config["routing"]["rules"].as_array().unwrap().len(), 1);
                assert_eq!(config["routing"]["rules"][0]["outboundTag"], "ip-match");
                assert!(session.routes["wrr-AQcA"].trail.is_empty());
                assert_eq!(session.filters.is_empty(), !with_default_metadata);
            }
        }
        let mut scripted =
            json!({"outbounds":[{"tag":"direct"}],"routing":{"script":"return 'direct'"}});
        let original = scripted.clone();
        assert!(instrument(&mut scripted, &DisplayNames::default(), 1, 7).is_none());
        assert_eq!(scripted, original);
    }
    #[test]
    fn companion_limits_diverse_routes_and_unicode_trails_below_chromium_frame_limit() {
        let log = Log::default();
        let mut metadata = names();
        let mut hop = metadata.routing["0"][0].clone();
        hop.rule = "界".repeat(160);
        hop.output = "界".repeat(160);
        metadata.routing.insert("0".into(), vec![hop; 8]);
        log.begin(instrument(&mut config(), &metadata, 1, 7));
        let mut hosts = BTreeSet::new();
        for i in 0..128 {
            let host = format!("host{i}.test");
            hosts.insert(host.clone());
            for port in 440..444 {
                log.ingest(1, &line(1, &format!("tcp:{host}:{port}"), "direct"));
            }
        }
        log.ingest(1, &line(1, "tcp:unrequested-private.test:443", "direct"));
        let snapshot = log.companion(&hosts, "instance", crate::traffic::timestamp_ms());
        let bytes = serde_json::to_vec(&snapshot).unwrap();
        assert!(bytes.len() < 900 * 1024);
        assert!(!String::from_utf8(bytes)
            .unwrap()
            .contains("unrequested-private"));
        assert!(snapshot["hosts"]
            .as_array()
            .unwrap()
            .iter()
            .all(|h| h["matches"].as_array().unwrap().len() <= 3));
        assert!(snapshot["hosts"]
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h["truncated"] == true));
    }
    #[test]
    fn companion_observes_simple_graphs_and_native_rules_without_filter_metadata() {
        let log = Log::default();
        let mut simple = json!({"outbounds":[{"tag":"direct"}]});
        let saved = simple.clone();
        let names = DisplayNames::default();
        log.begin(instrument(&mut simple, &names, 1, 7));
        assert!(saved.get("routing").is_none());
        assert_eq!(simple["routing"]["rules"], json!([]));
        log.consume(1, 100, b"{\"v\":1,\"network\":\"tcp\",\"destination\":\"example.org:443\",\"outbound\":\"direct\"}\n".as_slice());
        let hosts = BTreeSet::from(["example.org".into()]);
        let snapshot = log.companion(&hosts, "instance", crate::traffic::timestamp_ms());
        assert_eq!(snapshot["state"], "collecting");
        assert_eq!(snapshot["hosts"][0]["matches"][0]["outbound"], "direct");
        assert_eq!(snapshot["hosts"][0]["matches"][0]["path"], json!([]));
        assert_eq!(
            log.snapshot("unconfigured-filter", "instance")["rows"],
            json!([])
        );
    }
    #[test]
    fn companion_distinguishes_block_and_route_with_the_same_outbound_label() {
        let log = Log::default();
        let mut config = json!({
            "outbounds": [
                {"tag":"direct","protocol":"freedom"},
                {"tag":"block","protocol":"blackhole"}
            ],
            "routing":{"rules":[
                {"inboundTag":["blocked-source"],"outboundTag":"block"},
                {"network":"tcp","outboundTag":"direct"}
            ]}
        });
        let names = DisplayNames {
            outbound: BTreeMap::from([
                ("direct".into(), "Internet".into()),
                ("block".into(), "Internet".into()),
            ]),
            ..DisplayNames::default()
        };
        log.begin(instrument(&mut config, &names, 1, 7));
        let rule = |i: usize| config["routing"]["rules"][i]["ruleTag"].as_str().unwrap();
        log.ingest(1, &line(1, "tcp:example.org:443", "block"));
        log.ingest(
            1,
            &line(1, "tcp:example.org:443", "direct").replace(rule(0), rule(1)),
        );
        let result = log.companion(&BTreeSet::from(["example.org".into()]), "test", 0);
        let matches = result["hosts"][0]["matches"].as_array().unwrap();
        assert_eq!(matches.len(), 2);
        assert_eq!(matches[0]["action"], "route");
        assert_eq!(matches[1]["action"], "block");
    }

    #[test]
    fn companion_retains_last_known_routes_and_replaces_them_with_new_observations() {
        let log = Log::default();
        let hosts = BTreeSet::from([
            "example.org".into(),
            "2001:db8::1".into(),
            "other.test".into(),
        ]);
        log.begin(instrument(&mut config(), &names(), 1, 7));
        log.ingest(1, &line(1, "tcp:EXAMPLE.org.:443", "direct"));
        log.ingest(1, &line(1, "udp:[2001:db8::1]:443", "direct"));
        let now = crate::traffic::timestamp_ms();
        let snapshot = log.companion(&hosts, "instance", now);
        assert_eq!(snapshot["hosts"][0]["matches"][0]["outbound"], "Direct");
        assert_eq!(
            snapshot["hosts"][1]["matches"][0]["path"][0]["rule"],
            "Web 🌍"
        );
        assert_eq!(snapshot["hosts"][2]["matches"], json!([]));
        assert_eq!(
            log.companion(&hosts, "instance", now + 86_400_000)["hosts"][1]["matches"],
            snapshot["hosts"][1]["matches"]
        );
        log.stop();
        assert_eq!(
            log.companion(&hosts, "instance", now)["hosts"][1]["matches"],
            snapshot["hosts"][1]["matches"]
        );
        let mut blocked_config = config();
        blocked_config["outbounds"][1]["protocol"] = json!("blackhole");
        log.begin(instrument(&mut blocked_config, &names(), 2, 7));
        assert_eq!(
            log.companion(&hosts, "instance", now)["hosts"][1]["matches"],
            snapshot["hosts"][1]["matches"]
        );
        log.ingest(
            2,
            &line(2, "tcp:example.org:443", "block").replace("wrr-AggA", "wrr-AgcA"),
        );
        assert_eq!(
            log.companion(&hosts, "instance", now)["hosts"][1]["matches"][0]["outbound"],
            "Block"
        );
        let blocked = log.companion(&hosts, "instance", now + 120_001);
        assert_eq!(blocked["hosts"][1]["matches"][0]["action"], "block");
        assert_eq!(blocked["hosts"][1]["matches"][0]["generation"], 2);
        assert_eq!(blocked["hosts"][1]["matches"][0]["revision"], 7);
        // Activation is not evidence of a new connection. Retain the old Block
        // with its provenance until a newly observed route replaces it.
        log.live(instrument(&mut config(), &names(), 2, 8));
        assert_eq!(
            log.companion(&hosts, "instance", now)["hosts"][1]["matches"],
            blocked["hosts"][1]["matches"]
        );
        log.ingest(2, &line(2, "tcp:example.org:443", "direct"));
        let changed = log.companion(&hosts, "instance", now);
        assert_eq!(changed["hosts"][1]["matches"].as_array().unwrap().len(), 1);
        assert_eq!(changed["hosts"][1]["matches"][0]["outbound"], "Direct");
        assert_eq!(changed["hosts"][1]["matches"][0]["action"], "route");
        assert_eq!(changed["hosts"][1]["matches"][0]["revision"], 8);
    }
    #[test]
    fn companion_prefers_its_browser_and_page_window_before_limiting_routes() {
        let log = Log::default();
        log.begin(instrument(&mut config(), &names(), 1, 7));
        let observe = |owner: &str, port: u16, outbound: &str| {
            let mut event: Value =
                serde_json::from_str(&line(1, &format!("tcp:example.org:{port}"), outbound))
                    .unwrap();
            event["proof"] = json!(json!({"owner":{"name":owner,"pid":45},
                "matches":[{"process":{"name":"opera.exe","pid":34},"predicates":[1]}]})
            .to_string());
            assert!(log.ingest_from(1, 1, "TUN", &event.to_string()));
        };
        let query = |browser, port, first_seen| {
            let windows = BTreeMap::from([(
                "example.org".into(),
                Window {
                    ports: vec![port],
                    first_seen,
                    last_seen: first_seen,
                },
            )]);
            log.companion_routes(&windows, Some(browser), "test", 100_000)["hosts"][0]["matches"]
                .clone()
        };
        observe("OPERA.EXE", 443, "direct");
        observe("ChatGPT.exe", 443, "ai");
        observe("msedge.exe", 443, "edge");
        observe("opera.exe", 8443, "different-port");
        log.ingest(1, &line(1, "udp:example.org:443", "unknown"));
        let opera = query(Browser::Opera, 443, 99_000);
        assert_eq!(opera.as_array().unwrap().len(), 1);
        assert_eq!(opera[0]["outbound"], "Direct");
        assert_eq!(opera[0]["evidence"], "browser");
        assert!(!opera.to_string().contains(".exe"));
        assert_eq!(query(Browser::Edge, 443, 99_000)[0]["outbound"], "edge");
        assert_eq!(
            query(Browser::Firefox, 443, 99_000)[0]["evidence"],
            "destination"
        );
        assert_eq!(query(Browser::Firefox, 8443, 99_000), json!([]));
        assert_eq!(query(Browser::Opera, 8443, 1)[0]["evidence"], "earlier");
        log.live(instrument(&mut config(), &names(), 2, 8));
        log.ingest(2, &line(2, "udp:example.org:443", "new"));
        observe("opera.exe", 443, "late");
        assert_eq!(query(Browser::Opera, 443, 99_000)[0]["outbound"], "new");
        log.ingest(1, &line(1, "tcp:example.org:443", "late-unattributed"));
        for _ in 0..CAPACITY {
            log.ingest(2, &line(2, "tcp:busy.test:443", "direct"));
        }
        assert_eq!(query(Browser::Opera, 443, 99_000)[0]["outbound"], "new");
    }

    #[test]
    fn companion_keeps_renamed_block_after_connection_log_rollover() {
        let log = Log::default();
        let mut config = config();
        config["outbounds"][1]["protocol"] = json!("blackhole");
        let mut metadata = names();
        metadata
            .outbound
            .insert("block".into(), "Advertising".into());
        log.begin(instrument(&mut config, &metadata, 1, 7));
        log.ingest(1, &line(1, "tcp:blocked.test:443", "block"));
        for port in 1..=CAPACITY + 100 {
            log.ingest(1, &line(1, &format!("tcp:busy.test:{port}"), "direct"));
        }
        {
            let state = log.state.lock().unwrap();
            assert!(!state
                .rows
                .iter()
                .any(|row| row.destination == "blocked.test:443"));
            assert_eq!(state.known.len(), 2);
            assert!(state.known_bytes <= BYTES);
        }
        let snapshot = log.companion(
            &BTreeSet::from(["blocked.test".into()]),
            "instance",
            u64::MAX,
        );
        assert_eq!(
            snapshot["hosts"][0]["matches"][0]["outbound"],
            "Advertising"
        );
        assert_eq!(snapshot["hosts"][0]["matches"][0]["action"], "block");
    }
    #[test]
    fn companion_excludes_shared_clients_without_losing_local_history() {
        let log = Log::default();
        let mut config = config();
        config["routing"]["rules"]
            .as_array_mut()
            .unwrap()
            .push(json!({"outboundTag":"block"}));
        let mut metadata = names();
        let mut shared = metadata.routing["0"].clone();
        for hop in &mut shared {
            hop.filter_id = "tv".into();
            hop.rule = "TV streaming".into();
        }
        metadata.routing.insert("1".into(), shared);
        log.begin(instrument(&mut config, &metadata, 1, 7));
        let hosts = BTreeSet::from(["example.org".into(), "tv-only.test".into()]);
        log.ingest_from(1, 100, "TUN", &line(1, "tcp:example.org:443", "direct"));
        let shared_line =
            |destination: &str| line(1, destination, "block").replace("wrr-AQcA", "wrr-AQcB");
        for destination in ["udp:example.org:443", "tcp:tv-only.test:443"] {
            log.ingest_from(1, 200, "ICS TUN", &shared_line(destination));
        }
        let snapshot = log.companion(&hosts, "instance", 0);
        assert_eq!(snapshot["hosts"][0]["matches"].as_array().unwrap().len(), 1);
        assert_eq!(snapshot["hosts"][0]["matches"][0]["outbound"], "Direct");
        assert_eq!(
            snapshot["hosts"][0]["matches"][0]["path"][0]["filterId"],
            "parent"
        );
        assert_eq!(snapshot["hosts"][1]["matches"], json!([]));
        // Shared-client decisions still belong in their own filter traffic log.
        assert_eq!(
            log.snapshot("tv", "instance")["rows"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        for port in 1..=CAPACITY + 10 {
            log.ingest_from(
                1,
                200,
                "ICS TUN",
                &shared_line(&format!("udp:example.org:{port}")),
            );
        }
        assert!(!log
            .state
            .lock()
            .unwrap()
            .rows
            .iter()
            .any(|row| row.source == "TUN"));
        // ICS traffic must neither replace nor evict the retained PC observation.
        assert_eq!(
            log.companion(&hosts, "instance", 0)["hosts"],
            snapshot["hosts"]
        );
    }
    #[test]
    fn live_revisions_keep_late_old_decisions_and_rollback_metadata() {
        let log = Log::default();
        log.begin(instrument(&mut config(), &names(), 1, 7));
        let mut updated = names();
        updated.routing.get_mut("0").unwrap()[0].rule = "New rule".into();
        log.live(instrument(&mut config(), &updated, 1, 8));
        let old = line(1, "tcp:old.example:80", "direct");
        let new = line(1, "tcp:new.example:80", "direct").replace("wrr-AQcA", "wrr-AQgA");
        assert!(log.ingest(1, &new));
        assert!(log.ingest(1, &old));
        let snapshot = log.snapshot("parent", "instance");
        assert_eq!(snapshot["rows"][0]["revision"], 8);
        assert_eq!(snapshot["rows"][0]["rule"], "New rule");
        assert_eq!(snapshot["rows"][1]["revision"], 7);
        assert_eq!(snapshot["rows"][1]["rule"], "Web 🌍");
        log.rollback_live();
        assert_eq!(log.snapshot("parent", "instance")["revision"], 7);
        log.ingest(1, &new.replace("new.example", "late.example"));
        assert_eq!(
            log.snapshot("parent", "instance")["rows"][2]["rule"],
            "New rule"
        );
        // Rollback restores the previous rules under a new applied revision.
        // Their installed rule tags are deliberately unchanged.
        log.revision(9);
        log.ingest(1, &old.replace("old.example", "restored.example"));
        let restored = log.snapshot("parent", "instance");
        assert_eq!(restored["revision"], 9);
        assert_eq!(restored["rows"][3]["revision"], 9);
        assert_eq!(restored["rows"][3]["rule"], "Web 🌍");
        assert_eq!(restored["rows"][1]["revision"], 7);
        log.ingest(1, &new.replace("new.example", "still-pending.example"));
        assert_eq!(log.snapshot("parent", "instance")["rows"][4]["revision"], 8);
        assert_eq!(
            log.activity("test", None)["rules"],
            json!([{"index":0,"matches":1}])
        );
        // Renaming an adapter also retains these tags without reloading rules.
        log.revision(10);
        log.ingest(1, &old.replace("old.example", "renamed.example"));
        let renamed = log.companion(&BTreeSet::from(["renamed.example".into()]), "test", 0);
        assert_eq!(renamed["revision"], 10);
        assert_eq!(renamed["hosts"][0]["matches"][0]["revision"], 10);
        assert_eq!(
            log.activity("test", None)["rules"],
            json!([{"index":0,"matches":1}])
        );
    }
    #[test]
    fn preserves_distinct_connections_and_cores_to_one_destination() {
        let log = Log::default();
        let mut config = config();
        config["routing"]["rules"]
            .as_array_mut()
            .unwrap()
            .push(json!({"domain":["domain:example.org"],"outboundTag":"direct"}));
        let mut names = names();
        let mut later = names.routing["0"].clone();
        later[0].rule_id = Some("google".into());
        later[0].rule = "Google".into();
        names.routing.insert("1".into(), later);
        log.begin(instrument(&mut config, &names, 1, 7));
        let first = line(1, "tcp:mtalk.google.com:5228", "direct");
        let second = first.replace("345", "678").replace("wrr-AQcA", "wrr-AQcB");
        log.ingest_from(1, 100, "TUN", &first);
        log.ingest_from(1, 100, "TUN", &second);
        log.ingest_from(1, 200, "Xray", &first);
        let snapshot = log.snapshot("parent", "test");
        assert_eq!(snapshot["rows"].as_array().unwrap().len(), 3);
        assert_eq!(snapshot["rows"][0]["connectionId"], "1/100/345");
        assert_eq!(snapshot["rows"][1]["connectionId"], "1/100/678");
        assert_eq!(snapshot["rows"][1]["rule"], "Google");
        assert_eq!(snapshot["rows"][2]["connectionId"], "1/200/345");
        assert_eq!(snapshot["rows"][0]["transport"], "tcp");
        assert_eq!(snapshot["rows"][2]["source"], "Xray");
        // A later dispatch on one session is not an exact duplicate.
        log.ingest_from(1, 100, "TUN", &first);
        assert_eq!(
            log.snapshot("parent", "test")["rows"]
                .as_array()
                .unwrap()
                .len(),
            4
        );
    }
    #[test]
    fn absent_session_ids_are_not_conflated() {
        let log = Log::default();
        log.begin(instrument(&mut config(), &names(), 1, 7));
        let no_id = line(1, "udp:no-id.example:53", "direct").replace("345", "0");
        log.ingest_from(1, 100, "Xray", &no_id);
        log.ingest_from(1, 100, "Xray", &no_id);
        assert_eq!(
            log.snapshot("parent", "test")["rows"]
                .as_array()
                .unwrap()
                .len(),
            2
        );
        assert!(log.snapshot("parent", "test")["rows"][0]["connectionId"].is_null());
    }
    #[test]
    fn shared_ipv6_alias_keeps_the_original_filter_decision() {
        let log = Log::default();
        let mut session = instrument(&mut config(), &names(), 1, 7).unwrap();
        session.include_shared_aliases(&[("wrr-AQcA-ics6".into(), "wrr-AQcA".into())]);
        log.begin(Some(session));
        assert!(log.ingest_from(
            1,
            100,
            "TUN",
            &line(1, "tcp:[2001:db8::1]:443", "wi6-A").replace("wrr-AQcA", "wrr-AQcA-ics6")
        ));
        let rows = log.snapshot("parent", "test");
        assert_eq!(rows["rows"].as_array().unwrap().len(), 1);
        assert_eq!(rows["rows"][0]["rule"], "Web 🌍");
        assert_eq!(rows["rows"][0]["revision"], 7);
        let rates = [
            ("wrr-AQcA".into(), [17.0, 19.0]),
            ("wrr-AQcA-ics6".into(), [3.0, 1.0]),
            ("wrr-stale".into(), [500.0, 500.0]),
        ];
        assert_eq!(
            log.activity("test", Some(&rates))["rates"],
            json!([{"index": 0, "uploadPerSecond": 20.0, "downloadPerSecond": 20.0}])
        );
        assert_eq!(
            log.companion(&BTreeSet::from(["2001:db8::1".into()]), "test", 0)["hosts"][0]
                ["matches"],
            json!([])
        );
    }
    fn names() -> DisplayNames {
        serde_json::from_value(json!({"outbound":{"direct":"Direct","block":"Block"},"routing":{"0":[{"filterId":"parent","ruleId":"web","rule":"Web 🌍","outputId":"inspect","output":"Inspect"},{"filterId":"child","ruleId":null,"rule":"Unmatched traffic","outputId":"direct","output":"Direct"}]}})).unwrap()
    }
    fn config() -> Value {
        json!({"log":{"loglevel":"warning"},"outbounds":[{"tag":"direct"},{"tag":"block"}],"routing":{"rules":[{"domain":["domain:example.org"],"ruleTag":"original","outboundTag":"direct"}]}})
    }
    fn line(generation: u64, destination: &str, outbound: &str) -> String {
        let revision = if generation == 2 { 8 } else { 7 };
        let tag = format!("wrr-{}", crate::tags::sequence(&[generation, revision, 0]));
        let (network, destination) = destination.split_once(':').unwrap();
        json!({"v":1,"rule":tag,"outbound":outbound,"network":network,"destination":destination,"connection":345}).to_string()
    }
    #[test]
    fn actual_decision_retains_every_filter() {
        let log = Log::default();
        let mut config = config();
        log.begin(instrument(&mut config, &names(), 1, 7));
        assert!(log.ingest_from(1, 100, "TUN", &line(1, "tcp:[2001:db8::1]:443", "direct")));
        for filter in ["parent", "child"] {
            let snapshot = log.snapshot(filter, "test");
            assert_eq!(snapshot["rows"][0]["destination"], "[2001:db8::1]:443");
            assert_eq!(snapshot["rows"][0]["outbound"], "Direct");
            assert_eq!(snapshot["rows"][0]["revision"], 7);
        }
        assert_eq!(log.snapshot("parent", "test")["rows"][0]["rule"], "Web 🌍");
        assert_eq!(
            log.snapshot("child", "test")["rows"][0]["rule"],
            "Unmatched traffic"
        );
        assert_eq!(log.snapshot("missing", "test")["state"], "unconfigured");
    }
    #[test]
    fn shared_policy_selection_keeps_actual_member_out_of_host_history() {
        let log = Log::default();
        let mut names = names();
        names.outbound.insert("group".into(), "Auto US".into());
        names.outbound.insert("member".into(), "US server".into());
        let mut config = config();
        config["outbounds"][1]["protocol"] = json!("blackhole");
        config["routing"]["rules"][0] =
            json!({"domain":["domain:example.org"],"balancerTag":"group"});
        log.begin(instrument(&mut config, &names, 1, 7));

        let shared = |outbound: &str| {
            json!({"v":1,"rule":"wrr-AQcA","outbound":outbound,"network":"tcp","destination":"example.org:443","shared":true}).to_string()
        };
        log.ingest_from(1, 201, "Xray", &shared("member"));
        let before = log.snapshot("parent", "test");
        let companion = log.companion(&BTreeSet::from(["example.org".into()]), "test", 0);
        assert_eq!(companion["hosts"][0]["matches"], json!([]));
        log.ingest_from(1, 201, "Xray", &shared("block"));
        log.ingest(1, &line(1, "tcp:example.org:443", "member"));

        let snapshot = log.snapshot("parent", "test");
        let rows = snapshot["rows"].as_array().unwrap();
        assert_eq!(rows.len(), 3);
        assert!(rows.iter().all(|row| row["balancer"] == "Auto US"));
        assert_eq!(rows[0]["outbound"], "US server");
        assert_eq!(rows[1]["outbound"], "Block");
        assert_eq!(rows[2]["outbound"], "US server");
        let delta = log.page("parent", "test", before["cursor"].as_str());
        assert_eq!(delta["reset"], false);
        assert_eq!(rows[0]["source"], "ICS TUN");
        assert_eq!(delta["rows"], json!([rows[1], rows[2]]));
        let idle = log.page("parent", "test", delta["cursor"].as_str());
        assert_eq!(idle["reset"], false);
        assert_eq!(idle["rows"], json!([]));
        let restarted = log.page("parent", "new-instance", delta["cursor"].as_str());
        assert_eq!(restarted["reset"], true);
        assert_eq!(restarted["rows"], snapshot["rows"]);
    }
    #[test]
    fn private_decisions_distinguish_fallback_drop_reports_and_obsolete_cores() {
        let log = Log::default();
        let mut meta = names();
        meta.routing_default = meta.routing.get("0").cloned();
        log.begin(instrument(&mut ip_retry_config(), &meta, 1, 7));
        let input=concat!(
            r#"{"v":1,"network":"tcp","destination":"fallback.test:443","outbound":"default-block","dropped":2}"#, "\n",
            r#"{"v":1,"dropped":5}"#, "\n",
            r#"{"v":2,"network":"tcp","destination":"future.test:443","outbound":"default-block","dropped":55}"#, "\n",
            r#"{"v":1,"network":"tcp","destination":"wrong.test:443","outbound":"other"}"#, "\n",
            "bad line\n",
            r#"{"v":1,"network":"tcp","destination":"partial.test:443","outbound":"default-block"}"#
        ).as_bytes();
        log.consume(0, 100, input);
        log.consume(1, 100, input);
        let page = log.snapshot("parent", "test");
        assert_eq!(page["dropped"], 7);
        assert_eq!(page["rows"].as_array().unwrap().len(), 1);
        assert_eq!(page["rows"][0]["destination"], "fallback.test:443");
        log.stop();
        log.consume(1, 100, input);
        assert_eq!(log.snapshot("parent", "test")["dropped"], 7);
    }
    #[test]
    fn instrumentation_keeps_fallback_implicit() {
        let mut config = config();
        let original = config.clone();
        let mut names = names();
        names.routing_default = names.routing.get("0").cloned();
        let session = instrument(&mut config, &names, 8, 12).unwrap();
        assert_eq!(original["routing"]["rules"][0]["ruleTag"], "original");
        assert_eq!(config["routing"]["rules"].as_array().unwrap().len(), 1);
        assert_eq!(session.routes[""].target, "direct");
        assert_eq!(session.routes.len(), 2);
        enable(&mut config);
        assert_eq!(config["log"]["loglevel"], original["log"]["loglevel"]);
        config["log"]["loglevel"] = json!("debug");
        enable(&mut config);
        assert_eq!(config["log"]["loglevel"], "debug");
    }
    #[test]
    fn live_telemetry_preserves_address_masking() {
        for mask in ["quarter", "half", "full"] {
            let saved = json!({"log":{"maskAddress":mask,"loglevel":"warning"}});
            let mut runtime = saved.clone();
            enable(&mut runtime);
            assert_eq!(runtime["log"]["maskAddress"], mask);
            assert_eq!(saved["log"]["maskAddress"], mask);
            assert_eq!(runtime["log"]["access"], "none");
            assert_eq!(runtime["log"]["error"], "");
        }
    }
    #[test]
    fn runtime_rule_tags_do_not_collide_with_imported_tags() {
        let mut config = config();
        config["routing"]["rules"]
            .as_array_mut()
            .unwrap()
            .push(json!({"ruleTag":"wrr-AQEA", "outboundTag":"block"}));
        let session = instrument(&mut config, &names(), 1, 1).unwrap();
        assert_eq!(config["routing"]["rules"][0]["ruleTag"], "wrr-AQEA-1");
        assert!(session.routes.contains_key("wrr-AQEA-1"));
        assert_eq!(config["routing"]["rules"][1]["ruleTag"], "wrr-AQEB");
        assert_eq!(session.routes[""].index, 2);
    }
    #[test]
    #[cfg(feature = "core-integration")]
    fn core_integration_accepts_instrumented_implicit_fallback() {
        use std::{
            io::Write,
            process::{Command, Stdio},
        };
        let exe = std::env::var_os("WAYRILL_XRAY_TEST_EXE")
            .expect("Run tools/Check-Core.ps1 to prepare core integration tests");
        let config = json!({"inbounds":[{"tag":"test","protocol":"socks","listen":"127.0.0.1","port":22981,"settings":{}}],"outbounds":[{"tag":"direct","protocol":"freedom","settings":{}},{"tag":"block","protocol":"blackhole","settings":{}}],"routing":{"rules":[{"type":"field","domain":["full:blocked.example"],"outboundTag":"block"}]}});
        let mut names = names();
        names.routing_default = names.routing.get("0").cloned();
        let mut simple = config.clone();
        simple.as_object_mut().unwrap().remove("routing");
        for (mut config, names) in [
            (config.clone(), names),
            (config, DisplayNames::default()),
            (simple, DisplayNames::default()),
            (ip_retry_config(), DisplayNames::default()),
        ] {
            instrument(&mut config, &names, 1, 1);
            enable(&mut config);
            let mut child = Command::new(&exe)
                .args(["run", "-test", "-format", "json", "-config", "stdin:"])
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .spawn()
                .unwrap();
            child
                .stdin
                .take()
                .unwrap()
                .write_all(&serde_json::to_vec(&config).unwrap())
                .unwrap();
            let output = child.wait_with_output().unwrap();
            assert!(
                output.status.success(),
                "{} {}",
                String::from_utf8_lossy(&output.stdout),
                String::from_utf8_lossy(&output.stderr)
            );
            if config["routing"]["domainStrategy"] == "IPIfNonMatch" {
                let fixture = std::env::var_os("WAYRILL_XRAY_FIXTURE_DIR")
                    .expect("Run tools/Check-Core.ps1 to prepare fixtures");
                std::fs::write(
                    std::path::Path::new(&fixture).join("companion-ip-retry.json"),
                    serde_json::to_vec(&config).unwrap(),
                )
                .unwrap();
            }
        }
    }
    #[test]
    fn bounded_rollover_and_retired_generation_never_relabels_held_rows() {
        let log = Log::default();
        log.begin(instrument(&mut config(), &names(), 1, 7));
        let initial = log.snapshot("parent", "test");
        for i in 0..CAPACITY + 100 {
            log.ingest(1, &line(1, &format!("udp:host{i}.example:53"), "direct"));
        }
        assert!(log.state.lock().unwrap().rows.len() <= CAPACITY);
        assert!(log.state.lock().unwrap().known.len() <= CAPACITY);
        assert!(log.state.lock().unwrap().known_bytes <= BYTES);
        let before = log.snapshot("parent", "test");
        assert_eq!(before["rows"].as_array().unwrap().len(), PAGE);
        let rolled = log.page("parent", "test", initial["cursor"].as_str());
        assert_eq!(rolled["reset"], true);
        assert_eq!(rolled["rows"], before["rows"]);
        let mut updated = names();
        updated.routing.get_mut("0").unwrap()[0].rule = "Renamed draft".into();
        log.begin(instrument(&mut config(), &updated, 2, 8));
        assert!(log.ingest(1, &line(1, "tcp:late.example:443", "direct")));
        log.ingest(2, &line(2, "tcp:current.example:443", "direct"));
        let after = log.snapshot("parent", "test");
        let delta = log.page("parent", "test", before["cursor"].as_str());
        assert_eq!(delta["reset"], false);
        assert_eq!(delta["rows"], json!([after["rows"][999]]));
        assert_eq!(after["rows"][998]["rule"], "Web 🌍");
        assert_eq!(after["rows"][999]["rule"], "Renamed draft");
        log.stop();
        log.ingest(2, &line(2, "tcp:stopped.example:443", "direct"));
        assert_eq!(log.snapshot("parent", "test")["rows"], after["rows"]);
    }
    #[test]
    fn rejects_untrusted_or_malformed_metadata_and_messages() {
        for key in ["bad", "01", "999"] {
            let mut n = names();
            let trail = n.routing.remove("0").unwrap();
            n.routing.insert(key.into(), trail);
            assert!(validate_metadata(&n, &config()).is_err());
        }
        let log = Log::default();
        log.begin(instrument(&mut config(), &names(), 1, 7));
        for bad in [
            line(1, "tcp:bad\n.example:443", "direct"),
            line(1, "tcp:bad.example:443", "direct").replace("tcp", "unknown"),
            line(2, "tcp:wrong.example:443", "direct"),
            line(1, &format!("tcp:{}:443", "x".repeat(1025)), "direct"),
        ] {
            assert!(log.ingest(1, &bad));
        }
        assert_eq!(log.snapshot("parent", "test")["rows"], json!([]));
        assert!(!log.ingest(1, "[Info] proxy/socks: account secret-password"));
        assert!(!log.ingest(
            1,
            "2026/10/13 12:01:02 [Warning] failed target contains [Info]"
        ));
        let request: std::result::Result<Request, _> =
            serde_json::from_value(json!({"filterId":"x","query":"raw"}));
        assert!(request.is_err());
        assert!(Request {
            filter_id: "\n".into(),
            since: None,
        }
        .validate()
        .is_err());
    }
}
