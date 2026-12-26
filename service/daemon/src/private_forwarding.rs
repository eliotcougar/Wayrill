use crate::{
    native::{self, CoreIdentity, CoreProcess},
    sockets::LoopbackListeners,
    storage,
    tun::OutboundEgress,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    cell::LazyCell,
    collections::{HashMap, HashSet},
    net::IpAddr,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};
use wayrill_protocol::{params, ApiError, Result};

const FORMAT: &str = "wayrill.private-forward";
const MAX_PROFILES: usize = 16;
const MAX_SERVICES: usize = 32;
const STATE_BYTES: u64 = 1024 * 1024;
const SERVICE_PORT: u16 = 443;
const LOCAL: &str = "127.0.0.1";

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Role {
    Host,
    Viewer,
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Security {
    Tls,
    Reality,
}

#[derive(Clone, Copy, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
enum Transport {
    Raw,
    Ws,
    Xhttp,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Relay {
    address: String,
    port: u16,
    server_name: String,
    security: Security,
    network: Transport,
    public_key: Option<String>,
    short_id: Option<String>,
    alpn: Option<Vec<String>>,
    path: Option<String>,
    host: Option<String>,
    mode: Option<String>,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Service {
    id: String,
    name: String,
    local_port: u16,
}

#[derive(Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Profile {
    format: String,
    version: u8,
    id: String,
    name: String,
    role: Role,
    relay: Relay,
    credential: String,
    services: Vec<Service>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    profile: Profile,
    enabled: bool,
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Saved {
    entries: Vec<Entry>,
}

fn invalid(message: &str) -> ApiError {
    ApiError::new("PRIVATE_FORWARDING", message)
}

fn uuid(value: &str) -> bool {
    value.len() == 36
        && value.bytes().enumerate().all(|(index, byte)| match index {
            8 | 13 | 18 | 23 => byte == b'-',
            _ => matches!(byte, b'0'..=b'9' | b'a'..=b'f'),
        })
}

fn address(value: &str) -> bool {
    match value.parse::<IpAddr>() {
        Ok(ip) => !ip.is_unspecified(),
        Err(_) => {
            !value.is_empty()
                && value.len() <= 253
                && value.trim_end_matches('.').split('.').all(|label| {
                    !label.is_empty()
                        && label.len() <= 63
                        && !label.starts_with('-')
                        && !label.ends_with('-')
                        && label
                            .bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'-')
                })
        }
    }
}

fn label(value: &str) -> bool {
    !value.trim().is_empty()
        && value.encode_utf16().count() <= 100
        && !value.chars().any(char::is_control)
}

impl Profile {
    fn validate(&self) -> Result<()> {
        if self.format != FORMAT
            || self.version != 1
            || !uuid(&self.id)
            || !uuid(&self.credential)
            || !label(&self.name)
            || self.services.is_empty()
            || self.services.len() > MAX_SERVICES
            || (self.role == Role::Host
                && (self.services.len() != 1 || self.services[0].id != self.id))
        {
            return Err(invalid("Invalid private forwarding profile."));
        }
        let relay = &self.relay;
        if !address(&relay.address)
            || !address(&relay.server_name)
            || relay.port == 0
            || relay.host.as_deref().is_some_and(|host| !address(host))
            || relay.path.as_deref().is_some_and(|path| {
                !path.starts_with('/') || path.len() > 512 || path.chars().any(char::is_control)
            })
            || match relay.security {
                Security::Tls => relay.public_key.is_some() || relay.short_id.is_some(),
                Security::Reality => {
                    relay.network == Transport::Ws
                        || relay.alpn.is_some()
                        || !relay.public_key.as_deref().is_some_and(|key| {
                            use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine};
                            key.len() == 43
                                && URL_SAFE_NO_PAD
                                    .decode(key)
                                    .is_ok_and(|bytes| bytes.len() == 32)
                        })
                        || !relay.short_id.as_deref().is_some_and(|id| {
                            id.len() <= 16
                                && id.len().is_multiple_of(2)
                                && id.bytes().all(|byte| byte.is_ascii_hexdigit())
                        })
                }
            }
            || relay.alpn.as_ref().is_some_and(|protocols| {
                protocols.is_empty()
                    || protocols.len() > 3
                    || protocols
                        .iter()
                        .any(|protocol| !["h2", "http/1.1", "h3"].contains(&protocol.as_str()))
            })
            || (relay.network == Transport::Raw && (relay.path.is_some() || relay.host.is_some()))
            || relay.mode.as_deref().is_some_and(|mode| {
                relay.network != Transport::Xhttp
                    || !["auto", "packet-up", "stream-up", "stream-one"].contains(&mode)
            })
        {
            return Err(invalid("Invalid or unsupported secure relay settings."));
        }
        let mut ids = HashSet::new();
        let mut ports = HashSet::new();
        if self.services.iter().any(|service| {
            !uuid(&service.id)
                || !label(&service.name)
                || service.local_port == 0
                || !ids.insert(&service.id)
                || !ports.insert(service.local_port)
        }) {
            return Err(invalid(
                "Each service must have a distinct identity and local port.",
            ));
        }
        Ok(())
    }

    fn config(&self, egress: Option<&OutboundEgress>) -> Result<Value> {
        let relay = &self.relay;
        let mut stream = json!({"network":relay.network, "security":relay.security});
        match relay.security {
            Security::Tls => {
                stream["tlsSettings"] = json!({"serverName":relay.server_name, "useSystemCA":true});
                if let Some(alpn) = &relay.alpn {
                    stream["tlsSettings"]["alpn"] = json!(alpn);
                }
            }
            Security::Reality => {
                stream["realitySettings"] = json!({
                    "serverName":relay.server_name, "fingerprint":"chrome",
                    "password":relay.public_key, "shortId":relay.short_id,
                });
            }
        }
        if relay.network != Transport::Raw {
            let mut options = json!({});
            if let Some(path) = &relay.path {
                options["path"] = json!(path);
            }
            if let Some(host) = &relay.host {
                options["host"] = json!(host);
            }
            if let Some(mode) = &relay.mode {
                options["mode"] = json!(mode);
            }
            stream[if relay.network == Transport::Ws {
                "wsSettings"
            } else {
                "xhttpSettings"
            }] = options;
        }
        let mut relay_out = json!({
            "tag":"relay", "protocol":"vless",
            "settings":{
                "address":relay.address, "port":relay.port,
                "id":self.credential, "encryption":"none",
            },
            "streamSettings":stream,
        });
        let mut inbounds = Vec::new();
        let mut rules = Vec::new();
        let mut outbounds = vec![json!({"protocol":"blackhole","tag":"block"})];
        match self.role {
            Role::Host => {
                let service = &self.services[0];
                relay_out["settings"]["reverse"] = json!({"tag":"private-origin"});
                rules.push(json!({
                    "type":"field", "inboundTag":["private-origin"], "network":"tcp",
                    "domain":[format!("full:{}.invalid", service.id)], "port":SERVICE_PORT,
                    "outboundTag":"origin",
                }));
                outbounds.push(json!({
                    "tag":"origin", "protocol":"freedom",
                    "settings":{
                        "redirect":format!("{LOCAL}:{}", service.local_port),
                        "finalRules":[{"action":"allow","network":"tcp","ip":["127.0.0.1/32"],
                            "port":service.local_port}],
                    },
                }));
            }
            Role::Viewer => {
                for service in &self.services {
                    inbounds.push(json!({
                        "tag":service.id, "protocol":"tunnel", "listen":LOCAL,
                        "port":service.local_port, "settings":{
                            "allowedNetwork":"tcp", "rewriteAddress":format!("{}.invalid",service.id),
                            "rewritePort":SERVICE_PORT,
                        },
                    }));
                }
                rules.push(json!({
                    "type":"field", "network":"tcp",
                    "inboundTag":self.services.iter().map(|s| &s.id).collect::<Vec<_>>(),
                    "outboundTag":"relay",
                }));
            }
        }
        outbounds.push(relay_out);
        let mut config = json!({
            "log":{"loglevel":"warning"},
            "inbounds":inbounds, "outbounds":outbounds, "routing":{"rules":rules},
        });
        if let Some(egress) = egress {
            egress.bind(&mut config)?;
        }
        Ok(config)
    }
}

impl Saved {
    fn validate(&self) -> Result<()> {
        if self.entries.len() > MAX_PROFILES {
            return Err(invalid(
                "At most 16 private forwarding profiles can be saved.",
            ));
        }
        let mut profiles = HashSet::new();
        let mut active_ports = HashSet::new();
        let mut origins = HashSet::new();
        for entry in &self.entries {
            let profile = &entry.profile;
            profile.validate()?;
            if !profiles.insert(&profile.id) {
                return Err(invalid("Duplicate private forwarding profile."));
            }
            if entry.enabled
                && profile.role == Role::Viewer
                && profile
                    .services
                    .iter()
                    .any(|s| !active_ports.insert(s.local_port))
            {
                return Err(invalid("Two enabled viewers use the same local port."));
            }
            if entry.enabled && profile.role == Role::Host {
                origins.insert(profile.services[0].local_port);
            }
        }
        if !active_ports.is_disjoint(&origins) {
            return Err(invalid(
                "A viewer listener cannot use a port published from this PC.",
            ));
        }
        Ok(())
    }
}

enum Runtime {
    Starting(CoreProcess, Instant),
    Running(CoreProcess),
    Waiting { error: ApiError, retry_at: Instant },
}

impl Runtime {
    fn failed(now: Instant, error: ApiError) -> Self {
        Self::Waiting {
            error,
            retry_at: now + Duration::from_secs(10),
        }
    }

    fn update(
        self,
        now: Instant,
        launch: impl FnOnce() -> Result<CoreProcess>,
        ready: impl FnOnce(&CoreProcess) -> Result<bool>,
    ) -> Self {
        let check = |core: &CoreProcess| {
            if let Some(code) = core.exit_code()? {
                return Err(invalid(&format!("The private forwarding core stopped (exit {code}). Review the relay settings and local ports.")));
            }
            Ok(())
        };
        match self {
            Self::Waiting { retry_at, .. } if now >= retry_at => match launch() {
                Ok(core) => Self::Starting(core, now + native::XRAY_CONFIG_LOAD_TIMEOUT),
                Err(error) => Self::failed(now, error),
            },
            Self::Starting(core, deadline) => match check(&core).and_then(|()| ready(&core)) {
                Ok(true) => Self::Running(core),
                Ok(false) if now < deadline => Self::Starting(core, deadline),
                Ok(false) => {
                    Self::failed(now, invalid("Private forwarding did not start in time."))
                }
                Err(error) => Self::failed(now, error),
            },
            Self::Running(core) => match check(&core) {
                Ok(()) => Self::Running(core),
                Err(error) => Self::failed(now, error),
            },
            waiting => waiting,
        }
    }
}

// Losing the captured uplink must retire even a previously unbound worker.
#[derive(PartialEq, Eq)]
enum Binding {
    System,
    AwaitingUplink,
    Captured(OutboundEgress),
}

pub struct Manager {
    path: PathBuf,
    saved: Saved,
    error: Option<ApiError>,
    workers: HashMap<String, Runtime>,
    binding: Binding,
}

impl Manager {
    pub fn open(path: PathBuf) -> Self {
        let load = || {
            match std::fs::metadata(&path) {
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
                    return Ok(Saved::default())
                }
                Err(error) => {
                    return Err(ApiError::io("Inspect private forwarding storage", error))
                }
                Ok(meta) if meta.len() > STATE_BYTES => {
                    return Err(invalid(
                        "Private forwarding storage exceeds its size limit.",
                    ))
                }
                Ok(_) => {}
            }
            let encrypted = std::fs::read(&path)
                .map_err(|err| ApiError::io("Read private forwarding storage", err))?;
            let plain = storage::dpapi(&encrypted, false)?;
            let saved: Saved = serde_json::from_slice(&plain)
                .map_err(|_| invalid("The saved private forwarding profiles could not be read."))?;
            saved.validate()?;
            Ok(saved)
        };
        let (saved, error) = match load() {
            Ok(saved) => (saved, None),
            Err(error) => (Saved::default(), Some(error)),
        };
        Self {
            path,
            saved,
            error,
            workers: HashMap::new(),
            binding: Binding::System,
        }
    }

    fn list(&self) -> Value {
        json!({"error":self.error,"profiles":self.saved.entries.iter().map(|entry| {
            let profile = &entry.profile;
            let (state, error) = match self.workers.get(&profile.id) {
                Some(Runtime::Running(_)) => ("running", None),
                Some(Runtime::Waiting { error, .. }) => ("waiting", Some(error)),
                _ if entry.enabled => ("starting", None),
                _ => ("stopped", None),
            };
            json!({
                "id":profile.id, "name":profile.name, "role":profile.role,
                "relay":profile.relay.address, "relayPort":profile.relay.port,
                "services":profile.services, "enabled":entry.enabled, "state":state, "error":error,
            })
        }).collect::<Vec<_>>()})
    }

    pub fn handle(&mut self, method: &str, input: Value) -> Result<Value> {
        if method == "privateForwarding.list" {
            if input.as_object().is_none_or(|fields| !fields.is_empty()) {
                return Err(invalid("Private forwarding status takes no parameters."));
            }
            return Ok(self.list());
        }
        if let Some(error) = &self.error {
            return Err(error.clone());
        }
        let mut draft = self.saved.clone();
        let id = match method {
            "privateForwarding.import" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Import {
                    profile: Profile,
                }
                let mut profile = params::<Import>(input)?.profile;
                profile.validate()?;
                let id = profile.id.clone();
                if let Some(existing) = draft.entries.iter_mut().find(|e| e.profile.id == id) {
                    if profile.role != existing.profile.role {
                        return Err(invalid("The new profile has a different forwarding role."));
                    }
                    // Keep PC-specific ports for services the updated profile retains.
                    let old = &existing.profile.services;
                    let retained = profile
                        .services
                        .iter()
                        .filter_map(|service| {
                            old.iter()
                                .find(|previous| previous.id == service.id)
                                .map(|previous| (&service.id, previous.local_port))
                        })
                        .map(|(id, port)| (id.clone(), port))
                        .collect::<HashMap<_, _>>();
                    let mut used: HashSet<_> = retained.values().copied().collect();
                    for service in &mut profile.services {
                        if let Some(port) = retained.get(&service.id) {
                            service.local_port = *port;
                        } else if !used.insert(service.local_port) {
                            service.local_port = (15900..=u16::MAX)
                                .find(|port| used.insert(*port))
                                .ok_or_else(|| {
                                    invalid("No available local port for the new service.")
                                })?;
                        }
                    }
                    if existing.profile == profile {
                        return Ok(self.list());
                    }
                    if existing.enabled {
                        return Err(invalid("Stop this profile before importing an update."));
                    }
                    existing.profile = profile;
                } else {
                    draft.entries.push(Entry {
                        profile,
                        enabled: false,
                    });
                }
                id
            }
            "privateForwarding.start" | "privateForwarding.stop" | "privateForwarding.remove" => {
                #[derive(Deserialize)]
                #[serde(deny_unknown_fields)]
                struct Target {
                    id: String,
                }
                let Target { id } = params(input)?;
                let index = draft
                    .entries
                    .iter()
                    .position(|e| e.profile.id == id)
                    .ok_or_else(|| invalid("The private forwarding profile no longer exists."))?;
                if method == "privateForwarding.remove" {
                    draft.entries.remove(index);
                } else {
                    let enabled = method == "privateForwarding.start";
                    if draft.entries[index].enabled == enabled {
                        return Ok(self.list());
                    }
                    draft.entries[index].enabled = enabled;
                }
                id
            }
            "privateForwarding.port" => {
                #[derive(Deserialize)]
                #[serde(rename_all = "camelCase", deny_unknown_fields)]
                struct Port {
                    id: String,
                    service: String,
                    local_port: u16,
                }
                let Port {
                    id,
                    service,
                    local_port,
                } = params(input)?;
                let entry = draft
                    .entries
                    .iter_mut()
                    .find(|e| e.profile.id == id && !e.enabled)
                    .ok_or_else(|| invalid("Stop forwarding before changing local ports."))?;
                let destination = entry
                    .profile
                    .services
                    .iter_mut()
                    .find(|s| s.id == service)
                    .ok_or_else(|| invalid("This private service is no longer configured."))?;
                destination.local_port = local_port;
                id
            }
            _ => {
                return Err(ApiError::new(
                    "METHOD_NOT_FOUND",
                    "Unknown private forwarding command.",
                ))
            }
        };
        draft.validate()?;
        let bytes = serde_json::to_vec(&draft)
            .map_err(|err| ApiError::io("Encode private forwarding profiles", err))?;
        storage::write_bytes(&self.path, &storage::dpapi(&bytes, true)?)?;
        self.saved = draft;
        self.workers.remove(&id);
        Ok(self.list())
    }

    pub fn enabled(&self) -> bool {
        self.saved.entries.iter().any(|entry| entry.enabled)
    }

    pub fn tick(
        &mut self,
        now: Instant,
        exe: &Path,
        captured: bool,
        resolve: impl FnOnce() -> Result<OutboundEgress>,
    ) {
        // Capture changes invalidate existing connections. Without capture,
        // interface discovery is needed only when actually launching a worker.
        let egress = LazyCell::new(resolve);
        let binding = if captured {
            match &*egress {
                Ok(selection) => Binding::Captured(selection.clone()),
                Err(_) => Binding::AwaitingUplink,
            }
        } else {
            Binding::System
        };
        if self.binding != binding {
            self.workers.clear();
            self.binding = binding;
        }
        let listeners = LazyCell::new(LoopbackListeners::read);
        let launcher = native::CoreLauncher::new(exe);
        for entry in self.saved.entries.iter().filter(|entry| entry.enabled) {
            let profile = &entry.profile;
            let worker = self
                .workers
                .remove(&profile.id)
                .unwrap_or_else(|| Runtime::Waiting {
                    error: invalid("Starting private forwarding."),
                    retry_at: now,
                });
            let launch = || {
                let config = profile.config(Some(egress.as_ref().map_err(Clone::clone)?))?;
                launcher.spawn(
                    CoreIdentity::LocalService,
                    &config,
                    native::Role::Standalone,
                )
            };
            let ready = |core: &CoreProcess| match profile.role {
                Role::Host => Ok(core.started()),
                Role::Viewer => Ok(listeners
                    .as_ref()
                    .map_err(Clone::clone)?
                    .owns(core.pid, profile.services.iter().map(|s| s.local_port))),
            };
            self.workers
                .insert(profile.id.clone(), worker.update(now, launch, ready));
        }
    }

    pub fn shutdown(&mut self) {
        self.workers.clear();
    }
}
