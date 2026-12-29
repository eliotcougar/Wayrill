use crate::display_names::DisplayNames;
use crate::lifecycle::{
    Cleanup, CoreState, Fault, NetworkChange as RestartMode, Retirement, SharingExit,
};
mod activation;
mod sharing;
use crate::{
    capture::{self, Plan},
    events::Events,
    native::{validate_core, CoreIdentity, CoreProcess},
    operation_gate::{Command, Execution, Foreground},
    proxy::ProxyManager,
    storage,
    traffic::{Bridge, EndpointPageInput, MetricsReading, MetricsRequest, Traffic},
};
use activation::{ActivationKind, KernelActivation};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    net::{SocketAddr, TcpListener, TcpStream, UdpSocket},
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant},
};
use wayrill_protocol::CommandKind;
use wayrill_protocol::{
    companion::Policy as TimezonePolicy, listener_endpoints, normalize_config, params, ApiError,
    ListenerEndpoint, ListenerNetwork, Result,
};
struct ResourceReload {
    generation: u64,
    error: ApiError,
    retry_at: Option<Instant>,
}
impl ResourceReload {
    fn failed(generation: u64, mut error: ApiError, now: Instant) -> Self {
        // Invalid content needs corrected files or an explicit Apply. A native
        // availability failure must not leave healthy routing on stale matchers
        // forever; retry on the ordinary serialized tick with a bounded rate.
        let retry_at = (!matches!(
            error.code.as_str(),
            "XRAY_CONFIG_INVALID"
                | "RESOURCE_INVALID"
                | "STATE_INTEGRITY"
                | "OWNER_MISMATCH"
                | "ICS_DISABLED"
        ))
        .then_some(now + Duration::from_secs(30));
        error.retryable = retry_at.is_some();
        Self {
            generation,
            error,
            retry_at,
        }
    }
    fn blocks(&self, generation: u64, now: Instant) -> bool {
        self.generation == generation && self.retry_at.is_none_or(|at| now < at)
    }
}
// The protected source can change without a new routing revision. Its digest
// belongs to the ciphertext, including when restoring a profile from disk.
#[derive(Clone, Deserialize)]
#[serde(from = "String")]
pub(crate) struct ProtectedGraph {
    encrypted: Arc<String>,
    hash: String,
}
impl From<String> for ProtectedGraph {
    fn from(encrypted: String) -> Self {
        Self {
            hash: config_hash(&encrypted),
            encrypted: Arc::new(encrypted),
        }
    }
}
impl Serialize for ProtectedGraph {
    fn serialize<S: serde::Serializer>(
        &self,
        serializer: S,
    ) -> std::result::Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.encrypted)
    }
}
impl ProtectedGraph {
    pub(crate) fn identity(&self) -> &str {
        &self.hash
    }
    pub(crate) fn seal(source: &str) -> Result<Self> {
        crate::subscriptions::vault::protect_graph(source).map(Self::from)
    }
    fn open(&self) -> Result<String> {
        crate::subscriptions::vault::unprotect_graph(&self.encrypted)
    }
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Profile {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    resources: Option<crate::resources::View>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    source_graph: Option<ProtectedGraph>,
    owner_sid: String,
    revision: u64,
    hash: String,
    config: Value,
    #[serde(flatten, with = "crate::display_names::saved")]
    display_names: DisplayNames,
    #[serde(default, serialize_with = "serialize_saved_capture")]
    capture: Option<Plan>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ConfigInput {
    config: Value,
    #[serde(default)]
    capture: Option<Plan>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct ActivateInput {
    #[serde(default)]
    source_graph_token: Option<String>,
    #[serde(default)]
    source_graph: Option<String>,
    config: Value,
    #[serde(default)]
    display_names: DisplayNames,
    #[serde(default)]
    capture: Option<Plan>,
    expected_revision: u64,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Checkpoint<P = Profile> {
    previous: Option<P>,
    next_revision: u64,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    restore_stopped: bool,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Revision {
    revision: u64,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct Empty {}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct StopInput {
    #[serde(default)]
    disable_sharing: bool,
}
pub struct Kernel {
    sharing: Option<sharing::Handoff>,
    pub(crate) browser_timezone: crate::browser_timezone::Manager,
    pub(crate) host_attribution: crate::attribution::Host,
    protection: crate::app_protection::Manager,
    pool_loopback: crate::pool_device::Loopback,
    private_forwarding: crate::private_forwarding::Manager,
    pool_protection_retry: Option<(crate::app_protection::Config, Instant)>,
    pool_device_errors: [Option<ApiError>; 2],
    pub(crate) subscriptions: crate::subscriptions::Manager,
    startup: crate::startup::Startup,
    recovery: crate::recovery::Supervisor,
    upgrade_retry_at: Option<Instant>,
    retiring_for: Option<crate::upgrade::Intent>,
    network: crate::tun::network::Monitor,
    resources: crate::resources::Manager,
    outbound_tests: crate::outbound_tests::Manager,
    routing_diagnostics: crate::routing_diagnostics::Manager,
    direct_egress: Option<crate::tun::OutboundEgress>,
    core_resource_generation: u64,
    resource_reload: Option<ResourceReload>,
    resource_issues: crate::resource_rules::Report,
    resource_issues_generation: u64,
    owner: String,
    exe: PathBuf,
    profile_path: PathBuf,
    profile: Option<Profile>,
    empty_revision: u64,
    profile_recovery: Option<ApiError>,
    core: Option<CoreProcess>,
    fake_dns: Option<Arc<crate::fakedns::Pool>>,
    fake_dns_usage: Option<(u64, Instant, crate::fakedns::Usage)>,
    tun: crate::tun::Manager,
    statistics: Traffic,
    observation: Option<(u64, Instant, Value)>,
    statistics_bridge: Option<Bridge>,
    control: Option<crate::live::Control>,
    core_state: CoreState,
    health_fault: Option<Fault>,
    lifecycle: Option<crate::lifecycle::Progress>,
    generation: u64,
    last_error: Option<ApiError>,
    pub proxy: ProxyManager,

    pub events: Arc<Events>,
    started: Instant,
    shutting_down: bool,
    user_settings_retry: Option<Instant>,
    user_settings_error: Option<ApiError>,
}
// Authenticate exactly what was stored before serde adds new defaults. Hashing
// a deserialized Plan first rejects valid profiles after a new optional field.
pub(crate) fn advance_revision(revision: u64) -> Result<u64> {
    revision.checked_add(1).ok_or_else(|| {
        ApiError::new(
            "REVISION_EXHAUSTED",
            "The protected revision counter is exhausted.",
        )
    })
}
fn authenticate_saved_profile(value: &Value) -> Result<()> {
    let stored_hash = if value["capture"].is_null() {
        config_hash(&value["config"])
    } else {
        config_hash(&json!({"config":value["config"],"capture":value["capture"]}))
    };
    if value["hash"].as_str() != Some(&stored_hash) {
        return Err(ApiError::new(
            "STATE_INTEGRITY",
            "Protected profile hash mismatch.",
        ));
    }
    Ok(())
}

fn stored_profile(value: Value) -> Result<Profile> {
    authenticate_saved_profile(&value)?;
    decode_saved_profile(value)
}

fn decode_saved_profile(mut value: Value) -> Result<Profile> {
    let retired = capture::retire_unsupported_inputs(&mut value);
    if !retired.is_empty()
        && value["config"]["inbounds"]
            .as_array()
            .is_some_and(Vec::is_empty)
    {
        return Err(ApiError::new(
            "CAPTURE_RETIRED",
            "The applied graph used a retired capture input. Add and connect a TUN adapter or proxy inbound before starting routing.",
        ));
    }
    let mut profile: Profile = serde_json::from_value(value)
        .map_err(|e| ApiError::new("STATE_INTEGRITY", format!("Invalid protected profile: {e}")))?;
    if !retired.is_empty() {
        profile
            .display_names
            .inbound
            .retain(|tag, _| !retired.contains(tag));
    }
    profile.hash = profile_hash(&profile.config, profile.capture.as_ref());
    Ok(profile)
}

fn validate_saved_profile(profile: Profile) -> Result<Profile> {
    normalize_config(profile.config.clone())?;
    profile.display_names.validate(&profile.config)?;
    capture::validate(profile.capture.as_ref(), &profile.config)?;
    Ok(profile)
}
// Keep the API available when only the saved runtime profile is damaged. The
// original file remains untouched until the owner applies a new valid graph.
// Exact bytes are preserved separately before permitting that replacement.
type LoadedProfile = (Option<Profile>, u64, Option<ApiError>);
fn load_profile(path: &std::path::Path, owner: &str) -> Result<LoadedProfile> {
    let bytes = match std::fs::read(path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok((None, 0, None)),
        Err(error) => return Err(ApiError::io("Read protected profile", error)),
    };
    let raw = serde_json::from_slice::<Value>(&bytes);
    if raw
        .as_ref()
        .ok()
        .and_then(|raw| raw["ownerSid"].as_str())
        .is_some_and(|sid| sid != owner)
    {
        return Err(ApiError::new(
            "OWNER_MISMATCH",
            "The protected profile belongs to another installation owner.",
        ));
    }
    let revision = raw
        .as_ref()
        .ok()
        .and_then(|raw| raw["revision"].as_u64())
        .unwrap_or(0);
    let loaded = raw
        .map_err(|error| {
            ApiError::new(
                "STATE_INTEGRITY",
                format!("Unreadable protected profile: {error}"),
            )
        })
        .and_then(stored_profile)
        .and_then(validate_saved_profile);
    match loaded {
        Ok(profile) => Ok((Some(profile), revision, None)),
        Err(error) => Ok((None, revision, Some(preserve_profile(path, &bytes, error)?))),
    }
}
fn preserve_profile(path: &std::path::Path, bytes: &[u8], error: ApiError) -> Result<ApiError> {
    let backup = path.with_file_name(format!(
        "profile-recovery-{}.json",
        crate::system_native::hex(&Sha256::digest(bytes))
    ));
    // A replacement may proceed only after the old profile is recoverable.
    match std::fs::read(&backup) {
        Ok(saved) if saved == bytes => {}
        Ok(_) => {
            return Err(ApiError::new(
                "STATE_INTEGRITY",
                "The protected recovery copy differs from the saved profile.",
            ));
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            storage::write_bytes(&backup, bytes)?;
        }
        Err(error) => return Err(ApiError::io("Read profile recovery copy", error)),
    }
    let (code, guidance) = if error.code == "CAPTURE_RETIRED" {
        ("CAPTURE_RETIRED", "Routing is stopped.")
    } else {
        (
            "STATE_INTEGRITY",
            "Routing is stopped. Open your saved graph, run Check and Validate, then Start to apply it and restore routing.",
        )
    };
    Ok(ApiError::new(
        code,
        format!(
            "{} {guidance} The original profile was preserved at {}.",
            error.message,
            backup.display()
        ),
    ))
}
#[cfg(test)]
use crate::resource_rules::uses_resources;

fn require_recovered(profile_path: &std::path::Path) -> Result<()> {
    if profile_path
        .with_file_name("activation-rollback.json")
        .try_exists()
        .map_err(|e| ApiError::io("Inspect activation recovery", e))?
    {
        return Err(ApiError::new("RECOVERY_REQUIRED", "Previous activation recovery is incomplete. Stop networking to finish recovery before starting or applying a configuration."));
    }
    Ok(())
}
fn recover_checkpoint(
    profile_path: &std::path::Path,
    owner: &str,
    current_revision: u64,
    stop: impl FnOnce() -> Result<()>,
) -> Result<Option<LoadedProfile>> {
    let checkpoint_path = profile_path.with_file_name("activation-rollback.json");
    let revision_path = profile_path.with_file_name("revision-floor.json");
    let Some(checkpoint) = storage::read::<Checkpoint<Value>>(&checkpoint_path)? else {
        return Ok(None);
    };
    if checkpoint.restore_stopped {
        // A rebuild may have persisted Running for the candidate just before
        // the interruption. Cancel that intent before restoring the old graph.
        stop()?;
    }
    let revision = advance_revision(current_revision.max(checkpoint.next_revision))?;
    let (profile, recovery) = if let Some(mut saved) = checkpoint.previous {
        if saved["ownerSid"].as_str() != Some(owner) {
            return Err(ApiError::new(
                "STATE_INTEGRITY",
                "Activation checkpoint does not match its owner.",
            ));
        }
        authenticate_saved_profile(&saved)?;
        match decode_saved_profile(saved.clone()).and_then(validate_saved_profile) {
            Ok(mut previous) => {
                previous.revision = revision;
                storage::write(profile_path, &previous)?;
                (Some(previous), None)
            }
            Err(error) => {
                // Finish rollback without applying an incompatible profile.
                // Preserve the authenticated checkpoint profile and keep it on
                // disk so the next service start reports the same recovery.
                let original = serde_json::to_vec(&saved)
                    .map_err(|e| ApiError::io("Preserve activation checkpoint", e))?;
                let recovery = preserve_profile(profile_path, &original, error)?;
                saved["revision"] = json!(revision);
                storage::write(profile_path, &saved)?;
                (None, Some(recovery))
            }
        }
    } else {
        storage::write(&revision_path, &revision)?;
        storage::remove(profile_path)?;
        (None, None)
    };

    storage::remove(&checkpoint_path)?;
    Ok(Some((profile, revision, recovery)))
}
fn saved_capture(plan: &Plan) -> Value {
    // Capture plan v2 predates WinDivert retirement. Keep its inert fields on
    // disk so previous installers can resume a TUN-only applied profile.
    let mut saved = json!(plan);
    saved["interfaces"] = json!({"monitorNewInterfaces":false,"interfaces":[]});
    saved["bypassLocalTraffic"] = json!(false);
    for input in saved["inputs"].as_array_mut().unwrap() {
        input["selectors"] = json!([]);
        input["ports"] = json!("");
        input["networks"] = json!(["tcp", "udp"]);
    }
    saved
}

fn serialize_saved_capture<S: serde::Serializer>(
    plan: &Option<Plan>,
    serializer: S,
) -> std::result::Result<S::Ok, S::Error> {
    plan.as_ref().map(saved_capture).serialize(serializer)
}

fn preserve_rollback_format(path: &std::path::Path, profile: &Profile) -> Result<()> {
    let Some(mut saved) = storage::read::<Value>(path)? else {
        return Ok(());
    };
    if saved["ownerSid"] != profile.owner_sid || saved["revision"] != profile.revision {
        return Ok(());
    }
    // Upgrade authenticates the original bytes until its receipt is committed.
    if profile.resources.is_some() && saved["resources"].is_null() {
        saved["resources"] = json!(profile.resources);
        storage::write(path, &saved)?;
    }
    let Some(capture) = profile
        .capture
        .as_ref()
        .filter(|capture| capture.version == 2)
    else {
        return Ok(());
    };
    // Only migrate the compact TUN representation. Existing v2 records and
    // profiles that were projected to retire unsupported capture stay intact.
    if saved["capture"].get("interfaces").is_some()
        || saved["config"] != profile.config
        || saved["capture"] != json!(capture)
        || saved["hash"]
            != config_hash(&json!({"config":saved["config"],"capture":saved["capture"]}))
    {
        return Ok(());
    }
    saved["capture"] = saved_capture(capture);
    saved["hash"] = json!(profile.hash);
    storage::write(path, &saved)
}

fn try_preserve_rollback_format(path: &std::path::Path, profile: Option<&Profile>) {
    if let Some(profile) = profile {
        if let Err(error) = preserve_rollback_format(path, profile) {
            crate::diagnostics::log("installer", "warning", &error.message);
        }
    }
}

fn profile_hash(config: &Value, capture: Option<&Plan>) -> String {
    if let Some(plan) = capture {
        config_hash(&json!({"config":config,"capture":saved_capture(plan)}))
    } else {
        config_hash(config)
    }
}
pub fn config_hash(config: &impl Serialize) -> String {
    crate::system_native::hex(&Sha256::digest(serde_json::to_vec(config).unwrap()))
}
fn tcp_listeners(config: &Value) -> Vec<SocketAddr> {
    listener_endpoints(config)
        .into_iter()
        .filter(|e| e.network == ListenerNetwork::Tcp)
        .map(|e| {
            let mut address = e.address;
            if address.ip().is_unspecified() {
                address.set_ip(if address.is_ipv4() {
                    std::net::Ipv4Addr::LOCALHOST.into()
                } else {
                    std::net::Ipv6Addr::LOCALHOST.into()
                });
            }
            address
        })
        .collect()
}
fn check_endpoint(endpoint: ListenerEndpoint) -> Result<()> {
    if crate::sockets::listeners()?
        .iter()
        .any(|row| row.endpoint.overlaps(endpoint))
    {
        return Err(ApiError::new(
            "PORT_IN_USE",
            format!(
                "{:?} listener {} overlaps an occupied socket. No process was stopped.",
                endpoint.network, endpoint.address
            ),
        ));
    }
    let available = match endpoint.network {
        ListenerNetwork::Tcp => TcpListener::bind(endpoint.address).map(|_| ()),
        ListenerNetwork::Udp => UdpSocket::bind(endpoint.address).map(|_| ()),
    };
    available.map_err(|error| {
        ApiError::new(
            if error.kind() == std::io::ErrorKind::AddrInUse {
                "PORT_IN_USE"
            } else {
                "LISTENER_BIND_FAILED"
            },
            format!(
                "Cannot bind {:?} listener {}: {error}. No process was stopped.",
                endpoint.network, endpoint.address
            ),
        )
    })
}
impl Kernel {
    pub(crate) fn subscription_profile(&self) -> crate::subscriptions::RuntimeSource {
        let running = self.core_state == CoreState::Running;
        crate::subscriptions::RuntimeSource {
            revision: self.revision(),
            hash: self.profile.as_ref().map(|p| p.hash.clone()),
            source_hash: self
                .profile
                .as_ref()
                .and_then(|p| p.source_graph.as_ref())
                .map(|s| s.hash.clone()),
            running,
            wants_running: self.recovery.wants_running(),
            recovery_pending: self.recovery.retain_assignments()
                && (!running || !self.network.settled()),
        }
    }
    pub(crate) fn subscription_source_graph(
        &self,
    ) -> Result<Option<crate::subscriptions::Applied>> {
        let Some(profile) = &self.profile else {
            return Ok(None);
        };
        profile
            .source_graph
            .as_ref()
            .map(|source| {
                Ok(crate::subscriptions::Applied {
                    graph: source.open()?,
                    revision: profile.revision,
                    hash: profile.hash.clone(),
                    source_hash: source.hash.clone(),
                })
            })
            .transpose()
    }
    pub(crate) fn pool_source(&self) -> Result<Option<crate::subscriptions::Applied>> {
        require_recovered(&self.profile_path)?;
        if let Some(error) = &self.profile_recovery {
            return Err(error.clone());
        }
        self.subscription_source_graph()
    }
    pub(crate) fn attribution_root(&self) -> PathBuf {
        self.exe
            .parent()
            .unwrap()
            .parent()
            .unwrap()
            .join("attribution")
    }
    fn attribution_once(&self, method: &str, data: Value) -> Result<Value> {
        capture::Worker::spawn_attribution(&self.attribution_root())?.call(method, data)
    }
    pub(crate) fn pool_resource_downloads(
        &self,
        config: &Value,
        plans: Vec<crate::resources::FilePlan>,
    ) -> Result<(Vec<crate::resources::FilePlan>, Option<u16>)> {
        let files = self.resources.missing_pool_files(config, plans)?;
        let proxy = files
            .iter()
            .any(|file| file.through_wayrill)
            .then(|| self.subscription_proxy_port().ok())
            .flatten();
        Ok((files, proxy))
    }
    pub(crate) fn install_pool_resources(
        &mut self,
        config: &Value,
        files: Vec<(crate::resources::FilePlan, Vec<u8>)>,
        stop: &std::sync::atomic::AtomicBool,
    ) -> Result<()> {
        self.resources.install_pool_files(config, files, stop)
    }
    pub(crate) fn subscription_candidate_hash(config: &Value, capture: &Value) -> Result<String> {
        let config = normalize_config(config.clone())?;
        let capture: Option<Plan> = serde_json::from_value(capture.clone())
            .map_err(|_| ApiError::new("SUBSCRIPTION_GRAPH", "Invalid compiled capture plan."))?;
        Ok(profile_hash(&config, capture.as_ref()))
    }
    pub(crate) fn subscription_verify(&self, candidate: &Value, revision: u64) -> Result<()> {
        let profile = self
            .profile
            .as_ref()
            .filter(|p| p.revision == revision)
            .ok_or_else(|| ApiError::new("REVISION_CONFLICT", "The applied graph changed."))?;
        if Self::subscription_candidate_hash(&candidate["config"], &candidate["capture"])?
            != profile.hash
        {
            return Err(ApiError::new(
                "SUBSCRIPTION_GRAPH",
                "The graph does not match the applied configuration.",
            ));
        }
        Ok(())
    }
    pub(crate) fn subscription_proxy_port(&self) -> Result<u16> {
        if self.core_state == CoreState::Running {
            if let Some(profile) = &self.profile {
                for input in profile.config["inbounds"].as_array().into_iter().flatten() {
                    if let Some(port) = input["port"].as_u64().and_then(|p| u16::try_from(p).ok()) {
                        if wayrill_protocol::http_proxy_port(&profile.config, port) {
                            return Ok(port);
                        }
                    }
                }
            }
        }
        Err(ApiError::new(
            "SUBSCRIPTION_PROXY",
            "Start a plain HTTP-compatible loopback proxy inbound to download through Wayrill.",
        ))
    }
    pub(crate) fn subscription_test(&mut self, method: &str, input: Value) -> Result<Value> {
        if method == "outbounds.testStart" {
            self.resources.require_idle()?;
            let egress = self.outbound_egress()?;
            return self
                .outbound_tests
                .start_health(input, self.exe.clone(), egress);
        }
        self.outbound_tests.status(method, input, None)
    }
    pub fn new(owner: String, base: PathBuf, data: PathBuf, events: Arc<Events>) -> Result<Self> {
        let profile_path = data.join("profile.json");
        let (mut profile, saved_revision, mut profile_recovery) =
            load_profile(&profile_path, &owner)?;
        let revision_path = data.join("revision-floor.json");
        let mut empty_revision = storage::read::<u64>(&revision_path)?
            .unwrap_or(0)
            .max(saved_revision);
        let mut recovery =
            crate::recovery::Supervisor::new(&owner, data.join("routing-intent.json"))?;
        let mut interrupted_rebuild = false;
        match recover_checkpoint(&profile_path, &owner, empty_revision, || {
            interrupted_rebuild = true;
            recovery.stop()
        }) {
            Ok(Some(recovered)) => {
                (profile, empty_revision, profile_recovery) = recovered;
                events.publish(
                    "config.recovered",
                    json!({"revision":profile.as_ref().map(|p|p.revision),"coreStopped":true}),
                );
            }
            Ok(None) => {}
            Err(error) => {
                profile_recovery = Some(ApiError::new(
                    "ACTIVATION_RECOVERY_FAILED",
                    format!(
                        "{} Correct the recovery issue or rebuild routing from a saved graph.",
                        error.message
                    ),
                ));
            }
        }
        if !crate::upgrade::pending(&profile_path) {
            try_preserve_rollback_format(&profile_path, profile.as_ref());
        }
        let service_exe =
            std::env::current_exe().map_err(|e| ApiError::io("Find service executable", e))?;
        let statistics = Traffic::new(&owner, data.join("traffic-totals.json"))?;
        let startup = crate::startup::Startup::new(&owner, data.join("startup.json"))?;
        let session = crate::startup::session::Session::open()?;
        // A new Windows boot is explicit saved auto-start authorization. A
        // service crash/restart or installer handoff cannot re-arm a user Stop.
        if !interrupted_rebuild
            && startup.requests_boot_start(session.is_new, crate::upgrade::pending(&profile_path))
        {
            recovery.begin_boot();
            // A temporarily unreadable intent leaves the boot unobserved and
            // enters the same retry loop as other recovery work.
            let _ = recovery.reconcile_intent(Instant::now(), true);
        } else {
            session.acknowledge()?;
        }
        let host_attribution = crate::attribution::Host::new(base.join("attribution"));
        let mut kernel = Self {
            sharing: None,
            host_attribution: host_attribution.clone(),
            browser_timezone: crate::browser_timezone::Manager::new(
                data.join("browser-timezones.json"),
                &owner,
            ),
            protection: crate::app_protection::Manager::open(
                &owner,
                data.join("app-protection.json"),
                recovery.retain_assignments(),
            )?,
            pool_loopback: crate::pool_device::Loopback::new(
                data.join(crate::pool_device::LOOPBACK_JOURNAL),
                base.join("attribution"),
            ),
            private_forwarding: crate::private_forwarding::Manager::open(
                data.join("private-forwarding.dpapi"),
            ),
            pool_protection_retry: None,
            pool_device_errors: [None, None],
            subscriptions: crate::subscriptions::Manager::open(
                &owner,
                data.join("subscriptions.dpapi"),
                events.clone(),
            ),
            startup,
            recovery,
            network: crate::tun::network::Monitor::default(),
            resources: crate::resources::Manager::new(
                base.join("xray"),
                data.clone(),
                events.clone(),
            )?,
            outbound_tests: crate::outbound_tests::Manager::new(),
            routing_diagnostics: crate::routing_diagnostics::Manager::new(),
            direct_egress: None,
            core_resource_generation: 0,
            resource_reload: None,
            resource_issues: crate::resource_rules::Report::default(),
            resource_issues_generation: 0,
            proxy: ProxyManager::new(&owner, service_exe, &data),
            owner,
            exe: base.join("xray").join("xray.exe"),
            profile_path,
            upgrade_retry_at: None,
            retiring_for: None,
            profile,
            empty_revision,
            profile_recovery,
            core: None,
            fake_dns: None,
            fake_dns_usage: None,
            tun: crate::tun::Manager::new(&data, base.join("attribution"), host_attribution)?,
            observation: None,
            statistics,
            statistics_bridge: None,
            control: None,
            core_state: CoreState::Stopped,
            health_fault: None,
            lifecycle: None,
            generation: 0,
            last_error: None,

            events,
            started: Instant::now(),
            shutting_down: false,
            user_settings_retry: None,
            user_settings_error: None,
        };
        // Keep proven assignments while Running intent is recovered or unresolved.
        // Only a known Stopped state authorizes ordinary orphan restoration.
        if let Err(error) =
            if kernel.recovery.retain_assignments() && kernel.profile_recovery.is_none() {
                kernel.proxy.check_owned()
            } else {
                kernel.proxy.restore_all()
            }
        {
            kernel.events.publish(
                "system.captureRecovery",
                json!({"error":error,"status":kernel.proxy.status()}),
            );
        }
        Ok(kernel)
    }
    pub fn revision(&self) -> u64 {
        self.profile
            .as_ref()
            .map(|p| p.revision)
            .unwrap_or(0)
            .max(self.empty_revision)
    }
    fn save_timezone<T>(
        &self,
        policy: TimezonePolicy,
        probe_job: Option<u64>,
        save: impl FnOnce(TimezonePolicy) -> Result<T>,
    ) -> Result<T> {
        // The kernel already owns the applied revision. Also hold the Stash
        // publication lock when the policy depends on a Stash selection.
        let policy =
            self.outbound_tests
                .resolve_timezone_policy(policy, self.revision(), probe_job)?;
        if let Some(version) = policy.selection.as_ref().map(|selection| selection.version) {
            self.subscriptions
                .with_stash_version(version, || save(policy))
        } else {
            save(policy)
        }
    }
    fn fake_dns_status(&self) -> Value {
        if self.core_state != CoreState::Running {
            return Value::Null;
        }
        if let Some(pool) = &self.fake_dns {
            return json!({"pid":pool.pid(),"usage":pool.usage()});
        }
        self.fake_dns_usage
            .as_ref()
            .filter(|(generation, sampled, _)| {
                *generation == self.generation && sampled.elapsed() < Duration::from_secs(10)
            })
            .map(|(_, _, usage)| json!({"pid":null,"usage":usage}))
            .unwrap_or(Value::Null)
    }
    pub fn snapshot(&self) -> Value {
        let waiting_for_user = self.proxy.user_deferred();
        let observation = self
            .observation
            .as_ref()
            .filter(|(generation, time, _)| {
                *generation == self.generation
                    && self.core_state == CoreState::Running
                    && time.elapsed() < Duration::from_secs(10)
            })
            .map(|(_, _, value)| value);
        json!({
            "appProtection": self.protection.summary(),
            "serviceVersion": env!("CARGO_PKG_VERSION"),
            "apiVersion": 1,
            "canPrepareUpgrade": true,
            "instanceId": self.events.instance_id,
            "ownerSid": self.owner,
            "uptimeSeconds": self.started.elapsed().as_secs(),
            "config": {
                "present": self.profile.is_some(),
                "revision": self.revision(),
                "sha256": self.profile.as_ref().map(|p| &p.hash),
                "recoveryError": self.profile_recovery,
            },
            "startup": self.startup.snapshot(self.recovery.boot_waiting()),
            "lifecycle": self.lifecycle,
            "recovery": self.recovery.snapshot(),
            "core": {
                "userSid": self.core.as_ref().map(|c| &c.user_sid),
                "state": self.core_state,
                "failureSource": self.health_fault,
                "pid": self.core.as_ref().map(|c| c.pid),
                "generation": self.generation,
                "version": crate::native::XRAY_VERSION,
                "lastError": self.last_error,
            },
            "tun": self.tun.status(),
            "fakeDns": self.fake_dns_status(),
            "network": self.network.snapshot(),
            "tunAdapters": self.tun.adapter_preferences().ok(),
            "systemProxy": self.proxy.status(),
            "systemCapture": self.proxy.extras.summary(),
            "userSettings": {
                "waitingForUser": waiting_for_user,
                "lastError": self.user_settings_error.as_ref().filter(|_| waiting_for_user),
            },
            "traffic": self.statistics.snapshot(),
            "observation": observation,
            "resources": self.resource_status(self.resources.snapshot()),
        })
    }
    pub(crate) fn hello(&self) -> Value {
        json!({"serviceVersion":env!("CARGO_PKG_VERSION"),"apiVersion":1,"instanceId":self.events.instance_id,"capabilities":["service.sync","subscriptions.service","subscriptions.replace","pool.managed","service.startup","resources.management","resources.browse","xray.lifecycle","routing.commandReceipts","xray.routingLive","routing.diagnostics","config.refreshOutbounds","windows.tun","windows.tun.adapters","windows.tun.applications","windows.tun.fakedns","windows.tun.nat","windows.tun.sharing","windows.ics.graph","xray.observatory","xray.statistics","xray.routingLog","routing.activity","companion.routes","xray.statistics.pages","xray.statistics.sorting","xray.statistics.reset","xray.statistics.resetPriority","xray.statistics.dns","outbounds.testing","outbounds.interfaces","xray.nativeImport","xray.protocols","config.validate","config.apply","config.applyAndStart","config.rebuildRouting","config.displayNames","events.replay","windows.catalog","windows.loopback","system.capture","system.capture.diagnostics","system.capture.scope"],"notImplemented":["firewallRules","coreAutoUpdate","fullGraphCompilation"],"protocols":{"inbound":wayrill_protocol::INBOUND_PROTOCOLS,"outbound":wayrill_protocol::OUTBOUND_PROTOCOLS,"adapterRuntime":true},"maxFrameBytes":wayrill_protocol::MAX_FRAME,"maxConfigBytes":wayrill_protocol::MAX_CONFIG,"maxOutbounds":wayrill_protocol::MAX_OUTBOUNDS,"maxRoutingRules":wayrill_protocol::MAX_ROUTING_RULES})
    }
    fn config_view(&self) -> Value {
        json!({"revision":self.revision(),"config":self.profile.as_ref().map(|p|&p.config),"capture":self.profile.as_ref().and_then(|p|p.capture.as_ref()),"displayNames":self.profile.as_ref().map(|p|&p.display_names)})
    }
    fn resource_status(&self, mut result: Value) -> Value {
        let generation = result["generation"].as_u64().unwrap_or_default();
        result["reloadError"] = json!(self
            .resource_reload
            .as_ref()
            .filter(|reload| reload.generation == generation
                && reload.generation != self.core_resource_generation)
            .map(|reload| &reload.error));
        // A committed projection describes one DAT generation. Do not use stale
        // missing-group notices to disable editor rules after files change.
        let current = self.resource_issues_generation == generation;
        result["skippedSelectorCount"] = json!(if current {
            self.resource_issues.skipped_selector_count
        } else {
            0
        });
        result["skippedSelectors"] = if current {
            json!(self.resource_issues.skipped_selectors)
        } else {
            json!([])
        };
        result["restartRequired"] =
            json!(self.core.is_some() && self.core_resource_generation != generation);
        result["reloadPending"] = json!(
            result["reloadGeneration"].as_u64().unwrap_or_default() > self.core_resource_generation
        );
        result
    }
    pub(crate) fn changed(&self, kind: &str) {
        self.events
            .publish_runtime(kind, self.snapshot(), || self.config_view());
    }
    fn progress(&mut self, stage: crate::lifecycle::Stage) {
        if let Some(progress) = &mut self.lifecycle {
            progress.advance(stage);
            self.changed("runtime.progress");
        }
    }
    fn begin_progress(&mut self, operation: crate::lifecycle::Operation) {
        self.lifecycle = Some(crate::lifecycle::Progress::new(operation));
        self.changed("runtime.progress");
    }
    fn end_progress(&mut self) {
        self.lifecycle = None;
        self.changed("runtime.progress");
    }
    fn outbound_egress(&self) -> Result<crate::tun::OutboundEgress> {
        self.tun
            .worker_egress(self.core.as_ref().and(self.direct_egress.as_ref()))
    }
    fn probe_egress(&self) -> Result<crate::tun::ProbeEgress> {
        crate::tun::ProbeEgress::resolve(self.tun.has_capture(), self.outbound_egress())
    }
    pub fn handle(&mut self, method: &str, input: Value) -> Result<Value> {
        // Subscription maintenance already holds the background reservation.
        self.handle_command(method.into(), input, None)
    }

    fn handle_command(
        &mut self,
        command: Command<'_>,
        input: Value,
        reservation: Option<Foreground>,
    ) -> Result<Value> {
        self.execute_command(command, reservation, |kernel| {
            kernel.handle_request(command, input)
        })
    }

    fn execute_command(
        &mut self,
        command: Command<'_>,
        reservation: Option<Foreground>,
        run: impl FnOnce(&mut Self) -> Result<Value>,
    ) -> Result<Value> {
        self.admit_command(command)?;
        let events = self.events.clone();
        crate::activity::with_events(events, || {
            if let Execution::Routing(operation) = command.execution {
                self.begin_progress(operation);
            }
            let result = run(self);
            match command.execution {
                Execution::Routing(_) => {
                    self.end_progress();
                    // Publish a terminal snapshot even when the handler captured progress.
                    if command.method == "core.prepareUpgrade" {
                        return result;
                    }
                    result?;
                    let mut reply = self.snapshot();
                    if command.kind == CommandKind::StopForUpgrade {
                        // Older installers require this retirement acknowledgement.
                        reply["capture"] = json!({"state":"stopped"});
                    }
                    Ok(reply)
                }
                Execution::Probe => {
                    let reply = result?;
                    if let Some(job) = reply["job"].as_u64() {
                        self.outbound_tests.retain_reservation(job, reservation);
                    }
                    Ok(reply)
                }
                Execution::Diagnostic => {
                    let reply = result?;
                    self.routing_diagnostics.retain_reservation(reservation);
                    Ok(reply)
                }
                Execution::Foreground | Execution::Inline => result,
            }
        })
    }

    fn activation_input(&mut self, input: Value) -> Result<ActivateInput> {
        let mut p: ActivateInput = params(input)?;
        if let Some(token) = p.source_graph_token.take() {
            if p.source_graph.is_some() {
                return Err(ApiError::new(
                    "INVALID_PARAMS",
                    "Supply one source graph representation.",
                ));
            }
            p.source_graph = Some(self.subscriptions.take_source(&token)?);
        }
        Ok(p)
    }
    fn admit_command(&self, command: Command<'_>) -> Result<()> {
        if let Some(operation) = &self.sharing {
            let first_stop = command.kind == CommandKind::Stop && operation.stop.is_none();
            if !first_stop && !command.independent_of_sharing() {
                return Err(ApiError::new(
                    "ICS_BUSY",
                    "An Internet sharing operation is still in progress.",
                ));
            }
        }
        if command.waits_for_recovery() && crate::upgrade::pending(&self.profile_path) {
            return Err(ApiError::new("UPGRADE_RECOVERY_PENDING", "The update is restoring previous routing and Windows settings automatically. Stop cancels that recovery before applying another configuration."));
        }
        if (self.retiring_for.is_some()
            && !matches!(command.kind, CommandKind::Stop | CommandKind::Other)
            && command.method != "core.prepareUpgrade")
            || (self.protection.upgrading() && command.blocked_during_upgrade())
        {
            return Err(ApiError::new("UPGRADE_IN_PROGRESS", "Wayrill is being updated. Routing and app protection are held for the replacement service."));
        }
        if self.shutting_down {
            return Err(ApiError::new(
                "SERVICE_STOPPING",
                "The service is shutting down.",
            ));
        }
        Ok(())
    }
    fn handle_request(&mut self, command: Command<'_>, input: Value) -> Result<Value> {
        let method = command.method;
        if method.starts_with("subscriptions.") || method.starts_with("pool.") {
            let mut result = self.subscriptions.handle(method, input)?;
            if method == "pool.status" {
                result["deviceErrors"] =
                    json!(self.pool_device_errors.iter().flatten().collect::<Vec<_>>());
            }
            return Ok(result);
        }
        if command.kind == CommandKind::StartDiagnostic {
            let mut request: crate::routing_diagnostics::Input = params(input)?;
            let cancel = request
                .ticket
                .as_deref()
                .map(|id| self.events.receipts.diagnostic_stop(id))
                .transpose()?;
            if let Some(stop) = &cancel {
                stop.check()?;
            }
            request.config = normalize_config(request.config)?;
            self.resources.require_idle()?;
            let projection = self.resources.project(&request.config)?;
            if projection.report.skipped_selector_count > 0 {
                request.resource_warnings.push(format!(
                    "{} missing geodata selectors are inactive in this test.",
                    projection.report.skipped_selector_count
                ));
            }
            request.config = projection.config;
            let egress = self.probe_egress();
            return self.routing_diagnostics.start(
                request,
                self.exe.clone(),
                self.owner.clone(),
                egress,
                cancel,
            );
        }
        if matches!(method, "routing.diagnosticGet" | "routing.diagnosticCancel") {
            return self.routing_diagnostics.get(method, input);
        }
        if matches!(method, "outbounds.testGet" | "outbounds.testCancel") {
            return self
                .outbound_tests
                .status(method, input, Some(&self.subscriptions));
        }
        if matches!(method, "outbounds.testStart" | "outbounds.testPlanStart") {
            self.resources.require_idle()?;
            let egress = self.probe_egress()?;
            let active = if (input["mode"] == "speed" || input["settings"]["mode"] == "speed")
                && self.core_state == CoreState::Running
            {
                self.control
                    .as_ref()
                    .zip(self.profile.as_ref())
                    .map(|(control, profile)| crate::outbound_tests::ActivePolicy {
                        control: control.clone(),
                        config: Arc::new(profile.config.clone()),
                    })
            } else {
                None
            };
            if method == "outbounds.testPlanStart" {
                return self.outbound_tests.start_planned(
                    input,
                    &self.subscriptions,
                    self.exe.clone(),
                    self.owner.clone(),
                    egress,
                    active,
                );
            }
            return self.outbound_tests.start_input(
                input,
                self.exe.clone(),
                self.owner.clone(),
                egress,
                active,
            );
        }
        if method.starts_with("resources.") {
            let proxy_port = self.subscription_proxy_port().ok();
            self.resources.set_proxy_port(proxy_port);
            if (self.outbound_tests.busy() || self.routing_diagnostics.busy())
                && matches!(
                    command.kind,
                    CommandKind::UpdateResources | CommandKind::ConfigureResources
                )
            {
                return Err(ApiError::new(
                    "BUSY",
                    "Wait for tests to finish before changing resource files.",
                ));
            }
            let mut result = self.resources.handle(method, input)?;
            if result.get("generation").is_some() {
                result = self.resource_status(result);
            }
            return Ok(result);
        }
        if command.requires_idle_resources() {
            self.resources.require_idle()?;
        }
        if method.starts_with("privateForwarding.") {
            return self.private_forwarding.handle(method, input);
        }
        match method {
            "browserTimezone.list" => {
                let _: Empty = params(input)?;
                self.browser_timezone.list()
            }
            "browserTimezone.set" => {
                let mut request: crate::browser_timezone::Edit = params(input)?;
                self.save_timezone(
                    std::mem::take(&mut request.policy),
                    request.probe_job,
                    |policy| {
                        request.policy = policy;
                        self.browser_timezone.edit(request)
                    },
                )
            }
            "browserTimezone.refresh" => {
                let _: Empty = params(input)?;
                self.browser_timezone.refresh()
            }
            "browserTimezone.add" => self.browser_timezone.add(params(input)?),
            "browserTimezone.remove" => self.browser_timezone.remove(params(input)?),
            "companion.timezoneGet" => self.browser_timezone.request(params(input)?, false),
            "companion.timezoneSet" => {
                let mut request: crate::browser_timezone::Input = params(input)?;
                let policy = request.policy.take().ok_or_else(|| {
                    ApiError::new("INVALID_REQUEST", "Missing browser timezone policy.")
                })?;
                self.save_timezone(policy, None, |policy| {
                    request.policy = Some(policy);
                    self.browser_timezone.request(request, true)
                })
            }
            "appProtection.get" => {
                let _: Empty = params(input)?;
                Ok(self.protection.snapshot())
            }
            "appProtection.set" => {
                let request = params(input)?;
                let base = self.exe.parent().unwrap().parent().unwrap().to_path_buf();
                let value = self.protection.set(request, &base)?;
                self.changed("appProtection.changed");
                Ok(value)
            }
            "core.prepareUpgrade" => {
                let _: Empty = params(input)?;
                self.prepare_upgrade()
            }
            "core.stopForUpgrade" => {
                let _: Empty = params(input)?;
                self.retire_for_upgrade()?;
                Ok(self.snapshot())
            }
            "tun.sharing.keep" => {
                let p: crate::tun::sharing::Keep = params(input)?;
                if self.core.is_some() {
                    return Err(ApiError::new(
                        "ICS_RUNNING",
                        "Stop routing before keeping current sharing settings.",
                    ));
                }
                self.tun.sharing_keep(&p.expected_version)?;
                self.recovery.stop()?;
                self.stop_core()?;
                Ok(self.snapshot())
            }
            "tun.sharing.restore" => {
                let _: Empty = params(input)?;
                self.recovery.stop()?;
                self.stop_core()?;
                self.tun.restore_sharing()?;
                Ok(self.snapshot())
            }
            "tun.adapters.get" => {
                let _: Empty = params(input)?;
                self.tun.adapter_inspect()
            }
            "tun.adapters.set" => {
                let value: crate::tun::adapters::Preferences = params(input)?;
                if self.core.is_some() || self.tun.has_capture() {
                    return Err(ApiError::new(
                        "TUN_RUNNING",
                        "Stop routing before changing adapter management.",
                    ));
                }
                self.tun.adapter_set(value)?;
                self.changed("tun.adapters.changed");
                self.tun.adapter_inspect()
            }
            "tun.adapters.remove" => {
                let value: crate::tun::adapters::Remove = params(input)?;
                if self.core.is_some() {
                    return Err(ApiError::new(
                        "TUN_RUNNING",
                        "Stop routing before removing adapters.",
                    ));
                }
                self.tun.adapter_remove(value)?;
                self.changed("tun.adapters.changed");
                self.tun.adapter_inspect()
            }
            "outbounds.interfaces" => {
                let _: Empty = params(input)?;
                let selection = self.outbound_egress();
                Ok(
                    json!({"adapters":self.tun.outbound_interfaces()?, "automatic":selection.as_ref().ok().map(|s| &s.uplink), "captured":self.tun.has_capture(), "loopback":selection.as_ref().ok().map(|s| &s.loopback),
                    "error":selection.err().map(|e| e.message)}),
                )
            }
            "tun.interfaces" => {
                let _: Empty = params(input)?;
                self.tun.interfaces()
            }
            "service.hello" => {
                let _: Empty = params(input)?;
                let mut hello = self.hello();
                hello["capabilities"]
                    .as_array_mut()
                    .unwrap()
                    .push(json!("windows.appProtection"));
                Ok(hello)
            }
            "service.sync" => {
                let _: Empty = params(input)?;
                Ok(self.subscriptions.synchronized(|subscriptions| {
                    json!({"snapshot":self.snapshot(),"profile":self.config_view(),
                        "hello":self.hello(),"subscriptions":subscriptions,"sequence":self.events.sequence()})
                }))
            }
            "startup.set" => {
                let change: crate::startup::Change = params(input)?;
                if change.enabled {
                    if change.expected_revision != self.revision() {
                        return Err(ApiError::new(
                            "REVISION_CONFLICT",
                            "Applied configuration changed. Refresh before enabling startup.",
                        ));
                    }
                    let profile = self.profile.as_ref().ok_or_else(|| {
                        ApiError::new(
                            "NO_CONFIG",
                            "Apply a working configuration before enabling startup.",
                        )
                    })?;
                    crate::tun::validate(&profile.config)?;
                    let projection = self
                        .resources
                        .project_saved(&profile.config, profile.resources.as_ref())?;
                    validate_core(&self.exe, CoreIdentity::LocalService, &projection).map_err(
                        |e| {
                            ApiError::new(
                                "BOOT_CONFIG_INVALID",
                                format!(
                                    "The applied configuration cannot run as LocalService. {}",
                                    e.message
                                ),
                            )
                        },
                    )?;
                }
                self.startup.set(change.enabled)?;
                if !change.enabled {
                    self.recovery.cancel_boot();
                }
                if !change.enabled && self.recovery.boot_pending() {
                    let intent = self.recovery.stop();
                    self.finish_stopped_routing(intent).inspect_err(|error| {
                        self.recovery
                            .retirement_failed(error.clone(), Instant::now());
                    })?;
                }
                self.changed("startup.changed");
                Ok(self.snapshot())
            }
            "service.status" => {
                let _: Empty = params(input)?;
                Ok(self.snapshot())
            }
            "routing.activity" => {
                let _: Empty = params(input)?;
                let mut activity = self
                    .events
                    .routing
                    .activity(&self.events.instance_id, self.statistics.route_rates());
                activity["resolvers"] = self.statistics.resolver_activity();
                Ok(activity)
            }
            "routing.log" => {
                let p: crate::routing_log::Request = params(input)?;
                p.validate()?;
                Ok(self.events.routing.page(
                    &p.filter_id,
                    &self.events.instance_id,
                    p.since.as_deref(),
                ))
            }
            "companion.routes" => {
                let p: wayrill_protocol::companion::Lookup = params(input)?;
                let browser = p.browser;
                let hosts = p.normalized()?;
                // Windows can correct its clock after networking starts. Project uptime
                // onto the same clock as this reply so new requests survive a time sync.
                let now = crate::traffic::timestamp_ms();
                let uptime = wayrill_diagnostics::millis(self.started.elapsed());
                let mut result = self.events.routing.companion_routes(
                    &hosts,
                    browser,
                    &self.events.instance_id,
                    now,
                );
                result["serviceStartedAtMs"] = json!(now.saturating_sub(uptime));
                Ok(result)
            }
            "companion.timezoneStart" | "timezone.probeStart" => {
                let request: wayrill_protocol::companion::TimezoneRequest = params(input)?;
                self.resources.require_idle()?;
                let profile = self.profile.as_ref();
                let source = profile
                    .and_then(|p| p.source_graph.as_ref())
                    .map(ProtectedGraph::open)
                    .transpose()?;
                let preparation = request
                    .selection
                    .as_ref()
                    .map(|selection| {
                        self.subscriptions
                            .timezone_probe(selection, source.as_deref())
                    })
                    .transpose()?;
                let main = if preparation.is_none() {
                    Some(crate::outbound_tests::timezone::input(
                        &profile
                            .ok_or_else(|| {
                                ApiError::new(
                                    "MAIN_UNAVAILABLE",
                                    "Apply a graph with a Main outbound first.",
                                )
                            })?
                            .config,
                        source.as_deref(),
                    )?)
                } else {
                    None
                };
                let revision = self.revision();
                let active = profile
                    .zip(self.control.as_ref())
                    .filter(|_| self.core_state == CoreState::Running)
                    .map(|(profile, control)| crate::outbound_tests::ActivePolicy {
                        control: control.clone(),
                        config: Arc::new(profile.config.clone()),
                    });
                let egress = crate::tun::ProbeEgress::Selected(self.outbound_egress()?);
                let mut result = if let Some(preparation) = preparation {
                    self.outbound_tests.stash_timezone(
                        preparation,
                        self.exe.clone(),
                        self.owner.clone(),
                        egress,
                        active,
                    )?
                } else {
                    self.outbound_tests.start_input(
                        main.as_ref().unwrap().0.clone(),
                        self.exe.clone(),
                        self.owner.clone(),
                        egress,
                        active,
                    )?
                };
                self.outbound_tests.remember_timezone_probe(
                    revision,
                    request.selection,
                    main.as_ref().map(|(_, _, name)| name.clone()),
                );
                result["revision"] = json!(revision);
                if let Some((_, tag, name)) = main {
                    result["outbound"] = json!(tag);
                    result["name"] = json!(name);
                }
                Ok(result)
            }
            "traffic.dns" | "traffic.resetDns" => {
                let request: crate::traffic::DnsRequest = params(input)?;
                self.statistics.dns_statistics(
                    &self.events.instance_id,
                    request,
                    method == "traffic.resetDns",
                )
            }
            "traffic.get" => {
                let _: Empty = params(input)?;
                Ok(self.statistics.snapshot())
            }
            "traffic.endpoints" => {
                let p: EndpointPageInput = params(input)?;
                self.statistics.endpoints(
                    p,
                    self.profile
                        .as_ref()
                        .map(|profile| (profile.revision, &profile.display_names)),
                )
            }
            "traffic.resetPriority" => {
                let _: Empty = params(input)?;
                self.statistics.reset_priority()?;
                self.changed("traffic.resetPriority");
                Ok(self.statistics.snapshot())
            }
            "traffic.reset" => {
                let _: Empty = params(input)?;
                self.statistics.reset()?;
                self.changed("traffic.reset");
                Ok(self.statistics.snapshot())
            }
            "traffic.history" => {
                let _: Empty = params(input)?;
                Ok(self.statistics.history())
            }
            "config.get" => {
                let _: Empty = params(input)?;
                Ok(self.config_view())
            }
            "config.validate" => {
                let p: ConfigInput = params(input)?;
                let config = normalize_config(p.config)?;
                capture::validate(p.capture.as_ref(), &config)?;

                crate::tun::validate(&config)?;
                let projection = self.resources.project(&config)?;
                validate_core(&self.exe, self.identity(), &projection)?;
                require_recovered(&self.profile_path)?;
                self.tun.preflight(&config, p.capture.as_ref())?;
                Ok(
                    json!({"valid":true,"sha256":config_hash(&config),"resourceWarnings":projection.report,"normalization":["Access-file logging disabled; diagnostic output captured by the service."]}),
                )
            }
            "config.apply" => {
                let mut p = self.activation_input(input)?;
                let source = p
                    .source_graph
                    .take()
                    .as_deref()
                    .map(ProtectedGraph::seal)
                    .transpose()?;
                self.save_profile(p, source)?;
                Ok(self.snapshot())
            }
            "config.applyAndStart" | "config.refreshOutbounds" | "config.rebuildRouting" => {
                let p = self.activation_input(input)?;
                if method == "config.refreshOutbounds" {
                    let next = normalize_config(p.config.clone())?;
                    let previous = self.profile.as_ref().ok_or_else(|| {
                        ApiError::new("NO_CONFIG", "No running graph to refresh.")
                    })?;
                    if self.core_state != CoreState::Running
                        || self
                            .core
                            .as_ref()
                            .is_none_or(|core| !matches!(core.exit_code(), Ok(None)))
                    {
                        return Err(ApiError::new(
                            "NOT_RUNNING",
                            "Routing stopped; the updated outbounds remain in the graph draft.",
                        ));
                    }
                    if !crate::live::target_refresh(&previous.config, &next)
                        || serde_json::to_value(&previous.capture).ok()
                            != serde_json::to_value(&p.capture).ok()
                    {
                        return Err(ApiError::new("OUTBOUND_REFRESH_SCOPE","Apply other graph changes explicitly before refreshing running outbounds."));
                    }
                }
                if method == "config.rebuildRouting" {
                    self.rebuild_routing(p)?;
                } else if method == "config.refreshOutbounds" {
                    self.activate(p, ActivationKind::RefreshOutbounds)?;
                } else {
                    self.activate(p, ActivationKind::Apply)?;
                }
                Ok(self.snapshot())
            }
            "core.start" | "core.restart" => {
                let p: Revision = params(input)?;
                if p.revision != self.revision() {
                    return Err(ApiError::new(
                        "REVISION_CONFLICT",
                        "Start requires the current configuration revision.",
                    ));
                }
                require_recovered(&self.profile_path)?;
                let profile = self.profile.clone().ok_or_else(|| {
                    ApiError::new("NO_CONFIG", "Apply a configuration before starting.")
                })?;
                self.recovery
                    .request(crate::recovery::RunIntent::Established)?;
                if method == "core.start"
                    && self.healthy_runtime(&profile.config, profile.capture.as_ref())?
                {
                    self.proxy.check_owned()?;
                    self.recovery.healthy(Instant::now())?;
                    self.routing_ready()?;
                    return Ok(self.snapshot());
                }
                self.activate(
                    ActivateInput {
                        source_graph_token: None,
                        source_graph: None,
                        config: profile.config,
                        capture: profile.capture,
                        display_names: profile.display_names,
                        expected_revision: p.revision,
                    },
                    ActivationKind::Restart,
                )?;
                Ok(self.snapshot())
            }
            "core.stop" => {
                let stop = self.request_stop(params(input)?)?;
                self.finish_stop(stop)?;
                Ok(self.snapshot())
            }
            "windows.describeExecutable" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Description {
                    path: String,
                }
                let request: Description = params(input)?;
                self.attribution_once(
                    "applications.describe",
                    json!({"ownerSid":self.owner,"path":request.path}),
                )
            }
            "windows.loopback.get" => {
                let _: Empty = params(input)?;
                self.attribution_once("loopback.get", json!({"ownerSid":self.owner}))
            }
            "windows.loopback.set" => {
                let p: capture::LoopbackChanges = params(input)?;
                if p.expected_version.len() != 64
                    || !p.expected_version.bytes().all(|b| b.is_ascii_hexdigit())
                    || p.changes.is_empty()
                    || p.changes.len() > 4096
                    || p.changes.iter().any(|c| {
                        c.family.trim().is_empty()
                            || c.family.len() > 256
                            || c.family.chars().any(char::is_control)
                    })
                {
                    return Err(ApiError::new("INVALID_PARAMS", "Invalid loopback changes."));
                }
                self.pool_loopback.authorize_manual(&p.changes)?;
                let result = self.attribution_once("loopback.set",json!({"ownerSid":self.owner,"expectedVersion":p.expected_version,"changes":p.changes}))?;
                self.events.publish(
                    "windows.loopbackChanged",
                    json!({"changed":p.changes.len()}),
                );
                Ok(result)
            }
            "system.capture.get" => {
                let _: Empty = params(input)?;
                let profile = self.profile.as_ref();
                let config = profile.map(|p| &p.config).cloned().unwrap_or(json!({}));
                let mut inputs = crate::system_settings::inputs(&config);
                for input in &mut inputs {
                    let tag = input["tag"].as_str().unwrap_or("");
                    input["label"] = json!(profile
                        .and_then(|p| p.display_names.inbound.get(tag))
                        .cloned()
                        .unwrap_or_else(|| tag.into()));
                }
                Ok(
                    json!({"rows":self.proxy.capture_status()?,"inputs":inputs,"revision":self.revision(),"running":self.core.is_some(),"tun":self.tun.status(),"fakeDns":self.fake_dns_status(),"network":self.network.snapshot()}),
                )
            }
            "system.capture.diagnose" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Diagnose {
                    channel: crate::system_native::Channel,
                }
                let request: Diagnose = params(input)?;
                self.proxy.extras.diagnose(request.channel)
            }
            "system.capture.setScope" => {
                let request: crate::proxy::ScopeChange = params(input)?;
                if self.proxy.switch_scope(request)? {
                    self.changed("system.captureScopeChanged");
                }
                Ok(self.snapshot())
            }
            "system.capture.set" => {
                let request: crate::system_settings::Request = params(input)?;
                if request.mode == "proxy" && self.core.is_none() {
                    return Err(ApiError::new(
                        "INVALID_STATE",
                        "Apply & Start the selected proxy input before using it.",
                    ));
                }
                let profile = self.profile.as_ref();
                let config = profile.map(|p| p.config.clone()).unwrap_or(json!({}));
                self.proxy.set_capture(request, &config)?;
                self.changed("system.captureChanged");
                Ok(self.snapshot())
            }
            "system.capture.clear" | "system.capture.restore" | "system.capture.keepExternal" => {
                let action: crate::system_settings::Action = params(input)?;
                self.proxy
                    .capture_action(&action, method.rsplit('.').next().unwrap())?;
                self.changed("system.captureChanged");
                Ok(self.snapshot())
            }
            "system.capture.restoreAll" => {
                let _: Empty = params(input)?;
                self.proxy.restore_all()?;
                self.changed("system.captureChanged");
                Ok(self.snapshot())
            }
            _ => Err(ApiError::new(
                "METHOD_NOT_FOUND",
                "Unknown or unimplemented service method.",
            )),
        }
    }
    fn identity(&self) -> CoreIdentity<'_> {
        if self.startup.enabled() {
            CoreIdentity::LocalService
        } else {
            CoreIdentity::Owner(&self.owner)
        }
    }
    fn prepare_upgrade(&mut self) -> Result<Value> {
        use crate::upgrade;
        let id = upgrade::transaction(&self.profile_path, &self.owner, &self.events.instance_id)?;
        if let Some(active) = &self.retiring_for {
            if active.transaction_id != id {
                return Err(ApiError::new(
                    "UPGRADE_STATE",
                    "Another installation is in progress.",
                ));
            }
            active.verify_profile(&self.profile_path)?;
        } else {
            self.proxy.check_owned()?;
            let intent = upgrade::Intent::capture(
                &self.profile_path,
                &self.owner,
                self.revision(),
                id.clone(),
                self.core.is_some() || self.recovery.wants_running(),
                self.recovery.boot_pending(),
                self.proxy.requests()?,
            )?;
            // A crash on either side of retirement resumes exactly this intent.
            storage::write(&upgrade::path(&self.profile_path), &intent)?;
            self.retire_for_upgrade()?;
            intent.verify_profile(&self.profile_path)?;
            self.retiring_for = Some(intent);
        }
        Ok(json!({"transactionId":id,"revision":self.revision()}))
    }

    fn retire_for_upgrade(&mut self) -> Result<()> {
        self.events.receipts.stop_pending_routing();
        // Unlike explicit Stop, installer retirement must not release
        // applications between stopping this service and its successor.
        if self.core.is_some() || self.recovery.wants_running() || self.protection.armed() {
            if self.protection.enabled() {
                self.progress(crate::lifecycle::Stage::ProtectApps);
            }
            self.protection.arm(crate::app_protection::Phase::Upgrade)?;
        }
        self.subscriptions.stop_replacements();
        self.recovery.stop()?;
        self.upgrade_retry_at = None;
        self.network.cancel();
        self.stop_core()
    }

    pub fn resume_upgrade(&mut self) -> bool {
        use crate::upgrade::{Handoff, Progress, Receipt};
        self.upgrade_retry_at = None;
        let raw = match crate::upgrade::load(&self.profile_path) {
            Ok(None | Some(Handoff::Progress(Progress::Completed { .. }))) => return false,
            Ok(Some(
                Handoff::Prepared(intent) | Handoff::Progress(Progress::Retrying { intent, .. }),
            )) => intent,
            Err(error) => {
                self.last_error = Some(error);
                self.upgrade_retry_at = Some(Instant::now() + Duration::from_secs(30));
                return true;
            }
        };
        let id = raw["transactionId"].as_str().unwrap_or("").to_owned();
        self.begin_progress(crate::lifecycle::Operation::Start);
        let mut profile_needs_replacement = false;
        let mut profile_rejected_while_stopped = false;
        let mut result = (|| {
            // Keep the handoff until every scope is restored. Its version/CAS
            // checks remain authoritative across failed starts and service exits.
            let intent = crate::upgrade::validate(
                raw.clone(),
                &self.owner,
                self.revision(),
                &self.profile_path,
            )?;
            let run = intent.routing(self.startup.enabled(), self.recovery.established());
            let canceled_boot = run.is_none() && intent.boot_pending;
            if canceled_boot && self.recovery.boot_pending() {
                self.recovery.stop()?;
            }
            if let Some(error) = &self.profile_recovery {
                if let Some(run) = run {
                    if !self.recovery.wants_running() {
                        self.recovery.request(run)?;
                    }
                } else {
                    profile_rejected_while_stopped = !self.recovery.retain_assignments();
                }
                profile_needs_replacement = true;
                return Err(error.clone());
            }
            self.tun.finish_retirement()?;
            self.proxy.check_owned()?;
            let mut requests = intent.settings;
            if canceled_boot {
                requests.retain(|request| request.mode != "proxy");
            }
            let settings = crate::upgrade::remaining(requests, &self.proxy.requests()?)?;
            if let Some(run) = run {
                if !self.recovery.wants_running() {
                    self.recovery.request(run)?;
                }
                let profile = self.profile.as_mut().ok_or_else(|| {
                    ApiError::new("NO_CONFIG", "The upgrade's applied profile is unavailable.")
                })?;
                self.proxy.preflight_requests(&settings, &profile.config)?;
                let projection = if profile.resources.is_some() {
                    self.resources
                        .project_saved(&profile.config, profile.resources.as_ref())?
                } else {
                    let (view, projection) =
                        self.resources.prepare_view(&profile.config, None, false)?;
                    profile.resources = view;
                    projection
                };
                validate_core(&self.exe, self.identity(), &projection)?;
                self.start_core()?;
            }
            let profile = self.profile.as_ref();
            let config = profile.map(|p| p.config.clone()).unwrap_or(json!({}));
            for request in settings {
                if request.mode == "proxy" && self.core.is_none() {
                    return Err(ApiError::new(
                        "UPGRADE_STATE",
                        "A stopped core cannot reclaim a manual proxy.",
                    ));
                }
                // Preserve the exact post-stop versions. An external edit
                // during installation must fail rather than be overwritten.
                self.proxy.set_capture(request, &config)?;
            }
            self.routing_ready()?;
            if run.is_some() {
                self.recovery.healthy(Instant::now())?;
            } else {
                self.core_state = CoreState::Stopped;
                self.health_fault = None;
            }
            Ok::<(), ApiError>(())
        })();
        let mut retired = false;
        if let Err(error) = &mut result {
            // An incompatible profile needs replacement, but an upgrade of
            // already stopped routing must not start blocking protected apps.
            let retirement = if profile_rejected_while_stopped {
                Retirement::Stop(SharingExit::Suspend)
            } else {
                Retirement::Fault(Fault::Core)
            };
            if let Err(recovery) = self.retire_core(retirement) {
                error
                    .message
                    .push_str(&format!(" Recovery remains pending: {}", recovery.message));
            } else {
                retired = true;
            }
            self.recovery.fail(error.clone(), Instant::now());
            self.last_error = Some(error.clone());
            if self.core.is_none() {
                self.core_state = if self.profile_recovery.is_some() {
                    CoreState::Stopped
                } else {
                    CoreState::Failed
                };
            }
        }
        let receipt = Receipt {
            transaction_id: id,
            service_version: env!("CARGO_PKG_VERSION").into(),
            ok: result.is_ok(),
            error: result.err(),
            core: self.core_state,
            revision: self.revision(),
        };
        let phase = if receipt.ok || (profile_needs_replacement && retired) {
            Progress::Completed { result: receipt }
        } else {
            self.upgrade_retry_at = Some(Instant::now() + Duration::from_secs(30));
            Progress::Retrying {
                intent: raw,
                result: receipt,
            }
        };
        // Replacing the pending intent is the commit. A crash before it leaves
        // an intent to resume, and a crash after it leaves the installer's receipt.
        if let Err(error) = storage::write(&crate::upgrade::path(&self.profile_path), &phase) {
            self.last_error = Some(error);
            self.upgrade_retry_at = Some(Instant::now() + Duration::from_secs(30));
        } else {
            match phase {
                Progress::Completed { result } => {
                    self.last_error = result.error.clone();
                    // The pending handoff authenticates the original file bytes.
                    // The committed receipt makes it safe to update the format.
                    if result.ok {
                        try_preserve_rollback_format(&self.profile_path, self.profile.as_ref());
                    }
                    self.events.publish("upgrade.completed", json!(result));
                }
                Progress::Retrying { result, .. } => {
                    self.events.publish("upgrade.retrying", json!(result));
                }
            }
        }
        self.end_progress();
        true
    }
    pub fn resume_routing(&mut self) {
        self.retry_routing();
    }
    pub fn system_resumed(&mut self) {
        if self.shutting_down || self.protection.upgrading() || !self.recovery.wants_running() {
            return;
        }
        crate::diagnostics::log(
            "runtime",
            "info",
            "Windows resumed. Checking routing readiness.",
        );
        self.recovery.system_resumed(Instant::now());
        if self.core_state == CoreState::Running {
            self.network.system_resumed();
        }
    }
    fn finish_stopped_routing(&mut self, intent: Result<()>) -> Result<()> {
        // An interrupted Stop can still have a live router if recording the
        // handback failed. Retry that intent through the same ordered shutdown.
        let retirement = match self.tun.pending_retirement() {
            Some(sharing @ (SharingExit::Native | SharingExit::Disable)) => self
                .tun
                .request_sharing_handback(sharing)
                .and_then(|()| self.stop_core_with_sharing(sharing)),
            _ => self.stop_core(),
        };
        let mut cleanup = Cleanup::default();
        cleanup.record("cancel automatic recovery", intent);
        cleanup.record("retire routing", retirement);
        cleanup.finish()
    }
    fn retry_routing(&mut self) {
        let now = Instant::now();
        if self.shutting_down || self.protection.upgrading() {
            return;
        }
        if let Some(at) = self.upgrade_retry_at {
            if now >= at {
                self.resume_upgrade();
            }
            return;
        }
        if !self.recovery.due(now) {
            return;
        }
        let intent = self
            .recovery
            .reconcile_intent(now, self.startup.enabled())
            .and_then(|()| {
                if !self.startup.enabled() && self.recovery.boot_pending() {
                    // The preference may have been saved just before the service
                    // exited, leaving cancellation to this instance.
                    self.recovery.stop()?;
                }
                Ok(())
            });
        if let Err(error) = intent {
            self.last_error = Some(error);
            self.changed("recovery.waiting");
            return;
        }
        let checkpoint = self.profile_path.with_file_name("activation-rollback.json");
        // Recheck a blocked native uplink without touching the profile, TUN
        // adapters or Windows settings. A pending inverse takes precedence.
        let uplink_error = self.recovery.recheck_uplink(now, || {
            if self.profile_recovery.is_some()
                || checkpoint.exists()
                || self.tun.pending_retirement().is_some()
            {
                return Ok(());
            }
            self.profile.as_ref().map_or(Ok(()), |profile| {
                self.tun
                    .check_uplinks(&profile.config, profile.capture.as_ref())
            })
        });
        if let Some(error) = uplink_error {
            let changed = self.core_state != CoreState::Failed
                || self.last_error.as_ref().is_none_or(|previous| {
                    previous.code != error.code || previous.message != error.message
                });
            self.core_state = CoreState::Failed;
            self.last_error = Some(error);
            if changed {
                self.changed("recovery.waiting");
            }
            return;
        }
        self.begin_progress(crate::lifecycle::Operation::Start);
        if let Some(progress) = &mut self.lifecycle {
            progress.recover();
        }
        self.changed("recovery.attempting");
        let boot_start = self.recovery.boot_pending();
        let restoring_running = self.recovery.wants_running();
        let result = (|| {
            if !restoring_running {
                let intent = self.recovery.persist_stop();
                return self.finish_stopped_routing(intent);
            }
            // Cleanup belongs to the prior transition. Finish it even when a
            // disabled-sharing/invalid-new-plan guard will prohibit activation.
            self.tun.finish_retirement()?;
            if let Some(error) = &self.profile_recovery {
                if error.code != "ACTIVATION_RECOVERY_FAILED" {
                    return Err(error.clone());
                }
            }
            if checkpoint.exists() {
                // Keep a healthy capture barrier while replacing an uncertain
                // main-core table/handler update. A failed retention proof still
                // requires the existing ownership-guarded retirement path.
                let retain = self.profile.as_ref().is_some_and(|profile| {
                    self.tun
                        .can_replace(&profile.config, profile.capture.as_ref())
                        .unwrap_or(false)
                });
                self.retire_core(Retirement::Replace(
                    if retain {
                        RestartMode::PreserveNetwork
                    } else {
                        RestartMode::Reconfigure
                    },
                    SharingExit::Suspend,
                ))?;
                self.recover_activation_checkpoint()?;
            }
            let profile = self.profile.clone().ok_or_else(|| {
                self.profile_recovery.clone().unwrap_or_else(|| {
                    ApiError::new(
                        "NO_CONFIG",
                        "No applied configuration is available for recovery.",
                    )
                })
            })?;
            if profile
                .capture
                .as_ref()
                .is_some_and(|p| p.tun_sharing.is_some())
                && self.tun.sharing_intent() == crate::tun::sharing::NativeIntent::Disabled
            {
                return Err(ApiError::new(
                    "ICS_DISABLED",
                    "Internet sharing was disabled. Enable ICS TUN and Apply to resume sharing.",
                ));
            }
            self.activate(
                ActivateInput {
                    source_graph_token: None,
                    source_graph: None,
                    config: profile.config,
                    capture: profile.capture,
                    display_names: profile.display_names,
                    expected_revision: profile.revision,
                },
                ActivationKind::Recover,
            )
        })();
        if boot_start {
            self.startup.attempted(&result);
        }
        if let Err(error) = &result {
            self.core_state = CoreState::Failed;
            self.last_error = Some(error.clone());
            if restoring_running {
                self.recovery.fail(error.clone(), Instant::now());
            } else {
                self.recovery
                    .retirement_failed(error.clone(), Instant::now());
            }
        } else if !restoring_running {
            self.recovery.stopped();
        }
        self.end_progress();
        self.changed(if result.is_ok() {
            "recovery.completed"
        } else {
            "recovery.waiting"
        });
    }
    fn needs_capture_retirement_to_resolve(&self, config: &Value) -> Result<bool> {
        // A stopped router cannot carry fresh native DNS through remaining capture.
        let router_alive = self
            .core
            .as_ref()
            .is_some_and(|core| matches!(core.exit_code(), Ok(None)));
        Ok(!router_alive && self.tun.has_capture() && crate::tun::needs_bootstrap(config)?)
    }
    fn healthy_runtime(&mut self, config: &Value, capture: Option<&Plan>) -> Result<bool> {
        if self.core_state != CoreState::Running
            || self.core_resource_generation != self.resources.generation()
            || !self
                .core
                .as_ref()
                .is_some_and(|c| matches!(c.exit_code(), Ok(None)))
        {
            return Ok(false);
        }
        if self
            .fake_dns
            .as_ref()
            .is_some_and(|pool| pool.check().is_err())
        {
            return Ok(false);
        }
        if config["inbounds"]
            .as_array()
            .is_some_and(|a| a.iter().any(|i| i["protocol"] == "tun"))
        {
            self.tun.can_keep_running(config, capture)
        } else {
            self.tun.poll()?;
            Ok(true)
        }
    }
    /// Pool journals the exact sealed source before applying. Its identity
    /// becomes visible only with a committed profile, including a verified
    /// running graph that needs no Xray change.
    pub(crate) fn apply_pool(
        &mut self,
        start: bool,
        input: Value,
        source: ProtectedGraph,
    ) -> Result<()> {
        let command = if start {
            "config.applyAndStart"
        } else {
            "config.apply"
        };
        self.execute_command(command.into(), None, |kernel| {
            kernel.resources.require_idle()?;
            let p = params(input)?;
            if start {
                kernel.activate_prepared(p, ActivationKind::Apply, Some(source))?;
            } else {
                kernel.save_profile(p, Some(source))?;
            }
            Ok(Value::Null)
        })
        .map(drop)
    }

    fn save_profile(
        &mut self,
        p: ActivateInput,
        source_graph: Option<ProtectedGraph>,
    ) -> Result<()> {
        if p.expected_revision != self.revision() {
            return Err(ApiError::new(
                "REVISION_CONFLICT",
                "Configuration changed. Fetch config.get before applying.",
            ));
        }
        if self.core.is_some() {
            return Err(ApiError::new(
                "BUSY",
                "Stop Xray before applying a different configuration.",
            ));
        }
        let config = normalize_config(p.config)?;
        p.display_names.validate(&config)?;
        capture::validate(p.capture.as_ref(), &config)?;

        crate::tun::validate(&config)?;
        require_recovered(&self.profile_path)?;
        let (resources, projection) = self.resources.prepare_view(
            &config,
            self.profile.as_ref().and_then(|p| p.resources.as_ref()),
            false,
        )?;
        validate_core(&self.exe, self.identity(), &projection)?;
        self.tun.preflight(&config, p.capture.as_ref())?;
        let profile = Profile {
            resources,
            source_graph,
            owner_sid: self.owner.clone(),
            revision: advance_revision(self.revision())?,
            hash: profile_hash(&config, p.capture.as_ref()),
            capture: p.capture,
            display_names: p.display_names,
            config,
        };
        self.recovery.stop()?;
        storage::write(&self.profile_path, &profile)?;
        self.network.cancel();
        self.profile = Some(profile);
        self.resource_issues = projection.report;
        self.resource_issues_generation = self.resources.generation();
        self.profile_recovery = None;
        self.last_error = None;
        self.changed("config.applied");
        Ok(())
    }

    fn activate(&mut self, mut p: ActivateInput, kind: ActivationKind) -> Result<()> {
        let previous = self.profile.as_ref().and_then(|p| p.source_graph.as_ref());
        let source = match p.source_graph.take() {
            Some(source) if previous.and_then(|g| g.open().ok()).as_ref() == Some(&source) => {
                previous.cloned()
            }
            Some(source) => Some(ProtectedGraph::seal(&source)?),
            None => None,
        };
        self.activate_prepared(p, kind, source)
    }
    fn activate_prepared(
        &mut self,
        mut p: ActivateInput,
        kind: ActivationKind,
        source_graph: Option<ProtectedGraph>,
    ) -> Result<()> {
        if self.retiring_for.is_some() || self.protection.upgrading() {
            return Err(ApiError::new(
                "UPGRADE_IN_PROGRESS",
                "Routing is paused for the Wayrill update.",
            ));
        }
        if p.expected_revision != self.revision() {
            return Err(ApiError::new(
                "REVISION_CONFLICT",
                "Configuration changed. Refresh before Apply & Start.",
            ));
        }
        require_recovered(&self.profile_path)?;
        p.config = normalize_config(p.config)?;
        let config = &p.config;
        if kind.can_reuse_runtime()
            && self.profile.as_ref().is_some_and(|old| {
                old.hash == profile_hash(config, p.capture.as_ref())
                    && serde_json::to_value(&old.display_names).ok()
                        == serde_json::to_value(&p.display_names).ok()
            })
            && self.healthy_runtime(config, p.capture.as_ref())?
        {
            self.proxy.check_owned()?;
            self.recovery.healthy(Instant::now())?;
            self.routing_ready()?;
            let previous = self.profile.as_ref().and_then(|p| p.source_graph.as_ref());
            if source_graph
                .as_ref()
                .is_some_and(|source| previous.is_none_or(|old| old.hash != source.hash))
            {
                let mut updated = self.profile.clone().unwrap();
                updated.source_graph = source_graph;
                storage::write(&self.profile_path, &updated)?;
                self.profile = Some(updated);
            }
            return Ok(());
        }
        p.display_names.validate(config)?;
        capture::validate(p.capture.as_ref(), config)?;

        let capture_settings = self.proxy.requests()?;
        self.proxy.preflight_requests(&capture_settings, config)?;
        let result = crate::activation::execute(&mut KernelActivation::new(
            self,
            p,
            source_graph,
            capture_settings,
            kind,
        ));
        if let Err(error) = result {
            if error.code == "ACTIVATION_RECOVERY_FAILED" {
                self.profile_recovery = Some(error.clone());
                self.last_error = Some(error.clone());
            }
            if self.core_state != CoreState::Running || error.code == "ACTIVATION_RECOVERY_FAILED" {
                if self.recovery.wants_running() {
                    self.recovery.fail(error.clone(), Instant::now());
                } else if error.code == "ACTIVATION_RECOVERY_FAILED" {
                    self.recovery
                        .retirement_failed(error.clone(), Instant::now());
                }
            }
            return Err(error);
        }
        self.recovery.healthy(Instant::now())?;
        Ok(())
    }
    fn rebuild_routing(&mut self, mut input: ActivateInput) -> Result<()> {
        use std::{fs, os::windows::fs::OpenOptionsExt};

        if input.expected_revision != self.revision() {
            return Err(ApiError::new(
                "REVISION_CONFLICT",
                "The applied graph changed. Refresh before rebuilding routing.",
            ));
        }
        self.progress(crate::lifecycle::Stage::Validate);
        input.config = normalize_config(input.config)?;
        input.display_names.validate(&input.config)?;
        capture::validate(input.capture.as_ref(), &input.config)?;
        crate::tun::validate(&input.config)?;
        let projection = self.resources.project(&input.config)?;
        validate_core(&self.exe, self.identity(), &projection)?;

        let data = self.profile_path.parent().unwrap().to_path_buf();
        let installer_busy = || {
            ApiError::new(
                "INSTALLER_BUSY",
                "Finish Wayrill installation or installer recovery before rebuilding routing.",
            )
        };
        let _installer = fs::OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .share_mode(0)
            .open(data.join("installer-recovery.lock"))
            .map_err(|e| {
                if e.raw_os_error() == Some(32) {
                    installer_busy()
                } else {
                    ApiError::io("Lock installer recovery", e)
                }
            })?;
        if data
            .join("installer-recovery/state.json")
            .try_exists()
            .map_err(|e| ApiError::io("Check installer recovery", e))?
        {
            return Err(installer_busy());
        }
        let checkpoint = data.join("activation-rollback.json");
        let mut revision_floor = self.revision();
        let backup = data.join(format!("routing-recovery-{}", crate::tun::random_id()?));
        fs::create_dir(&backup)
            .map_err(|e| ApiError::io("Create protected routing recovery backup", e))?;
        for name in [
            "profile.json",
            "revision-floor.json",
            "activation-rollback.json",
            "upgrade-resume.json",
            "routing-intent.json",
            "tun-sharing-barrier.json",
            "tun-sharing-lease.json",
            "app-protection.json",
        ] {
            match fs::read(data.join(name)) {
                Ok(bytes) => {
                    if matches!(name, "profile.json" | "activation-rollback.json") {
                        if let Ok(record) = serde_json::from_slice::<Value>(&bytes) {
                            let revision = if name == "profile.json" {
                                &record["revision"]
                            } else {
                                &record["nextRevision"]
                            };
                            revision_floor =
                                revision_floor.max(revision.as_u64().unwrap_or_default());
                        }
                    }
                    storage::write_bytes(&backup.join(name), &bytes)?;
                }
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(ApiError::io("Back up protected routing state", error)),
            }
        }
        advance_revision(advance_revision(revision_floor)?)?;
        self.events.receipts.stop_pending_routing();
        self.subscriptions.stop_replacements();
        self.network.cancel();
        self.recovery.stop()?;
        storage::remove(&crate::upgrade::path(&self.profile_path))?;
        self.upgrade_retry_at = None;
        let result = (|| {
            // Keep native sharing suspended. The selected graph installs its
            // own forwarding boundary if it uses ICS TUN.
            self.retire_core(Retirement::Rebuild)?;
            self.proxy.retire_incompatible_bindings(&input.config)?;
            if let Some(profile) = &mut self.profile {
                if profile.revision < revision_floor {
                    let mut previous = profile.clone();
                    previous.revision = revision_floor;
                    storage::write(&self.profile_path, &previous)?;
                    *profile = previous;
                }
            } else {
                storage::write(&data.join("revision-floor.json"), &revision_floor)?;
            }
            self.empty_revision = revision_floor;
            storage::remove(&checkpoint)?;
            if self.profile.is_some()
                && self
                    .profile_recovery
                    .as_ref()
                    .is_some_and(|error| error.code == "ACTIVATION_RECOVERY_FAILED")
            {
                self.profile_recovery = None;
            }
            // Keep the applied profile until the replacement passes preflight.
            // A failed rebuild must leave it stopped and available to the owner.
            input.expected_revision = revision_floor;
            self.activate(input, ActivationKind::Rebuild)
        })();
        result.map_err(|error| {
            if self.core.is_none() {
                Cleanup::after_failure(
                    error,
                    "restore Windows proxy settings",
                    self.proxy.restore_all(),
                )
            } else {
                error
            }
        })
    }
    fn start_core(&mut self) -> Result<()> {
        if self.core.is_some() {
            return Ok(());
        }
        let hosts = if let Some(profile) = &self.profile {
            let config = self.network.configuration(&profile.config)?;
            self.tun.preflight(&config, profile.capture.as_ref())?;
            let projected = self
                .resources
                .project_saved(&profile.config, profile.resources.as_ref())?;
            if self.needs_capture_retirement_to_resolve(&projected.config)? {
                self.retire_core(Retirement::Replace(
                    RestartMode::Rebootstrap,
                    SharingExit::Suspend,
                ))?;
                None
            } else {
                self.progress(crate::lifecycle::Stage::Resolve);
                crate::tun::bootstrap_hosts(&projected.config)?
            }
        } else {
            None
        };
        self.start_core_with_hosts(hosts)
    }
    fn start_core_with_hosts(&mut self, bootstrap_hosts: Option<Value>) -> Result<()> {
        self.start_core_with_adapter(bootstrap_hosts, None)
    }
    fn start_core_with_adapter(
        &mut self,
        bootstrap_hosts: Option<Value>,
        retained: Option<crate::tun::RetainedAdapter>,
    ) -> Result<()> {
        self.start_core_with_runtime(bootstrap_hosts, retained, RestartMode::Reconfigure)
    }
    fn start_core_with_runtime(
        &mut self,
        bootstrap_hosts: Option<Value>,
        retained: Option<crate::tun::RetainedAdapter>,
        mode: RestartMode,
    ) -> Result<()> {
        self.protection
            .arm(crate::app_protection::Phase::Recovery)?;
        self.start_core_without_app_barrier(bootstrap_hosts, retained, mode)
    }
    fn start_core_without_app_barrier(
        &mut self,
        bootstrap_hosts: Option<Value>,
        retained: Option<crate::tun::RetainedAdapter>,
        mode: RestartMode,
    ) -> Result<()> {
        let mut retained = retained;
        let result = retry_private_listener(|attempt| {
            if attempt > 0 {
                self.events
                    .publish("core.privateListenerRetry", json!({"attempt":attempt + 1}));
            }
            self.start_core_attempt(bootstrap_hosts.clone(), &mut retained, mode)
        });
        if let Err(error) = &result {
            if self.core_state == CoreState::Starting {
                self.core_state = CoreState::Failed;
                self.last_error = Some(error.clone());
                self.changed("core.state");
            }
        }
        result
    }
    fn runtime_projection(
        &self,
        config: &Value,
        names: &DisplayNames,
        generation: u64,
        revision: u64,
    ) -> Result<(Value, Option<crate::routing_log::Session>)> {
        let mut runtime = self.network.configuration(config)?;
        crate::traffic::instrument_resolvers(&mut runtime);
        let session = crate::routing_log::instrument(&mut runtime, names, generation, revision);
        Ok((runtime, session))
    }

    fn start_core_attempt(
        &mut self,
        bootstrap_hosts: Option<Value>,
        retained: &mut Option<crate::tun::RetainedAdapter>,
        mode: RestartMode,
    ) -> Result<()> {
        if self.core.is_some() {
            return Ok(());
        }
        let profile = self.profile.clone().ok_or_else(|| {
            ApiError::new(
                "NO_CONFIG",
                "Validate and apply a complete configuration first.",
            )
        })?;
        self.progress(crate::lifecycle::Stage::Prepare);

        if mode == RestartMode::PreserveNetwork {
            self.tun.rename(&profile.config, profile.capture.as_ref())?;
        }
        let projection = self
            .resources
            .project_saved(&profile.config, profile.resources.as_ref())?;
        let (network_config, mut routing_log) = self.runtime_projection(
            &projection.config,
            &profile.display_names,
            self.generation + 1,
            profile.revision,
        )?;
        self.tun
            .preflight(&network_config, profile.capture.as_ref())?;
        // A main-core failure can retain healthy capture. Release our old TUN
        // before selecting the next uplink; otherwise its own split routes win.
        if mode != RestartMode::PreserveNetwork {
            self.tun.retire(
                if profile.capture.as_ref().is_some_and(|p| p.sharing_disabled) {
                    SharingExit::Disable
                } else {
                    SharingExit::Suspend
                },
            )?;
        }
        let mut runtime_config = network_config;
        if let Some(hosts) = &bootstrap_hosts {
            if !runtime_config["dns"].is_object() {
                runtime_config["dns"] = json!({});
            }
            // Rollback hosts can predate a DAT update. Keep resolved addresses
            // without reinserting now-unavailable selectors.
            let projected = self
                .resources
                .project_fragment(&json!({"dns":{"hosts":hosts}}), profile.resources.as_ref())?;
            runtime_config["dns"]["hosts"] = projected.config["dns"]["hosts"].clone();
        }
        let fake_dns = crate::fakedns::prepare(
            self.fake_dns.as_ref(),
            &runtime_config,
            self.exe.parent().unwrap().parent().unwrap(),
            if self.startup.enabled() {
                CoreIdentity::LocalService
            } else {
                CoreIdentity::Owner(&self.owner)
            },
        )?;
        if let Some(pool) = &fake_dns {
            pool.instrument(&mut runtime_config)?;
        }
        self.progress(crate::lifecycle::Stage::Resolve);
        let client_rules = crate::tun::take_routes(
            &mut runtime_config,
            profile.capture.as_ref(),
            routing_log.as_mut(),
        )?;
        let mut tun_plan = crate::tun::prepare_with_applications(
            &runtime_config,
            fake_dns.is_some(),
            profile.capture.as_ref(),
            retained.as_ref().map(|r| r.index()).or_else(|| {
                (mode == RestartMode::PreserveNetwork)
                    .then(|| self.tun.owned_host_index())
                    .flatten()
            }),
        )?;
        let uplinks =
            crate::tun::network::PreparedUplinks::new(&profile.config, tun_plan.as_ref())?;
        self.direct_egress = None;
        if tun_plan.is_none() && crate::tun::needs_direct_binding(&runtime_config) {
            let selection = self.tun.outbound_egress()?;
            selection.bind(&mut runtime_config)?;
            self.direct_egress = Some(selection);
        }
        let loopback = crate::tun::loopback_interface()?;
        let main = tun_plan
            .as_mut()
            .map(|plan| &mut plan.main)
            .unwrap_or(&mut runtime_config);
        let policy = crate::loopback::Policy::bind(main, &loopback)?;
        let mut bridge = Bridge::new(main)?.with_outbound_sources(policy.counter_sources());
        if routing_log.is_some() {
            crate::routing_log::enable(std::sync::Arc::make_mut(&mut bridge.config));
        }
        // The reserved resolver and other private scopes form a stable prefix.
        let mut control = crate::live::Control::new(&bridge.config)?;
        control.assets = Some(projection.assets.clone());
        control.commit(control.routing(client_rules));
        crate::loopback::check_size(&control.config)?;
        if let Some(plan) = &mut tun_plan {
            plan.release_resolver();
        }
        bridge.config = control.config.clone();
        let listeners = tcp_listeners(&bridge.config);
        let endpoints = listener_endpoints(&bridge.config);
        for &endpoint in &endpoints {
            check_endpoint(endpoint)?;
        }
        self.generation += 1;
        self.events.routing.begin(routing_log);
        self.core_state = CoreState::Starting;
        self.changed("core.state");
        let result = (|| {
            self.progress(crate::lifecycle::Stage::StartCore);
            let router = self
                .tun
                .prepare_router(tun_plan.as_mut(), mode == RestartMode::PreserveNetwork)?;
            let core = crate::native::spawn_routing(
                &self.exe,
                self.identity(),
                &bridge.config,
                crate::native::Role::Routing {
                    assets: &projection.assets,
                    dns: crate::native::DnsIpc {
                        fakedns: fake_dns.as_ref().map(|p| p.endpoint()),
                        resolver_auth: tun_plan.as_ref().and_then(crate::tun::Plan::resolver_auth),
                    },
                    events: self.events.clone(),
                    generation: self.generation,
                    router: router.as_ref(),
                },
            )?;
            self.progress(crate::lifecycle::Stage::WaitCore);
            let now = Instant::now();
            let until = now + crate::native::XRAY_CONFIG_LOAD_TIMEOUT;
            let ready_after = now + Duration::from_millis(300);
            loop {
                if let Some(code) = core.exit_code()? {
                    let detail = core.lines.lock().unwrap().join("");
                    let failure =
                        if private_listener_failure(&bridge.config, &profile.config, &detail) {
                            "PRIVATE_LISTENER_RETRY"
                        } else {
                            "XRAY_START_FAILED"
                        };
                    return Err(ApiError::new(
                        failure,
                        format!("Xray exited during startup (code {code}). {detail}"),
                    ));
                }
                if Instant::now() >= ready_after
                    && listeners
                        .iter()
                        .all(|a| TcpStream::connect_timeout(a, Duration::from_millis(100)).is_ok())
                    && {
                        let owned = crate::sockets::listeners()?;
                        endpoints.iter().all(|endpoint| {
                            owned
                                .iter()
                                .any(|row| row.pid == core.pid && row.endpoint.overlaps(*endpoint))
                        })
                    }
                {
                    // Listener ownership proves startup even if the user disabled
                    // the warning log that normally announces Xray readiness.
                    core.mark_started();
                    if let Some(plan) = tun_plan.take() {
                        self.progress(
                            if profile
                                .capture
                                .as_ref()
                                .is_some_and(|p| p.tun_sharing.is_some())
                            {
                                crate::lifecycle::Stage::StartSharing
                            } else {
                                crate::lifecycle::Stage::StartTun
                            },
                        );
                        if mode == RestartMode::PreserveNetwork {
                            self.tun.replace(
                                &self.exe,
                                plan,
                                self.events.clone(),
                                self.generation,
                            )?;
                        } else {
                            self.tun.start(
                                &self.exe,
                                plan,
                                self.events.clone(),
                                self.generation,
                                retained.take(),
                            )?;
                        }
                    }
                    self.tun.resume_sharing()?;
                    self.network.activated(uplinks);
                    return Ok(core);
                }
                if Instant::now() >= until {
                    return Err(ApiError::new(
                        "TIMEOUT",
                        "Xray listeners did not become ready.",
                    ));
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        })();
        match result {
            Ok(core) => {
                self.statistics
                    .begin(self.generation, profile.revision, &profile.config);
                if let Some(tag) = policy.local_counter_tag() {
                    self.statistics.include_outbound(tag);
                }
                self.statistics_bridge = Some(bridge);
                self.control = Some(control);
                self.core_resource_generation = profile
                    .resources
                    .as_ref()
                    .map_or_else(|| self.resources.generation(), |v| v.generation);
                self.resource_issues = projection.report;
                self.resource_issues_generation = self.core_resource_generation;
                self.core = Some(core);
                self.fake_dns = fake_dns;
                self.core_state = CoreState::Running;
                self.health_fault = None;
                self.last_error = None;
                self.changed("core.state");
                Ok(())
            }
            Err(error) => {
                self.events.routing.stop();
                // This marker is emitted only before main-core readiness: no
                // TUN/ICS cutover has occurred. Reallocate our private endpoints
                // without resetting a retained adapter or published authority.
                if error.code == "PRIVATE_LISTENER_RETRY" {
                    return Err(error);
                }
                if mode != RestartMode::PreserveNetwork {
                    let cleanup = self.tun.retire(SharingExit::Suspend);
                    let error = Cleanup::after_failure(error, "candidate TUN retirement", cleanup);
                    self.core_state = CoreState::Failed;
                    self.last_error = Some(error.clone());
                    self.changed("core.state");
                    return Err(error);
                }
                self.core_state = CoreState::Failed;
                self.last_error = Some(error.clone());
                self.changed("core.state");
                Err(error)
            }
        }
    }
    fn stop_core(&mut self) -> Result<()> {
        self.stop_core_with_sharing(SharingExit::Suspend)
    }
    fn stop_core_with_sharing(&mut self, sharing: SharingExit) -> Result<()> {
        let sharing = if self
            .profile
            .as_ref()
            .and_then(|p| p.capture.as_ref())
            .is_some_and(|p| p.sharing_disabled)
        {
            SharingExit::Disable
        } else {
            sharing
        };
        self.retire_core(Retirement::Stop(sharing))?;
        self.recover_activation_checkpoint()
    }
    fn recover_activation_checkpoint(&mut self) -> Result<()> {
        let revision = self.revision();
        if let Some(recovered) =
            recover_checkpoint(&self.profile_path, &self.owner, revision, || {
                self.recovery.stop()
            })?
        {
            (self.profile, self.empty_revision, self.profile_recovery) = recovered;
            self.changed("config.recovered");
        }
        Ok(())
    }
    fn routing_ready(&mut self) -> Result<()> {
        let capture = if self.core_state == CoreState::Running {
            self.tun.protection_capture()?
        } else {
            None
        };
        self.protection.ready(capture)
    }
    fn retire_core(&mut self, intent: Retirement) -> Result<()> {
        if intent.arm_app_protection() {
            if self.protection.enabled() {
                self.progress(crate::lifecycle::Stage::ProtectApps);
            }
            let phase = match intent {
                Retirement::Fault(_) | Retirement::Resume(..) => {
                    crate::app_protection::Phase::Recovery
                }
                _ => crate::app_protection::Phase::Restart,
            };
            self.protection.arm(phase)?;
        }
        if intent != Retirement::Rebuild {
            self.tun.pause_sharing()?;
        }
        self.events.routing.stop();
        self.core_state = CoreState::Stopping;
        // Take the last counters while the router is still reachable.
        self.progress(crate::lifecycle::Stage::SaveCounters);
        if let Some(bridge) = &self.statistics_bridge {
            if let Ok(sample) = bridge.read() {
                self.statistics
                    .record(&sample.counters, sample.observed_at, sample.timestamp_ms);
            }
        }
        self.statistics.stopped();
        self.statistics_bridge = None;
        self.control = None;
        let proxy_result = if intent.restore_settings() {
            self.progress(crate::lifecycle::Stage::RestoreSettings);
            self.proxy.restore_all()
        } else {
            Ok(())
        };
        // The router treats a lost adapter as a fatal packet read. Stop and
        // wait for it first. Both adapters hold their routes on pipe closure
        // until retired here or replaced by a warm restart.
        self.progress(crate::lifecycle::Stage::StopCore);
        let core_result = self.core.take().map_or(Ok(()), |core| core.stop());
        let tun_result = if !intent.retain_network() {
            if self.tun.shared_pid().is_some() {
                self.progress(crate::lifecycle::Stage::RetireSharing);
            } else if self.tun.host_pid().is_some() {
                self.progress(crate::lifecycle::Stage::RetireTun);
            }
            if intent == Retirement::Rebuild {
                self.tun.retire_for_rebuild()
            } else {
                self.tun.retire(intent.sharing())
            }
        } else {
            Ok(())
        };
        if !intent.retain_network() {
            self.direct_egress = None;
        }
        if intent.release_fake_dns() {
            self.fake_dns = None;
        }
        let retired = tun_result.is_ok() && core_result.is_ok();
        let mut cleanup = Cleanup::default();
        cleanup.record("TUN retirement", tun_result);
        cleanup.record("core retirement", core_result);
        cleanup.record("Windows settings restoration", proxy_result);
        if intent == Retirement::Rebuild
            || matches!(
                intent,
                Retirement::Stop(_) | Retirement::Shutdown(crate::lifecycle::ServiceExit::Stop)
            ) && retired
                && !self.protection.upgrading()
        {
            cleanup.record("release app protection", self.protection.release());
        }
        let result = cleanup.finish();
        // A fault publishes one terminal failure with its original cause after
        // cleanup; never advertise an intermediate successful Stop.
        if !matches!(intent, Retirement::Fault(_)) {
            self.health_fault = None;
            self.core_state = if result.is_ok() {
                CoreState::Stopped
            } else {
                CoreState::Failed
            };
            self.last_error = result.as_ref().err().cloned();
            self.changed("core.state");
        }
        result
    }
    /// Recheck the current jobs under the kernel lock. Exit notifications
    /// can be coalesced and are never themselves evidence of a live fault.
    pub fn check_runtime(&mut self) -> bool {
        if self.sharing.as_ref().is_some_and(|r| r.fault.is_some()) {
            return false;
        }
        if let Some((fault, error)) = self.runtime_fault() {
            if let Some(operation) = &mut self.sharing {
                // A failed host router needs protection immediately. Only the
                // retirement that touches the keeper must wait for its reply.
                let guard = self.protection.arm(crate::app_protection::Phase::Recovery);
                let error = Cleanup::after_failure(error, "protect apps", guard);
                operation.fault = Some((fault, error.clone()));
                self.core_state = CoreState::Failed;
                self.last_error = Some(error);
                self.changed(fault.event());
            } else {
                self.fail_runtime(fault, error);
            }
            return false;
        }
        true
    }
    fn monitors_runtime(&self) -> bool {
        self.core_state != CoreState::Failed
            || self.health_fault.is_some_and(Fault::monitor_after_failure)
    }
    /// Health faults share retirement policy. Evaluate one fault per check so a
    /// consequence of teardown cannot overwrite the cause or its cleanup errors.
    fn runtime_fault(&mut self) -> Option<(Fault, ApiError)> {
        if !self.monitors_runtime() {
            return None;
        }
        if let Some(error) = self.fake_dns.as_ref().and_then(|pool| pool.check().err()) {
            return Some((Fault::FakeDns, error));
        }
        if let Err(error) = self.tun.poll() {
            return Some((Fault::Tun, error));
        }
        if let Some(core) = &self.core {
            let message = match core.exit_code() {
                Ok(None) => return None,
                Ok(Some(code)) => format!("Xray exited unexpectedly with code {code}."),
                Err(_) => "Xray process state could not be read; its owned job was ended.".into(),
            };
            return Some((Fault::Core, ApiError::new("XRAY_EXITED", format!("{message} Capture and owned proxy assignments were retained. Automatic routing recovery is pending; Stop cancels it."))));
        }
        None
    }
    fn fail_runtime(&mut self, fault: Fault, error: ApiError) {
        crate::diagnostics::log(
            "runtime",
            "error",
            &format!("{}: {}", error.code, error.message),
        );
        crate::diagnostics::snapshot(&self.snapshot());
        self.network.cancel();
        let cleanup = self.retire_core(Retirement::Fault(fault));
        let error = Cleanup::after_failure(error, "runtime retirement", cleanup);
        let error = if self.health_fault.is_some() {
            self.last_error
                .clone()
                .map(|original| {
                    Cleanup::after_failure(original, "retained runtime failure", Err(error.clone()))
                })
                .unwrap_or(error)
        } else {
            error
        };
        self.health_fault = Some(fault);
        self.core_state = CoreState::Failed;
        self.recovery.fail(error.clone(), Instant::now());
        self.last_error = Some(error);
        self.changed(fault.event());
    }
    pub fn tick(&mut self) {
        if self.retiring_for.is_some() {
            return;
        }
        let now = Instant::now();
        if self.private_forwarding.enabled() {
            let cached = self.core.as_ref().and(self.direct_egress.as_ref());
            self.private_forwarding
                .tick(now, &self.exe, self.tun.has_capture(), || {
                    self.tun.worker_egress(cached)
                });
        }
        self.reconcile_pool_device(now);
        if self.protection.reconcile(now) {
            self.changed("appProtection.changed");
        }
        if crate::diagnostics::sampling_due() {
            crate::diagnostics::snapshot(&self.snapshot());
        }
        self.maintain_routing(now);
        if !self.outbound_tests.busy() && !self.routing_diagnostics.busy() {
            let proxy_port = self.subscription_proxy_port().ok();
            self.resources.set_proxy_port(proxy_port);
            self.resources.tick();
        }
        if self.sharing.is_none() {
            self.reconcile_user_settings();
        }
    }
    fn maintain_routing(&mut self, now: Instant) {
        if self.sharing.is_some() {
            self.check_runtime();
            return;
        }
        // Recovery can use committed DAT files while the next batch downloads.
        // Keep that generation stable from preflight through Xray readiness.
        let installation = self.resources.installation_gate();
        let Ok(_generation) = installation.try_lock() else {
            // Retry on the next monitor tick without blocking service commands on disk I/O.
            return;
        };
        if self.check_runtime() {
            self.poll_network();
            if self.core_state == CoreState::Running
                && self.core.is_some()
                && self.profile_recovery.is_none()
                && self.recovery.wants_running()
            {
                if let Err(error) = self.recovery.healthy(Instant::now()) {
                    self.last_error = Some(error);
                }
            }
        }
        let resume_proxy = !self.proxy.recovery_pending
            || (self.recovery.retain_assignments() && self.profile_recovery.is_none());
        if self.proxy.reconcile_scope(now, resume_proxy) {
            self.changed("system.captureScopeChanged");
        }
        if (self.proxy.recovery_pending || self.proxy.extras.recovery_pending)
            && !self.recovery.retain_assignments()
            && self.core_state != CoreState::Failed
            && self.proxy.restore_all().is_ok()
        {
            self.changed("system.captureRecovered");
        }
        self.reload_resource_filters();
        self.retry_routing();
    }
    pub(crate) fn set_pool_protection(
        &mut self,
        config: crate::app_protection::Config,
    ) -> Result<()> {
        self.pool_protection_retry = None;
        if self.protection.set_pool(
            config,
            self.exe.parent().and_then(std::path::Path::parent).unwrap(),
        )? {
            self.changed("appProtection.changed");
        }
        Ok(())
    }
    pub(crate) fn reconcile_pool_device(&mut self, now: Instant) {
        if self.protection.upgrading() {
            return;
        }
        let Ok(desired) = self.subscriptions.pool_device_settings() else {
            // The subscription status reports the read failure. Leave both
            // ownership journals intact until the desired state is known.
            return;
        };
        if let Some(result) = self
            .pool_loopback
            .reconcile(desired.loopback, &self.owner, now)
        {
            self.report_pool_device(0, "Loopback exemptions", result.err());
        }
        if self
            .pool_protection_retry
            .as_ref()
            .is_some_and(|(previous, at)| *previous == desired.protection && now < *at)
        {
            return;
        }
        let result = self.set_pool_protection(desired.protection.clone());
        self.pool_protection_retry = result
            .as_ref()
            .err()
            .map(|_| (desired.protection, now + Duration::from_secs(30)));
        self.report_pool_device(1, "App protection", result.err());
    }
    fn report_pool_device(&mut self, index: usize, setting: &str, error: Option<ApiError>) {
        let error = error.map(|mut error| {
            error.message = format!("{setting}: {}", error.message);
            error
        });
        let previous = self.pool_device_errors[index].as_ref();
        if previous.map(|e| (&e.code, &e.message)) == error.as_ref().map(|e| (&e.code, &e.message))
        {
            return;
        }
        if let Some(error) = &error {
            crate::diagnostics::log(
                "settings",
                "warning",
                &format!("Deferred Pool {}", error.message),
            );
        }
        self.pool_device_errors[index] = error;
    }
    fn reconcile_user_settings(&mut self) {
        if !self.proxy.user_deferred() {
            self.user_settings_retry = None;
            self.user_settings_error = None;
            return;
        }
        if self.core_state != CoreState::Running
            || self
                .user_settings_retry
                .is_some_and(|at| Instant::now() < at)
        {
            return;
        }
        self.user_settings_retry = Some(Instant::now() + Duration::from_secs(30));
        let Some(profile) = &self.profile else {
            return;
        };
        let result = self.proxy.reconcile_user(&profile.config);
        if let Err(error) = &result {
            if self
                .user_settings_error
                .as_ref()
                .map(|e| (&e.code, &e.message))
                != Some((&error.code, &error.message))
            {
                crate::diagnostics::log(
                    "settings",
                    "warning",
                    &format!("Deferred user settings ({}): {}", error.code, error.message),
                );
                self.events.publish(
                    "system.captureRecovery",
                    json!({"error":error,"deferred":true}),
                );
            }
        } else if !self.proxy.user_deferred() {
            self.changed("system.captureRecovered");
        }
        self.user_settings_error = result.err();
    }
    fn reload_resource_filters(&mut self) {
        if self.shutting_down
            || !self.recovery.wants_running()
            || self.profile_recovery.is_some()
            || self.core_state != CoreState::Running
            || self.core.is_none()
            || self.outbound_tests.busy()
            || self.routing_diagnostics.busy()
            || !self.network.settled()
        {
            return;
        }
        let resources = self.resources.status();
        let generation = resources.generation;
        if resources.busy
            || generation == self.core_resource_generation
            || resources.reload_generation <= self.core_resource_generation
            || self
                .resource_reload
                .as_ref()
                .is_some_and(|reload| reload.blocks(generation, Instant::now()))
        {
            return;
        }
        self.resource_reload = None;
        let Some(profile) = self.profile.clone() else {
            return;
        };
        let files = self
            .resources
            .changed_files_after(self.core_resource_generation);
        if !self.resources.uses(&profile.config, &files) {
            // Unreferenced changes do not invalidate this projection's notices.
            self.resource_issues_generation = generation;
            self.core_resource_generation = generation;
            self.changed("resources.runtimeUnchanged");
            return;
        }
        // DNS and routing both expand DAT selectors at core construction. The
        // routing API alone cannot refresh the resolver's cached domain/IP sets.
        self.begin_progress(crate::lifecycle::Operation::ReloadResources);
        let result = self.activate(
            ActivateInput {
                source_graph_token: None,
                source_graph: None,
                config: profile.config,
                capture: profile.capture,
                display_names: profile.display_names,
                expected_revision: profile.revision,
            },
            ActivationKind::RefreshResources,
        );
        let succeeded = result.is_ok();
        if let Err(error) = result {
            self.resource_reload = Some(ResourceReload::failed(generation, error, Instant::now()));
        }
        self.end_progress();
        self.changed(if succeeded {
            "resources.runtimeReloaded"
        } else {
            "resources.runtimeReloadFailed"
        });
    }
    fn poll_network(&mut self) {
        if self.shutting_down
            || !self.network.active()
            || self.profile_recovery.is_some()
            || !self.recovery.wants_running()
        {
            return;
        }
        let change = if let Some(profile) = &self.profile {
            self.network.poll(&profile.config)
        } else {
            self.network.cancel();
            return;
        };
        match change {
            Ok(crate::tun::network::Change::None) => return,
            Ok(crate::tun::network::Change::Status) => {
                self.changed("network.changed");
                return;
            }
            Ok(crate::tun::network::Change::Reconnect) => {}
            Err(error) => {
                self.fail_runtime(Fault::Network, error);
                return;
            }
        }
        // Large subscription profiles are copied only for an actual reconnect,
        // never on the steady-state service tick.
        let profile = self.profile.clone().unwrap();
        let projected = match self
            .resources
            .project_saved(&profile.config, profile.resources.as_ref())
        {
            Ok(projection) => projection,
            Err(error) => {
                self.network.waiting(error);
                self.changed("network.changed");
                return;
            }
        };
        let preflight = self
            .network
            .configuration(&projected.config)
            .and_then(|config| self.tun.preflight(&config, profile.capture.as_ref()));
        drop(projected);
        if let Err(error) = &preflight {
            if crate::tun::network::network_unavailable(error) {
                // A settled candidate can disappear before cutover. The old
                // runtime is still owned. Re-observe the uplinks before retiring it.
                self.network.waiting(error.clone());
                self.changed("network.changed");
                return;
            }
        }
        self.begin_progress(crate::lifecycle::Operation::Restart);
        self.changed("network.reconnecting");
        let result = preflight.and_then(|()| {
            let retained = self
                .tun
                .retain_adapter(&profile.config, profile.capture.as_ref());
            self.retire_core(Retirement::Replace(
                RestartMode::Reconfigure,
                SharingExit::Suspend,
            ))?;
            if let Some(adapter) = &retained {
                // Keep the lease and routes, but take the old TUN out of the
                // Windows resolver's path before looking up new peer addresses.
                adapter.park()?;
            }
            self.start_core_with_adapter(None, retained)?;
            self.routing_ready()
        });
        if let Err(error) = result {
            self.fail_runtime(Fault::Network, error);
        }
        self.end_progress();
        self.changed("network.changed");
    }
    // The metrics read runs outside the lifecycle lock. Ignore results from a replaced core.
    pub(crate) fn traffic_request(&self) -> Option<MetricsRequest> {
        if self.shutting_down
            || self.core_state != CoreState::Running
            || !self.statistics.due(Instant::now())
        {
            return None;
        }
        Some(MetricsRequest {
            generation: self.generation,
            revision: self.revision(),
            counter_epoch: self.statistics.counter_epoch(),
            main: self.statistics_bridge.as_ref()?.clone(),
        })
    }
    pub(crate) fn accept_traffic(&mut self, mut reading: MetricsReading) {
        let generation = reading.generation;
        if self.generation != generation
            || self.statistics.counter_epoch() != reading.counter_epoch
            || self.core.is_none()
            || self.shutting_down
        {
            return;
        }
        if self
            .core
            .as_ref()
            .is_some_and(|c| !matches!(c.exit_code(), Ok(None)))
        {
            return;
        }
        self.statistics.record_activity(&mut reading);
        match reading.traffic {
            Ok(value) => {
                self.fake_dns_usage = value
                    .fake_dns
                    .map(|usage| (generation, value.observed_at, usage));
                self.observation = self.control.as_ref().map(|control| {
                    let groups = control.observed_groups(&value.observatory);
                    let truncated = control.config["routing"]["balancers"]
                        .as_array()
                        .is_some_and(|groups| {
                            groups.len() > wayrill_protocol::MAX_SNAPSHOT_ENDPOINTS
                        });
                    let outbounds = self
                        .profile
                        .as_ref()
                        .map(|profile| {
                            crate::observation::outbounds(
                                &control.config,
                                &value.observatory,
                                &profile.display_names,
                            )
                        })
                        .unwrap_or_else(|| json!([]));
                    let snapshot = json!({
                        "generation": generation,
                        "revision": self.revision(),
                        "sampledAtMs": value.timestamp_ms,
                        "groups": groups,
                        "outbounds": outbounds,
                        "truncated": truncated,
                    });
                    (generation, value.observed_at, snapshot)
                });
                self.statistics
                    .record(&value.counters, value.observed_at, value.timestamp_ms);
            }
            Err(_) => self.statistics.unavailable(),
        }
    }
    pub fn shutdown(&mut self, reason: crate::lifecycle::ServiceExit) -> Result<()> {
        self.private_forwarding.shutdown();
        self.outbound_tests.shutdown();
        self.routing_diagnostics.shutdown();
        self.resources.shutdown();
        if self.shutting_down {
            return Ok(());
        }
        self.shutting_down = true;
        if let Some(Err(error)) = self.pool_loopback.drain() {
            crate::diagnostics::log("service", "warn", &error.message);
        }
        let boot = if reason == crate::lifecycle::ServiceExit::WindowsShutdown {
            // Also covers Windows Fast Startup, which can retain volatile hives.
            crate::startup::session::Session::prepare_shutdown()
        } else {
            Ok(())
        };
        let intent = if reason == crate::lifecycle::ServiceExit::Stop {
            self.recovery.stop()
        } else {
            Ok(())
        };
        self.network.cancel();
        self.begin_progress(crate::lifecycle::Operation::Stop);
        let core = if self.recovery.wants_running() {
            // Desired assignments stay owned through Windows/service restart;
            // otherwise a proxy-only graph would resume with Windows proxy Off.
            // Shared traffic stays protected and suspended across service exit.
            self.retire_core(Retirement::Shutdown(reason))
        } else {
            self.stop_core()
        };

        self.end_progress();
        self.events.publish("service.stopping", self.snapshot());
        let mut cleanup = Cleanup::default();
        cleanup.record("Windows boot policy", boot);
        cleanup.record("cancel routing recovery", intent);
        cleanup.record("routing shutdown", core);

        cleanup.finish()
    }
}
impl Drop for Kernel {
    fn drop(&mut self) {
        let _ = self.shutdown(crate::lifecycle::ServiceExit::Unexpected);
    }
}

// Numeric configuration listeners cannot be handed off atomically to another
// process. Only generated loopback TCP bind failures may retry; authored inputs
// and unrelated startup errors retain the normal rejection/rollback behavior.
fn private_listener_failure(runtime: &Value, authored: &Value, detail: &str) -> bool {
    let original = listener_endpoints(authored);
    listener_endpoints(runtime).iter().any(|endpoint| {
        endpoint.network == ListenerNetwork::Tcp
            && endpoint.address.ip().is_loopback()
            && !original.iter().any(|old| old.overlaps(*endpoint))
            && detail.contains(&format!(
                "failed to listen TCP on {} ",
                endpoint.address.port()
            ))
    })
}
fn retry_private_listener(mut start: impl FnMut(usize) -> Result<()>) -> Result<()> {
    for attempt in 0..3 {
        match start(attempt) {
            Err(error) if error.code == "PRIVATE_LISTENER_RETRY" && attempt < 2 => continue,
            Err(mut error) if error.code == "PRIVATE_LISTENER_RETRY" => {
                error.code = "XRAY_START_FAILED".into();
                error
                    .message
                    .push_str(" Private listener allocation failed after three attempts.");
                return Err(error);
            }
            result => return result,
        }
    }
    unreachable!()
}
#[cfg(test)]
mod tests {
    use super::*;
    use wayrill_protocol::direct_example;

    #[test]
    fn accepts_profile_hashes_written_before_the_digest_upgrade() {
        let profile = json!({
            "ownerSid": "test-owner",
            "revision": 1,
            "config": {"outbounds": []},
            "hash": "13d1e3db45f13dbcf8a7dbab9084fd3a7bc9f32985792238767a564099ebb037"
        });
        assert!(stored_profile(profile.clone()).is_ok());
        let mut changed = profile;
        changed["config"]["outbounds"] = json!([{"protocol":"freedom"}]);
        assert_eq!(
            stored_profile(changed).err().unwrap().code,
            "STATE_INTEGRITY"
        );
    }

    #[test]
    fn tracks_resource_dependencies_in_routing_dns_and_hosts_without_refreshing_unused_files() {
        let config = json!({"routing":{"rules":[{"ip":["geoip:private"],"domain":["ext:office.dat:local"]}]},
            "dns":{"hosts":{"geosite:private":"127.0.0.1"},"servers":[{"domains":["geosite:cn"],"expectIPs":["ext:expected.dat:cn"]}]}});
        for file in [
            "geoip.dat",
            "geosite.dat",
            "office.dat",
            "expected.dat",
            "OFFICE.DAT",
        ] {
            assert!(uses_resources(&config, &[file.into()]), "{file}");
        }
        assert!(!uses_resources(&config, &["unused.dat".into()]));
        assert!(!uses_resources(
            &json!({"routing":{"rules":[{"ip":["10.0.0.0/8"],"domain":["example.org"]}]}}),
            &["geoip.dat".into(), "geosite.dat".into()]
        ));
    }
    #[test]
    fn resource_reload_recovers_after_a_temporary_checkpoint_lock_without_a_new_download() {
        use std::os::windows::fs::OpenOptionsExt;
        let (root, profile) = checkpoint_fixture();
        let checkpoint = root.join("activation-rollback.json");
        storage::write(&checkpoint, &profile).unwrap();
        let lock = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ)
            .open(&checkpoint)
            .unwrap();
        let now = Instant::now();
        let error = storage::write(&checkpoint, &profile).unwrap_err();
        let failed = ResourceReload::failed(2, error, now);
        assert!(failed.error.retryable);
        assert!(failed.blocks(2, now));
        assert!(failed.blocks(2, now + Duration::from_secs(29)));
        drop(lock);
        assert!(!failed.blocks(2, now + Duration::from_secs(30)));
        storage::write(&checkpoint, &profile).unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn resource_reload_validation_failure_waits_for_corrected_data_and_transient_retries_do_not_expire(
    ) {
        let now = Instant::now();
        for code in ["XRAY_CONFIG_INVALID", "RESOURCE_INVALID"] {
            let failed = ResourceReload::failed(3, ApiError::new(code, "invalid data"), now);
            assert!(!failed.error.retryable);
            assert!(failed.blocks(3, now + Duration::from_secs(86400)));
            assert!(!failed.blocks(4, now));
        }
        for attempt in 0..100 {
            let now = now + Duration::from_secs(attempt * 30);
            let failed = ResourceReload::failed(3, ApiError::new("TIMEOUT", "temporary"), now);
            assert!(failed.blocks(3, now));
            assert!(!failed.blocks(3, now + Duration::from_secs(30)));
        }
    }
    #[test]
    fn names_credentials_and_payload_text_are_not_resource_dependencies() {
        let config = json!({"outbounds":[{"tag":"ext:unused.dat:QA","settings":{"user":"geosite:cn","pass":"geoip:private"}}],
            "routing":{"balancers":[{"selector":["ext:unused.dat:QA"]}],"rules":[{"user":["geosite:cn"]}]},
            "dns":{"tag":"ext:unused.dat:QA","servers":[{"tag":"geosite:cn","address":"localhost"}]}});
        assert!(!uses_resources(
            &config,
            &[
                "unused.dat".into(),
                "geoip.dat".into(),
                "geosite.dat".into()
            ]
        ));
    }
    fn checkpoint_fixture() -> (PathBuf, Profile) {
        let root = std::env::temp_dir().join(format!(
            "wayrill-checkpoint-{}",
            crate::tun::random_id().unwrap()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let config = direct_example();
        let previous = Profile {
            resources: None,
            source_graph: None,
            owner_sid: "test-owner".into(),
            revision: 7,
            hash: profile_hash(&config, None),
            config,
            display_names: DisplayNames::default(),
            capture: None,
        };
        (root, previous)
    }
    #[test]
    fn rollback_clients_can_read_app_routing_labels_in_profiles_and_checkpoints() {
        let (root, mut profile) = checkpoint_fixture();
        profile.config["routing"]["rules"] = json!([{"network":"tcp","outboundTag":"direct"}]);
        profile.hash = profile_hash(&profile.config, None);
        let legacy = serde_json::to_value(&profile).unwrap();
        profile.display_names.routing_predicates = Some([("0".into(), vec![1, 4])].into());
        let saved = serde_json::to_value(Checkpoint {
            previous: Some(profile),
            next_revision: 8,
            restore_stopped: false,
        })
        .unwrap();
        let previous = &saved["previous"];
        assert_eq!(previous["displayNames"], legacy["displayNames"]);
        assert_eq!(previous["routingPredicates"], json!({"0":[1,4]}));
        let loaded = stored_profile(previous.clone()).unwrap();
        assert_eq!(serde_json::to_value(loaded).unwrap(), *previous);
        assert!(stored_profile(legacy)
            .unwrap()
            .display_names
            .routing_predicates
            .is_none());
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn pending_recovery_cannot_be_replaced_and_stop_restores_a_monotonic_profile() {
        let (root, mut previous) = checkpoint_fixture();
        let encrypted = "c29tZQ==";
        previous.source_graph = Some(ProtectedGraph::from(encrypted.to_owned()));
        let path = root.join("profile.json");
        let checkpoint = root.join("activation-rollback.json");
        storage::write(
            &checkpoint,
            &Checkpoint {
                previous: Some(previous.clone()),
                next_revision: 9,
                restore_stopped: false,
            },
        )
        .unwrap();
        let saved = std::fs::read(&checkpoint).unwrap();
        assert_eq!(
            require_recovered(&path).unwrap_err().code,
            "RECOVERY_REQUIRED"
        );
        assert_eq!(std::fs::read(&checkpoint).unwrap(), saved);
        let (profile, floor, error) = recover_checkpoint(&path, "test-owner", 12, || {
            panic!("ordinary rollback must preserve routing intent")
        })
        .unwrap()
        .unwrap();
        let restored = profile.unwrap();
        assert_eq!(floor, 13);
        assert!(error.is_none());
        assert_eq!(restored.revision, 13);
        assert_eq!(
            serde_json::to_value(&restored).unwrap()["sourceGraph"],
            encrypted
        );
        assert_eq!(
            restored.source_graph.unwrap().hash,
            config_hash(&json!(encrypted))
        );
        assert_eq!(restored.config, previous.config);
        assert_eq!(restored.hash, previous.hash);
        assert!(!checkpoint.exists());
        assert!(require_recovered(&path).is_ok());
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn interrupted_rebuild_restores_the_saved_graph_without_resuming_it() {
        let (root, previous) = checkpoint_fixture();
        let path = root.join("profile.json");
        let intent = root.join("routing-intent.json");
        let checkpoint = root.join("activation-rollback.json");
        let mut recovery = crate::recovery::Supervisor::new("test-owner", intent.clone()).unwrap();
        recovery.healthy(Instant::now()).unwrap();
        storage::write(
            &checkpoint,
            &Checkpoint {
                previous: Some(previous.clone()),
                next_revision: 9,
                restore_stopped: true,
            },
        )
        .unwrap();
        assert!(recover_checkpoint(&path, "test-owner", 9, || {
            Err(ApiError::new("TEST", "could not write stopped intent"))
        })
        .is_err());
        assert!(checkpoint.exists());
        let (profile, revision, error) =
            recover_checkpoint(&path, "test-owner", 9, || recovery.stop())
                .unwrap()
                .unwrap();
        assert_eq!(profile.unwrap().hash, previous.hash);
        assert_eq!(revision, 10);
        assert!(error.is_none());
        assert!(!checkpoint.exists());
        assert!(!crate::recovery::Supervisor::new("test-owner", intent)
            .unwrap()
            .wants_running());
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn empty_checkpoint_recovery_retains_revision_floor() {
        let (root, previous) = checkpoint_fixture();
        let path = root.join("profile.json");
        storage::write(&path, &previous).unwrap();
        storage::write(
            &root.join("activation-rollback.json"),
            &Checkpoint::<Profile> {
                previous: None,
                next_revision: 11,
                restore_stopped: false,
            },
        )
        .unwrap();
        let (profile, floor, error) = recover_checkpoint(&path, "test-owner", 15, || Ok(()))
            .unwrap()
            .unwrap();
        assert!(profile.is_none());
        assert!(error.is_none());
        assert!(!path.exists());
        assert_eq!(floor, 16);
        assert_eq!(
            storage::read::<u64>(&root.join("revision-floor.json")).unwrap(),
            Some(16)
        );
        assert!(recover_checkpoint(&path, "test-owner", 16, || Ok(()))
            .unwrap()
            .is_none());
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn unauthenticated_checkpoint_is_never_discarded_or_applied() {
        let (root, previous) = checkpoint_fixture();
        let path = root.join("profile.json");
        let checkpoint = root.join("activation-rollback.json");
        let mut broken = serde_json::to_value(Checkpoint {
            previous: Some(previous.clone()),
            next_revision: 9,
            restore_stopped: false,
        })
        .unwrap();
        broken["previous"]["config"]["outbounds"][0]["protocol"] = json!("blackhole");
        storage::write(&checkpoint, &broken).unwrap();
        let bytes = std::fs::read(&checkpoint).unwrap();
        assert_eq!(
            recover_checkpoint(&path, "test-owner", previous.revision, || Ok(()))
                .err()
                .unwrap()
                .code,
            "STATE_INTEGRITY"
        );
        assert_eq!(std::fs::read(&checkpoint).unwrap(), bytes);
        assert!(!path.exists());
        std::fs::remove_dir_all(root).unwrap();
    }
    fn old_shared_profile() -> Value {
        let config = direct_example();
        let capture = json!({"version":1,"inputs":[],"interfaces":{"monitorNewInterfaces":true,"interfaces":[]},"bypassLocalTraffic":true,"tunSharing":{"tag":"shared","expectedVersion":"a".repeat(64),"publicId":"22944640-3598-4b5d-aa13-06ea38f26fb0","privateId":"830b3b6e-fa82-4103-8ff5-66f93d1dafa4","upstreamTags":["direct"]}});
        json!({"ownerSid":"test-owner","revision":7,"hash":config_hash(&json!({"config":config,"capture":capture})),"config":config,"capture":capture})
    }
    #[test]
    fn saved_profile_retires_old_capture_without_exposing_its_relay_or_widening_rules() {
        let scope = |tags: &[&str]| json!({"inboundTag":tags,"outboundTag":"direct"});
        let trail = |rule: &str| json!([{"filterId":"filter","ruleId":null,"rule":rule,"outputId":"direct","output":"Direct"}]);
        let config = json!({
            "inbounds":[
                {"tag":"old","protocol":"socks","listen":"127.0.0.1","port":22080,"settings":{"auth":"noauth","udp":true}},
                {"tag":"proxy","protocol":"socks","listen":"127.0.0.1","port":10808},
                {"tag":"tun","protocol":"tun"}
            ],
            "outbounds":[{"tag":"direct","protocol":"freedom"},{"tag":"loop","protocol":"loopback","settings":{"inboundTag":"old"}}],
            "routing":{"rules":[{"inboundTag":"old","outboundTag":"direct"},
                {"inboundTag":"old,proxy","outboundTag":"direct"},scope(&["tun"])]}
        });
        let capture = json!({"version":2,"interfaces":{"monitorNewInterfaces":true,"interfaces":[]},"bypassLocalTraffic":true,
            "inputs":[{"tag":"old","selectors":[],"ports":"","networks":["tcp","udp"]},
                {"tag":"tun","source":"tun","selectors":[],"ports":"","networks":["tcp","udp"]}]});
        let saved = json!({"ownerSid":"test-owner","revision":7,"hash":config_hash(&json!({"config":config,"capture":capture})),
            "config":config,"capture":capture,"displayNames":{"inbound":{"old":"Retired","tun":"Host TUN"},"routing":{"0":trail("Old only"),"1":trail("Proxy"),"2":trail("TUN")}}});
        let profile = stored_profile(saved).unwrap();
        assert_eq!(profile.config["inbounds"].as_array().unwrap().len(), 2);
        assert_eq!(profile.config["inbounds"][0]["tag"], "proxy");
        assert_eq!(profile.config["inbounds"][1]["tag"], "tun");
        assert_eq!(
            profile.config["routing"]["rules"],
            json!([scope(&["proxy"]), scope(&["tun"])])
        );
        assert_eq!(
            profile.config["outbounds"][1],
            json!({"tag":"loop","protocol":"blackhole"})
        );
        assert_eq!(profile.capture.as_ref().unwrap().inputs[0].tag, "tun");
        let normalized = serde_json::to_value(&profile).unwrap();
        assert_eq!(
            normalized["displayNames"]["routing"],
            json!({"0":trail("Proxy"),"1":trail("TUN")})
        );
        assert_eq!(
            normalized["displayNames"]["inbound"],
            json!({"tun":"Host TUN"})
        );
        assert_eq!(normalized["capture"]["inputs"][0]["selectors"], json!([]));
        assert_eq!(normalized["capture"]["inputs"][0]["ports"], "");
        assert_eq!(
            normalized["capture"]["inputs"][0]["networks"],
            json!(["tcp", "udp"])
        );
        assert_eq!(normalized["capture"]["interfaces"]["interfaces"], json!([]));
        assert_eq!(normalized["capture"]["bypassLocalTraffic"], false);
        assert_eq!(
            normalized["hash"],
            config_hash(&json!({"config":normalized["config"],"capture":normalized["capture"]}))
        );
        assert_eq!(
            crate::system_settings::inputs(&profile.config),
            vec![json!({"tag":"proxy","port":10808,"http":true,"socks":true})]
        );
        assert!(stored_profile(normalized).is_ok());
    }
    #[test]
    fn authenticates_saved_representation_before_applying_new_capture_defaults() {
        let raw = old_shared_profile();
        let profile = stored_profile(raw.clone()).unwrap();
        assert!(
            !profile
                .capture
                .as_ref()
                .unwrap()
                .tun_sharing
                .as_ref()
                .unwrap()
                .ipv6
        );
        assert_ne!(profile.hash, raw["hash"].as_str().unwrap());
        assert_eq!(
            profile.hash,
            profile_hash(&profile.config, profile.capture.as_ref())
        );
        // Subsequent saves use the new normalized representation consistently.
        assert!(stored_profile(serde_json::to_value(profile).unwrap()).is_ok());
        for ipv6 in [false, true] {
            let mut current = raw.clone();
            current["capture"]["tunSharing"]["ipv6"] = json!(ipv6);
            current["hash"] = json!(config_hash(
                &json!({"config":current["config"],"capture":current["capture"]})
            ));
            assert_eq!(
                stored_profile(current)
                    .unwrap()
                    .capture
                    .unwrap()
                    .tun_sharing
                    .unwrap()
                    .ipv6,
                ipv6
            );
        }
    }

    #[test]
    fn compact_tun_profile_is_saved_in_the_rollback_format_once() {
        let root = std::env::temp_dir().join(format!(
            "wayrill-tun-profile-{}",
            crate::tun::random_id().unwrap()
        ));
        std::fs::create_dir(&root).unwrap();
        let path = root.join("profile.json");
        let config = json!({"inbounds":[{"tag":"host","protocol":"tun"}],"outbounds":[{"tag":"direct","protocol":"freedom"}]});
        let capture = json!({"version":2,"inputs":[{"source":"tun","tag":"host","predicates":[],"masks":["0"]}]});
        let original = json!({"ownerSid":"test-owner","revision":7,"config":config,"capture":capture,"hash":config_hash(&json!({"config":config,"capture":capture}))});
        storage::write(&path, &original).unwrap();
        let (profile, _, _) = load_profile(&path, "test-owner").unwrap();
        let profile = profile.unwrap();
        preserve_rollback_format(&path, &profile).unwrap();
        let saved: Value = storage::read(&path).unwrap().unwrap();
        assert_eq!(saved["config"], original["config"]);
        assert_eq!(saved["revision"], 7);
        assert_eq!(saved["capture"]["inputs"][0]["selectors"], json!([]));
        assert_eq!(stored_profile(saved).unwrap().hash, profile.hash);
        let first = std::fs::read(&path).unwrap();
        preserve_rollback_format(&path, &profile).unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), first);
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn protected_profile_integrity_still_rejects_capture_and_config_tampering() {
        let mut changed = old_shared_profile();
        changed["capture"]["tunSharing"]["ipv6"] = json!(true);
        assert_eq!(
            stored_profile(changed).err().unwrap().code,
            "STATE_INTEGRITY"
        );
        let mut changed = old_shared_profile();
        changed["config"]["inbounds"][0]["port"] = json!(19080);
        assert_eq!(
            stored_profile(changed).err().unwrap().code,
            "STATE_INTEGRITY"
        );
    }
    #[test]
    fn older_profiles_without_capture_keep_the_same_digest() {
        let mut profile = old_shared_profile();
        profile.as_object_mut().unwrap().remove("capture");
        profile["hash"] = json!(config_hash(&profile["config"]));
        assert!(stored_profile(profile.clone()).is_ok());
        profile["capture"] = Value::Null;
        assert!(stored_profile(profile).is_ok());
    }
    #[test]
    fn retired_only_capture_leaves_a_recoverable_stopped_profile_after_upgrade_or_rollback() {
        let (root, _) = checkpoint_fixture();
        let path = root.join("profile.json");
        let checkpoint = root.join("activation-rollback.json");
        let mut config = direct_example();
        config["inbounds"]
            .as_array_mut()
            .unwrap()
            .retain(|inbound| inbound["tag"] == "local-socks");
        let capture = json!({"version":2,"inputs":[{"tag":"local-socks","selectors":[],"ports":"","networks":["tcp","udp"]}]});
        let saved = json!({"ownerSid":"test-owner","revision":7,"hash":config_hash(&json!({"config":config,"capture":capture})),
            "config":config,"capture":capture});
        storage::write(&path, &saved).unwrap();
        let original = std::fs::read(&path).unwrap();
        let (profile, revision, error) = load_profile(&path, "test-owner").unwrap();
        assert!(profile.is_none());
        assert_eq!(revision, 7);
        assert_eq!(error.unwrap().code, "CAPTURE_RETIRED");
        assert_eq!(std::fs::read(&path).unwrap(), original);

        storage::write(&checkpoint, &json!({"previous":saved,"nextRevision":12})).unwrap();
        let (profile, revision, error) = recover_checkpoint(&path, "test-owner", 12, || Ok(()))
            .unwrap()
            .unwrap();
        assert!(profile.is_none());
        assert_eq!(revision, 13);
        assert_eq!(error.unwrap().code, "CAPTURE_RETIRED");
        assert!(!checkpoint.exists());
        let mut restored = storage::read::<Value>(&path).unwrap().unwrap();
        restored["revision"] = json!(7);
        assert_eq!(restored, saved);
        assert_eq!(
            load_profile(&path, "test-owner").unwrap().2.unwrap().code,
            "CAPTURE_RETIRED"
        );
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn damaged_profile_is_preserved_and_cannot_be_executed() {
        let root = std::env::temp_dir().join(format!(
            "wayrill-profile-recovery-{}-{}",
            std::process::id(),
            crate::traffic::timestamp_ms()
        ));
        std::fs::create_dir_all(&root).unwrap();
        let path = root.join("profile.json");
        let mut profile = old_shared_profile();
        profile["config"]["log"] = json!({"loglevel":"debug"});
        let changed = serde_json::to_vec_pretty(&profile).unwrap();
        std::fs::write(&path, &changed).unwrap();
        for _ in 0..2 {
            let (loaded, revision, recovery) = load_profile(&path, "test-owner").unwrap();
            assert!(loaded.is_none());
            assert_eq!(revision, 7);
            assert_eq!(recovery.unwrap().code, "STATE_INTEGRITY");
            assert_eq!(std::fs::read(&path).unwrap(), changed);
            let backups: Vec<_> = std::fs::read_dir(&root)
                .unwrap()
                .map(|e| e.unwrap().path())
                .filter(|p| p != &path)
                .collect();
            assert_eq!(backups.len(), 1);
            assert_eq!(std::fs::read(&backups[0]).unwrap(), changed);
        }
        assert_eq!(
            load_profile(&path, "another-owner").err().unwrap().code,
            "OWNER_MISMATCH"
        );
        let config = direct_example();
        let repaired = json!({"ownerSid":"test-owner","revision":8,"hash":config_hash(&config),"config":config});
        storage::write(&path, &repaired).unwrap();
        let (loaded, _, recovery) = load_profile(&path, "test-owner").unwrap();
        assert!(loaded.is_some());
        assert!(recovery.is_none());
        std::fs::write(&path, b"{broken JSON").unwrap();
        let (loaded, _, recovery) = load_profile(&path, "test-owner").unwrap();
        assert!(loaded.is_none());
        assert_eq!(recovery.unwrap().code, "STATE_INTEGRITY");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn unsupported_capture_version_leaves_the_service_repairable() {
        let (root, _) = checkpoint_fixture();
        let path = root.join("profile.json");
        let mut saved = old_shared_profile();
        saved["capture"]["version"] = json!(3);
        saved["hash"] = json!(config_hash(
            &json!({"config":saved["config"],"capture":saved["capture"]})
        ));
        storage::write(&path, &saved).unwrap();
        let bytes = std::fs::read(&path).unwrap();
        let (profile, revision, error) = load_profile(&path, "test-owner").unwrap();
        assert!(profile.is_none());
        assert_eq!(revision, 7);
        assert!(error
            .unwrap()
            .message
            .contains("capture plan capacity/version"));
        assert_eq!(std::fs::read(&path).unwrap(), bytes);

        let checkpoint = root.join("activation-rollback.json");
        storage::write(&checkpoint, &json!({"previous":saved,"nextRevision":12})).unwrap();
        let (profile, revision, error) = recover_checkpoint(&path, "test-owner", 12, || Ok(()))
            .unwrap()
            .unwrap();
        assert!(profile.is_none());
        assert_eq!(revision, 13);
        assert!(error
            .unwrap()
            .message
            .contains("capture plan capacity/version"));
        assert!(!checkpoint.exists());
        assert!(load_profile(&path, "test-owner").unwrap().2.is_some());
        std::fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn revision_overflow_is_an_error_instead_of_panicking_or_wrapping() {
        assert_eq!(
            advance_revision(u64::MAX).unwrap_err().code,
            "REVISION_EXHAUSTED"
        );
        assert_eq!(advance_revision(u64::MAX - 1).unwrap(), u64::MAX);
    }
    #[test]
    fn readiness_uses_loopback_for_wildcards_and_preserves_specific_ips() {
        for (listen, probe) in [
            ("0.0.0.0", "127.0.0.1"),
            ("::", "::1"),
            ("192.0.2.1", "192.0.2.1"),
            ("2001:db8::1", "2001:db8::1"),
        ] {
            let mut c = direct_example();
            c["inbounds"][0]["listen"] = json!(listen);
            let c = normalize_config(c).unwrap();
            assert_eq!(
                tcp_listeners(&c)[0].ip(),
                probe.parse::<std::net::IpAddr>().unwrap()
            );
            assert_eq!(
                listener_endpoints(&c)[0].address.ip(),
                listen.parse::<std::net::IpAddr>().unwrap()
            );
        }
    }
    #[test]
    fn reports_unassigned_addresses_as_bind_failures() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        drop(listener);
        assert_eq!(
            check_endpoint(ListenerEndpoint {
                address: std::net::SocketAddr::from(([192, 0, 2, 254], port)),
                network: ListenerNetwork::Tcp
            })
            .unwrap_err()
            .code,
            "LISTENER_BIND_FAILED"
        );
    }

    #[test]
    fn rejects_occupied_udp_endpoints_without_stopping_any_process() {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        assert_eq!(
            check_endpoint(ListenerEndpoint {
                address: socket.local_addr().unwrap(),
                network: ListenerNetwork::Udp
            })
            .unwrap_err()
            .code,
            "PORT_IN_USE"
        );
    }
    #[test]
    fn quic_and_wireguard_have_no_tcp_readiness_probe() {
        let mut config = direct_example();
        config["inbounds"] = json!([{"tag":"hy","protocol":"hysteria","listen":"127.0.0.1","port":20920,"streamSettings":{"network":"hysteria"}}]);
        assert!(tcp_listeners(&config).is_empty());
        config["inbounds"][0]["protocol"] = json!("wireguard");
        assert!(tcp_listeners(&config).is_empty());
    }
    #[test]
    fn only_generated_loopback_tcp_failures_can_retry() {
        let original = json!({"inbounds":[{"protocol":"socks","tag":"user","listen":"127.0.0.1","port":30001}]});
        let mut runtime = original.clone();
        runtime["inbounds"]
            .as_array_mut()
            .unwrap()
            .push(json!({"protocol":"socks","tag":"generated","listen":"127.0.0.1","port":30002}));
        assert!(private_listener_failure(
            &runtime,
            &original,
            "failed to listen TCP on 30002 > bind: forbidden"
        ));
        assert!(!private_listener_failure(
            &runtime,
            &original,
            "failed to listen TCP on 30001 > bind: forbidden"
        ));
        assert!(!private_listener_failure(
            &runtime,
            &original,
            "TLS configuration failed on 30002"
        ));
        runtime["inbounds"][1]["listen"] = json!("0.0.0.0");
        assert!(!private_listener_failure(
            &runtime,
            &original,
            "failed to listen TCP on 30002 > bind: forbidden"
        ));
    }
    #[test]
    fn private_listener_retry_is_bounded_and_never_retries_public_failures() {
        let mut calls = 0;
        retry_private_listener(|attempt| {
            calls += 1;
            if attempt < 2 {
                Err(ApiError::new("PRIVATE_LISTENER_RETRY", "busy"))
            } else {
                Ok(())
            }
        })
        .unwrap();
        assert_eq!(calls, 3);
        calls = 0;
        let error = retry_private_listener(|_| {
            calls += 1;
            Err(ApiError::new("PRIVATE_LISTENER_RETRY", "busy"))
        })
        .unwrap_err();
        assert_eq!(calls, 3);
        assert_eq!(error.code, "XRAY_START_FAILED");
        calls = 0;
        let error = retry_private_listener(|_| {
            calls += 1;
            Err(ApiError::new("XRAY_START_FAILED", "user input is busy"))
        })
        .unwrap_err();
        assert_eq!(calls, 1);
        assert_eq!(error.message, "user input is busy");
    }
}
