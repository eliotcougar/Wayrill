use super::*;
use crate::native::{spawn_with_token, CoreIdentity};
use crate::operation_gate::Background;
use crate::outbound_tests::Health;
use std::thread;

pub(super) fn cancelled() -> ApiError {
    ApiError::new(
        "CANCELLED",
        "Subscription work cancelled; committed results were retained.",
    )
}
pub(super) fn check(stop: &AtomicBool, shutdown: &AtomicBool) -> Result<()> {
    if stop.load(Ordering::Acquire) || shutdown.load(Ordering::Acquire) {
        Err(cancelled())
    } else {
        Ok(())
    }
}
pub(crate) fn helper(input: &Value, stop: &AtomicBool, shutdown: &AtomicBool) -> Result<Value> {
    helper_as(input, CoreIdentity::LocalService, stop, shutdown)
}
pub(super) fn helper_as(
    input: &Value,
    identity: CoreIdentity<'_>,
    stop: &AtomicBool,
    shutdown: &AtomicBool,
) -> Result<Value> {
    check(stop, shutdown)?;
    let exe = std::env::current_exe().map_err(|e| ApiError::io("Find subscription worker", e))?;
    let process = spawn_with_token(
        &exe,
        identity.token()?,
        input,
        crate::native::Role::Subscription,
    )?;
    let deadline = Instant::now() + Duration::from_secs(120);
    loop {
        check(stop, shutdown)?;
        if process.exit_code()?.is_some() {
            if let Some(mut value) = process.private_reply()? {
                return if value["ok"] == true {
                    Ok(value["result"].take())
                } else {
                    Err(serde_json::from_value(value["error"].clone())
                        .unwrap_or_else(|_| invalid("Subscription worker failed.")))
                };
            }
        }
        if Instant::now() >= deadline {
            return Err(ApiError::new(
                "SUBSCRIPTION_TIMEOUT",
                "Subscription worker timed out; previous data was preserved.",
            ));
        }
        thread::sleep(Duration::from_millis(25));
    }
}
fn engine(
    library: &Library,
    operation: &str,
    extra: Value,
    stop: &AtomicBool,
    shutdown: &AtomicBool,
) -> Result<Value> {
    let mut input = json!({"operation":operation,"trusted":true,"stash":library.stash.as_deref().unwrap_or(""),
        "graph":library.draft,"appliedGraph":library.applied.as_ref().map(|a|&a.graph),"publications":library.publications});
    if let Value::Object(extra) = extra {
        input.as_object_mut().unwrap().extend(extra);
    }
    helper(&input, stop, shutdown)
}
pub(super) fn accept(
    manager: &Manager,
    library: Library,
    value: Value,
    groups: impl IntoIterator<Item = String>,
) -> Result<()> {
    manager.commit(prepare_library(library, value, groups)?)
}

fn prepare_library(
    mut library: Library,
    mut value: Value,
    groups: impl IntoIterator<Item = String>,
) -> Result<Library> {
    let Some(Value::String(stash)) = value.get_mut("stash").map(Value::take) else {
        return Err(invalid("Missing prepared library."));
    };
    if stash.len() > 64 * 1024 * 1024 {
        return Err(invalid("The subscription library exceeds 64 MiB."));
    }
    library.catalog = serde_json::from_value(value["catalog"].take())
        .map_err(|_| invalid("Invalid prepared subscription catalogue."))?;
    if library.catalog.len() > 500
        || library
            .catalog
            .iter()
            .map(|g| g.entries.len())
            .sum::<usize>()
            > 50000
    {
        return Err(invalid("The subscription library exceeds its capacity."));
    }
    library.stash = Some(stash);
    library.version = library
        .version
        .checked_add(1)
        .ok_or_else(|| invalid("Subscription version exhausted."))?;
    let approved: BTreeSet<_> = value["runtimeGroups"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|id| id.as_str())
        .collect();
    let published: BTreeSet<_> = groups
        .into_iter()
        .filter(|id| approved.contains(id.as_str()))
        .collect();
    for id in &published {
        let snapshot = value["publications"][id.as_str()]
            .as_str()
            .ok_or_else(|| invalid("Missing approved provider publication."))?;
        library.publications.insert(id.clone(), snapshot.into());
    }
    library.pending.extend(published);
    let ids: BTreeSet<_> = library.catalog.iter().map(|g| g.id.clone()).collect();
    library.pending.retain(|id| ids.contains(id));
    library
        .publications
        .retain(|id, _| library.pending.contains(id));
    library.retry_after.retain(|id, _| ids.contains(id));
    Ok(library)
}
fn library(manager: &Manager) -> Arc<Library> {
    manager.state.lock().unwrap().library.clone()
}
fn profile(kernel: &Arc<Mutex<Kernel>>) -> Result<RuntimeSource> {
    Ok(kernel
        .lock()
        .map_err(|_| invalid("Routing controller unavailable."))?
        .subscription_profile())
}
fn pending_source(kernel: &Arc<Mutex<Kernel>>, current: &Library) -> Result<Option<Applied>> {
    if current.stash.is_none() {
        return Ok(None);
    }
    let observed = profile(kernel)?;
    if observed.source_hash.is_none() {
        return Ok(None);
    }
    if current
        .applied
        .as_ref()
        .is_some_and(|a| a.matches(&observed))
    {
        return Ok(None);
    }
    kernel
        .lock()
        .map_err(|_| invalid("Routing controller unavailable."))?
        .subscription_source_graph()
}
fn synchronize_applied(
    kernel: &Arc<Mutex<Kernel>>,
    manager: &Manager,
    source: Applied,
    stop: &AtomicBool,
    shutdown: &AtomicBool,
) -> Result<()> {
    let current = library(manager);
    let compiled = helper(
        &json!({"operation":"runtime","stash":current.stash,"appliedGraph":source.graph}),
        stop,
        shutdown,
    )?;
    kernel
        .lock()
        .map_err(|_| invalid("Routing controller unavailable."))?
        .subscription_verify(&compiled, source.revision)?;
    let mut next = (*current).clone();
    if next.draft.is_none() {
        next.draft = Some(source.graph.clone());
    }
    next.applied = Some(source);
    manager.commit(next)?;
    manager.clear_status("runtime");
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Save {
    base: String,
    document: String,
    restore_id: Option<String>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct ContextInput {
    draft: Option<String>,
    test_url: Option<String>,
    test_context: Option<String>,
}

impl ContextInput {
    pub(super) fn parse(text: &str) -> Result<Self> {
        serde_json::from_str(text).map_err(|_| invalid("Invalid subscription context."))
    }

    pub(super) fn changes(&self, library: &Library) -> bool {
        self.draft
            .as_ref()
            .is_some_and(|draft| Some(draft) != library.draft.as_ref())
            || self
                .test_url
                .as_ref()
                .is_some_and(|url| url != &library.test_url)
            || self
                .test_context
                .as_ref()
                .is_some_and(|context| context != &library.test_context)
    }
}

fn upload(
    manager: &Manager,
    kind: &str,
    text: &str,
    stop: &AtomicBool,
    shutdown: &AtomicBool,
) -> Result<()> {
    let current = library(manager);
    if kind == "save" {
        let input: Save =
            serde_json::from_str(text).map_err(|_| invalid("Invalid subscription save."))?;
        if let Some(id) = &input.restore_id {
            if id.len() != 32 || !id.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                return Err(invalid("Invalid backup restore identity."));
            }
            if current.stash_restore_id.as_ref() == Some(id) {
                return Ok(());
            }
        }
        let value = if current.stash.is_none() {
            if !input.base.is_empty() {
                return Err(invalid("The service library has not been initialized."));
            }
            helper(
                &json!({"operation":"validate","stash":input.document}),
                stop,
                shutdown,
            )?
        } else {
            engine(
                &current,
                "merge",
                json!({"base":input.base,"local":input.document}),
                stop,
                shutdown,
            )?
        };
        let groups = value["runtimeGroups"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|id| id.as_str().map(str::to_owned))
            .collect::<Vec<_>>();
        let mut next = (*current).clone();
        if input.restore_id.is_some() {
            next.stash_restore_id = input.restore_id;
        }
        accept(manager, next, value, groups)
    } else {
        let input = ContextInput::parse(text)?;
        // An earlier queued edit may have changed the library since admission.
        if !input.changes(&current) {
            return Ok(());
        }
        let mut next = (*current).clone();
        if let Some(url) = input.test_url {
            crate::subscription_http::validate_url(&url, true)
                .map_err(|_| invalid("Invalid health test URL."))?;
            if next.test_url != url {
                next.test_url = url;
                next.retry_after.clear();
            }
        }
        if let Some(context) = input.test_context {
            if context.len() > 1024 * 1024 {
                return Err(invalid("Invalid health test context."));
            }
            next.test_context = context;
        }
        if let Some(graph) = input.draft.filter(|g| Some(g) != current.draft.as_ref()) {
            if graph.len() > 64 * 1024 * 1024 {
                return Err(invalid("Subscription graph exceeds 64 MiB."));
            }
            // The fixed engine validates graph input before it can protect entries
            // or participate in subsequent tests. No configuration is activated.
            helper(
                &json!({"operation":"validate","stash":"","graph":graph}),
                stop,
                shutdown,
            )?;
            next.draft = Some(graph);
        }
        check(stop, shutdown)?;
        manager.commit(next)
    }
}

// A load is published once its removal scan finishes. Test batches remain durable
// without repeatedly restarting routing or exposing an untested candidate pool.
fn cleanup_pending(group: &Group) -> bool {
    group.maintenance.remove_unreachable
        && (group.test_cycle_at.is_some()
            || group.last_test_at.is_none()
                && (!group.entries.is_empty() || group.updated_at.is_some()))
}
fn publication_ready(library: &Library, group: &str) -> bool {
    library.pending.contains(group)
        && library
            .catalog
            .iter()
            .find(|g| g.id == group)
            .is_some_and(|g| !cleanup_pending(g))
}

#[cfg(test)]
fn next_task(library: &Library, time: u64) -> Option<(&Group, &'static str)> {
    next_after(library, time, &library.last_group)
}

fn next_after<'a>(
    library: &'a Library,
    time: u64,
    last_group: &str,
) -> Option<(&'a Group, &'static str)> {
    let index = library
        .catalog
        .iter()
        .position(|g| g.id == last_group)
        .map_or(0, |i| i + 1);
    for g in library.catalog[index..]
        .iter()
        .chain(&library.catalog[..index])
    {
        if g.maintenance_paused || library.retry_after.get(&g.id).is_some_and(|t| *t > time) {
            continue;
        }
        let m = &g.maintenance;
        // Finish the current load before downloading the next one. A short
        // refresh interval must not endlessly reset a large subscription scan.
        if cleanup_pending(g) {
            return Some((g, "test"));
        }
        if m.auto_refresh
            && !g.url.is_empty()
            && time.saturating_sub(g.updated_at.unwrap_or(0)) >= m.refresh_minutes * 60000
        {
            return Some((g, "refresh"));
        }
    }
    None
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Trigger {
    Manual,
    Scheduled,
}

impl Trigger {
    // Only the last successful checkpoint advances the automatic schedule.
    fn commit(self, manager: &Manager, group: &Group, mut next: Library) -> Result<()> {
        if self == Self::Scheduled {
            next.last_group.clone_from(&group.id);
            next.retry_after.remove(&group.id);
        }
        manager.commit(next)
    }
}

fn schedule_retry(manager: &Manager, group: &Group, error: ApiError) {
    // Start from the last durable checkpoint, never a rejected candidate.
    let mut next = (*library(manager)).clone();
    next.last_group.clone_from(&group.id);
    let (state, delay) = match error.code.as_str() {
        "CANCELLED" if manager.user_cancelled() => {
            ("idle", group.maintenance.refresh_minutes.min(30) * 60_000)
        }
        "CANCELLED" => ("idle", 15_000),
        _ => ("error", 60_000),
    };
    manager.status(&group.id, state, error.message);
    next.retry_after.insert(group.id.clone(), now() + delay);
    if let Err(error) = manager.commit(next) {
        manager.status(&group.id, "error", error.message);
    }
}

fn refresh(
    kernel: &Arc<Mutex<Kernel>>,
    manager: &Manager,
    group: &Group,
    trigger: Trigger,
    reservation: &Background,
    shutdown: &AtomicBool,
) -> Result<()> {
    let stop = &reservation.stop;
    manager.status(&group.id, "refreshing", "Downloading subscriptionвЂ¦");
    let proxy_port = if group.maintenance.via_proxy {
        Some(
            kernel
                .lock()
                .map_err(|_| invalid("Routing controller unavailable."))?
                .subscription_proxy_port()?,
        )
    } else {
        None
    };
    let download = reservation
        .network(|| {
            helper(
                &json!({
                    "operation":"download","url":group.url,"allowHttp":group.allow_http,
                    "userAgent":group.user_agent,"headers":group.headers,"proxyPort":proxy_port
                }),
                stop,
                shutdown,
            )
        })
        .ok_or_else(cancelled)??;
    let current = library(manager);
    let value = engine(
        &current,
        "refresh",
        json!({"groupId":group.id,"text":download}),
        stop,
        shutdown,
    )?;
    check(stop, shutdown)?;
    let next = prepare_library((*current).clone(), value, [group.id.clone()])?;
    check(stop, shutdown)?;
    trigger.commit(manager, group, next)?;
    // A cancelled manual scan must not undo a successful download.
    if trigger == Trigger::Manual {
        let current = library(manager);
        if let Some(loaded) = current
            .catalog
            .iter()
            .find(|g| g.id == group.id)
            .filter(|g| cleanup_pending(g))
        {
            test(
                kernel,
                manager,
                loaded,
                None,
                trigger,
                reservation,
                shutdown,
            )?;
        }
    }
    manager.status(&group.id, "idle", "Subscription updated.");
    Ok(())
}

#[derive(Deserialize)]
struct HealthBatch {
    results: Vec<Measurement>,
    error: Option<ApiError>,
}

#[derive(Deserialize)]
struct Measurement {
    id: String,
    health: Health,
}

fn probe(
    kernel: &Arc<Mutex<Kernel>>,
    targets: &[&Value],
    url: &str,
    stop: &AtomicBool,
    shutdown: &AtomicBool,
) -> Result<HealthBatch> {
    check(stop, shutdown)?;
    let job = kernel
        .lock()
        .map_err(|_| invalid("Routing controller unavailable."))?
        .subscription_test(
            "outbounds.testStart",
            json!({"testUrl":url,"countryUrl":"","targets":targets}),
        )?;
    let id = job["job"]
        .as_u64()
        .ok_or_else(|| invalid("Health test job unavailable."))?;
    let result = (|| loop {
        check(stop, shutdown)?;
        thread::sleep(Duration::from_millis(250));
        let job = kernel
            .lock()
            .map_err(|_| invalid("Routing controller unavailable."))?
            .subscription_test("outbounds.testGet", json!({"job":id}))?;
        if job["busy"] != true {
            return Ok(job);
        }
    })();
    if result.is_err() {
        // Drain this exact job before another actor or foreground test can use
        // the lane. A service shutdown retains the same bounded core deadlines.
        let _ = kernel
            .lock()
            .map_err(|_| invalid("Routing controller unavailable."))?
            .subscription_test("outbounds.testCancel", json!({"job":id}));
        loop {
            let job = kernel
                .lock()
                .map_err(|_| invalid("Routing controller unavailable."))?
                .subscription_test("outbounds.testGet", json!({"job":id}))?;
            if job["busy"] != true {
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
    }
    let job = result?;
    if job["cancelled"] == true && job["error"].is_null() {
        return Err(cancelled());
    }
    params(job)
}

// Keep only definitive outcomes. A failure with retries left is pending,
// including while earlier batches of the final round are completing.
fn probe_rounds(
    targets: &[Value],
    retries: usize,
    outcomes: &mut BTreeMap<String, Health>,
    mut probe: impl FnMut(&[&Value], usize, usize) -> Result<HealthBatch>,
) -> Result<()> {
    let mut pending: Vec<_> = targets.iter().collect();
    let mut issue = None;
    for attempt in 0..=retries {
        let mut retry = BTreeSet::new();
        for batch in pending.chunks(8) {
            let measured = probe(batch, attempt, outcomes.len())?;
            // Unmeasured targets stay due for the next scan. Other targets
            // in the same batch still get their full independent retry budget.
            if measured.results.is_empty() {
                return Err(measured
                    .error
                    .unwrap_or_else(|| invalid("Empty subscription health test.")));
            }
            issue = issue.or(measured.error);
            for result in measured.results {
                if result.health == Health::NoResponse && attempt < retries {
                    retry.insert(result.id);
                } else {
                    outcomes.insert(result.id, result.health);
                }
            }
        }
        if retry.is_empty() {
            break;
        }
        pending.retain(|target| target["id"].as_str().is_some_and(|id| retry.contains(id)));
    }
    if let Some(error) = issue {
        return Err(error);
    }
    if outcomes.len() != targets.len() {
        return Err(invalid("Incomplete subscription health test."));
    }
    Ok(())
}

fn health_observations(
    plan: &Value,
    outcomes: &BTreeMap<String, Health>,
    complete: bool,
) -> Result<Vec<Value>> {
    let rows = plan["plan"]["rows"]
        .as_array()
        .ok_or_else(|| invalid("Missing subscription test rows."))?;
    let checked_at = now();
    // A missing response is evidence against an individual route only when
    // peers confirm the same endpoint works. Keep the set on a shared outage.
    let reachable = outcomes
        .values()
        .filter(|&&v| v == Health::Reachable)
        .count();
    let corroborated = reachable > 0 && reachable * 2 >= outcomes.len();
    Ok(rows
        .iter()
        .filter_map(|row| {
            if row["hidden"] == true {
                return None;
            }
            let key = row["key"].as_str()?.strip_prefix("stash:")?;
            let link: Value = serde_json::from_str(key).ok()?;
            let id = link["entryId"].as_str()?;
            let targets = row["targets"].as_array()?;
            let mut results = targets
                .iter()
                .map(|t| t.as_str().and_then(|id| outcomes.get(id)).copied());
            let status = if row["error"].is_string() || targets.is_empty() {
                "unavailable"
            } else if results.clone().any(|v| v == Some(Health::Reachable)) {
                "alive"
            } else if !complete || results.clone().any(|v| v.is_none()) {
                return None;
            } else if corroborated && results.all(|v| v == Some(Health::NoResponse)) {
                "dead"
            } else {
                "unavailable"
            };
            Some(json!({
                "entryId": id,
                "health": {
                    "profileId": plan["identities"][id],
                    "checkedAt": checked_at,
                    "status": status,
                    "latencyMs": null
                }
            }))
        })
        .collect())
}
fn test(
    kernel: &Arc<Mutex<Kernel>>,
    manager: &Manager,
    group: &Group,
    ids: Option<&[String]>,
    trigger: Trigger,
    reservation: &Background,
    shutdown: &AtomicBool,
) -> Result<()> {
    reservation.bookkeeping();
    let stop = &reservation.stop;
    let automatic = trigger == Trigger::Scheduled;
    if automatic && group.test_cycle_at.is_none() {
        let current = library(manager);
        let stamped = engine(
            &current,
            "cycle",
            json!({"groupId":group.id}),
            stop,
            shutdown,
        )?;
        accept(manager, (*current).clone(), stamped, [])?;
    }
    let requested = ids.map(|ids| ids.iter().collect::<BTreeSet<_>>());
    let mut manual_done = BTreeSet::new();
    loop {
        let current = library(manager);
        let group = current
            .catalog
            .iter()
            .find(|g| g.id == group.id)
            .ok_or_else(|| invalid("Subscription no longer exists."))?;
        let mut progress = scan::Progress::open(&manager.path, &current, group);
        let measured: BTreeSet<_> = progress
            .rows
            .iter()
            .filter_map(|row| row["entryId"].as_str())
            .collect();
        let mut total = 0;
        let mut pending = Vec::new();
        for (position, entry) in group.entries.iter().enumerate() {
            if entry.kind.is_none()
                || entry.kind.as_deref() == Some("block-outbound")
                || !requested
                    .as_ref()
                    .map_or(!entry.retained, |ids| ids.contains(&entry.id))
            {
                continue;
            }
            total += 1;
            let tested = if automatic {
                entry.tested || measured.contains(entry.id.as_str())
            } else {
                manual_done.contains(&entry.id)
            };
            if !tested {
                pending.push(position);
            }
        }
        let mut completed = total - pending.len();
        let mut more = false;
        let mut rebuild_catalog = false;
        let scan = (|| {
            for batch in pending.chunks(scan::BATCH) {
                let plan = helper(
                    &scan::plan(&current, group, batch, automatic),
                    stop,
                    shutdown,
                )?;
                let targets = plan["targets"]
                    .as_array()
                    .ok_or_else(|| invalid("Invalid subscription test plan."))?;
                let mut outcomes = BTreeMap::new();
                let result = probe_rounds(
                    targets,
                    group.maintenance.max_retries,
                    &mut outcomes,
                    |batch, attempt, done| {
                        manager.status(
                            &group.id,
                            "testing",
                            format!(
                                "{completed}/{total} checked · {done}/{} targets · attempt {}",
                                targets.len(),
                                attempt + 1
                            ),
                        );
                        reservation
                            .network(|| probe(kernel, batch, &current.test_url, stop, shutdown))
                            .ok_or_else(cancelled)?
                    },
                );
                let complete = result.is_ok() && !stop.load(Ordering::Acquire);
                let observations = health_observations(&plan, &outcomes, complete)?;
                if complete
                    && observations.len()
                        != plan["identities"].as_object().map_or(0, |ids| ids.len())
                {
                    return Err(invalid("Incomplete subscription observations."));
                }
                let fresh = !observations.is_empty();
                // After restart the catalogue has no transient "tested" hints.
                // If the engine recognized saved results, fold this batch in
                // once instead of re-planning the same prefix on every turn.
                rebuild_catalog |= observations.len() < batch.len();
                progress.rows.extend(observations);
                result?;
                check(stop, shutdown)?;
                completed += batch.len();
                if !automatic {
                    manual_done.extend(batch.iter().map(|&i| group.entries[i].id.clone()));
                }
                more = completed < total;
                if more && fresh && (automatic || progress.rows.len() >= scan::WINDOW) {
                    break;
                }
            }
            check(stop, shutdown)
        })();
        // A manual scan may have repeated a checkpointed row. The engine
        // accepts only the newest observation for the exact connection.
        let finish = scan.is_ok() && !more && ids.is_none();
        if !Arc::ptr_eq(&current, &library(manager)) {
            return Err(cancelled());
        }
        if scan.is_err() {
            progress.retain_non_destructive();
        } else if automatic
            && more
            && !rebuild_catalog
            && progress.checkpoint(&manager.path, group)?
        {
            // Yield to other providers without rewriting the stable library.
            manager.status(&group.id, "idle", format!("{completed}/{total} checked"));
            return Ok(());
        }
        if !progress.rows.is_empty() || finish {
            let mut update =
                json!({"groupId":group.id, "removeDead":group.maintenance.remove_unreachable});
            update["observations"] = Value::Array(progress.rows);
            if finish {
                update["lastTestAt"] = json!(now());
            }
            // On interruption save only completed evidence. A failed scan
            // never advances lastTestAt or approves a partial deletion.
            let cancel = if scan.is_ok() { stop } else { shutdown };
            let value = engine(&current, "health", update, cancel, shutdown)?;
            let next = prepare_library((*current).clone(), value, [group.id.clone()])?;
            check(cancel, shutdown)?;
            trigger.commit(manager, group, next)?;
            scan::clear(&manager.path, &group.id);
        }
        scan?;
        if automatic || !more {
            manager.status(&group.id, "idle", format!("{completed}/{total} checked"));
            return Ok(());
        }
    }
}

fn apply_pending(
    kernel: &Arc<Mutex<Kernel>>,
    manager: &Manager,
    group: &str,
    stop: &AtomicBool,
    shutdown: &AtomicBool,
) -> Result<()> {
    let current = library(manager);
    let observed = profile(kernel)?;
    if !observed.running || !observed.wants_running {
        return Ok(());
    }
    if !publication_ready(&current, group) {
        return Ok(());
    }
    let Some(applied) = &current.applied else {
        return Ok(());
    };
    if !applied.matches(&observed) {
        return Ok(());
    }
    let candidate = engine(
        &current,
        "runtime",
        json!({"groupId":group,"groupSnapshot":current.publications.get(group)}),
        stop,
        shutdown,
    )?;
    commit_runtime(
        kernel,
        manager,
        &current,
        candidate,
        Some(group),
        stop,
        shutdown,
    )
}

fn replace(
    kernel: &Arc<Mutex<Kernel>>,
    manager: &Manager,
    selection: &Replacement,
    stop: &AtomicBool,
    shutdown: &AtomicBool,
) -> Result<()> {
    let observed = profile(kernel)?;
    if !observed.wants_running {
        return Err(cancelled());
    }
    if !observed.running {
        return Err(ApiError::new(
            "REVISION_CONFLICT",
            "Waiting for routing recovery.",
        ));
    }
    if let Some(source) = pending_source(kernel, &library(manager))? {
        synchronize_applied(kernel, manager, source, stop, shutdown)?;
    }
    let current = library(manager);
    if current.applied.is_none() {
        return Err(invalid(
            "The running configuration has no source graph. Apply the graph first.",
        ));
    }
    let group = current
        .pending
        .contains(&selection.group_id)
        .then_some(selection.group_id.as_str())
        .filter(|group| publication_ready(&current, group));
    let candidate = engine(
        &current,
        "runtime",
        json!({"replacement":selection,"groupId":group,"groupSnapshot":group.and_then(|id| current.publications.get(id))}),
        stop,
        shutdown,
    )?;
    commit_runtime(kernel, manager, &current, candidate, group, stop, shutdown)
}

// Manual assignments and provider publications have one activation boundary.
// Preparation runs outside the kernel; this proof is rechecked under its lock.
fn commit_runtime(
    kernel: &Arc<Mutex<Kernel>>,
    manager: &Manager,
    current: &Library,
    candidate: Value,
    group: Option<&str>,
    stop: &AtomicBool,
    shutdown: &AtomicBool,
) -> Result<()> {
    check(stop, shutdown)?;
    let observed = {
        let mut routing = Kernel::for_subscription(kernel, || check(stop, shutdown))?;
        let source = routing.subscription_profile();
        if !source.wants_running {
            return Err(cancelled());
        }
        if !source.running || !current.applied.as_ref().is_some_and(|a| a.matches(&source)) {
            return Err(ApiError::new(
                "REVISION_CONFLICT",
                "The applied graph changed during preparation.",
            ));
        }
        routing.handle("config.refreshOutbounds", json!({
            "config":candidate["config"],"capture":candidate["capture"],"displayNames":candidate["displayNames"],
            "sourceGraph":candidate["graph"],"expectedRevision":source.revision}))?;
        routing.subscription_profile()
    };
    let mut next = current.clone();
    if let Some(group) = group {
        next.pending.remove(group);
        next.publications.remove(group);
    }
    next.applied = Some(Applied {
        graph: candidate["graph"]
            .as_str()
            .ok_or_else(|| invalid("Missing refreshed graph."))?
            .into(),
        revision: observed.revision,
        hash: observed
            .hash
            .ok_or_else(|| invalid("Missing committed runtime profile."))?,
        source_hash: observed
            .source_hash
            .ok_or_else(|| invalid("Missing committed source graph."))?,
    });
    let complete = next.pending.is_empty();
    manager.commit(next)?;
    if complete {
        manager.clear_status("runtime");
    }
    Ok(())
}

fn next_pending<'a>(
    library: &'a Library,
    source: &RuntimeSource,
    retry_after: &mut BTreeMap<String, Instant>,
    last_group: &str,
    time: Instant,
) -> Option<&'a str> {
    retry_after.retain(|group, _| library.pending.contains(group));
    if !source.running
        || !source.wants_running
        || library.applied.as_ref().is_none_or(|a| !a.matches(source))
    {
        return None;
    }
    library
        .pending
        .iter()
        .filter(|group| group.as_str() > last_group)
        .chain(
            library
                .pending
                .iter()
                .take_while(|group| group.as_str() <= last_group),
        )
        .find(|group| {
            publication_ready(library, group)
                && retry_after.get(*group).is_none_or(|until| *until <= time)
        })
        .map(String::as_str)
}

pub(super) fn run(kernel: Arc<Mutex<Kernel>>, manager: Manager, shutdown: Arc<AtomicBool>) {
    let mut runtime_retry_after = BTreeMap::new();
    let mut last_runtime_group = String::new();
    let mut last_provider = library(&manager).last_group.clone();
    let mut next_source = Instant::now();
    let mut next_pool = Instant::now();
    let mut next_pool_recovery = Instant::now();
    let mut next_open = Instant::now() + Duration::from_secs(30);
    while !shutdown.load(Ordering::Acquire) {
        if Instant::now() >= next_open {
            manager.retry_open();
            next_open = Instant::now() + Duration::from_secs(30);
        }
        {
            let mut state = manager.state.lock().unwrap();
            if state
                .upload
                .as_ref()
                .is_some_and(|u| u.at.elapsed() >= Duration::from_secs(120))
            {
                state.upload = None;
            }
            if state
                .source
                .as_ref()
                .is_some_and(|(_, _, at)| at.elapsed() >= Duration::from_secs(120))
            {
                state.source = None;
            }
            if state
                .outbound_test_source
                .as_ref()
                .is_some_and(|(_, _, at)| at.elapsed() >= Duration::from_secs(120))
            {
                state.outbound_test_source = None;
            }
        }
        if Instant::now() >= next_pool_recovery && library(&manager).pool_pending.is_some() {
            if let Some(reservation) = manager.gate.background() {
                let result = pool::finish_pending(&kernel, &manager, &reservation.stop, &shutdown);
                next_pool_recovery = Instant::now() + Duration::from_secs(30);
                if !result.as_ref().is_err_and(|e| e.code == "CANCELLED") {
                    manager.state.lock().unwrap().pool_error = result.err();
                }
            }
        }
        if let Some(Dispatch {
            work,
            reservation,
            stop,
        }) = manager.next_work()
        {
            let (id, group) = (work.id(), work.group());
            let retry = matches!(work, Work::Replace { .. }).then(|| work.clone());
            let result = match work {
                Work::Replace { selection, .. } => {
                    if library(&manager).pool_pending.is_some() {
                        Err(pool_recovering())
                    } else {
                        replace(&kernel, &manager, &selection, &stop, &shutdown)
                    }
                }
                Work::Pool { task, .. } => {
                    let preview = matches!(task, pool::Task::Preview(_));
                    let changes_interval = matches!(task, pool::Task::SetInterval(_));
                    let refresh = matches!(task, pool::Task::Refresh);
                    let result = pool::perform(&kernel, &manager, task, Some(id), &stop, &shutdown);
                    let mut state = manager.state.lock().unwrap();
                    state.pool_busy = false;
                    if refresh {
                        next_pool = pool::record_refresh(&mut state, &result);
                    } else if !preview {
                        if state.library.pool.is_none() {
                            state.pool_last_check = None;
                        }
                        if !changes_interval {
                            state.pool_error = result.as_ref().err().cloned();
                        }
                        next_pool = pool::next_check(&state);
                    }
                    if state.library.pool_pending.is_some() {
                        next_pool_recovery = Instant::now();
                    }
                    result
                }
                Work::Upload { kind, text, .. } => upload(&manager, &kind, &text, &stop, &shutdown),
                Work::Run {
                    group,
                    operation,
                    entries,
                    ..
                } => {
                    let reservation = reservation.as_ref().expect("reserved subscription run");
                    let library = library(&manager);
                    match library.catalog.iter().find(|g| g.id == group) {
                        Some(group) => {
                            if operation == "refresh" {
                                refresh(
                                    &kernel,
                                    &manager,
                                    group,
                                    Trigger::Manual,
                                    reservation,
                                    &shutdown,
                                )
                            } else {
                                test(
                                    &kernel,
                                    &manager,
                                    group,
                                    entries.as_deref(),
                                    Trigger::Manual,
                                    reservation,
                                    &shutdown,
                                )
                            }
                        }
                        None => Err(invalid("This subscription was removed.")),
                    }
                }
            };
            if let Some(work) = retry {
                if result
                    .as_ref()
                    .is_err_and(|e| matches!(e.code.as_str(), "CANCELLED" | "REVISION_CONFLICT"))
                    && !shutdown.load(Ordering::Acquire)
                    && profile(&kernel).is_ok_and(|p| p.wants_running)
                {
                    manager.retry_replacement(work);
                    thread::sleep(Duration::from_millis(100));
                    continue;
                }
            }
            if let (Some(group), Err(error)) = (group, &result) {
                drop(reservation);
                if manager.user_cancelled() {
                    let mut next = (*library(&manager)).clone();
                    let minutes = next
                        .catalog
                        .iter()
                        .find(|g| g.id == group)
                        .map_or(30, |g| g.maintenance.refresh_minutes.min(30));
                    next.retry_after
                        .insert(group.clone(), now() + minutes * 60000);
                    if let Err(error) = manager.commit(next) {
                        manager.status(&group, "error", error.message);
                    }
                }
                manager.status(
                    &group,
                    if error.code == "CANCELLED" {
                        "idle"
                    } else {
                        "error"
                    },
                    error.message.clone(),
                );
            }
            manager.finish(id, result.err());
            continue;
        }
        let pool_pending = library(&manager).pool_pending.is_some();
        if let Some(reservation) = (!pool_pending && Instant::now() >= next_source)
            .then(|| manager.gate.background())
            .flatten()
        {
            let stop = reservation.stop.clone();
            // Comparing the committed source is polling, not a subscription job.
            let result = pending_source(&kernel, &library(&manager)).and_then(|source| {
                let Some(source) = source else {
                    return Ok(());
                };
                manager.begin(0, None, true, stop.clone());
                let result = synchronize_applied(&kernel, &manager, source, &stop, &shutdown);
                manager.finish(0, None);
                result
            });
            match result {
                Ok(()) => next_source = Instant::now() + Duration::from_secs(1),
                Err(error) if error.code == "CANCELLED" => {
                    next_source = Instant::now() + Duration::from_secs(1)
                }
                Err(error) => {
                    manager.status("runtime", "error", error.message);
                    next_source = Instant::now() + Duration::from_secs(30);
                }
            }
        }
        if Instant::now() >= next_pool {
            if let Some(reservation) = manager.reserve_pool_refresh() {
                let result = pool::perform(
                    &kernel,
                    &manager,
                    pool::Task::Refresh,
                    None,
                    &reservation.stop,
                    &shutdown,
                );
                let mut state = manager.state.lock().unwrap();
                state.pool_busy = false;
                next_pool = pool::record_refresh(&mut state, &result);
                if state.library.pool_pending.is_some() {
                    next_pool_recovery = Instant::now();
                    continue;
                }
            }
        }
        let mut ready = {
            let state = manager.state.lock().unwrap();
            state.error.is_none() && state.library.stash.is_some() && state.library.draft.is_some()
        };
        if ready && !pool_pending {
            let current = library(&manager);
            match profile(&kernel) {
                Ok(observed) => {
                    if observed.hash.is_some()
                        && current
                            .applied
                            .as_ref()
                            .is_none_or(|a| !a.matches(&observed))
                    {
                        ready = false;
                    }
                }
                Err(_) => ready = false,
            }
        }
        if let Some(reservation) = ready.then(|| manager.gate.background()).flatten() {
            let stop = reservation.stop.clone();
            let current = library(&manager);
            if let Some(group) = (!pool_pending && !current.pending.is_empty())
                .then(|| profile(&kernel).ok())
                .flatten()
                .and_then(|source| {
                    next_pending(
                        &current,
                        &source,
                        &mut runtime_retry_after,
                        &last_runtime_group,
                        Instant::now(),
                    )
                })
            {
                manager.begin(0, None, true, stop.clone());
                last_runtime_group = group.to_owned();
                if let Err(error) = apply_pending(&kernel, &manager, group, &stop, &shutdown) {
                    if error.code != "CANCELLED" {
                        manager.status("runtime", "error", error.message);
                    }
                    runtime_retry_after.insert(
                        group.to_owned(),
                        Instant::now()
                            + Duration::from_secs(if error.code == "CANCELLED" { 1 } else { 30 }),
                    );
                } else {
                    runtime_retry_after.remove(group);
                }
                manager.finish(0, None);
            }
            let current = library(&manager);
            if let Some((group, operation)) = next_after(&current, now(), &last_provider)
                .filter(|_| check(&stop, &shutdown).is_ok())
            {
                last_provider.clone_from(&group.id);
                let job = run_id().unwrap_or_default();
                manager.begin(job, Some(group.id.clone()), true, stop.clone());
                let result = if operation == "refresh" {
                    refresh(
                        &kernel,
                        &manager,
                        group,
                        Trigger::Scheduled,
                        &reservation,
                        &shutdown,
                    )
                } else {
                    test(
                        &kernel,
                        &manager,
                        group,
                        None,
                        Trigger::Scheduled,
                        &reservation,
                        &shutdown,
                    )
                };
                drop(reservation);
                if let Err(error) = result {
                    schedule_retry(&manager, group, error);
                }
                manager.finish(0, None);
            }
        }
        for _ in 0..10 {
            if shutdown.load(Ordering::Acquire) {
                break;
            }
            thread::sleep(Duration::from_millis(100));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn source() -> RuntimeSource {
        RuntimeSource {
            revision: 7,
            hash: Some("config".into()),
            source_hash: Some("source".into()),
            running: true,
            wants_running: true,
            recovery_pending: false,
        }
    }
    fn pending_library(ids: &[&str]) -> Library {
        let mut library = Library::empty("test".into());
        library.applied = Some(Applied {
            graph: String::new(),
            revision: 7,
            hash: "config".into(),
            source_hash: "source".into(),
        });
        for id in ids {
            library.pending.insert((*id).into());
            library.catalog.push(serde_json::from_value(json!({
                "id":id,"name":id,"url":"https://example.test/sub","userAgent":"","headers":{},
                "allowHttp":false,"maintenance":{"autoRefresh":true,"refreshMinutes":60},
                "maintenancePaused":false,"updatedAt":1000,"lastTestAt":null,"testCycleAt":null,"entries":[]
            })).unwrap());
        }
        library
    }
    #[test]
    fn a_pending_publication_is_frozen_across_saves_and_service_reopen() {
        let path = std::env::temp_dir().join(format!(
            "wayrill-publication-{}.dpapi",
            crate::tun::random_id().unwrap()
        ));
        let manager = Manager::open("test", path.clone(), Events::new());
        let group = json!({"id":"provider","name":"Provider","url":"","userAgent":"","headers":{},
            "allowHttp":false,"maintenance":{"autoRefresh":false,"refreshMinutes":360,"removeUnreachable":false,"maxRetries":2,"viaProxy":false},
            "maintenancePaused":false,"updatedAt":1,"lastTestAt":null,"testCycleAt":null,"entries":[]});
        let prepared = |port| {
            json!({"stash":json!({"groups":[{"id":"provider","settingsDefaults":{},"entries":[{"port":port}]}]}).to_string(),
            "catalog":[group.clone()],"runtimeGroups":["provider"],"publications":{"provider":json!({"entries":[{"port":port}]}).to_string()}})
        };
        let mut initial = (*library(&manager)).clone();
        initial.retry_after.insert("provider".into(), 1);
        manager.commit(initial).unwrap();
        let before = manager.events.sequence();
        let next = prepare_library(
            (*library(&manager)).clone(),
            prepared(2080),
            ["provider".into()],
        )
        .unwrap();
        let provider = next.catalog[0].clone();
        Trigger::Scheduled
            .commit(&manager, &provider, next)
            .unwrap();
        assert_eq!(manager.events.sequence(), before + 1);
        let saved = vault::read(&path).unwrap().unwrap();
        assert_eq!(saved.last_group, "provider");
        assert!(!saved.retry_after.contains_key("provider"));
        assert!(saved.stash.unwrap().contains("2080"));
        assert!(saved.pending.contains("provider"));
        assert!(saved.publications["provider"].contains("2080"));

        // An ordinary Stash edit must not change the pending runtime snapshot.
        accept(&manager, (*library(&manager)).clone(), prepared(3080), []).unwrap();
        let reopened = Manager::open("test", path.clone(), Events::new());
        let current = library(&reopened);
        let snapshot: Value = serde_json::from_str(&current.publications["provider"]).unwrap();
        assert_eq!(snapshot["entries"][0]["port"], 2080);
        assert!(current.stash.as_ref().unwrap().contains("3080"));
        assert!(current.pending.contains("provider"));
        // A newer completed provider load coalesces the old publication.
        accept(
            &reopened,
            (*current).clone(),
            prepared(4080),
            ["provider".into()],
        )
        .unwrap();
        let snapshot: Value =
            serde_json::from_str(&library(&reopened).publications["provider"]).unwrap();
        assert_eq!(snapshot["entries"][0]["port"], 4080);
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn failed_scheduled_write_retries_from_the_durable_library_and_yields() {
        let path = std::env::temp_dir().join(format!(
            "wayrill-refresh-{}.dpapi",
            crate::tun::random_id().unwrap()
        ));
        let manager = Manager::open("test", path.clone(), Events::new());
        let mut initial = pending_library(&["a", "b"]);
        initial.stash = Some("previous".into());
        manager.commit(initial).unwrap();
        let before = library(&manager);
        let group = &before.catalog[0];
        let mut candidate = (*before).clone();
        candidate.stash = Some("uncommitted".into());
        let sequence = manager.events.sequence();
        // Simulate an unavailable staging file without damaging the live vault.
        let staging = path.with_extension("tmp");
        std::fs::create_dir(&staging).unwrap();
        let error = Trigger::Scheduled
            .commit(&manager, group, candidate)
            .unwrap_err();
        std::fs::remove_dir(staging).unwrap();
        assert_eq!(manager.events.sequence(), sequence);
        assert!(Arc::ptr_eq(&before, &library(&manager)));

        let start = now();
        schedule_retry(&manager, group, error);
        let saved = vault::read(&path).unwrap().unwrap();
        assert_eq!(saved.stash.as_deref(), Some("previous"));
        assert_eq!(saved.last_group, "a");
        assert!(saved.retry_after["a"] > start);
        assert_eq!(next_task(&saved, start).unwrap().0.id, "b");
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn a_failed_provider_does_not_starve_other_pending_runtime_updates() {
        let time = Instant::now();
        let mut library = pending_library(&["a-broken", "b-rotated"]);
        let source = source();
        let mut retries = BTreeMap::new();
        assert_eq!(
            next_pending(&library, &source, &mut retries, "", time),
            Some("a-broken")
        );
        retries.insert("a-broken".into(), time + Duration::from_secs(30));
        assert_eq!(
            next_pending(&library, &source, &mut retries, "a-broken", time),
            Some("b-rotated")
        );
        // A long maintenance scan can outlast the failed provider's backoff.
        // Rotation must still give the other provider its turn.
        assert_eq!(
            next_pending(
                &library,
                &source,
                &mut retries,
                "a-broken",
                time + Duration::from_secs(60)
            ),
            Some("b-rotated")
        );
        // A successful update acknowledges only its provider. The failed intent
        // remains durable and becomes eligible after its own bounded backoff.
        library.pending.remove("b-rotated");
        assert!(next_pending(&library, &source, &mut retries, "b-rotated", time).is_none());
        assert_eq!(
            next_pending(
                &library,
                &source,
                &mut retries,
                "b-rotated",
                time + Duration::from_secs(30)
            ),
            Some("a-broken")
        );
        library.pending.clear();
        assert!(next_pending(&library, &source, &mut retries, "a-broken", time).is_none());
        assert!(retries.is_empty());
    }
    #[test]
    fn deferred_publications_are_not_jobs_until_the_runtime_and_scan_are_ready() {
        let time = Instant::now();
        let mut library = pending_library(&["a-scanning", "b-ready"]);
        let mut source = source();
        let mut retries = BTreeMap::new();
        library.catalog[0].maintenance.remove_unreachable = true;
        assert_eq!(
            next_pending(&library, &source, &mut retries, "", time),
            Some("b-ready")
        );
        library.pending.remove("b-ready");
        assert!(next_pending(&library, &source, &mut retries, "", time).is_none());
        library.catalog[0].last_test_at = Some(1000);
        assert_eq!(
            next_pending(&library, &source, &mut retries, "", time),
            Some("a-scanning")
        );
        source.running = false;
        assert!(next_pending(&library, &source, &mut retries, "", time).is_none());
        source.running = true;
        source.wants_running = false;
        assert!(next_pending(&library, &source, &mut retries, "", time).is_none());
        source.wants_running = true;
        source.source_hash = Some("new source".into());
        assert!(next_pending(&library, &source, &mut retries, "", time).is_none());
        source.source_hash = Some("source".into());
        library.applied = None;
        assert!(next_pending(&library, &source, &mut retries, "", time).is_none());
    }
    #[test]
    fn idle_maintenance_waits_for_its_interval_pause_and_retry_deadline() {
        let mut library = pending_library(&["provider"]);
        library.pending.clear();
        assert!(next_task(&library, 1000 + 60 * 60000 - 1).is_none());
        let due = 1000 + 60 * 60000;
        assert_eq!(next_task(&library, due).unwrap().1, "refresh");
        library.catalog[0].maintenance_paused = true;
        assert!(next_task(&library, due).is_none());
        library.catalog[0].maintenance_paused = false;
        library.retry_after.insert("provider".into(), due + 60000);
        assert!(next_task(&library, due).is_none());
        assert_eq!(next_task(&library, due + 60000).unwrap().1, "refresh");
        library.catalog[0].maintenance.auto_refresh = false;
        assert!(next_task(&library, due + 60000).is_none());
    }
    #[test]
    fn schedules_refresh_and_rotates_health_work() {
        let mut library = Library::empty("test".into());
        let group = |id: &str| Group {
            id: id.into(),
            name: id.into(),
            url: "https://example.test/sub".into(),
            user_agent: String::new(),
            headers: BTreeMap::new(),
            allow_http: false,
            maintenance: Settings {
                auto_refresh: true,
                refresh_minutes: 1,
                remove_unreachable: true,
                max_retries: 0,
                via_proxy: false,
            },
            maintenance_paused: false,
            updated_at: None,
            last_test_at: None,
            test_cycle_at: None,
            entries: vec![],
        };
        library.catalog = vec![group("a"), group("b")];
        assert_eq!(next_task(&library, 60000).unwrap().0.id, "a");
        library.last_group = "a".into();
        assert_eq!(next_task(&library, 60000).unwrap().0.id, "b");
        library.retry_after.insert("b".into(), 120000);
        assert_eq!(next_task(&library, 60000).unwrap().0.id, "a");
    }
    #[test]
    fn cleanup_runs_once_per_load_and_holds_publication_until_complete() {
        let mut library = Library::empty("test".into());
        let mut group = Group {
            id: "g".into(),
            name: "Provider".into(),
            url: String::new(),
            user_agent: String::new(),
            headers: BTreeMap::new(),
            allow_http: false,
            maintenance: Settings {
                remove_unreachable: true,
                ..Settings::default()
            },
            maintenance_paused: false,
            updated_at: Some(100),
            last_test_at: None,
            test_cycle_at: None,
            entries: vec![],
        };
        library.pending.insert(group.id.clone());
        library.catalog.push(group.clone());
        assert_eq!(next_task(&library, 100).unwrap().1, "test");
        assert!(!publication_ready(&library, "g"));
        group.last_test_at = Some(50); // clock corrected backwards during the scan
        library.catalog[0] = group.clone();
        assert!(next_task(&library, 99_999_999).is_none());
        assert!(publication_ready(&library, "g"));
        group.test_cycle_at = Some(50); // even two loads in the same millisecond
        library.catalog[0] = group;
        assert_eq!(next_task(&library, 200).unwrap().1, "test");
        assert!(!publication_ready(&library, "g"));
    }
    #[test]
    fn cleanup_requires_working_peers_and_a_definitive_failure_for_every_path() {
        use Health::{Inconclusive, NoResponse, Reachable};
        let row = |id: &str, targets: &[&str]| json!({"key": format!("stash:{}", json!({"entryId":id})), "targets":targets});
        let plan = json!({"plan":{"rows":[
            row("one", &["a"]), row("two", &["b"]), row("mixed", &["a","b"])
        ]}});
        let statuses = |measurements: &[Health]| {
            let outcomes = ["a", "b", "c", "d"]
                .into_iter()
                .zip(measurements)
                .map(|(id, &status)| (id.to_owned(), status))
                .collect();
            health_observations(&plan, &outcomes, true)
                .unwrap()
                .into_iter()
                .map(|row| row["health"]["status"].as_str().unwrap().to_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            statuses(&[NoResponse, NoResponse, Reachable]),
            ["unavailable"; 3]
        );
        assert_eq!(
            statuses(&[NoResponse, Inconclusive, Reachable, Reachable]),
            ["dead", "unavailable", "unavailable"]
        );
        assert_eq!(
            statuses(&[NoResponse, Reachable]),
            ["dead", "alive", "alive"]
        );
    }
    #[test]
    fn final_retry_and_interruption_only_decide_completed_targets() {
        for count in [8, 9, 12] {
            let targets: Vec<_> = (0..count).map(|i| json!({"id":i.to_string()})).collect();
            let row = |id: &str, targets: Value| {
                json!({
                    "key": format!("stash:{}", json!({"groupId":"g","entryId":id})), "targets":targets
                })
            };
            let mut rows: Vec<_> = targets
                .iter()
                .map(|t| row(t["id"].as_str().unwrap(), json!([t["id"]])))
                .collect();
            rows.push(row("multi", json!(["0", (count - 1).to_string()])));
            let plan = json!({"plan":{"rows":rows}});
            for interrupt in [true, false] {
                let mut outcomes = BTreeMap::new();
                let scan = probe_rounds(&targets, 2, &mut outcomes, |batch, attempt, done| {
                    if interrupt && attempt == 2 && done == 8 {
                        return Err(cancelled());
                    }
                    Ok(HealthBatch {
                        results: batch
                            .iter()
                            .map(|t| Measurement {
                                id: t["id"].as_str().unwrap().into(),
                                health: if attempt < 2 || t["id"] == "0" {
                                    Health::NoResponse
                                } else {
                                    Health::Reachable
                                },
                            })
                            .collect(),
                        error: None,
                    })
                });
                let rows = health_observations(&plan, &outcomes, scan.is_ok()).unwrap();
                let interrupted = interrupt && count > 8;
                assert_eq!(scan.is_err(), interrupted);
                assert_eq!(rows.len(), if interrupted { 7 } else { count + 1 });
                if !interrupted {
                    assert_eq!(rows[0]["health"]["status"], "dead");
                }
                assert!(rows[usize::from(!interrupted)..]
                    .iter()
                    .all(|row| row["health"]["status"] == "alive"));
            }
        }
    }
    #[test]
    fn local_failure_leaves_only_unmeasured_targets_due() {
        let targets = [
            json!({"id":"local"}),
            json!({"id":"up"}),
            json!({"id":"down"}),
        ];
        let mut outcomes = BTreeMap::new();
        let scan = probe_rounds(&targets, 1, &mut outcomes, |batch, attempt, _| {
            if attempt == 0 {
                Ok(HealthBatch {
                    error: Some(ApiError::new("HEALTH_PROBE", "No local listener.")),
                    results: vec![
                        Measurement {
                            id: "up".into(),
                            health: Health::Reachable,
                        },
                        Measurement {
                            id: "down".into(),
                            health: Health::NoResponse,
                        },
                    ],
                })
            } else {
                assert_eq!(batch, [&targets[2]]);
                Ok(HealthBatch {
                    error: None,
                    results: vec![Measurement {
                        id: "down".into(),
                        health: Health::NoResponse,
                    }],
                })
            }
        });
        assert_eq!(scan.unwrap_err().code, "HEALTH_PROBE");
        assert_eq!(
            outcomes,
            BTreeMap::from([
                ("up".into(), Health::Reachable),
                ("down".into(), Health::NoResponse)
            ])
        );
    }
}
