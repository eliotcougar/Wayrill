//! Memory-only routing decisions. Collection never depends on an open UI or its pause state.
use crate::display_names::DisplayNames;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    sync::{Arc, Mutex, OnceLock, Weak},
    time::{Duration, Instant},
};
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
    if names.routing.keys().any(|key| {
        key.parse::<usize>()
            .ok()
            .is_none_or(|i| i.to_string() != *key || rules.is_none_or(|r| i >= r.len()))
    }) || trails.clone().any(|trail| {
        trail.is_empty()
            || trail.len() > 128
            || trail.iter().any(|h| {
                !printable(&h.filter_id, 160)
                    || !printable(&h.output_id, 160)
                    || !printable(&h.rule, 160)
                    || !printable(&h.output, 160)
                    || h.rule_id.as_ref().is_some_and(|id| !printable(id, 160))
            })
    }) || serde_json::to_vec(&(&names.routing, &names.routing_default))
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
    if config["log"]["loglevel"] != "debug" {
        config["log"]["loglevel"] = json!("info");
    }
    config["log"]["access"] = json!("none");
    config["log"]["error"] = json!("");
    // The live decision ring needs the real destination. Privacy masking is a
    // presentation/export concern; it cannot be undone after Xray formats a line.
    config["log"].as_object_mut().unwrap().remove("maskAddress");
}
/// Read the required bits of the compiler's authenticated application user
/// pattern. This also works for a saved graph restored by an installer upgrade.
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
        let expected = "0123456789abcdef"
            .chars()
            .enumerate()
            .filter_map(|(n, c)| ((n as u32 & bits) == bits).then_some(c));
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
    // IPIfNonMatch must first exhaust the domain pass before resolving and
    // retrying IP rules. A catch-all would suppress that second pass. Leave its
    // implicit fallback unobserved rather than change the route to observe it.
    let observe_default = !config["routing"]["domainStrategy"]
        .as_str()
        .is_some_and(|s| s.eq_ignore_ascii_case("IPIfNonMatch"));
    if observe_default {
        config["routing"]["rules"]
            .as_array_mut()
            .unwrap()
            .push(json!({"type":"field", "network":"tcp,udp", "outboundTag":default}));
    }
    let rules = config["routing"]["rules"].as_array_mut()?;
    let mut used_tags: BTreeSet<String> = rules
        .iter()
        .filter_map(|r| r["ruleTag"].as_str().map(str::to_owned))
        .collect();
    let last = rules.len().saturating_sub(1);
    let empty_trail = Vec::new();
    for (index, rule) in rules.iter_mut().enumerate() {
        let trail = names.routing.get(&index.to_string()).or_else(|| {
            (observe_default && index == last)
                .then_some(names.routing_default.as_ref())
                .flatten()
        });
        let trail = trail.unwrap_or(&empty_trail);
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
                application_predicates: application_predicates(rule).unwrap_or_default(),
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
fn application_match(required: &[usize], proof: Option<&str>) -> Option<ApplicationMatch> {
    if required.is_empty() {
        return None;
    }
    let proof: ApplicationProof = serde_json::from_str(proof?.trim()).ok()?;
    if !proof.owner.valid() {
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
    selection: OnceLock<Selection>,
    trail: Arc<Vec<Hop>>,
    connection_id: Option<String>,
    transport: &'static str,
    source: &'static str,
    companion: Option<(Arc<str>, u16)>,
    application_match: Option<ApplicationMatch>,
    event: Option<Arc<(u32, String)>>,
    weight: usize,
}
impl Row {
    fn outbound(&self) -> &str {
        self.selection.get().map_or(&self.outbound, |s| &s.outbound)
    }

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

struct Selection {
    outbound: String,
    blocked: bool,
}
enum RelayObservation {
    Rule(Weak<Row>),
    Selection(Selection),
}
#[derive(Default)]
struct RelayObservations {
    by_id: HashMap<Arc<str>, Option<RelayObservation>>,
    order: VecDeque<Arc<str>>,
}
impl RelayObservations {
    fn record(&mut self, id: &str, next: RelayObservation) -> Option<u64> {
        if let Some(previous) = self.by_id.get_mut(id) {
            let pair = match (previous.as_ref(), &next) {
                (Some(RelayObservation::Rule(_)), RelayObservation::Selection(_))
                | (Some(RelayObservation::Selection(_)), RelayObservation::Rule(_)) => {
                    previous.take()
                }
                _ => None,
            };
            match (pair, next) {
                (Some(RelayObservation::Rule(row)), RelayObservation::Selection(selection))
                | (Some(RelayObservation::Selection(selection)), RelayObservation::Rule(row)) => {
                    let row = row.upgrade()?;
                    row.selection.set(selection).ok()?;
                    return Some(row.id);
                }
                _ => {}
            }
            return None;
        }
        if self.order.len() == CAPACITY {
            if let Some(old) = self.order.pop_front() {
                self.by_id.remove(&old);
            }
        }
        let id: Arc<str> = id.into();
        self.order.push_back(id.clone());
        self.by_id.insert(id, Some(next));
        None
    }
}
#[derive(Default)]
struct State {
    session: Option<Session>,
    previous_sessions: VecDeque<Session>,
    monitored: VecDeque<u64>,
    collecting: bool,
    sequence: u64,
    expired_through: u64,
    bytes: usize,
    rows: VecDeque<Arc<Row>>,
    late_selections: VecDeque<(u64, u64)>,
    // Retain one last host decision per destination independently of log churn.
    // Shared clients must neither replace nor evict this Companion history.
    // Both stores have explicit row and byte bounds.
    known: BTreeMap<Arc<str>, Arc<Row>>,
    known_order: BTreeMap<u64, Arc<str>>,
    known_bytes: usize,
    seen: HashSet<Arc<(u32, String)>>,
    relays: RelayObservations,
}
#[derive(Default)]
pub struct Log {
    state: Mutex<State>,
}
impl Log {
    pub fn begin(&self, session: Option<Session>) {
        let mut state = self.state.lock().unwrap();
        if let Some(s) = &session {
            state.monitored.push_back(s.generation);
            if state.monitored.len() > 8 {
                state.monitored.pop_front();
            }
        }
        state.previous_sessions.clear();
        state.relays = RelayObservations::default();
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
    /// Consume monitored Info messages before the generic core-log event/tail.
    /// Keep dispatcher decisions and their authenticated relay selections.
    #[cfg(test)]
    fn ingest(&self, generation: u64, text: &str) -> bool {
        self.ingest_from(generation, 0, "Xray", text)
    }
    pub fn ingest_from(
        &self,
        generation: u64,
        origin: u32,
        source: &'static str,
        text: &str,
    ) -> bool {
        if !is_info(text) {
            return false;
        }
        let mut state = self.state.lock().unwrap();
        if !state.collecting {
            return state.monitored.contains(&generation);
        }
        if source == "Xray" {
            if let Some((id, tag)) = relay_selection(text) {
                if let Some(session) = state
                    .session
                    .as_ref()
                    .filter(|s| s.generation == generation)
                {
                    let outbound = session.outbound_name(tag);
                    if printable(outbound, 160) {
                        let selection = Selection {
                            outbound: outbound.to_owned(),
                            blocked: session.blocked.contains(tag),
                        };
                        if let Some(row_id) = state
                            .relays
                            .record(id, RelayObservation::Selection(selection))
                        {
                            // Already displayed rows can acquire their final outbound later.
                            state.sequence += 1;
                            let sequence = state.sequence;
                            state.late_selections.push_back((sequence, row_id));
                            if state.late_selections.len() > CAPACITY {
                                let (expired, _) = state.late_selections.pop_front().unwrap();
                                state.expired_through = state.expired_through.max(expired);
                            }
                        }
                    }
                }
                return true;
            }
        }
        let Some(decision) = decision(text) else {
            return state.monitored.contains(&generation);
        };
        let Some(session) = state
            .session
            .iter()
            .chain(state.previous_sessions.iter().rev())
            .find(|s| s.generation == generation && s.routes.contains_key(decision.tag))
        else {
            return state.monitored.contains(&generation);
        };
        let Some(route) = session.routes.get(decision.tag) else {
            return true;
        };
        // Dedupe an exact logger observation, never a destination. Independent
        // cores/connections and later dispatches must retain their own decisions.
        let event = decision
            .session_id
            .map(|_| Arc::new((origin, text.trim_end().to_owned())));
        if event
            .as_ref()
            .is_some_and(|event| state.seen.contains(event))
        {
            return true;
        }
        let relay = route.balanced
            && matches!(source, "TUN" | "ICS TUN")
            && decision.outbound.starts_with("wtr-p-");
        let outbound = if relay || decision.outbound.starts_with("wtr-") && source != "Xray" {
            session.outbound_name(&route.target)
        } else {
            session.outbound_name(decision.outbound)
        }
        .to_owned();
        let balancer = route
            .balanced
            .then(|| session.outbound_name(&route.target).to_owned());
        let application_match = if source == "TUN" && !route.shared {
            application_match(&route.application_predicates, decision.application_proof)
        } else {
            None
        };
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
                    Some((Arc::<str>::from(host), port))
                })
        };
        let weight = decision.destination.len()
            + companion.as_ref().map_or(0, |(host, _)| host.len())
            + outbound.len()
            + balancer.as_ref().map_or(0, String::len)
            // Reserve room for a member name arriving after this row.
            + usize::from(relay) * (160 * 4)
            + route.weight
            + text.len()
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
            selection: OnceLock::new(),
            trail: route.trail.clone(),
            connection_id: decision
                .session_id
                .map(|id| format!("{generation}/{origin}/{id}")),
            transport: decision.transport,
            source,
            companion,
            application_match,
            event,
            weight,
        };
        if let Some(event) = &row.event {
            state.seen.insert(event.clone());
        }
        state.sequence = row.id;
        state.bytes += weight;
        let row = Arc::new(row);
        if let Some(id) = decision.relay_id.filter(|_| relay) {
            let _ = state
                .relays
                .record(id, RelayObservation::Rule(Arc::downgrade(&row)));
        }
        if let Some((host, _)) = &row.companion {
            if let Some(old) = state.known.insert(host.clone(), row.clone()) {
                state.known_bytes -= old.weight;
                state.known_order.remove(&old.id);
            }
            state.known_bytes += row.weight;
            state.known_order.insert(row.id, host.clone());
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
                if let Some(event) = &old.event {
                    state.seen.remove(event);
                }
            } else {
                break;
            }
        }
        true
    }
    /// Decorative graph activity, using the existing bounded decision ring.
    /// No destinations, new log stream, draining cursor, or per-packet work.
    pub fn activity(&self, instance: &str) -> Value {
        self.activity_at(instance, Instant::now())
    }
    fn activity_at(&self, instance: &str, now: Instant) -> Value {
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
        json!({"instanceId":instance,"generation":session.map(|s|s.generation),
            "revision":session.map(|s|s.revision),"state":if state.collecting {"collecting"} else {"stopped"},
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
        let belongs = |row: &Row| row.trail.iter().position(|hop| hop.filter_id == filter);
        let mut rows: Vec<_> = state
            .rows
            .iter()
            .rev()
            .take_while(|row| after.is_none_or(|after| row.id > after))
            .filter_map(|row| Some((row.clone(), belongs(row)?)))
            .take(PAGE)
            .collect();
        if let Some(after) = after.filter(|_| rows.len() < PAGE) {
            rows.extend(
                state
                    .late_selections
                    .iter()
                    .rev()
                    .take_while(|(sequence, _)| *sequence > after)
                    .filter_map(|&(_, id)| {
                        // New rows already appear above. Skip edits of evicted rows.
                        if id > after || oldest.is_none_or(|oldest| id < oldest) {
                            return None;
                        }
                        let index = state.rows.partition_point(|row| row.id < id);
                        let row = state.rows.get(index).filter(|row| row.id == id)?;
                        Some((row.clone(), belongs(row)?))
                    }),
            );
            rows.sort_unstable_by_key(|(row, _)| std::cmp::Reverse(row.id));
            rows.truncate(PAGE);
        }
        drop(state);
        let rows: Vec<_> = rows.into_iter().rev().map(|(row, index)| {
            let hop = &row.trail[index];
            let mut item = json!({"id":row.id.to_string(),"timestampMs":row.timestamp,"revision":row.revision,"destination":row.destination,"outbound":row.outbound(),"output":hop.output,"outputId":hop.output_id,"rule":hop.rule,"ruleId":hop.rule_id,"connectionId":row.connection_id,"transport":row.transport,"source":row.source});
            if let Some(balancer) = &row.balancer {
                item["balancer"] = json!(balancer);
            }
            if let Some(application) = &row.application_match {
                item["applicationMatch"] = json!(application);
            }
            Some(item)
        }).collect();
        json!({"instanceId":instance,"generation":generation,"revision":revision,"state":status,"capacity":PAGE,"rows":rows,
            "cursor":format!("{instance}:{sequence}"),"reset":after.is_none(),"oldestRetainedId":oldest.map(|id| id.to_string())})
    }
    /// Host destination correlation, never proof about a browser tab or socket.
    /// Keep last known decisions in a bounded per-destination history, including Block.
    /// Each match carries its own revision/generation, even after Stop or activation.
    pub fn companion(&self, hosts: &BTreeSet<String>, instance: &str, now: u64) -> Value {
        let state = self.state.lock().unwrap();
        let session = state.session.as_ref().map(|s| (s.generation, s.revision));
        let collecting = state.collecting;
        let rows: Vec<_> = state.rows.iter().rev().cloned().collect();
        // Entries still in the ring are already present in newest-first order.
        let mut older: Vec<_> = hosts
            .iter()
            .filter_map(|host| state.known.get(host.as_str()))
            .filter(|row| row.id <= state.expired_through)
            .cloned()
            .collect();
        drop(state);
        older.sort_unstable_by_key(|row| std::cmp::Reverse(row.id));

        #[derive(Default)]
        struct Matches<'a> {
            epoch: Option<(u64, u64)>,
            routes: Vec<(&'a Row, &'a str, bool, u16)>,
            values: Vec<Value>,
            truncated: bool,
        }
        let mut results: BTreeMap<_, _> = hosts
            .iter()
            .map(|s| (s.as_str(), Matches::default()))
            .collect();
        let mut bytes = 0;
        for row in rows.iter().chain(&older) {
            let Some((host, port)) = &row.companion else {
                continue;
            };
            let Some(matches) = results.get_mut(host.as_ref()) else {
                continue;
            };
            // A newer observed revision replaces the old route set for this
            // host. Do not mix an old Block with a new Direct observation.
            let epoch = matches.epoch.get_or_insert((row.generation, row.revision));
            if *epoch != (row.generation, row.revision) {
                continue;
            }
            // A late selection must supply both the action and the member together.
            let (outbound, blocked) = row
                .selection
                .get()
                .map_or((row.outbound.as_str(), row.blocked), |s| {
                    (s.outbound.as_str(), s.blocked)
                });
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
                    "action":action,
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
pub(crate) fn is_info(text: &str) -> bool {
    wayrill_diagnostics::xray_level(text) == Some("info")
}
pub(crate) struct Decision<'a> {
    tag: &'a str,
    outbound: &'a str,
    destination: &'a str,
    transport: &'static str,
    session_id: Option<u32>,
    application_proof: Option<&'a str>,
    relay_id: Option<&'a str>,
}
// Only the timestamp, severity and session may precede a dispatcher observation.
fn dispatcher_message<'a>(text: &'a str, marker: &str) -> Option<(&'a str, &'a str)> {
    let (prefix, message) = text.trim_end().split_once(marker)?;
    (prefix.contains("[Info]")
        && prefix
            .chars()
            .all(|c| c.is_ascii_digit() || "/:. []Info".contains(c)))
    .then_some((prefix, message))
}
fn valid_relay_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}
fn relay_selection(text: &str) -> Option<(&str, &str)> {
    let (_, message) = dispatcher_message(text, " app/dispatcher: Wayrill relay selected: [")?;
    let (id, tag) = message.strip_suffix(']')?.split_once("] [")?;
    (valid_relay_id(id) && printable(tag, 160)).then_some((id, tag))
}
pub(crate) fn decision(text: &str) -> Option<Decision<'_>> {
    let (prefix, message) = dispatcher_message(text, " app/dispatcher: Hit route rule: [")?;
    let (tag, tail) = message.split_once("] so taking detour [")?;
    let (outbound, tail) = tail.split_once("] for [")?;
    let (target, application_proof) = match tail.rsplit_once("\twayrill-app=") {
        Some((target, proof))
            if proof.len() <= 4096 && proof.starts_with('{') && proof.ends_with('}') =>
        {
            (target, Some(proof))
        }
        _ => (tail, None),
    };
    let (target, relay_id) = match target.rsplit_once("\twayrill-relay=") {
        Some((target, id)) if valid_relay_id(id) => (target, Some(id)),
        _ => (target, None),
    };
    let target = target.strip_suffix(']')?;
    let (transport, destination) = if let Some(destination) = target.strip_prefix("tcp:") {
        ("tcp", destination)
    } else {
        ("udp", target.strip_prefix("udp:")?)
    };
    if !tag.starts_with("wrr-")
        || !printable(tag, 128)
        || !printable(outbound, 160)
        || !printable(destination, 1024)
    {
        return None;
    }
    let session_id = prefix.split_once("[Info]").and_then(|(_, rest)| {
        rest.trim()
            .strip_prefix('[')?
            .strip_suffix(']')?
            .parse::<u32>()
            .ok()
            .filter(|id| *id != 0)
    });
    Some(Decision {
        tag,
        outbound,
        destination,
        transport,
        session_id,
        application_proof,
        relay_id,
    })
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
        let with_proof = format!(
            "{}\twayrill-app={proof}",
            line(1, "tcp:example.org:443", "direct").trim_end()
        );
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
        log.ingest(1, &first); // Exact duplicate reports are not new matches.
        let other = first
            .replace("wrr-AQcA", "wrr-AQcB")
            .replace("[345]", "[346]");
        log.ingest(1, &other);
        let now = Instant::now();
        let expected = json!([{"index":0,"matches":1},{"index":1,"matches":1}]);
        assert_eq!(log.activity_at("test", now)["rules"], expected);
        // Reading is non-destructive, and no destinations or log contents escape.
        assert_eq!(log.activity_at("test", now)["rules"], expected);
        assert!(!log
            .activity_at("test", now)
            .to_string()
            .contains("example.org"));
        assert_eq!(
            log.activity_at("test", now + Duration::from_secs(3))["rules"],
            json!([])
        );
        log.live(instrument(&mut config.clone(), &names(), 1, 8));
        log.ingest(1, &first.replace("example.org", "late-old.test"));
        assert_eq!(log.activity("test")["rules"], json!([]));
        log.ingest(1, &first.replace("wrr-AQcA", "wrr-AQgA"));
        assert_eq!(
            log.activity("test")["rules"],
            json!([{"index":0,"matches":1}])
        );
        log.stop();
        assert_eq!(log.activity("test")["rules"], json!([]));
        log.begin(instrument(&mut config, &names(), 2, 8));
        assert_eq!(log.activity("test")["rules"], json!([]));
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
                assert!(session.routes.values().all(|route| route.trail.is_empty()));
                assert!(session.filters.is_empty());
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
        assert_eq!(simple["routing"]["rules"][0]["outboundTag"], "direct");
        log.ingest(1, &line(1, "tcp:example.org:443", "direct"));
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
            log.activity("test")["rules"],
            json!([{"index":0,"matches":1}])
        );
        // Renaming an adapter also retains these tags without reloading rules.
        log.revision(10);
        log.ingest(1, &old.replace("old.example", "renamed.example"));
        let renamed = log.companion(&BTreeSet::from(["renamed.example".into()]), "test", 0);
        assert_eq!(renamed["revision"], 10);
        assert_eq!(renamed["hosts"][0]["matches"][0]["revision"], 10);
        assert_eq!(
            log.activity("test")["rules"],
            json!([{"index":0,"matches":1}])
        );
    }
    #[test]
    fn preserves_distinct_connections_and_cores_to_one_destination_but_deduplicates_exact_observations(
    ) {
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
        let second = first
            .replace("[345]", "[678]")
            .replace("wrr-AQcA", "wrr-AQcB");
        log.ingest_from(1, 100, "TUN", &first);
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
        log.ingest_from(1, 100, "TUN", &first.replace("02.123", "03.123"));
        assert_eq!(
            log.snapshot("parent", "test")["rows"]
                .as_array()
                .unwrap()
                .len(),
            4
        );
    }
    #[test]
    fn duplicate_index_expires_with_the_bounded_ring_and_absent_session_ids_are_not_conflated() {
        let log = Log::default();
        log.begin(instrument(&mut config(), &names(), 1, 7));
        let no_id = line(1, "udp:no-id.example:53", "direct").replace(" [345]", "");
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
        for i in 0..CAPACITY + 10 {
            log.ingest_from(
                1,
                100,
                "Xray",
                &line(1, &format!("udp:host{i}.example:53"), "direct"),
            );
        }
        let state = log.state.lock().unwrap();
        assert!(state.seen.len() <= CAPACITY);
        assert_eq!(state.seen.len(), state.rows.len());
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
            &line(1, "tcp:[2001:db8::1]:443", "wi6-A").replace("[wrr-AQcA]", "[wrr-AQcA-ics6]")
        ));
        let rows = log.snapshot("parent", "test");
        assert_eq!(rows["rows"].as_array().unwrap().len(), 1);
        assert_eq!(rows["rows"][0]["rule"], "Web 🌍");
        assert_eq!(rows["rows"][0]["revision"], 7);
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
        format!("2026/10/13 12:01:02.123 [Info] [345] app/dispatcher: Hit route rule: [{tag}] so taking detour [{outbound}] for [{destination}]\r\n")
    }
    #[test]
    fn actual_decision_retains_every_filter_and_hides_tun_relay() {
        let log = Log::default();
        let mut config = config();
        log.begin(instrument(&mut config, &names(), 1, 7));
        assert!(log.ingest_from(1, 100, "TUN", &line(1, "tcp:[2001:db8::1]:443", "wtr-3")));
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
    fn policy_selection_follows_the_flow_across_cores_in_either_order() {
        let log = Log::default();
        let mut names = names();
        names.outbound.insert("group".into(), "Auto US".into());
        names.outbound.insert("member".into(), "US server".into());
        let mut config = config();
        config["outbounds"][1]["protocol"] = json!("blackhole");
        config["routing"]["rules"][0] =
            json!({"domain":["domain:example.org"],"balancerTag":"group"});
        log.begin(instrument(&mut config, &names, 1, 7));

        let worker = |id| {
            let rule = line(1, "tcp:example.org:443", "wtr-p-a");
            format!("{}\twayrill-relay={id}", rule.trim_end())
        };
        let selection = |id, tag| {
            format!("2026/10/13 12:01:02.123 [Info] [345] app/dispatcher: Wayrill relay selected: [{id}] [{tag}]")
        };
        log.ingest_from(1, 101, "TUN", &worker("first"));
        log.ingest_from(1, 201, "Xray", &selection("second", "block"));
        log.ingest_from(1, 102, "ICS TUN", &worker("second"));
        log.ingest_from(2, 202, "Xray", &selection("first", "block"));
        let before = log.snapshot("parent", "test");
        assert_eq!(before["rows"][0]["outbound"], "Auto US");
        log.ingest_from(1, 201, "Xray", &selection("first", "member"));
        log.ingest_from(1, 201, "Xray", &selection("first", "block"));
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
        assert_eq!(delta["rows"], json!([rows[0], rows[2]]));
        let idle = log.page("parent", "test", delta["cursor"].as_str());
        assert_eq!(idle["reset"], false);
        assert_eq!(idle["rows"], json!([]));
        let restarted = log.page("parent", "new-instance", delta["cursor"].as_str());
        assert_eq!(restarted["reset"], true);
        assert_eq!(restarted["rows"], snapshot["rows"]);
    }
    #[test]
    fn instrumentation_does_not_change_author_profile_and_fallback_is_last() {
        let mut config = config();
        let original = config.clone();
        let mut names = names();
        names.routing_default = names.routing.get("0").cloned();
        let session = instrument(&mut config, &names, 8, 12).unwrap();
        assert_eq!(original["routing"]["rules"][0]["ruleTag"], "original");
        assert_eq!(config["routing"]["rules"].as_array().unwrap().len(), 2);
        assert_eq!(config["routing"]["rules"][1]["outboundTag"], "direct");
        assert_eq!(config["routing"]["rules"][1]["network"], "tcp,udp");
        assert_eq!(session.routes.len(), 2);
        enable(&mut config);
        assert_eq!(config["log"]["loglevel"], "info");
        config["log"]["loglevel"] = json!("debug");
        enable(&mut config);
        assert_eq!(config["log"]["loglevel"], "debug");
    }
    #[test]
    fn live_telemetry_removes_irreversible_address_masking_from_runtime_only() {
        for mask in ["quarter", "half", "full"] {
            let saved = json!({"log":{"maskAddress":mask,"loglevel":"warning"}});
            let mut runtime = saved.clone();
            enable(&mut runtime);
            assert!(runtime["log"].get("maskAddress").is_none());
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
        assert_eq!(config["routing"]["rules"][2]["ruleTag"], "wrr-AQEC");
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
            line(1, "tcp:bad.example:443", "direct").replace("app/dispatcher:", "proxy/vless:"),
            line(2, "tcp:wrong.example:443", "direct"),
            line(1, &format!("tcp:{}:443", "x".repeat(1025)), "direct"),
            "[Info] proxy/socks: account secret-password".into(),
        ] {
            assert!(log.ingest(1, &bad));
        }
        assert_eq!(log.snapshot("parent", "test")["rows"], json!([]));
        assert!(!log.ingest(1, "[Warning] cannot connect"));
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
