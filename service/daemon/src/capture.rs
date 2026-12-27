//! TUN attribution metadata and the service-owned GPL worker bridge.
use crate::native::{verify_hash, Handle};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    fs::File,
    io::{BufRead, BufReader, Write},
    os::windows::{io::AsRawHandle, process::CommandExt},
    path::Path,
    process::{Child, Command, Stdio},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};
use wayrill_protocol::{ApiError, Result};
use windows_sys::Win32::System::JobObjects::*;

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Selector {
    pub kind: String,
    pub value: String,
    pub mode: String,
    pub children: bool,
    pub enabled: bool,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Input {
    pub source: String,
    pub tag: String,
    #[serde(default)]
    pub predicates: Vec<Vec<Selector>>,
    #[serde(default)]
    pub masks: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub nat_tag: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ambiguous_mask: Option<String>,
}

// The wire format pads every profile to the reserved identity's width.
// For example, when 0..f are all used, ambiguity needs 10 and zero becomes 00.
pub(crate) fn identity_width(predicate_count: usize, ambiguous_mask: Option<&str>) -> usize {
    ambiguous_mask.map_or_else(|| predicate_count.div_ceil(4).max(1), str::len)
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Plan {
    pub version: u32,
    pub inputs: Vec<Input>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub priority: Option<TrafficPriority>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tun_sharing: Option<crate::tun::sharing::Options>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub sharing_disabled: bool,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TrafficPriority {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    high: Option<PriorityClass>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    background: Option<PriorityClass>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    sharing: Option<SharingPriority>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    upload_bytes_per_second: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    download_bytes_per_second: Option<u64>,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
enum SharingPriority {
    High,
    Background,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct PriorityClass {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    predicate: Option<usize>,
    ports: Vec<[u16; 2]>,
}

impl TrafficPriority {
    fn validate(&self, plan: &Plan) -> Result<()> {
        if self.sharing.is_some() && plan.tun_sharing.is_none() {
            return Err(invalid("Shared priority requires ICS TUN."));
        }
        let limits = [self.upload_bytes_per_second, self.download_bytes_per_second];
        if limits
            .into_iter()
            .flatten()
            .any(|rate| !(12_500..=12_500_000_000).contains(&rate))
        {
            return Err(invalid(
                "TUN bandwidth limits must be between 0.1 and 100000 Mbit/s.",
            ));
        }
        match (&self.high, &self.background) {
            (None, None) if self.sharing.is_none() && limits == [None, None] => {
                return Err(invalid("Empty traffic priority."))
            }
            (Some(high), Some(background))
                if high
                    .ports
                    .iter()
                    .any(|[a, b]| background.ports.iter().any(|[c, d]| a <= d && b >= c)) =>
            {
                return Err(invalid(
                    "A destination port cannot have both high and background priority.",
                ));
            }
            _ => {}
        }
        for class in [&self.high, &self.background].into_iter().flatten() {
            let host = plan
                .inputs
                .first()
                .ok_or_else(|| invalid("Host priority requires TUN."))?;
            if class
                .predicate
                .is_some_and(|index| index >= host.predicates.len())
                || class.ports.len() > 64
                || class.ports.iter().any(|[lo, hi]| *lo == 0 || lo > hi)
                || class.ports.is_empty() && class.predicate.is_none()
            {
                return Err(invalid(
                    "Invalid TUN priority ports or application condition.",
                ));
            }
        }
        Ok(())
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LoopbackChanges {
    pub expected_version: String,
    pub changes: Vec<LoopbackChange>,
}
#[derive(Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct LoopbackChange {
    pub family: String,
    pub enabled: bool,
}
fn invalid(message: &str) -> ApiError {
    ApiError::new("INVALID_CAPTURE", message)
}

/// Old saved plans used private relay templates that must never become ordinary
/// listeners. Project the authenticated profile before it can be resumed.
pub(crate) fn retire_unsupported_inputs(profile: &mut Value) -> HashSet<String> {
    let Some(plan) = profile.get_mut("capture").and_then(Value::as_object_mut) else {
        return HashSet::new();
    };
    plan.remove("interfaces");
    plan.remove("bypassLocalTraffic");
    let Some(inputs) = plan.get_mut("inputs").and_then(Value::as_array_mut) else {
        return HashSet::new();
    };
    let mut retired = HashSet::new();
    inputs.retain_mut(|input| {
        if input["source"] == "tun" {
            let input = input.as_object_mut().unwrap();
            for (key, empty) in [
                ("selectors", json!([])),
                ("ports", json!("")),
                ("networks", json!(["tcp", "udp"])),
            ] {
                if input.get(key) == Some(&empty) {
                    input.remove(key);
                }
            }
            return true;
        }
        if let Some(tag) = input["tag"].as_str() {
            retired.insert(tag.to_owned());
        }
        false
    });
    if retired.is_empty() {
        return retired;
    }
    if inputs.is_empty()
        && plan.get("tunSharing").is_none_or(Value::is_null)
        && plan.get("sharingDisabled") != Some(&Value::Bool(true))
    {
        profile["capture"] = Value::Null;
    }
    let Some(config) = profile.get_mut("config").and_then(Value::as_object_mut) else {
        return retired;
    };
    if let Some(inbounds) = config.get_mut("inbounds").and_then(Value::as_array_mut) {
        inbounds.retain(|input| {
            !input["tag"]
                .as_str()
                .is_some_and(|tag| retired.contains(tag))
        });
    }
    if let Some(outbounds) = config.get_mut("outbounds").and_then(Value::as_array_mut) {
        for outbound in outbounds {
            if outbound["protocol"] == "loopback"
                && outbound["settings"]["inboundTag"]
                    .as_str()
                    .is_some_and(|tag| retired.contains(tag))
            {
                *outbound = json!({"tag":outbound["tag"],"protocol":"blackhole"});
            }
        }
    }
    if let Some(rules) = config
        .get_mut("routing")
        .and_then(|routing| routing.get_mut("rules"))
        .and_then(Value::as_array_mut)
    {
        let mut index = 0;
        let mut kept = Vec::with_capacity(rules.len());
        rules.retain_mut(|rule| {
            let original_index = index;
            index += 1;
            if let Some(scope) = rule.get_mut("inboundTag") {
                // Native Xray rules can encode StringList as comma-separated text.
                // Project it to an array only when the retired input is present.
                if let Some(csv) = scope.as_str() {
                    if csv.split(',').any(|tag| retired.contains(tag)) {
                        *scope = json!(csv.split(',').collect::<Vec<_>>());
                    }
                }
                if let Some(tags) = scope.as_array_mut() {
                    let had_scope = !tags.is_empty();
                    tags.retain(|tag| !tag.as_str().is_some_and(|tag| retired.contains(tag)));
                    if had_scope && tags.is_empty() {
                        return false;
                    }
                }
            }
            kept.push(original_index);
            true
        });
        for pointer in [
            "/displayNames/routing",
            "/routingPredicates",
            "/displayNames/routingPredicates",
        ] {
            let Some(routing) = profile.pointer_mut(pointer).and_then(Value::as_object_mut) else {
                continue;
            };
            let mut old = std::mem::take(routing);
            for (next, prev) in kept.iter().enumerate() {
                if let Some(name) = old.remove(&prev.to_string()) {
                    routing.insert(next.to_string(), name);
                }
            }
        }
    }
    retired
}
fn text(value: &str, max: usize) -> bool {
    !value.trim().is_empty() && value.len() <= max && !value.chars().any(char::is_control)
}
fn absolute_windows_path(value: &str) -> bool {
    let bytes = value.as_bytes();
    value.starts_with("\\\\")
        || (bytes.first().is_some_and(u8::is_ascii_alphabetic)
            && bytes.get(1) == Some(&b':')
            && matches!(bytes.get(2), Some(b'\\' | b'/')))
}
pub(crate) fn validate_sharing_settings(settings: &Value) -> Result<()> {
    if settings["autoSystemRoutingTable"]
        .as_array()
        .is_none_or(|routes| !routes.is_empty())
        || settings
            .get("autoSystemWfpBlockLeak")
            .is_some_and(|v| v.as_array().is_none_or(|a| !a.is_empty()))
        || settings.get("dns").is_some()
    {
        return Err(invalid(
            "ICS TUN must not install host capture routes, DNS or WFP blocking.",
        ));
    }
    Ok(())
}

pub fn validate(plan: Option<&Plan>, config: &Value) -> Result<()> {
    let tuns = config["inbounds"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|i| i["protocol"] == "tun")
        .count();
    if tuns > 2 || (tuns > 1 && plan.is_none_or(|p| p.tun_sharing.is_none())) {
        return Err(invalid("Use at most one host TUN and one ICS TUN."));
    }
    let Some(plan) = plan else {
        return Ok(());
    };
    if plan.version != 2
        || (plan.inputs.is_empty() && plan.tun_sharing.is_none() && !plan.sharing_disabled)
        || (plan.sharing_disabled && plan.tun_sharing.is_some())
        || plan.inputs.len() > 1
    {
        return Err(invalid("Invalid capture plan capacity/version."));
    }
    if let Some(priority) = &plan.priority {
        priority.validate(plan)?;
    }
    if serde_json::to_vec(plan)
        .map_err(|_| invalid("Invalid capture plan."))?
        .len()
        > 2 * 1024 * 1024
    {
        return Err(invalid("Capture plan exceeds 2 MiB."));
    }
    let inbounds = config["inbounds"]
        .as_array()
        .ok_or_else(|| invalid("Capture needs Xray inbounds."))?;
    if let Some(sharing) = &plan.tun_sharing {
        if !text(&sharing.tag, 128)
            || !crate::tun::sharing::valid_options(sharing)
            || plan.inputs.iter().any(|i| i.tag == sharing.tag)
            || !inbounds
                .iter()
                .any(|i| i["protocol"] == "tun" && i["tag"].as_str() == Some(&sharing.tag))
        {
            return Err(invalid(
                "ICS support must reference the enabled TUN inbound.",
            ));
        }
    }
    if let Some(sharing) = &plan.tun_sharing {
        if sharing.ipv6
            && !inbounds
                .iter()
                .filter(|i| i["protocol"] == "tun" && i["tag"] != sharing.tag)
                .any(|i| crate::tun::client_ipv6_settings(&i["settings"]).unwrap_or(false))
        {
            return Err(ApiError::new("ICS_IPV6_TUN","IPv6 sharing requires an enabled dual-stack host TUN with complete IPv6 capture and MTU at least 1280."));
        }
    }
    if let Some(sharing) = &plan.tun_sharing {
        let input = inbounds.iter().find(|i| i["tag"] == sharing.tag).unwrap();
        validate_sharing_settings(&input["settings"])?;
        for tag in &sharing.upstream_tags {
            if !config["outbounds"].as_array().is_some_and(|outbounds| {
                outbounds
                    .iter()
                    .any(|o| o["tag"] == *tag && o["protocol"] == "freedom")
            }) {
                return Err(invalid(
                    "ICS upstream binding must refer to a Direct outbound.",
                ));
            }
        }
        for rule in config["routing"]["rules"].as_array().into_iter().flatten() {
            if rule["inboundTag"]
                .as_array()
                .is_none_or(|tags| tags.is_empty() || tags.iter().any(|t| t == &sharing.tag))
                && [
                    "process",
                    "sourceIP",
                    "sourcePort",
                    "user",
                    "localIP",
                    "localPort",
                    "localOS",
                    "vlessRoute",
                ]
                .iter()
                .any(|key| rule.get(key).is_some())
            {
                return Err(invalid("ICS traffic cannot match host processes, proxy accounts or original client identity. Scope that rule to a host input."));
            }
        }
    }
    for input in &plan.inputs {
        if !text(&input.tag, 128) {
            return Err(invalid("Invalid TUN input tag."));
        }
        let inbound = inbounds
            .iter()
            .find(|i| i["tag"].as_str() == Some(&input.tag))
            .ok_or_else(|| invalid("Capture tag has no inbound."))?;
        if input.source != "tun"
            || inbound["protocol"] != "tun"
            || input
                .nat_tag
                .as_deref()
                .is_some_and(|tag| !matches!(tag, "wr-n" | "wayrill-runtime-nat"))
        {
            return Err(invalid("Invalid TUN application scope."));
        }
        if input.predicates.len() > 768
            || input.predicates.iter().map(Vec::len).sum::<usize>() > 4096
        {
            return Err(invalid("Windows application predicates exceed capacity."));
        }
        let digits = identity_width(input.predicates.len(), None);
        if let Some(mask) = &input.ambiguous_mask {
            if mask.len() < digits
                || mask.len() > 192
                || !mask
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                || input
                    .masks
                    .iter()
                    .any(|m| m.trim_start_matches('0') == mask.trim_start_matches('0'))
            {
                return Err(invalid("Invalid ambiguous TUN identity profile."));
            }
        }
        {
            let mut masks = HashSet::new();
            if input.masks.is_empty()
                || input.masks.len() > 4096
                || !input.masks.contains(&"0".repeat(digits))
            {
                return Err(invalid("Invalid Windows identity profiles."));
            }
            for mask in &input.masks {
                if mask.len() != digits
                    || !mask
                        .bytes()
                        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
                    || !masks.insert(mask)
                {
                    return Err(invalid("Invalid or duplicate Windows identity profile."));
                }
                if (input.predicates.is_empty() && mask != "0")
                    || (input.predicates.len() % 4 != 0
                        && u8::from_str_radix(&mask[..1], 16).unwrap()
                            >= 1 << (input.predicates.len() % 4))
                {
                    return Err(invalid(
                        "Windows identity profile exceeds its predicate width.",
                    ));
                }
            }
        }
        if input
            .predicates
            .iter()
            .any(|p| p.is_empty() || p.iter().all(|s| !s.enabled))
        {
            return Err(invalid("An application predicate needs enabled selectors."));
        }
        for s in input.predicates.iter().flatten() {
            if !text(&s.value, 4096)
                || !["process", "package", "service"].contains(&s.kind.as_str())
                || !["name", "path", "folder"].contains(&s.mode.as_str())
                || (s.kind == "service" && s.children)
            {
                return Err(invalid("Invalid process, package or service selector."));
            }
            if s.kind == "process" && s.mode != "name" && !absolute_windows_path(&s.value) {
                return Err(invalid("Executable and folder paths must be absolute."));
            }
        }
    }
    Ok(())
}
pub(crate) struct Worker {
    resource_sample: Option<Instant>,
    child: Child,
    input: mpsc::SyncSender<(u64, Vec<u8>)>,
    written: mpsc::Receiver<(u64, Result<()>)>,
    output: mpsc::Receiver<Result<Value>>,
    job: Handle,
    sequence: u64,
    graceful_stop: bool,
    synchronized: bool,
}
impl Worker {
    pub(crate) fn spawn_attribution(root: &Path) -> Result<Self> {
        let entries: Vec<Value> = serde_json::from_str(include_str!("attribution-manifest.json"))
            .map_err(|_| invalid("Invalid embedded attribution manifest."))?;
        if entries.is_empty() {
            return Err(invalid("The attribution worker has not been packaged."));
        }
        for entry in entries {
            verify_hash(
                &root.join(entry["path"].as_str().unwrap()),
                entry["sha256"].as_str().unwrap(),
            )?;
        }
        let job = crate::native::limited_job(1, 512 * 1024 * 1024)?;
        let mut child = Command::new(root.join("wayrill-attribution.exe"))
            .current_dir(root)
            .creation_flags(0x08000000)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| ApiError::io("Start attribution worker", e))?;
        // SAFETY: Both the configured job and the newly spawned child own live handles.
        if unsafe { AssignProcessToJobObject(job.0, child.as_raw_handle()) } == 0 {
            let error = crate::native::os_error("Contain attribution worker");
            let _ = child.kill();
            let _ = child.wait();
            return Err(error);
        }
        crate::diagnostics::output(child.stderr.take().unwrap(), "attribution").inspect_err(
            |_| {
                let _ = child.kill();
                let _ = child.wait();
            },
        )?;
        let mut stdin = child.stdin.take().unwrap();
        let (input, requests) = mpsc::sync_channel::<(u64, Vec<u8>)>(1);
        let (acknowledge, written) = mpsc::sync_channel(1);
        let stdout = child.stdout.take().unwrap();
        let (send, output) = mpsc::sync_channel(4);
        std::thread::Builder::new()
            .name("wayrill-attribution-output".into())
            .spawn(move || {
                let mut reader = BufReader::new(stdout);
                loop {
                    let mut bytes = Vec::new();
                    let result = std::io::Read::take(&mut reader, 8 * 1024 * 1024 + 1)
                        .read_until(b'\n', &mut bytes);
                    match result {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {}
                    };
                    if bytes.len() > 8 * 1024 * 1024 || bytes.last() != Some(&b'\n') {
                        let _ = send.try_send(Err(ApiError::new(
                            "CAPTURE_ERROR",
                            "Worker response exceeds capacity.",
                        )));
                        break;
                    }
                    let parsed = serde_json::from_slice(&bytes)
                        .map_err(|_| ApiError::new("CAPTURE_ERROR", "Invalid worker response."));
                    if send.send(parsed).is_err() {
                        break;
                    }
                }
            })
            .map_err(|error| {
                let _ = child.kill();
                let _ = child.wait();
                ApiError::io("Start capture output reader", error)
            })?;
        std::thread::Builder::new()
            .name("wayrill-attribution-input".into())
            .spawn(move || {
                while let Ok((id, frame)) = requests.recv() {
                    let result = stdin
                        .write_all(&frame)
                        .map_err(|e| ApiError::io("Write capture request", e));
                    let failed = result.is_err();
                    if acknowledge.send((id, result)).is_err() || failed {
                        break;
                    }
                }
            })
            .map_err(|error| {
                let _ = child.kill();
                let _ = child.wait();
                ApiError::io("Start capture input writer", error)
            })?;
        Ok(Self {
            child,
            input,
            written,
            output,
            job,
            sequence: 0,
            graceful_stop: true,
            resource_sample: None,
            synchronized: true,
        })
    }
    pub(crate) fn abort(mut self) {
        self.graceful_stop = false;
    }
    pub(crate) fn stop_attribution(&mut self) -> Result<()> {
        self.call_inner("stop", json!({}), None, Some(Duration::from_secs(1)))?;
        Ok(())
    }

    pub(crate) fn timezone_pipes(&mut self) -> Result<(File, File)> {
        use windows_sys::Win32::{
            Foundation::{DuplicateHandle, DUPLICATE_SAME_ACCESS},
            System::Threading::GetCurrentProcess,
        };
        let (child_read, parent_write) = crate::native::file_pipe()?;
        let (parent_read, child_write) = crate::native::file_pipe()?;
        let duplicate = |file: &File| -> Result<usize> {
            let mut handle = std::ptr::null_mut();
            // Duplicate each end directly into this child only. A failed
            // handoff is handled by terminating the newly spawned child.
            // SAFETY: File and child are borrowed for the call and handle receives an independent,
            // child-local copy.
            if unsafe {
                DuplicateHandle(
                    GetCurrentProcess(),
                    file.as_raw_handle(),
                    self.child.as_raw_handle(),
                    &mut handle,
                    0,
                    0,
                    DUPLICATE_SAME_ACCESS,
                )
            } == 0
            {
                return Err(crate::native::os_error("Transfer timezone pipe"));
            }
            Ok(handle as usize)
        };
        let (read, write) = (duplicate(&child_read)?, duplicate(&child_write)?);
        self.call("timezone.attach", json!({"read":read,"write":write}))?;
        Ok((parent_read, parent_write))
    }

    pub(crate) fn running(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }
    pub(crate) fn usable(&mut self) -> bool {
        self.synchronized && self.running()
    }
    pub(crate) fn call(&mut self, method: &str, data: Value) -> Result<Value> {
        self.call_inner(method, data, None, None)
    }
    pub(crate) fn call_until_stopped(
        &mut self,
        method: &str,
        data: Value,
        stop: &AtomicBool,
    ) -> Result<Value> {
        self.call_inner(method, data, Some(stop), None)
    }
    fn call_inner(
        &mut self,
        method: &str,
        data: Value,
        stop: Option<&AtomicBool>,
        timeout: Option<Duration>,
    ) -> Result<Value> {
        if stop.is_some_and(|flag| flag.load(Ordering::Acquire)) {
            return Err(ApiError::new(
                "CANCELLED",
                "The attribution worker is being retired.",
            ));
        }
        if method == "stop"
            || self
                .resource_sample
                .is_none_or(|sample| sample.elapsed() >= Duration::from_secs(60))
        {
            crate::diagnostics::process("attribution", self.child.id());
            self.resource_sample = Some(Instant::now());
        }
        if !self.synchronized {
            return Err(ApiError::new(
                "CAPTURE_ERROR",
                "Worker transport is no longer synchronized; restart is required.",
            ));
        }
        let response_timeout = timeout.unwrap_or_else(|| worker_response_timeout(method));
        let operation = if method == "sharing.set" {
            match data["role"].as_i64() {
                Some(0) => "sharing.enablePublic",
                Some(1) => "sharing.enablePrivate",
                _ if data["role"].is_null() => "sharing.disable",
                _ => method,
            }
        } else {
            method
        };
        self.sequence += 1;
        let mut frame =
            serde_json::to_vec(&json!({"id":self.sequence,"method":method,"data":data})).unwrap();
        frame.push(b'\n');
        // After an uncertain exchange, a late response cannot be paired with a
        // new command (including Drop's stop request). Retire the owned job.
        self.synchronized = false;
        let response = (|| {
            let started = Instant::now();
            let deadline = started + response_timeout;
            // A Stop may arrive during a perfectly healthy poll. Give that
            // read-only reply a short window to drain before aborting the job.
            let mut wait = WorkerWait::new(
                stop,
                if method == "applications.status" {
                    Duration::from_secs(1)
                } else {
                    Duration::ZERO
                },
            );
            self.input.try_send((self.sequence, frame)).map_err(|_| {
                ApiError::new("CAPTURE_ERROR", "Capture request writer is unavailable.")
            })?;
            wait_written(
                &self.written,
                self.sequence,
                started + response_timeout.min(Duration::from_secs(15)),
                &mut wait,
            )?;
            let mut deadline = deadline;
            loop {
                let response = wait.receive(
                    &self.output,
                    deadline,
                    "Capture worker stopped responding; the mutation outcome must be reconciled.",
                )??;
                if let Some(progress) = worker_progress(&response, self.sequence, method)? {
                    crate::activity::report(progress);
                    deadline = Instant::now() + response_timeout;
                    continue;
                }
                validate_worker_response(&response, self.sequence)?;
                break Ok(response);
            }
        })()
        .map_err(|mut error: ApiError| {
            error.message = format!("{operation}: {}", error.message);
            if let Ok(Some(status)) = self.child.try_wait() {
                error
                    .message
                    .push_str(&format!(" Worker exited with code {:?}.", status.code()));
            }
            crate::diagnostics::log("attribution", "error", &error.message);
            error
        })?;
        self.synchronized = true;
        if response["ok"] != true {
            return Err(ApiError::new(
                response["error"]["code"]
                    .as_str()
                    .unwrap_or("CAPTURE_ERROR"),
                response["error"]["message"]
                    .as_str()
                    .unwrap_or("Capture operation failed."),
            ));
        }
        Ok(response["result"].clone())
    }
}
fn worker_response_timeout(method: &str) -> Duration {
    // Inactivity bounds, not native completion deadlines. Only a correctly
    // correlated, typed ICS progress frame renews the wait. Never replay a
    // mutation after transport loss.
    Duration::from_secs(match method {
        "applications.detect" => 45,
        "sharing.set" => 30,
        _ => 15,
    })
}
fn worker_progress(
    response: &Value,
    sequence: u64,
    method: &str,
) -> Result<Option<wayrill_protocol::NativeActivity>> {
    let Some(progress) = response.get("progress") else {
        return Ok(None);
    };
    if !matches!(method, "sharing.set" | "sharing.inspect")
        || response["id"].as_u64() != Some(sequence)
        || response.get("ok").is_some()
    {
        return Err(ApiError::new(
            "CAPTURE_ERROR",
            "Invalid native progress identity or envelope.",
        ));
    }
    serde_json::from_value(progress.clone())
        .map(Some)
        .map_err(|_| ApiError::new("CAPTURE_ERROR", "Invalid native progress phase."))
}
fn validate_worker_response(response: &Value, sequence: u64) -> Result<()> {
    if response["id"].as_u64() != Some(sequence) || response["ok"].as_bool().is_none() {
        return Err(ApiError::new(
            "CAPTURE_ERROR",
            "Invalid capture response identity or envelope.",
        ));
    }
    Ok(())
}
fn wait_written(
    written: &mpsc::Receiver<(u64, Result<()>)>,
    sequence: u64,
    deadline: Instant,
    wait: &mut WorkerWait<'_>,
) -> Result<()> {
    let (id, result) = wait.receive(
        written,
        deadline,
        "Capture request write timed out or disconnected.",
    )?;
    if id != sequence {
        return Err(ApiError::new(
            "CAPTURE_ERROR",
            "Capture write identity mismatch.",
        ));
    }
    result
}
pub(crate) fn wait_worker<T>(
    receiver: &mpsc::Receiver<T>,
    deadline: Instant,
    stop: Option<&AtomicBool>,
    message: &str,
) -> Result<T> {
    WorkerWait::new(stop, Duration::ZERO).receive(receiver, deadline, message)
}

struct WorkerWait<'a> {
    stop: Option<&'a AtomicBool>,
    grace: Duration,
    stop_at: Option<Instant>,
}

impl<'a> WorkerWait<'a> {
    fn new(stop: Option<&'a AtomicBool>, grace: Duration) -> Self {
        Self {
            stop,
            grace,
            stop_at: None,
        }
    }

    fn receive<T>(
        &mut self,
        receiver: &mpsc::Receiver<T>,
        deadline: Instant,
        message: &str,
    ) -> Result<T> {
        loop {
            let now = Instant::now();
            let mut end = deadline;
            if self
                .stop
                .is_some_and(|signal| signal.load(Ordering::Acquire))
            {
                let stop_at = *self.stop_at.get_or_insert(now + self.grace);
                if now >= stop_at {
                    return Err(ApiError::new(
                        "CANCELLED",
                        "The attribution worker is being retired.",
                    ));
                }
                end = end.min(stop_at);
            }
            let remaining = end.saturating_duration_since(now);
            let wait = if self.stop.is_some() {
                remaining.min(Duration::from_millis(50))
            } else {
                remaining
            };
            match receiver.recv_timeout(wait) {
                Ok(value) => return Ok(value),
                Err(mpsc::RecvTimeoutError::Timeout) if wait < remaining => continue,
                Err(_) => return Err(ApiError::new("CAPTURE_ERROR", message)),
            }
        }
    }
}
impl Drop for Worker {
    fn drop(&mut self) {
        // Includes abandoned candidates/one-shot companions. A hard process kill
        // cannot run ETW/COM destructors and leaves the owned trace session alive.
        if self.graceful_stop && self.synchronized && matches!(self.child.try_wait(), Ok(None)) {
            let _ = self.call("stop", json!({}));
        }
        crate::diagnostics::job(
            "attribution",
            self.child.id(),
            &self.job,
            self.child
                .try_wait()
                .ok()
                .flatten()
                .and_then(|status| status.code()),
        );
        // SAFETY: Worker owns this job and retains its handle through termination.
        if unsafe { TerminateJobObject(self.job.0, 0) } == 0 {
            let _ = self.child.kill();
        }
        // Never block the lifecycle forever if Windows cannot terminate a child.
        // Closing this owned kill-on-close job remains the final containment step.
        let deadline = Instant::now() + Duration::from_secs(5);
        while matches!(self.child.try_wait(), Ok(None)) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    fn plan() -> Plan {
        serde_json::from_value(
            json!({"version":2,"inputs":[{"source":"tun","tag":"local-tun","masks":["0"]}]}),
        )
        .unwrap()
    }
    fn config() -> Value {
        json!({"inbounds":[{"tag":"local-tun","protocol":"tun","settings":{}}],"outbounds":[{"tag":"direct","protocol":"freedom"}]})
    }
    #[test]
    fn priority_cannot_refer_to_an_unavailable_owner_or_adapter() {
        let mut p = plan();
        for rules in [
            json!({}),
            json!({"high":{"ports":[[443,443]]},"background":{"ports":[[400,443]]}}),
            json!({"sharing":"high"}),
            json!({"uploadBytesPerSecond":0}),
            json!({"downloadBytesPerSecond":12_500_000_001_u64}),
            json!({"high":{"predicate":0,"ports":[]}}),
            json!({"background":{"ports":[[4100,4000]]}}),
            json!({"high":{"ports":[[0,53]]}}),
        ] {
            p.priority = Some(serde_json::from_value(rules).unwrap());
            assert!(validate(Some(&p), &config()).is_err());
        }
        p.priority = Some(serde_json::from_value(json!({"uploadBytesPerSecond":12500})).unwrap());
        validate(Some(&p), &config()).unwrap();
        p.priority = Some(serde_json::from_value(json!({"high":{"ports":[[443,443]]}})).unwrap());
        validate(Some(&p), &config()).unwrap();
    }

    #[test]
    fn validates_tun_applications_and_rejects_other_sources() {
        let mut p = plan();
        p.inputs[0].predicates = vec![vec![Selector {
            kind: "package".into(),
            value: "Example_family".into(),
            mode: "name".into(),
            children: true,
            enabled: true,
        }]];
        p.inputs[0].masks = vec!["0".into(), "1".into()];
        let c = config();
        assert!(validate(Some(&p), &c).is_ok());
        let mut malformed = p.clone();
        malformed.inputs[0].source = "unknown".into();
        assert!(validate(Some(&malformed), &c).is_err());
        let mut malformed = p.clone();
        malformed.inputs[0].source.clear();
        assert!(validate(Some(&malformed), &c).is_err());
        let mut malformed = p.clone();
        malformed.inputs[0].predicates[0][0].kind = "unknown".into();
        assert!(validate(Some(&malformed), &c).is_err());
        let mut malformed = p;
        malformed.inputs[0].predicates[0][0].kind = "service".into();
        assert!(validate(Some(&malformed), &c).is_err()); // service descendants are never guessed
    }
    #[test]
    fn nat_scope_is_fixed_and_available_without_application_predicates() {
        let mut p = plan();
        p.inputs[0].predicates.clear();
        p.inputs[0].masks = vec!["0".into()];
        p.inputs[0].nat_tag = Some("wr-n".into());
        let c = config();
        assert!(validate(Some(&p), &c).is_ok());
        p.inputs[0].nat_tag = Some("arbitrary-inbound".into());
        assert!(validate(Some(&p), &c).is_err());
        p.inputs[0].nat_tag = Some("wr-n".into());
        p.inputs[0].source.clear();
        assert!(validate(Some(&p), &config()).is_err());
    }
    #[test]
    fn stalled_capture_writes_and_stale_acknowledgements_are_bounded() {
        let (sender, written) = mpsc::sync_channel(1);
        let start = Instant::now();
        let mut wait = WorkerWait::new(None, Duration::ZERO);
        assert!(wait_written(&written, 1, start + Duration::from_millis(20), &mut wait).is_err());
        assert!(start.elapsed() < Duration::from_secs(1));
        sender.send((1, Ok(()))).unwrap();
        assert!(wait_written(
            &written,
            2,
            Instant::now() + Duration::from_secs(1),
            &mut wait
        )
        .is_err());
        sender.send((3, Ok(()))).unwrap();
        assert!(wait_written(
            &written,
            3,
            Instant::now() + Duration::from_secs(1),
            &mut wait
        )
        .is_ok());
    }
    #[test]
    fn cancelled_health_poll_can_drain_its_ack_and_reply_on_one_deadline() {
        let stopped = AtomicBool::new(true);
        let deadline = Instant::now() + Duration::from_secs(15);
        let (acks, written) = mpsc::channel();
        let (replies, read) = mpsc::channel();
        acks.send((5, Ok(()))).unwrap();
        replies
            .send(json!({"id":5,"ok":true,"result":{"state":"running"}}))
            .unwrap();
        let mut wait = WorkerWait::new(Some(&stopped), Duration::from_secs(1));
        wait_written(&written, 5, deadline, &mut wait).unwrap();
        let stop_at = wait.stop_at.unwrap();
        let response = wait.receive(&read, deadline, "No reply").unwrap();
        validate_worker_response(&response, 5).unwrap();
        assert_eq!(wait.stop_at, Some(stop_at));
        wait.stop_at = Some(Instant::now());
        assert_eq!(
            wait.receive(&read, deadline, "No reply").unwrap_err().code,
            "CANCELLED"
        );
    }
    #[test]
    fn progress_is_typed_correlated_and_only_valid_for_native_sharing() {
        let frame = json!({"id":7,"progress":{"phase":"enablePublic","elapsedMs":45000}});
        assert!(worker_progress(&frame, 7, "sharing.set").unwrap().is_some());
        assert!(worker_progress(&frame, 7, "sharing.inspect")
            .unwrap()
            .is_some());
        assert!(worker_progress(&frame, 8, "sharing.set").is_err());
        assert!(worker_progress(&frame, 7, "stop").is_err());
        let mut bad = frame.clone();
        bad["ok"] = json!(true);
        assert!(worker_progress(&bad, 7, "sharing.set").is_err());
        let mut bad = frame;
        bad["progress"]["phase"] = json!("arbitrary");
        assert!(worker_progress(&bad, 7, "sharing.set").is_err());
    }
    #[test]
    fn only_a_matching_worker_envelope_allows_another_command() {
        for response in [
            json!(null),
            json!({"id":1,"ok":true}),
            json!({"id":2}),
            json!({"id":2,"ok":"true"}),
        ] {
            assert!(validate_worker_response(&response, 2).is_err());
        }
        assert!(validate_worker_response(
            &json!({"id":2,"ok":false,"error":{"code":"ICS_STATE","message":"Conflict"}}),
            2
        )
        .is_ok());
        assert!(validate_worker_response(&json!({"id":2,"ok":true,"result":{}}), 2).is_ok());
    }
    #[test]
    fn ambiguous_identity_is_disjoint_from_normal_profiles() {
        let mut p = plan();
        p.inputs[0].ambiguous_mask = Some("1".into());
        let config = config();
        validate(Some(&p), &config).unwrap();
        for mask in ["", "0", "00", "Q", &"f".repeat(193)] {
            p.inputs[0].ambiguous_mask = Some(mask.into());
            assert!(validate(Some(&p), &config).is_err(), "{mask}");
        }
    }
    #[test]
    fn zero_predicates_cannot_claim_nonzero_identity_bits() {
        let mut p = plan();
        p.inputs[0].masks.push("f".into());
        assert!(validate(Some(&p), &config()).is_err());
    }
}
