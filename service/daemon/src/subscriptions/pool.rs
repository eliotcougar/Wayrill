//! Managed Pool enrollment shares the subscription actor's admission and durable
//! library. Downloads and compilation run outside the routing lock.
use super::*;
use crate::pool_access::Source;
use base64::{engine::general_purpose::STANDARD, Engine};
use sha2::{Digest, Sha256};

// Increase when existing publications need to be read again after an upgrade.
const DELIVERY_READER: u16 = 5;
const WAITING_FOR_ROUTING: &str = "POOL_WAITING_FOR_ROUTING";

fn default_minutes() -> u64 {
    5
}

pub(super) fn validate_minutes(minutes: u64) -> Result<()> {
    if !(1..=1440).contains(&minutes) {
        return Err(error(
            "Enter a Pool update interval from 1 to 1440 minutes.",
        ));
    }
    Ok(())
}

fn error(message: &str) -> ApiError {
    ApiError::new("POOL", message)
}
fn digest(text: &str) -> String {
    STANDARD.encode(Sha256::digest(text.as_bytes()))
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Connection {
    source: Source,
    name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pool_name: Option<String>,
    digest: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    etag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    verified_source: Option<String>,
    checked_at: u64,
    #[serde(default = "default_minutes")]
    pub(super) refresh_minutes: u64,
    #[serde(default)]
    published_version: u64,
    #[serde(default)]
    delivery_reader: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    bindings: Option<BTreeMap<String, String>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    selection: Option<Selection>,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    choice_names: Value,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    routing_digest: Option<String>,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    preference_base: Value,
    #[serde(
        default,
        skip_serializing_if = "crate::pool_device::Settings::is_empty"
    )]
    pub(super) device_settings: crate::pool_device::Settings,
    #[serde(default, skip_serializing_if = "PortableApplications::is_empty")]
    portable_applications: PortableApplications,
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(rename_all = "camelCase")]
struct PortableApplications {
    descriptors: BTreeMap<String, Value>,
    paths: BTreeMap<String, String>,
}
impl PortableApplications {
    fn is_empty(&self) -> bool {
        self.descriptors.is_empty()
    }
}
fn detect_apps(
    root: &std::path::Path,
    owner: &str,
    descriptors: &BTreeMap<String, Value>,
    stop: &AtomicBool,
    shutdown: &AtomicBool,
) -> Result<Value> {
    if descriptors.is_empty() {
        return Ok(json!({}));
    }
    worker::check(stop, shutdown)?;
    let mut helper = crate::capture::Worker::spawn_attribution(root)?;
    let detection = helper.call(
        "applications.detect",
        json!({"ownerSid":owner, "descriptors":descriptors}),
    )?;
    worker::check(stop, shutdown)?;
    Ok(detection)
}
fn detected_paths(detection: &Value) -> BTreeMap<String, String> {
    detection
        .as_object()
        .into_iter()
        .flat_map(|map| map.iter())
        .filter_map(|(id, result)| {
            result["path"]
                .as_str()
                .map(|path| (id.clone(), path.to_owned()))
        })
        .collect()
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct OutboundChoice {
    #[serde(rename = "groupId")]
    group_id: String,
    #[serde(rename = "entryId")]
    entry_id: String,
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    graph: String,
    #[serde(default, rename = "followDefault")]
    follow_default: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    stashes: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    filters: Option<BTreeMap<String, String>>,
    #[serde(rename = "stashOverrides", skip_serializing_if = "Option::is_none")]
    stash_overrides: Option<BTreeMap<String, bool>>,
    #[serde(rename = "filterOverrides", skip_serializing_if = "Option::is_none")]
    filter_overrides: Option<BTreeMap<String, Option<String>>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    outbounds: Option<BTreeMap<String, OutboundChoice>>,
    #[serde(rename = "deviceLayers", skip_serializing_if = "Option::is_none")]
    device_layers: Option<Vec<String>>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Pending {
    connection: Connection,
    source_digest: String,
    config_hash: String,
    // Only pre-identity journals predicted a revision.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    activation_revision: Option<u64>,
    stash: String,
    catalog: Vec<Group>,
    #[serde(default)]
    base_version: Option<u64>,
}

impl Pending {
    fn matches(&self, applied: &Applied) -> bool {
        self.connection.verified_source.as_ref().map_or_else(
            || {
                self.activation_revision
                    .is_none_or(|revision| revision == applied.revision)
            },
            |source| *source == applied.source_hash,
        ) && self.config_hash == applied.hash
            && self.source_digest == digest(&applied.graph)
    }
}

impl Library {
    // The delivery journal is also the protection transition journal. Until
    // confirmation, retain old targets, cover additions and defer new exemptions.
    pub(super) fn device_settings(&self) -> crate::pool_device::Settings {
        let mut settings = self
            .pool
            .as_ref()
            .map(|connection| connection.device_settings.clone())
            .unwrap_or_default();
        if let Some(pending) = &self.pool_pending {
            let incoming = &pending.connection.device_settings.protection;
            if incoming.enabled {
                if settings.protection.enabled {
                    settings
                        .protection
                        .applications
                        .extend_from_slice(&incoming.applications);
                } else {
                    settings.protection = incoming.clone();
                }
            }
        }
        settings
    }
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Enrollment {
    source: Source,
    capture: String,
    start: bool,
    expected_revision: u64,
    expected_source_hash: Option<String>,
    bindings: Option<BTreeMap<String, String>>,
    application_changes: Option<ApplicationChanges>,
    expected_digest: Option<String>,
    selection: Option<Selection>,
    #[serde(default = "default_minutes")]
    refresh_minutes: u64,
}
impl Enrollment {
    pub(super) fn validate(&self) -> Result<()> {
        self.source.location()?;
        validate_minutes(self.refresh_minutes)?;
        validate_application_changes(self.application_changes.as_ref())?;
        validate_selection(
            &self.capture,
            self.bindings.as_ref(),
            self.selection.as_ref(),
        )
    }
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct PreviewRequest {
    source: Option<Source>,
    capture: String,
    expected_revision: u64,
    expected_source_hash: Option<String>,
    selection: Option<Selection>,
    bindings: Option<BTreeMap<String, String>>,
    expected_digest: Option<String>,
    #[serde(default)]
    reset_bindings: bool,
    #[serde(default)]
    use_defaults: bool,
}
impl PreviewRequest {
    pub(super) fn validate(&self) -> Result<()> {
        if let Some(source) = &self.source {
            source.location()?;
        }
        validate_selection(
            &self.capture,
            self.bindings.as_ref(),
            self.selection.as_ref(),
        )
    }
}

#[derive(Clone, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct BindingChange {
    capture: String,
    expected_revision: u64,
    expected_source_hash: Option<String>,
    expected_digest: String,
    bindings: BTreeMap<String, String>,
    application_changes: Option<ApplicationChanges>,
    selection: Option<Selection>,
    #[serde(default)]
    reset_preferences: BTreeMap<String, Vec<String>>,
}
impl BindingChange {
    pub(super) fn validate(&self) -> Result<()> {
        validate_application_changes(self.application_changes.as_ref())?;
        if self.reset_preferences.len() > 500
            || self.reset_preferences.iter().any(|(id, keys)| {
                id.len() > 128
                    || keys.len() > 50_000
                    || keys.iter().any(|key| key.len() > 131_072 + 5)
            })
        {
            return Err(error("Invalid selection of personal settings."));
        }
        validate_selection(&self.capture, Some(&self.bindings), self.selection.as_ref())
    }
}

type ApplicationChanges = BTreeMap<String, Option<ApplicationBinding>>;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct ApplicationBinding {
    kind: String,
    value: String,
}

fn validate_application_changes(changes: Option<&ApplicationChanges>) -> Result<()> {
    if changes.is_some_and(|map| {
        map.len() > 1024
            || map.iter().any(|(id, binding)| {
                id.len() != 36
                    || binding.as_ref().is_some_and(|binding| {
                        !matches!(binding.kind.as_str(), "process" | "package" | "service")
                            || binding.value.len() > 16 * 1024
                    })
            })
    }) {
        return Err(error("Invalid Pool application bindings."));
    }
    Ok(())
}

fn validate_selection(
    capture: &str,
    bindings: Option<&BTreeMap<String, String>>,
    selection: Option<&Selection>,
) -> Result<()> {
    if !matches!(capture, "current" | "proxy" | "tun" | "both") {
        return Err(error("Choose the capture setup for this computer."));
    }
    let valid_id = |id: &str| {
        !id.is_empty()
            && id.len() <= 128
            && id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
    };
    if bindings.is_some_and(|map| {
        map.len() > 1500
            || map
                .iter()
                .any(|(inbound, placeholder)| !valid_id(inbound) || !valid_id(placeholder))
    }) {
        return Err(error("Invalid Pool inbound assignments."));
    }
    let map_valid = |map: &BTreeMap<String, String>| {
        map.len() <= 500
            && map
                .iter()
                .all(|(key, value)| valid_id(key) && valid_id(value))
    };
    let valid_stash_id =
        |id: &str| !id.is_empty() && id.len() <= 128 && !id.chars().any(char::is_control);
    if selection.is_some_and(|choice| {
        !valid_id(&choice.graph)
            || choice
                .stashes
                .as_ref()
                .is_some_and(|ids| ids.len() > 500 || !ids.iter().all(|id| valid_id(id)))
            || choice.filters.as_ref().is_some_and(|map| !map_valid(map))
            || choice
                .device_layers
                .as_ref()
                .is_some_and(|ids| ids.len() > 500 || !ids.iter().all(|id| valid_id(id)))
            || (choice.filters.is_some() && choice.filter_overrides.is_some())
            || (choice.stashes.is_some() && choice.stash_overrides.is_some())
            || choice
                .stash_overrides
                .as_ref()
                .is_some_and(|map| map.len() > 500 || !map.keys().all(|key| valid_id(key)))
            || choice.filter_overrides.as_ref().is_some_and(|map| {
                map.len() > 500
                    || !map.iter().all(|(key, value)| {
                        valid_id(key) && value.as_ref().is_none_or(|id| valid_id(id))
                    })
            })
            || choice.outbounds.as_ref().is_some_and(|map| {
                map.len() > 500
                    || map.iter().any(|(node, entry)| {
                        !valid_id(node)
                            || !valid_stash_id(&entry.group_id)
                            || !valid_stash_id(&entry.entry_id)
                    })
            })
    }) {
        return Err(error("Invalid Pool layer selection."));
    }
    Ok(())
}

#[derive(Clone)]
pub(super) enum Task {
    Preview(Box<PreviewRequest>),
    Bind(Box<BindingChange>),
    Enroll(Box<Enrollment>),
    Refresh,
    Disconnect { keep_stash: bool },
    SetInterval(u64),
}

pub(super) fn view(state: &State) -> Value {
    let connection = state.library.pool.as_ref().map(|connection| {
        json!({
            "name": connection.name, "poolName": connection.pool_name, "kind": connection.source.kind,
            "address": connection.source.address, "appliedAt": connection.checked_at, "refreshMinutes": connection.refresh_minutes,
            "personalSettings": !connection.preference_base.is_null(),
        })
    });
    let pending = state.library.pool_pending.is_some();
    json!({"connection":connection,"error":state.pool_error,"lastCheckAt":state.pool_last_check,
        "applying":pending && state.pool_busy,"recovering":pending && !state.pool_busy,
        "busy":state.pool_busy || state.queue.iter().any(|work| matches!(work, Work::Pool { .. }))})
}

fn verify_routing(
    connection: &Connection,
    graph: Option<&str>,
    accepted_bundle: Option<&Value>,
    stop: &AtomicBool,
    shutdown: &AtomicBool,
) -> Result<Value> {
    if connection.routing_digest.is_none() && accepted_bundle.is_none() {
        return Err(ApiError::new("POOL_REVIEW_REQUIRED", "A new Pool delivery is available. Review and apply your choices once to resume automatic updates."));
    }
    let routing = worker::helper(
        &json!({"operation":"poolRoutingState","appliedGraph":graph,"layeredRouting":!connection.preference_base.is_null(),
          "bundle":accepted_bundle,"recipient":connection.source.parts()?.0,"poolSelection":connection.selection,"bindings":connection.bindings}),
        stop,
        shutdown,
    )?;
    if routing["matchesPublication"] != true
        && connection.routing_digest.as_ref()
            != Some(&digest(&routing["poolRoutingState"].to_string()))
    {
        return Err(ApiError::new("POOL_LOCAL_ROUTING", "Pool updates are paused because you applied personal routing changes. Open Edit configuration choices to resume managed routing."));
    }
    Ok(routing)
}

pub(super) fn require_refresh_ready(routing: &RuntimeSource) -> Result<()> {
    if routing.recovery_pending {
        return Err(ApiError {
            retryable: true,
            ..ApiError::new(
                WAITING_FOR_ROUTING,
                "Pool will check for updates when the current routing has recovered.",
            )
        });
    }
    Ok(())
}

mod prepare;
use prepare::{Delivery, Outcome};

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    Preview { use_defaults: bool },
    Enroll { start: bool },
    Rebind,
    Refresh,
}

struct Expected<'a> {
    revision: u64,
    source_hash: Option<&'a str>,
    digest: Option<&'a str>,
}

struct Request<'a> {
    mode: Mode,
    source: &'a Source,
    expected: Option<Expected<'a>>,
    capture: &'a str,
    selection: Option<&'a Selection>,
    bindings: Option<&'a BTreeMap<String, String>>,
    application_changes: Option<&'a ApplicationChanges>,
    reset_preferences: Option<&'a BTreeMap<String, Vec<String>>>,
    refresh_minutes: u64,
}

struct Snapshot {
    runtime: RuntimeSource,
    applied: Option<Applied>,
    attribution: PathBuf,
}

impl Snapshot {
    fn read(kernel: &Kernel, request: &Request<'_>) -> Result<Self> {
        let runtime = kernel.subscription_profile();
        if let Some(expected) = &request.expected {
            if expected.revision != runtime.revision
                || expected
                    .source_hash
                    .is_some_and(|h| h != runtime.source_hash.as_deref().unwrap_or_default())
            {
                return Err(error(
                    "The applied graph changed. Review the capture choice and try again.",
                ));
            }
        }
        if request.mode == Mode::Refresh {
            require_refresh_ready(&runtime)?;
        }
        Ok(Self {
            runtime,
            applied: kernel.pool_source()?,
            attribution: kernel.attribution_root(),
        })
    }

    fn recheck(&self, observed: &RuntimeSource, mode: Mode) -> Result<()> {
        if observed.revision != self.runtime.revision
            || observed.hash != self.runtime.hash
            || observed.source_hash != self.runtime.source_hash
            || observed.wants_running != self.runtime.wants_running
        {
            return Err(error(
                "Routing changed during the Pool check. The previous configuration was kept.",
            ));
        }
        if mode == Mode::Refresh {
            require_refresh_ready(observed)?;
        }
        Ok(())
    }
}

fn controller(kernel: &Mutex<Kernel>) -> Result<std::sync::MutexGuard<'_, Kernel>> {
    kernel
        .lock()
        .map_err(|_| error("Routing controller unavailable."))
}

struct Check<'a> {
    current: &'a Library,
    kernel: &'a Mutex<Kernel>,
    stop: &'a AtomicBool,
    shutdown: &'a AtomicBool,
}

impl Check<'_> {
    fn disconnect(&self, manager: &Manager, keep_stash: bool) -> Result<()> {
        let mut next = self.current.clone();
        // The controller retains the applied profile and its recovery checkpoint.
        next.pool_pending = None;
        if let Some(connection) = next.pool.take().filter(|_| !keep_stash) {
            let (recipient, _) = connection.source.parts()?;
            let prefix = format!("pool-{recipient}-");
            if next
                .catalog
                .iter()
                .any(|group| group.id.starts_with(&prefix))
            {
                let response = worker::helper(
                    &json!({"operation": "poolForgetStash", "recipient": recipient,
                            "stash": next.stash, "trusted": true}),
                    self.stop,
                    self.shutdown,
                )?;
                return worker::accept(manager, next, response, []);
            }
        }
        manager.commit(next)
    }

    fn set_interval(&self, manager: &Manager, minutes: u64) -> Result<()> {
        let mut next = self.current.clone();
        let connection = next
            .pool
            .as_mut()
            .ok_or_else(|| error("Connect to a Pool first."))?;
        connection.refresh_minutes = minutes;
        manager.commit(next)
    }

    fn deliver(&self, manager: &Manager, job: Option<u64>, request: Request<'_>) -> Result<()> {
        let snapshot = {
            let kernel = controller(self.kernel)?;
            Snapshot::read(&kernel, &request)?
        };
        let outcome = self.prepare(&request, &snapshot)?;
        worker::check(self.stop, self.shutdown)?;
        match outcome {
            Outcome::Preview(preview) => {
                let id = job.ok_or_else(|| error("Missing Pool preview job."))?;
                manager.state.lock().unwrap().pool_preview = Some((id, preview));
                Ok(())
            }
            Outcome::Unchanged => Ok(()),
            Outcome::Metadata(connection) => {
                let kernel = controller(self.kernel)?;
                snapshot.recheck(&kernel.subscription_profile(), request.mode)?;
                worker::check(self.stop, self.shutdown)?;
                let mut next = self.current.clone();
                next.pool = Some(*connection);
                manager.commit(next)
            }
            Outcome::Prepared(delivery) => self.apply(manager, &snapshot, request.mode, *delivery),
        }
    }

    fn apply(
        &self,
        manager: &Manager,
        snapshot: &Snapshot,
        mode: Mode,
        delivery: Delivery,
    ) -> Result<()> {
        let Delivery {
            mut pending,
            graph,
            config,
            capture,
            display_names,
            files,
        } = delivery;
        // Changing an unselected layer can update the Stash without a restart.
        let already_applied = matches!(mode, Mode::Refresh | Mode::Rebind)
            && snapshot
                .applied
                .as_ref()
                .is_some_and(|a| a.graph == graph && a.hash == pending.config_hash);
        // A new seal distinguishes a successful re-enrollment from the
        // identical routes that were present before a failed start.
        let source = if already_applied {
            None
        } else {
            Some(crate::kernel::ProtectedGraph::seal(&graph)?)
        };
        let mut routing =
            Kernel::for_subscription(self.kernel, || worker::check(self.stop, self.shutdown))?;
        let observed = routing.subscription_profile();
        snapshot.recheck(&observed, mode)?;
        pending.connection.verified_source = source
            .as_ref()
            .map(|s| s.identity().to_owned())
            .or_else(|| observed.source_hash.clone());
        routing.install_pool_resources(&config, files, self.stop)?;
        worker::check(self.stop, self.shutdown)?;
        let mut next = self.current.clone();
        next.pool_pending = Some(pending);
        // Stage before writing a confirmable delivery. A protection-only
        // update can already match the current graph, even after a crash.
        if let Err(error) = routing
            .set_pool_protection(next.device_settings().protection)
            .and_then(|_| manager.commit(next))
        {
            routing.reconcile_pool_device(Instant::now());
            return Err(error);
        }

        // From here on, reconcile even on cancellation or failed activation.
        // A checkpoint still awaiting recovery leaves the journal in place.
        let result = if let Some(source) = source {
            let start = observed.wants_running
                || observed.running
                || matches!(mode, Mode::Enroll { start: true });
            routing.apply_pool(
                start,
                json!({
                    "config": config, "capture": capture, "displayNames": display_names,
                    "expectedRevision": observed.revision,
                }),
                source,
            )
        } else {
            Ok(())
        };
        drop(routing);
        let reconciled = finish_pending(self.kernel, manager, self.stop, self.shutdown);
        result?;
        if !reconciled? {
            return Err(error("The applied graph changed before this Pool delivery was confirmed. Check for updates again."));
        }
        Ok(())
    }
}

pub(super) fn perform(
    kernel: &Mutex<Kernel>,
    manager: &Manager,
    task: Task,
    job: Option<u64>,
    stop: &AtomicBool,
    shutdown: &AtomicBool,
) -> Result<()> {
    let current = manager.state.lock().unwrap().library.clone();
    let check = Check {
        current: &current,
        kernel,
        stop,
        shutdown,
    };
    let saved = current.pool.as_ref();
    let connected = || saved.ok_or_else(|| error("Connect to a Pool first."));
    let request = match &task {
        Task::Disconnect { keep_stash } => return check.disconnect(manager, *keep_stash),
        Task::SetInterval(minutes) => return check.set_interval(manager, *minutes),
        Task::Enroll(input) => {
            if saved.is_some() {
                return Err(error(
                    "Disconnect from the current Pool before enrolling again.",
                ));
            }
            Request {
                mode: Mode::Enroll { start: input.start },
                source: &input.source,
                expected: Some(Expected {
                    revision: input.expected_revision,
                    source_hash: input.expected_source_hash.as_deref(),
                    digest: input.expected_digest.as_deref(),
                }),
                capture: &input.capture,
                selection: input.selection.as_ref(),
                bindings: input.bindings.as_ref(),
                application_changes: input.application_changes.as_ref(),
                reset_preferences: None,
                refresh_minutes: input.refresh_minutes,
            }
        }
        Task::Preview(input) => {
            let source = match &input.source {
                Some(_) if saved.is_some() => {
                    return Err(error("Disconnect before reviewing a different Pool."))
                }
                Some(source) => source,
                None => &connected()?.source,
            };
            Request {
                mode: Mode::Preview {
                    use_defaults: input.use_defaults,
                },
                source,
                expected: Some(Expected {
                    revision: input.expected_revision,
                    source_hash: input.expected_source_hash.as_deref(),
                    digest: input.expected_digest.as_deref(),
                }),
                capture: &input.capture,
                selection: input
                    .selection
                    .as_ref()
                    .or_else(|| saved.filter(|_| !input.use_defaults)?.selection.as_ref()),
                bindings: input
                    .bindings
                    .as_ref()
                    .or_else(|| saved.filter(|_| !input.reset_bindings)?.bindings.as_ref()),
                application_changes: None,
                reset_preferences: None,
                refresh_minutes: saved.map_or_else(default_minutes, |s| s.refresh_minutes),
            }
        }
        Task::Bind(input) => {
            let pool = connected()?;
            Request {
                mode: Mode::Rebind,
                source: &pool.source,
                expected: Some(Expected {
                    revision: input.expected_revision,
                    source_hash: input.expected_source_hash.as_deref(),
                    digest: Some(&input.expected_digest),
                }),
                capture: &input.capture,
                selection: input.selection.as_ref().or(pool.selection.as_ref()),
                bindings: Some(&input.bindings),
                application_changes: input.application_changes.as_ref(),
                reset_preferences: Some(&input.reset_preferences),
                refresh_minutes: pool.refresh_minutes,
            }
        }
        Task::Refresh => {
            let pool = connected()?;
            Request {
                mode: Mode::Refresh,
                source: &pool.source,
                expected: None,
                capture: "current",
                selection: pool.selection.as_ref(),
                bindings: pool.bindings.as_ref(),
                application_changes: None,
                reset_preferences: None,
                refresh_minutes: pool.refresh_minutes,
            }
        }
    };
    check.deliver(manager, job, request)
}

pub(super) fn finish_pending(
    kernel: &Mutex<Kernel>,
    manager: &Manager,
    stop: &AtomicBool,
    shutdown: &AtomicBool,
) -> Result<bool> {
    let current = manager.state.lock().unwrap().library.clone();
    let mut next = (*current).clone();
    let Some(mut pending) = next.pool_pending.take() else {
        return Ok(false);
    };
    let mut routing = controller(kernel)?;
    let Some(applied) = routing.pool_source()?.filter(|a| pending.matches(a)) else {
        manager.commit(next)?;
        routing.reconcile_pool_device(Instant::now());
        return Ok(false);
    };
    pending.connection.verified_source = Some(applied.source_hash.clone());
    if pending.base_version != Some(current.version) {
        // Regular subscriptions can change while the routing proof is deferred.
        // Only the committed Pool's groups come from the frozen delivery.
        drop(routing);
        let (recipient, _) = pending.connection.source.parts()?;
        let stash = worker::helper(
            &json!({"operation":"poolReconcileStash","recipient":recipient,"stash":current.stash,
                    "local":pending.stash,"trusted":true}),
            stop,
            shutdown,
        )?;
        routing = controller(kernel)?;
        require_same_source(&routing, &applied)?;
        next.pool = Some(pending.connection);
        next.applied = Some(applied);
        worker::accept(manager, next, stash, [])?;
    } else {
        next.applied = Some(applied);
        next.pool = Some(pending.connection);
        next.stash = Some(pending.stash);
        next.catalog = pending.catalog;
        next.version = next
            .version
            .checked_add(1)
            .ok_or_else(|| error("Stash version exhausted."))?;
        manager.commit(next)?;
    }
    routing.reconcile_pool_device(Instant::now());
    Ok(true)
}

fn require_same_source(routing: &Kernel, applied: &Applied) -> Result<()> {
    if routing.pool_source()?.is_none_or(|now| {
        now.revision != applied.revision
            || now.hash != applied.hash
            || now.source_hash != applied.source_hash
    }) {
        return Err(error(
            "Routing changed while restoring the Pool delivery. Wayrill will check again.",
        ));
    }
    Ok(())
}

pub(super) fn record_refresh(state: &mut State, result: &Result<()>) -> Instant {
    // Foreground work can reclaim the reservation during a download. Nothing
    // was checked, so retain the last completed result and retry when idle.
    if result.as_ref().is_err_and(|e| e.code == "CANCELLED") {
        return Instant::now() + RETRY_DELAY;
    }
    state.pool_error = result.as_ref().err().cloned();
    if state.library.pool.is_none() {
        state.pool_last_check = None;
    } else if !waiting_for_routing(state) {
        state.pool_last_check = Some(now());
    }
    next_check(state)
}

fn waiting_for_routing(state: &State) -> bool {
    state
        .pool_error
        .as_ref()
        .is_some_and(|error| error.code == WAITING_FOR_ROUTING)
}

const RETRY_DELAY: Duration = Duration::from_secs(15);

pub(super) fn next_check(state: &State) -> Instant {
    let delay = if waiting_for_routing(state) {
        RETRY_DELAY
    } else {
        let minutes = state
            .library
            .pool
            .as_ref()
            .map_or_else(default_minutes, |pool| pool.refresh_minutes.clamp(1, 1440));
        Duration::from_secs(60 * minutes)
    };
    Instant::now() + delay
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pending_delivery_protects_both_selections_but_never_grants_unconfirmed_exemptions() {
        use crate::app_protection::Target;
        let delivery = |family: &str| {
            serde_json::from_value::<Pending>(json!({
                "connection": {"source":{"kind":"folder","address":"C:\\Pool","invite":"fixture"},
                    "name":"Test","digest":"delivery","checkedAt":1,
                    "deviceSettings":{"loopback":[family],"protection":{"enabled":true,
                        "applications":[{"kind":"package","value":family}]}}},
                "sourceDigest":"graph","configHash":"config","stash":"{}","catalog":[]
            }))
            .unwrap()
        };
        let previous = delivery("Old_123456789abcd").connection;
        let mut library = Library::empty("owner".into());
        library.pool = Some(previous.clone());
        library.pool_pending = Some(delivery("New_123456789abcd"));
        let mut reopened: Library =
            serde_json::from_slice(&serde_json::to_vec(&library).unwrap()).unwrap();
        let transition = reopened.device_settings();
        assert_eq!(transition.loopback, previous.device_settings.loopback);
        assert_eq!(
            transition.protection.applications,
            ["Old_123456789abcd", "New_123456789abcd"].map(|family| Target::Package {
                value: family.into()
            })
        );
        let next = reopened.pool_pending.take().unwrap().connection;
        assert_eq!(
            reopened.device_settings().protection,
            previous.device_settings.protection
        );
        reopened.pool = Some(next.clone());
        assert_eq!(
            reopened.device_settings().protection,
            next.device_settings.protection
        );
    }

    #[test]
    fn reenrollment_cannot_be_confirmed_by_identical_routes_before_start_or_after_rollback() {
        let mut applied = Applied {
            graph: "same graph".into(),
            revision: 12,
            hash: "config".into(),
            source_hash: "source".into(),
        };
        let mut pending: Pending = serde_json::from_value(json!({
            "connection": {"source":{"kind":"folder","address":"C:\\Pool","invite":"fixture"},
                "name":"Test","digest":"delivery","checkedAt":1},
            "sourceDigest":digest(&applied.graph),"configHash":"config","stash":"{}","catalog":[]
        }))
        .unwrap();
        assert!(pending.matches(&applied)); // Legacy journal, no revision proof.
        pending.activation_revision =
            Some(crate::kernel::advance_revision(applied.revision).unwrap());
        let reopened: Pending =
            serde_json::from_slice(&serde_json::to_vec(&pending).unwrap()).unwrap();
        assert!(!reopened.matches(&applied));
        applied.revision += 1;
        assert!(reopened.matches(&applied));
        applied.revision += 1;
        assert!(!reopened.matches(&applied));

        // A fresh seal proves the save, even when a healthy runtime is reused
        // and the cleartext graph is byte-identical to the previous one.
        let graph = r#"{"format":"wayrill.graph","version":2}"#;
        let original = crate::kernel::ProtectedGraph::seal(graph).unwrap();
        let replacement = crate::kernel::ProtectedGraph::seal(graph).unwrap();
        applied.graph = graph.to_owned();
        applied.source_hash = original.identity().to_owned();
        pending.source_digest = digest(graph);
        pending.activation_revision = None;
        pending.connection.verified_source = Some(replacement.identity().to_owned());
        let reopened: Pending =
            serde_json::from_slice(&serde_json::to_vec(&pending).unwrap()).unwrap();
        assert!(!reopened.matches(&applied));
        applied.source_hash = replacement.identity().to_owned();
        assert!(reopened.matches(&applied));
        applied.hash = "other config".into();
        assert!(!reopened.matches(&applied));
        applied.hash = "config".into();
        applied.revision += 1;
        applied.source_hash = original.identity().to_owned();
        assert!(!reopened.matches(&applied));
    }
}
