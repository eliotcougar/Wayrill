//! Service-owned library and a single background maintenance actor.
//! Slow parsing, downloads and probes never hold the routing mutex.
pub(crate) mod pool;
mod scan;
mod timezone_choices;
pub(crate) mod vault;
mod worker;
use crate::{events::Events, kernel::Kernel};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::{
    collections::{BTreeMap, BTreeSet, VecDeque},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, OnceLock,
    },
    time::{Duration, Instant},
};
pub(super) use wayrill_diagnostics::timestamp_ms as now;
use wayrill_protocol::{params, ApiError, Result};
pub(crate) use worker::helper as prepare_probe;

const MAX_UPLOAD: usize = 256 * 1024 * 1024;
const CHUNK: usize = 512 * 1024;
fn staged_document(kind: &str) -> bool {
    matches!(kind, "source" | "outbound-tests")
}
fn invalid(message: &str) -> ApiError {
    ApiError::new("SUBSCRIPTION_STATE", message)
}

fn pool_recovering() -> ApiError {
    ApiError::new(
        "POOL_RECOVERY_PENDING",
        "Wayrill is verifying the previous Pool update. You can disconnect while it waits.",
    )
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Settings {
    #[serde(default)]
    auto_refresh: bool,
    #[serde(default = "refresh_default")]
    refresh_minutes: u64,
    #[serde(default)]
    remove_unreachable: bool,
    #[serde(default = "retries_default")]
    max_retries: usize,
    #[serde(default)]
    via_proxy: bool,
}
fn refresh_default() -> u64 {
    360
}
fn retries_default() -> usize {
    2
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Entry {
    id: String,
    kind: Option<String>,
    retained: bool,
    checked_at: Option<u64>,
    // A hint from the engine. After a vault reopen the planner rechecks the
    // cycle itself, so older vaults need no migration.
    #[serde(default, skip_serializing)]
    tested: bool,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Group {
    id: String,
    name: String,
    url: String,
    user_agent: String,
    headers: BTreeMap<String, String>,
    allow_http: bool,
    maintenance: Settings,
    maintenance_paused: bool,
    updated_at: Option<u64>,
    last_test_at: Option<u64>,
    test_cycle_at: Option<u64>,
    entries: Vec<Entry>,
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Applied {
    pub(crate) graph: String,
    pub(crate) revision: u64,
    pub(crate) hash: String,
    #[serde(default)]
    pub(crate) source_hash: String,
}
pub(crate) struct RuntimeSource {
    pub(crate) revision: u64,
    pub(crate) hash: Option<String>,
    pub(crate) source_hash: Option<String>,
    pub(crate) running: bool,
    pub(crate) wants_running: bool,
    pub(crate) recovery_pending: bool,
}
impl Applied {
    fn matches(&self, source: &RuntimeSource) -> bool {
        self.revision == source.revision
            && source.hash.as_deref() == Some(&self.hash)
            && source.source_hash.as_deref() == Some(&self.source_hash)
    }
}
#[derive(Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Library {
    #[serde(skip)]
    scan_index: OnceLock<Option<Arc<scan::Index>>>,
    owner_sid: String,
    version: u64,
    stash: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    stash_restore_id: Option<String>,
    catalog: Vec<Group>,
    draft: Option<String>,
    applied: Option<Applied>,
    test_url: String,
    #[serde(default)]
    test_context: String,
    pending: BTreeSet<String>,
    // Completed provider publications, frozen independently of editable Stash
    // definitions until runtime acknowledgement. Compact group JSON, not graphs.
    #[serde(default)]
    publications: BTreeMap<String, String>,
    retry_after: BTreeMap<String, u64>,
    last_group: String,
    #[serde(default)]
    pool: Option<pool::Connection>,
    #[serde(default)]
    pool_pending: Option<pool::Pending>,
}
impl Library {
    fn empty(owner: String) -> Self {
        Self {
            scan_index: OnceLock::new(),
            owner_sid: owner,
            version: 0,
            stash: None,
            stash_restore_id: None,
            catalog: vec![],
            draft: None,
            applied: None,
            test_url: "https://www.google.com/generate_204".into(),
            test_context: String::new(),
            pending: BTreeSet::new(),
            publications: BTreeMap::new(),
            retry_after: BTreeMap::new(),
            last_group: String::new(),
            pool: None,
            pool_pending: None,
        }
    }
}
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Status {
    state: &'static str,
    message: String,
}
struct Upload {
    id: String,
    job: u64,
    kind: String,
    expected: usize,
    text: String,
    at: Instant,
}

const UPLOAD_LIFETIME: Duration = Duration::from_secs(120);

impl Upload {
    fn prepare(input: Begin) -> Result<Self> {
        if !["save", "context"].contains(&input.kind.as_str()) && !staged_document(&input.kind)
            || input.bytes > MAX_UPLOAD
            || input.kind == "source" && input.bytes > 64 * 1024 * 1024
        {
            return Err(invalid("Invalid subscription upload."));
        }
        let id = crate::tun::random_id()?;
        let job = u64::from_str_radix(&id[..13], 16)
            .map_err(|_| invalid("Cannot create subscription job identity."))?
            .max(1);
        Ok(Self {
            id,
            job,
            kind: input.kind,
            expected: input.bytes,
            text: String::new(),
            at: Instant::now(),
        })
    }

    fn receipt(&self) -> Value {
        json!({"token":self.id,"job":self.job,"chunkBytes":CHUNK})
    }
}
#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Replacement {
    node_id: String,
    group_id: String,
    entry_id: String,
}
#[derive(Clone)]
enum Work {
    Pool {
        id: u64,
        task: pool::Task,
    },
    Replace {
        id: u64,
        selection: Replacement,
    },
    Upload {
        id: u64,
        kind: String,
        text: Arc<String>,
    },
    Run {
        id: u64,
        group: String,
        operation: String,
        entries: Option<Vec<String>>,
    },
}
impl Work {
    fn id(&self) -> u64 {
        match self {
            Self::Pool { id, .. }
            | Self::Upload { id, .. }
            | Self::Run { id, .. }
            | Self::Replace { id, .. } => *id,
        }
    }
    fn group(&self) -> Option<String> {
        match self {
            Self::Run { group, .. } => Some(group.clone()),
            _ => None,
        }
    }
}
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Completed {
    job: u64,
    error: Option<ApiError>,
}
struct Active {
    job: u64,
    group: Option<String>,
    automatic: bool,
    cancelled_by_user: bool,
    stop: Arc<AtomicBool>,
}
struct Dispatch {
    work: Work,
    reservation: Option<crate::operation_gate::Background>,
    stop: Arc<AtomicBool>,
}
struct State {
    source: Option<(String, String, Instant)>,
    outbound_test_source: Option<(String, String, Instant)>,
    library: Arc<Library>,
    // Cloning the pair under the state lock binds every search to one version.
    // Concurrent readers share the parse, without serializing their searches.
    timezone_catalog: Arc<OnceLock<Result<timezone_choices::Catalog>>>,
    error: Option<ApiError>,
    statuses: BTreeMap<String, Status>,
    prepared_uploads: BTreeMap<String, Upload>,
    upload: Option<Upload>,
    prepared_runs: BTreeMap<u64, Instant>,
    queue: VecDeque<Work>,
    active: Option<Active>,
    completed: VecDeque<Completed>,
    pool_busy: bool,
    pool_error: Option<ApiError>,
    pool_last_check: Option<u64>,
    pool_preview: Option<(u64, Value)>,
}
#[derive(Clone)]
pub struct Manager {
    state: Arc<Mutex<State>>,
    pub(crate) gate: crate::operation_gate::Gate,
    path: PathBuf,
    events: Arc<Events>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Read {
    kind: String,
    #[serde(default)]
    offset: usize,
    version: Option<u64>,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Begin {
    kind: String,
    bytes: usize,
}
#[derive(Deserialize)]
#[serde(untagged)]
enum StartUpload {
    Reserved(Token),
    Direct(Begin),
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Chunk {
    token: String,
    offset: usize,
    text: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Token {
    token: String,
}
#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Job {
    job: u64,
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Run {
    job: Option<u64>,
    group_id: String,
    operation: String,
    entry_ids: Option<Vec<String>>,
}

const RUN_PREPARATION_LIFETIME: Duration = Duration::from_secs(120);

fn run_id() -> Result<u64> {
    u64::from_str_radix(&crate::tun::random_id()?[..13], 16)
        .map(|id| id.max(1))
        .map_err(|_| invalid("Cannot create subscription job identity."))
}

impl Manager {
    fn read_library(owner: &str, path: &std::path::Path) -> Result<Option<Library>> {
        let Some(mut library) = vault::read(path)? else {
            return Ok(None);
        };
        if library.owner_sid != owner {
            return Err(invalid(
                "Subscription storage belongs to another owner; it was preserved.",
            ));
        }
        // Older versions recorded group IDs without the approved definitions.
        // Never turn an unproven historical intent into activation of drafts.
        library
            .pending
            .retain(|id| library.publications.contains_key(id));
        Ok(Some(library))
    }
    pub fn open(owner: &str, path: PathBuf, events: Arc<Events>) -> Self {
        let (library, error) = match Self::read_library(owner, &path) {
            Ok(Some(library)) => (library, None),
            Ok(None) => (Library::empty(owner.into()), None),
            Err(error) => (Library::empty(owner.into()), Some(error)),
        };
        Self {
            state: Arc::new(Mutex::new(State {
                source: None,
                outbound_test_source: None,
                library: Arc::new(library),
                timezone_catalog: Arc::default(),
                error,
                statuses: BTreeMap::new(),
                prepared_uploads: BTreeMap::new(),
                upload: None,
                prepared_runs: BTreeMap::new(),
                queue: VecDeque::new(),
                active: None,
                completed: VecDeque::new(),
                pool_busy: false,
                pool_error: None,
                pool_last_check: None,
                pool_preview: None,
            })),
            gate: crate::operation_gate::Gate::default(),
            path,
            events,
        }
    }
    /// Hold the library state through cursor capture so a newer event cannot
    /// be acknowledged while returning an older subscription view.
    pub(crate) fn synchronized<T>(&self, read: impl FnOnce(Value) -> T) -> T {
        let state = self.state.lock().unwrap();
        read(Self::view(&state))
    }
    pub fn snapshot(&self) -> Value {
        self.synchronized(|view| view)
    }
    // Only the subscription actor replaces the library. Keep disk and DPAPI
    // work outside the state lock so foreground routing remains available.
    fn retry_open(&self) {
        let owner = {
            let state = self.state.lock().unwrap();
            if state.error.is_none() {
                return;
            }
            state.library.owner_sid.clone()
        };
        // Once a vault failed to open, its disappearance does not prove that
        // the user disconnected. Wait for a readable, correctly owned vault.
        if let Ok(Some(library)) = Self::read_library(&owner, &self.path) {
            let mut state = self.state.lock().unwrap();
            // Another reader may have recovered and published newer data during I/O.
            if state.error.is_none() {
                return;
            }
            state.library = Arc::new(library);
            state.timezone_catalog = Arc::default();
            state.error = None;
            self.notify(&state, "subscriptions.changed");
        }
    }
    pub fn pool_device_settings(&self) -> Result<crate::pool_device::Settings> {
        let state = self.state.lock().unwrap();
        if let Some(error) = &state.error {
            return Err(error.clone());
        }
        Ok(state.library.device_settings())
    }
    pub(crate) fn timezone_choices(&self, input: Value) -> Result<Value> {
        let query: wayrill_protocol::companion::TimezoneChoices = params(input)?;
        query.validate()?;
        let (library, catalog) = {
            let state = self.state.lock().unwrap();
            if let Some(error) = &state.error {
                return Err(error.clone());
            }
            (state.library.clone(), state.timezone_catalog.clone())
        };
        catalog
            .get_or_init(|| {
                timezone_choices::Catalog::parse(library.stash.as_deref(), library.version)
            })
            .as_ref()
            .map(|catalog| catalog.search(&query))
            .map_err(Clone::clone)
    }
    pub(crate) fn timezone_probe(
        &self,
        selection: &wayrill_protocol::companion::TimezoneSelection,
        graph: Option<&str>,
    ) -> Result<Value> {
        selection.validate()?;
        let library = self.state.lock().unwrap().library.clone();
        if library.version != selection.version {
            return Err(ApiError::new(
                "CONFIG_CHANGED",
                "Stash changed. Select the outbound again.",
            ));
        }
        let exists = library.catalog.iter().any(|group| {
            group.id == selection.group_id
                && group
                    .entries
                    .iter()
                    .any(|entry| entry.id == selection.entry_id && entry.kind.is_some())
        });
        if !exists {
            return Err(ApiError::new(
                "OUTBOUND_UNAVAILABLE",
                "The selected Stash outbound is unavailable.",
            ));
        }
        Ok(
            json!({"operation":"plan","trusted":true,"stash":library.stash,"graph":graph,
            "groupId":selection.group_id,"entryIds":[selection.entry_id],"mode":"speed"}),
        )
    }
    pub(crate) fn with_stash_version<T>(
        &self,
        expected: u64,
        save: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        let state = self.state.lock().unwrap();
        if state.library.version != expected {
            return Err(ApiError::new(
                "CONFIG_CHANGED",
                "Stash changed. Select the outbound again.",
            ));
        }
        save()
    }
    fn view(state: &State) -> Value {
        let run = state.active.as_ref().and_then(|active| {
            let group = active.group.as_ref()?;
            (active.job != 0).then(|| {
                json!({"job":active.job,"groupId":group,"automatic":active.automatic,
                    "cancelling":active.cancelled_by_user})
            })
        });
        json!({"version":state.library.version,"initialized":state.library.stash.is_some(),"error":state.error,
            "busy":state.active.is_some(),"automatic":state.active.as_ref().is_some_and(|a|a.automatic),
            "activeRun":run,"statuses":state.statuses,"appliedRevision":state.library.applied.as_ref().map(|a|a.revision),
            "appliedSourceHash":state.library.applied.as_ref().map(|a|&a.source_hash)})
    }
    fn notify(&self, state: &State, kind: &str) {
        self.events.publish(kind, Self::view(state));
    }
    pub fn handle(&self, method: &str, input: Value) -> Result<Value> {
        let mut state = self.state.lock().unwrap();
        // Applying a saved graph must remain possible when the separate library
        // cannot be opened. Source staging never replaces that damaged file.
        let source_transfer = match method {
            "subscriptions.uploadPrepare" | "subscriptions.uploadStart" => {
                input["kind"].as_str().is_some_and(staged_document)
                    || input["token"]
                        .as_str()
                        .and_then(|token| state.prepared_uploads.get(token))
                        .is_some_and(|upload| staged_document(&upload.kind))
            }
            "subscriptions.uploadChunk" | "subscriptions.uploadCommit" => state
                .upload
                .as_ref()
                .is_some_and(|u| staged_document(&u.kind)),
            _ => false,
        };
        if state.error.is_some()
            && !source_transfer
            && !matches!(
                method,
                "subscriptions.status" | "subscriptions.cancel" | "subscriptions.uploadAbort"
            )
        {
            return Err(state.error.clone().unwrap());
        }
        match method {
            "subscriptions.status" => {
                let _: crate::kernel::Empty = params(input)?;
                drop(state);
                Ok(self.snapshot())
            }
            "subscriptions.read" => {
                let p: Read = params(input)?;
                let (text, version) = match p.kind.as_str() {
                    "stash" => (state.library.stash.as_deref(), state.library.version),
                    "applied" => (
                        state.library.applied.as_ref().map(|a| a.graph.as_str()),
                        state.library.version,
                    ),
                    _ => return Err(invalid("Unknown subscription document.")),
                };
                if p.version.is_some_and(|v| v != version) {
                    return Err(ApiError::new(
                        "REVISION_CONFLICT",
                        "Subscription document changed while reading; retry.",
                    ));
                }
                let text = text.unwrap_or("");
                if p.offset > text.len() || !text.is_char_boundary(p.offset) {
                    return Err(invalid("Invalid document offset."));
                }
                let mut end = (p.offset + CHUNK).min(text.len());
                while !text.is_char_boundary(end) {
                    end -= 1;
                }
                let applied_source_hash = state
                    .library
                    .applied
                    .as_ref()
                    .filter(|_| p.kind == "applied")
                    .map(|a| &a.source_hash);
                Ok(
                    json!({"version":version,"initialized":!text.is_empty(),"text":&text[p.offset..end],"nextOffset":end,"totalBytes":text.len(),"appliedSourceHash":applied_source_hash,"stashRestoreId":state.library.stash_restore_id}),
                )
            }
            "subscriptions.uploadPrepare" => {
                state
                    .prepared_uploads
                    .retain(|_, upload| upload.at.elapsed() < UPLOAD_LIFETIME);
                if state.prepared_uploads.len() >= 8 {
                    return Err(ApiError::new(
                        "BUSY",
                        "Too many subscription uploads are pending.",
                    ));
                }
                let upload = Upload::prepare(params(input)?)?;
                let receipt = upload.receipt();
                state.prepared_uploads.insert(upload.id.clone(), upload);
                Ok(receipt)
            }
            "subscriptions.uploadStart" => {
                let request: StartUpload = params(input)?;
                if state
                    .upload
                    .as_ref()
                    .is_some_and(|u| u.at.elapsed() < UPLOAD_LIFETIME)
                {
                    return Err(ApiError::new(
                        "BUSY",
                        "Another subscription upload is in progress.",
                    ));
                }
                let mut upload = match request {
                    StartUpload::Reserved(p) => state
                        .prepared_uploads
                        .remove(&p.token)
                        .filter(|u| u.at.elapsed() < UPLOAD_LIFETIME)
                        .ok_or_else(|| {
                            invalid("Missing or expired subscription upload reservation.")
                        })?,
                    StartUpload::Direct(p) => Upload::prepare(p)?,
                };
                upload.at = Instant::now();
                let receipt = upload.receipt();
                state.upload = Some(upload);
                Ok(receipt)
            }
            "subscriptions.uploadChunk" => {
                let p: Chunk = params(input)?;
                let upload = state
                    .upload
                    .as_mut()
                    .filter(|u| u.id == p.token && u.at.elapsed() < UPLOAD_LIFETIME)
                    .ok_or_else(|| invalid("Subscription upload expired."))?;
                if p.offset != upload.text.len()
                    || p.text.len() > CHUNK
                    || upload.text.len() + p.text.len() > upload.expected
                {
                    return Err(invalid("Invalid subscription upload chunk."));
                }
                upload.text.push_str(&p.text);
                upload.at = Instant::now();
                Ok(json!({"offset":upload.text.len()}))
            }
            "subscriptions.uploadAbort" => {
                let p: Token = params(input)?;
                state.prepared_uploads.remove(&p.token);
                if state.upload.as_ref().is_some_and(|u| u.id == p.token) {
                    state.upload = None;
                }
                if state
                    .source
                    .as_ref()
                    .is_some_and(|(id, _, _)| id == &p.token)
                {
                    state.source = None;
                }
                if state
                    .outbound_test_source
                    .as_ref()
                    .is_some_and(|(id, _, _)| *id == p.token)
                {
                    state.outbound_test_source = None;
                }
                Ok(json!({}))
            }
            "subscriptions.uploadCommit" => {
                let p: Token = params(input)?;
                if state.queue.len() >= 4
                    && !state
                        .upload
                        .as_ref()
                        .is_some_and(|u| staged_document(&u.kind))
                {
                    return Err(ApiError::new("BUSY", "Subscription work queue is full."));
                }
                let upload = state
                    .upload
                    .as_ref()
                    .filter(|u| u.id == p.token && u.at.elapsed() < UPLOAD_LIFETIME)
                    .ok_or_else(|| invalid("Missing or expired subscription upload."))?;
                if upload.text.len() != upload.expected {
                    return Err(invalid("Incomplete subscription upload."));
                }
                if staged_document(&upload.kind) {
                    let upload = state.upload.take().unwrap();
                    let token = upload.id.clone();
                    let document = Some((upload.id, upload.text, Instant::now()));
                    return if upload.kind == "source" {
                        state.source = document;
                        Ok(json!({"sourceGraphToken":token}))
                    } else {
                        state.outbound_test_source = document;
                        Ok(json!({"outboundTestToken":token}))
                    };
                }
                let queued_bytes: usize = state
                    .queue
                    .iter()
                    .map(|w| match w {
                        Work::Upload { text, .. } => text.len(),
                        _ => 0,
                    })
                    .sum();
                if queued_bytes + upload.text.len() > MAX_UPLOAD {
                    return Err(ApiError::new(
                        "BUSY",
                        "Wait for subscription saves to finish.",
                    ));
                }
                let upload = state.upload.take().unwrap();
                let id = upload.job;
                let context = upload.kind == "context";
                let text = Arc::new(upload.text);
                state.queue.push_back(Work::Upload {
                    id,
                    kind: upload.kind,
                    text: text.clone(),
                });
                if !context {
                    interrupt_maintenance(&state, false);
                } else if let Some(active) = state.active.as_ref().filter(|a| a.automatic) {
                    // Compare large drafts outside the coordinator lock. Only the
                    // scan that was active at admission can be interrupted here.
                    let stop = active.stop.clone();
                    let library = state.library.clone();
                    drop(state);
                    if worker::ContextInput::parse(&text).is_ok_and(|input| input.changes(&library))
                    {
                        stop.store(true, Ordering::Release);
                    }
                }
                Ok(json!({"job":id}))
            }
            "pool.status" => Ok(pool::view(&state)),
            "pool.previewResult" => {
                let input: Job = params(input)?;
                state
                    .pool_preview
                    .as_ref()
                    .filter(|(id, _)| *id == input.job)
                    .map(|(_, preview)| preview.clone())
                    .ok_or_else(|| invalid("Review the Pool placeholders again."))
            }
            "pool.enroll" | "pool.refresh" | "pool.disconnect" | "pool.setInterval"
            | "pool.preview" | "pool.bind" => {
                let task = match method {
                    "pool.enroll" => {
                        let enrollment: pool::Enrollment = params(input)?;
                        enrollment.validate()?;
                        if state.library.pool.is_some() {
                            return Err(invalid(
                                "Disconnect from the current Pool before enrolling again.",
                            ));
                        }
                        pool::Task::Enroll(Box::new(enrollment))
                    }
                    "pool.preview" => {
                        let request: pool::PreviewRequest = params(input)?;
                        request.validate()?;
                        pool::Task::Preview(Box::new(request))
                    }
                    "pool.bind" => {
                        if state.library.pool.is_none() {
                            return Err(invalid("Connect to a Pool first."));
                        }
                        let request: pool::BindingChange = params(input)?;
                        request.validate()?;
                        pool::Task::Bind(Box::new(request))
                    }
                    "pool.setInterval" => {
                        #[derive(Deserialize)]
                        #[serde(rename_all = "camelCase", deny_unknown_fields)]
                        struct Interval {
                            refresh_minutes: u64,
                        }
                        let p: Interval = params(input)?;
                        pool::validate_minutes(p.refresh_minutes)?;
                        pool::Task::SetInterval(p.refresh_minutes)
                    }
                    "pool.refresh" => pool::Task::Refresh,
                    _ => {
                        #[derive(Deserialize)]
                        #[serde(rename_all = "camelCase", deny_unknown_fields)]
                        struct Disconnect {
                            keep_stash: Option<bool>,
                        }
                        let p: Disconnect =
                            params(if input.is_null() { json!({}) } else { input })?;
                        pool::Task::Disconnect {
                            keep_stash: p.keep_stash.unwrap_or(true),
                        }
                    }
                };
                let resolving = state.library.pool_pending.is_some();
                if resolving && !matches!(task, pool::Task::Disconnect { .. }) {
                    return Err(pool_recovering());
                }
                if (!resolving && state.queue.len() >= 4)
                    || state.pool_busy
                    || state
                        .queue
                        .iter()
                        .any(|work| matches!(work, Work::Pool { .. }))
                {
                    return Err(ApiError::new(
                        "BUSY",
                        "Wait for the current Pool or subscription operation.",
                    ));
                }
                let id = u64::from_str_radix(&crate::tun::random_id()?[..13], 16)
                    .map_err(|_| invalid("Cannot create Pool job identity."))?
                    .max(1);
                if resolving {
                    state.queue.push_front(Work::Pool { id, task });
                } else {
                    state.queue.push_back(Work::Pool { id, task });
                }
                interrupt_maintenance(&state, true);
                Ok(json!({"job":id}))
            }
            "subscriptions.replace" => {
                if state.library.pool_pending.is_some() {
                    return Err(pool_recovering());
                }
                let selection: Replacement = params(input)?;
                if [&selection.node_id, &selection.group_id, &selection.entry_id]
                    .iter()
                    .any(|s| s.is_empty() || s.len() > 128)
                {
                    return Err(invalid("Invalid outbound replacement identity."));
                }
                // Coalesce choices that have not started, without overtaking
                // earlier library saves or growing a second work queue.
                let mut superseded = vec![];
                state.queue.retain(|work| {
                    if let Work::Replace { id, selection: old } = work {
                        if old.node_id == selection.node_id {
                            superseded.push(*id);
                            return false;
                        }
                    }
                    true
                });
                for job in superseded {
                    Self::complete_locked(
                        &mut state,
                        job,
                        Some(ApiError::new(
                            "SUPERSEDED",
                            "A newer replacement was selected.",
                        )),
                    );
                }
                if state.queue.len() >= 4 {
                    return Err(ApiError::new("BUSY", "Subscription work queue is full."));
                }
                let id = u64::from_str_radix(&crate::tun::random_id()?[..13], 16)
                    .map_err(|_| invalid("Cannot create subscription job identity."))?
                    .max(1);
                state.queue.push_back(Work::Replace { id, selection });
                interrupt_maintenance(&state, false);
                Ok(json!({"job":id}))
            }
            "subscriptions.prepareRun" => {
                let _: crate::kernel::Empty = params(input)?;
                state
                    .prepared_runs
                    .retain(|_, at| at.elapsed() < RUN_PREPARATION_LIFETIME);
                if state.prepared_runs.len() >= 8 {
                    return Err(ApiError::new(
                        "BUSY",
                        "Too many subscription runs are pending.",
                    ));
                }
                let job = run_id()?;
                state.prepared_runs.insert(job, Instant::now());
                Ok(json!({"job":job}))
            }
            "subscriptions.run" => {
                let p: Run = params(input)?;
                let id = match p.job {
                    Some(id) => {
                        if let Some(done) = state.completed.iter().find(|done| done.job == id) {
                            if let Some(error) = &done.error {
                                return Err(error.clone());
                            }
                            return Ok(json!({"job":id}));
                        }
                        if state.active.as_ref().is_some_and(|a| a.job == id)
                            || state.queue.iter().any(|work| work.id() == id)
                        {
                            return Ok(json!({"job":id}));
                        }
                        if !state
                            .prepared_runs
                            .remove(&id)
                            .is_some_and(|at| at.elapsed() < RUN_PREPARATION_LIFETIME)
                        {
                            return Err(run_not_submitted());
                        }
                        id
                    }
                    None => run_id()?,
                };
                if !["refresh", "test"].contains(&p.operation.as_str())
                    || p.group_id.len() > 128
                    || p.entry_ids.as_ref().is_some_and(|e| e.len() > 50000)
                {
                    return Err(invalid("Invalid subscription operation."));
                }
                if state.queue.len() >= 4 {
                    return Err(ApiError::new("BUSY", "Subscription work queue is full."));
                }
                state.queue.push_back(Work::Run {
                    id,
                    group: p.group_id,
                    operation: p.operation,
                    entries: p.entry_ids,
                });
                interrupt_maintenance(&state, true);
                Ok(json!({"job":id}))
            }
            "subscriptions.job" => {
                let p: Job = params(input)?;
                if let Some(done) = state.completed.iter().find(|r| r.job == p.job) {
                    return Ok(json!({"busy":false,"error":done.error}));
                }
                if state.active.as_ref().is_some_and(|a| a.job == p.job)
                    || state.queue.iter().any(|w| w.id() == p.job)
                {
                    return Ok(json!({"busy":true,"error":null}));
                }
                if state.prepared_runs.remove(&p.job).is_some() {
                    let error = run_not_submitted();
                    Self::complete_locked(&mut state, p.job, Some(error.clone()));
                    return Ok(json!({"busy":false,"error":error}));
                }
                Err(ApiError::new(
                    "SUBSCRIPTION_JOB_UNAVAILABLE",
                    "Subscription job is unavailable; refresh the library before retrying.",
                ))
            }
            "subscriptions.cancel" => {
                let Job { job } = params(input)?;
                if let Some(active) = state
                    .active
                    .as_mut()
                    .filter(|a| job != 0 && a.job == job && a.group.is_some())
                {
                    active.cancelled_by_user = true;
                    active.stop.store(true, Ordering::Release);
                    self.notify(&state, "subscriptions.progress");
                } else {
                    let length = state.queue.len();
                    state
                        .queue
                        .retain(|work| !matches!(work, Work::Run { id, .. } if *id == job));
                    if state.prepared_runs.remove(&job).is_some() || state.queue.len() != length {
                        Self::complete_locked(&mut state, job, Some(worker::cancelled()));
                    }
                }
                Ok(json!({}))
            }
            _ => Err(ApiError::new(
                "METHOD_NOT_FOUND",
                "Unknown subscription method.",
            )),
        }
    }
    fn commit(&self, mut library: Library) -> Result<()> {
        library.scan_index.take();
        {
            let state = self.state.lock().unwrap();
            if state.library.applied.as_ref().map(|a| &a.graph)
                != library.applied.as_ref().map(|a| &a.graph)
            {
                library.version = library.version.max(
                    state
                        .library
                        .version
                        .checked_add(1)
                        .ok_or_else(|| invalid("Subscription version exhausted."))?,
                );
            }
        }
        vault::write(&self.path, &library)?;
        let ids: BTreeSet<_> = library.catalog.iter().map(|g| g.id.clone()).collect();
        let mut state = self.state.lock().unwrap();
        let old_catalog = (state.library.version != library.version)
            .then(|| std::mem::take(&mut state.timezone_catalog));
        let old_library = std::mem::replace(&mut state.library, Arc::new(library));
        state
            .statuses
            .retain(|id, _| ids.contains(id) || id == "runtime");
        self.notify(&state, "subscriptions.changed");
        // A large Stash can take longer to destroy than to publish.
        drop(state);
        for removed in old_library
            .catalog
            .iter()
            .filter(|group| !ids.contains(&group.id))
        {
            scan::clear(&self.path, &removed.id);
        }
        drop((old_library, old_catalog));
        Ok(())
    }
    pub(crate) fn take_source(&self, token: &str) -> Result<String> {
        let mut state = self.state.lock().unwrap();
        if !state
            .source
            .as_ref()
            .is_some_and(|(id, _, at)| id == token && at.elapsed() < Duration::from_secs(120))
        {
            return Err(invalid("The source graph upload expired. Apply again."));
        }
        Ok(state.source.take().unwrap().1)
    }
    pub(crate) fn take_outbound_test_source(&self, token: &str) -> Result<String> {
        let mut state = self.state.lock().unwrap();
        if !state
            .outbound_test_source
            .as_ref()
            .is_some_and(|(id, _, at)| id == token && at.elapsed() < Duration::from_secs(120))
        {
            return Err(invalid(
                "The outbound test draft expired. Start the test again.",
            ));
        }
        Ok(state.outbound_test_source.take().unwrap().1)
    }
    pub(crate) fn discard_outbound_test_source(&self, token: &str) {
        let mut state = self.state.lock().unwrap();
        if state
            .outbound_test_source
            .as_ref()
            .is_some_and(|(id, _, _)| id == token)
        {
            state.outbound_test_source = None;
        }
    }
    fn status(&self, id: &str, state: &'static str, message: impl Into<String>) {
        let message = message.into();
        if state == "error" {
            crate::diagnostics::log(
                "subscriptions",
                "warning",
                &format!("Subscription maintenance: {message}"),
            );
        }
        let mut current = self.state.lock().unwrap();
        current
            .statuses
            .insert(id.into(), Status { state, message });
        self.notify(&current, "subscriptions.progress");
    }
    fn clear_status(&self, id: &str) {
        let mut state = self.state.lock().unwrap();
        if state.statuses.remove(id).is_some() {
            self.notify(&state, "subscriptions.progress");
        }
    }
    fn begin(&self, job: u64, group: Option<String>, automatic: bool, stop: Arc<AtomicBool>) {
        let mut state = self.state.lock().unwrap();
        Self::begin_locked(&mut state, job, group, automatic, stop);
        self.notify(&state, "subscriptions.progress");
    }
    fn begin_locked(
        state: &mut State,
        job: u64,
        group: Option<String>,
        automatic: bool,
        stop: Arc<AtomicBool>,
    ) {
        state.active = Some(Active {
            job,
            group,
            automatic,
            cancelled_by_user: false,
            stop: stop.clone(),
        });
    }
    fn reserve_pool_refresh(&self) -> Option<crate::operation_gate::Background> {
        // A disconnect or rebind can arrive while the worker synchronizes
        // the applied graph. Claim the timer under the same lock as admission.
        let mut state = self.state.lock().unwrap();
        if !state.queue.is_empty()
            || state.library.pool_pending.is_some()
            || state.library.pool.is_none()
        {
            return None;
        }
        let reservation = self.gate.background()?;
        state.pool_busy = true;
        Some(reservation)
    }
    fn next_work(&self) -> Option<Dispatch> {
        let mut state = self.state.lock().unwrap();
        let reservation = match state.queue.front()? {
            Work::Run { .. } | Work::Replace { .. } | Work::Pool { .. } => {
                Some(self.gate.background()?)
            }
            Work::Upload { .. } => None,
        };
        let work = state.queue.pop_front()?;
        if matches!(work, Work::Pool { .. }) {
            state.pool_busy = true;
        }
        let (id, group) = (work.id(), work.group());
        let stop = reservation
            .as_ref()
            .map_or_else(|| Arc::new(AtomicBool::new(false)), |r| r.stop.clone());
        Self::begin_locked(&mut state, id, group, false, stop.clone());
        self.notify(&state, "subscriptions.progress");
        Some(Dispatch {
            work,
            reservation,
            stop,
        })
    }
    fn finish(&self, job: u64, error: Option<ApiError>) {
        if let Some(error) = error.as_ref().filter(|e| e.code != "CANCELLED") {
            crate::diagnostics::log(
                "subscriptions",
                "warning",
                &format!(
                    "Subscription job failed ({}): {}",
                    error.code, error.message
                ),
            );
        }
        let mut state = self.state.lock().unwrap();
        state.active = None;
        Self::complete_locked(&mut state, job, error);
        self.notify(&state, "subscriptions.progress");
    }
    fn complete_locked(state: &mut State, job: u64, error: Option<ApiError>) {
        if job != 0 {
            state.completed.push_back(Completed { job, error });
            while state.completed.len() > 8 {
                state.completed.pop_front();
            }
        }
    }
    fn retry_replacement(&self, work: Work) {
        let mut state = self.state.lock().unwrap();
        state.active = None;
        let Work::Replace { selection, .. } = &work else {
            return;
        };
        if state.queue.iter().any(|w| matches!(w, Work::Replace { selection: newer, .. } if newer.node_id == selection.node_id)) {
            Self::complete_locked(&mut state, work.id(), Some(ApiError::new("SUPERSEDED", "A newer replacement was selected.")));
        } else { state.queue.push_back(work); }
        self.notify(&state, "subscriptions.progress");
    }
    pub(crate) fn stop_replacements(&self) {
        let mut state = self.state.lock().unwrap();
        let mut cancelled = vec![];
        state.queue.retain(|work| {
            if matches!(work, Work::Replace { .. }) {
                cancelled.push(work.id());
                false
            } else {
                true
            }
        });
        for job in cancelled {
            Self::complete_locked(&mut state, job, Some(worker::cancelled()));
        }
        self.notify(&state, "subscriptions.progress");
    }
    fn user_cancelled(&self) -> bool {
        self.state
            .lock()
            .unwrap()
            .active
            .as_ref()
            .is_some_and(|a| a.cancelled_by_user)
    }
}
fn run_not_submitted() -> ApiError {
    ApiError::new(
        "SUBSCRIPTION_NOT_STARTED",
        "The subscription run did not reach the service.",
    )
}
// Authored library changes and route assignments take precedence over checks or
// downloads. The actor drains the interrupted work before accepting the edit;
// uploads and an in-flight route commit retain their ordered transaction.
fn interrupt_maintenance(state: &State, automatic_only: bool) {
    if let Some(active) = &state.active {
        if active.automatic || !automatic_only && active.group.is_some() {
            active.stop.store(true, Ordering::Release);
        }
    }
}
pub struct Actor {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl Actor {
    pub fn failed(&self) -> bool {
        self.thread
            .as_ref()
            .is_some_and(|thread| thread.is_finished())
            && !self.stop.load(Ordering::Acquire)
    }
    pub fn start(kernel: Arc<Mutex<Kernel>>, manager: Manager) -> Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let shutdown = stop.clone();
        let thread = std::thread::Builder::new()
            .name("wayrill-subscriptions".into())
            .stack_size(4 * 1024 * 1024)
            .spawn(move || worker::run(kernel, manager, shutdown))
            .map_err(|e| ApiError::io("Start subscription maintenance", e))?;
        Ok(Self {
            stop,
            thread: Some(thread),
        })
    }
}
impl Drop for Actor {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn connected_manager() -> Manager {
        let manager = manager();
        Arc::make_mut(&mut manager.state.lock().unwrap().library).pool = Some(
            serde_json::from_value(json!({
                "source":{"kind":"folder","address":"C:\\Pool","invite":"fixture"},
                "name":"Test Pool","digest":"delivery","checkedAt":1,"refreshMinutes":1440
            }))
            .unwrap(),
        );
        manager
    }

    #[test]
    fn pool_retries_interrupted_and_deferred_checks_before_the_regular_interval() {
        let manager = connected_manager();
        let mut state = manager.state.lock().unwrap();
        state.pool_last_check = Some(1);
        let retry = pool::record_refresh(&mut state, &Err(worker::cancelled()));
        assert_eq!(state.pool_last_check, Some(1));
        assert!(state.pool_error.is_none());
        assert!(retry > Instant::now() && retry <= Instant::now() + Duration::from_secs(15));
        let mut routing = RuntimeSource {
            revision: 3,
            hash: None,
            source_hash: None,
            running: true,
            wants_running: true,
            recovery_pending: true,
        };
        let deferred = pool::require_refresh_ready(&routing);
        assert!(deferred.as_ref().unwrap_err().retryable);
        let retry = pool::record_refresh(&mut state, &deferred);
        assert_eq!(state.pool_last_check, Some(1));
        assert!(retry <= Instant::now() + Duration::from_secs(15));

        routing.recovery_pending = false;
        let scheduled = pool::record_refresh(&mut state, &pool::require_refresh_ready(&routing));
        assert!(state.pool_last_check.unwrap() > 1);
        assert!(state.pool_error.is_none());
        assert!(scheduled > Instant::now() + Duration::from_secs(23 * 3600));

        routing.running = false;
        routing.wants_running = false;
        assert!(pool::require_refresh_ready(&routing).is_ok());
    }

    #[test]
    fn queued_disconnect_and_scheduled_pool_delivery_cannot_overtake_each_other() {
        let queued = connected_manager();
        queued.handle("pool.disconnect", json!({})).unwrap();
        assert!(queued.reserve_pool_refresh().is_none());
        assert!(matches!(
            queued.next_work().unwrap().work,
            Work::Pool {
                task: pool::Task::Disconnect { .. },
                ..
            }
        ));

        let active = connected_manager();
        let _reservation = active.reserve_pool_refresh().unwrap();
        assert_eq!(
            active
                .handle("pool.disconnect", json!({}))
                .unwrap_err()
                .code,
            "BUSY"
        );
    }

    #[test]
    fn a_deferred_pool_delivery_leaves_subscription_jobs_and_disconnect_available() {
        let manager = manager();
        {
            let mut state = manager.state.lock().unwrap();
            Arc::make_mut(&mut state.library).pool_pending = Some(serde_json::from_value(json!({
                "connection": {"source":{"kind":"folder","address":"C:\\Pool","invite":"fixture"},
                    "name":"Pending","digest":"delivery","checkedAt":1},
                "sourceDigest":"graph","configHash":"config",
                "stash":"{}", "catalog":[]
            })).unwrap());
            for id in 1..=4 {
                state.queue.push_back(Work::Upload {
                    id,
                    kind: "context".into(),
                    text: Arc::new("{}".into()),
                });
            }
        }
        let status = manager.handle("pool.status", json!({})).unwrap();
        assert_eq!(status["recovering"], true);
        assert_eq!(status["busy"], false);
        assert_eq!(
            manager.handle("pool.refresh", json!({})).unwrap_err().code,
            "POOL_RECOVERY_PENDING"
        );
        let dispatch = manager.next_work().unwrap();
        assert!(matches!(dispatch.work, Work::Upload { id: 1, .. }));
        manager.finish(1, None);
        drop(dispatch);
        // A full subscription queue must still admit the user's disconnect.
        manager.state.lock().unwrap().queue.push_back(Work::Upload {
            id: 5,
            kind: "context".into(),
            text: Arc::new("{}".into()),
        });
        manager
            .handle("pool.disconnect", json!({"keepStash":false}))
            .unwrap();
        assert!(matches!(
            manager.next_work().unwrap().work,
            Work::Pool {
                task: pool::Task::Disconnect { keep_stash: false },
                ..
            }
        ));
    }

    #[test]
    fn replacement_choices_coalesce_only_while_queued_and_stop_does_not_discard_saves() {
        let manager = manager();
        let choose = |node, entry| {
            manager
                .handle(
                    "subscriptions.replace",
                    json!({"nodeId":node,"groupId":"g","entryId":entry}),
                )
                .unwrap()["job"]
                .as_u64()
                .unwrap()
        };
        let old = choose("one", "first");
        let newer = choose("one", "second");
        let other = choose("two", "third");
        assert_eq!(
            manager
                .handle("subscriptions.job", json!({"job":old}))
                .unwrap()["error"]["code"],
            "SUPERSEDED"
        );
        let reservation = manager.gate.foreground(&AtomicBool::new(false)).unwrap();
        assert!(manager.next_work().is_none());
        manager.state.lock().unwrap().queue.push_back(Work::Upload {
            id: 99,
            kind: "context".into(),
            text: Arc::new("{}".into()),
        });
        manager.stop_replacements();
        for job in [newer, other] {
            assert_eq!(
                manager
                    .handle("subscriptions.job", json!({"job":job}))
                    .unwrap()["error"]["code"],
                "CANCELLED"
            );
        }
        let save = manager.next_work().unwrap();
        assert!(matches!(save.work, Work::Upload { id: 99, .. }));
        assert!(!save.stop.load(Ordering::Acquire));
        drop(reservation);
    }
    #[test]
    fn interrupted_replacement_yields_to_newer_choices_without_losing_job_identity() {
        let manager = manager();
        let choose = |entry| {
            manager
                .handle(
                    "subscriptions.replace",
                    json!({"nodeId":"one","groupId":"g","entryId":entry}),
                )
                .unwrap()["job"]
                .as_u64()
                .unwrap()
        };
        let first = choose("first");
        let dispatch = manager.next_work().unwrap();
        manager.retry_replacement(dispatch.work.clone());
        drop(dispatch);
        let dispatch = manager.next_work().unwrap();
        assert_eq!(dispatch.work.id(), first);
        let newer = choose("second");
        manager.retry_replacement(dispatch.work.clone());
        drop(dispatch);
        assert_eq!(
            manager
                .handle("subscriptions.job", json!({"job":first}))
                .unwrap()["error"]["code"],
            "SUPERSEDED"
        );
        let dispatch = manager.next_work().unwrap();
        assert_eq!(dispatch.work.id(), newer);
        // A competing foreground action interrupts preparation and drains it
        // before it can take the kernel; its reservation then blocks retry.
        use std::{sync::mpsc, thread};
        let gate = manager.gate.clone();
        let (tx, rx) = mpsc::channel();
        let waiter = thread::spawn(move || {
            let guard = gate.foreground(&AtomicBool::new(false)).unwrap();
            tx.send(guard).unwrap();
        });
        let until = Instant::now() + Duration::from_secs(2);
        while !dispatch.stop.load(Ordering::Acquire) {
            assert!(Instant::now() < until);
            thread::yield_now();
        }
        manager.retry_replacement(dispatch.work.clone());
        assert!(rx.try_recv().is_err());
        drop(dispatch);
        let guard = rx.recv_timeout(Duration::from_secs(2)).unwrap();
        assert!(manager.next_work().is_none());
        manager.stop_replacements();
        drop(guard);
        waiter.join().unwrap();
        assert!(manager.next_work().is_none());
    }
    #[test]
    fn source_proof_includes_metadata_identity_even_when_config_revision_is_unchanged() {
        let applied = Applied {
            graph: "graph".into(),
            revision: 7,
            hash: "config".into(),
            source_hash: "one".into(),
        };
        let mut source = RuntimeSource {
            revision: 7,
            hash: Some("config".into()),
            source_hash: Some("one".into()),
            running: true,
            wants_running: true,
            recovery_pending: false,
        };
        assert!(applied.matches(&source));
        source.source_hash = Some("two".into());
        assert!(!applied.matches(&source));
    }
    fn manager() -> Manager {
        Manager::open(
            "test-owner",
            std::env::temp_dir().join(format!(
                "wayrill-subscriptions-{}.dpapi",
                crate::tun::random_id().unwrap()
            )),
            Events::new(),
        )
    }
    #[test]
    fn timezone_search_tracks_stash_replacements_while_old_readers_finish() {
        let manager = manager();
        let mut library = Library::empty("test-owner".into());
        let old = manager.state.lock().unwrap().timezone_catalog.clone();
        library.version = 1;
        library.stash = Some(json!({"groups":[{"id":"g","name":"New","entries":[]}]}).to_string());
        manager.commit(library).unwrap();
        std::fs::remove_file(&manager.path).unwrap();
        old.get_or_init(|| timezone_choices::Catalog::parse(None, 0));
        let current = manager.timezone_choices(json!({})).unwrap();
        assert_eq!(current["version"], 1);
        assert_eq!(current["groups"][0]["name"], "New");
    }

    #[test]
    fn an_unacknowledged_upload_start_can_be_aborted_without_holding_the_slot() {
        let manager = manager();
        let prepare = || {
            manager
                .handle(
                    "subscriptions.uploadPrepare",
                    json!({"kind":"source","bytes":2}),
                )
                .unwrap()
        };
        let first = prepare();
        let second = prepare();
        let first_token = json!({"token":first["token"]});
        let second_token = json!({"token":second["token"]});
        manager
            .handle("subscriptions.uploadStart", first_token.clone())
            .unwrap();
        assert_eq!(
            manager
                .handle("subscriptions.uploadStart", second_token.clone())
                .unwrap_err()
                .code,
            "BUSY"
        );
        manager
            .handle("subscriptions.uploadAbort", first_token.clone())
            .unwrap();
        assert!(manager
            .handle("subscriptions.uploadStart", first_token.clone())
            .is_err());
        manager
            .handle("subscriptions.uploadStart", second_token.clone())
            .unwrap();
        manager
            .handle("subscriptions.uploadAbort", first_token)
            .unwrap();
        manager
            .handle(
                "subscriptions.uploadChunk",
                json!({"token":second["token"],"offset":0,"text":"{}"}),
            )
            .unwrap();
        assert_eq!(
            manager
                .handle("subscriptions.uploadCommit", second_token)
                .unwrap()["sourceGraphToken"],
            second["token"]
        );
        let cancelled = prepare();
        let token = json!({"token":cancelled["token"]});
        manager
            .handle("subscriptions.uploadAbort", token.clone())
            .unwrap();
        assert!(manager.handle("subscriptions.uploadStart", token).is_err());
    }

    #[test]
    fn uploads_enforce_utf8_byte_offsets_and_consume_source_tokens_once() {
        let manager = manager();
        let begin = manager
            .handle(
                "subscriptions.uploadStart",
                json!({"kind":"source","bytes":7}),
            )
            .unwrap();
        let token = begin["token"].as_str().unwrap();
        manager
            .handle(
                "subscriptions.uploadChunk",
                json!({"token":token,"offset":0,"text":"🛰"}),
            )
            .unwrap();
        assert!(manager
            .handle(
                "subscriptions.uploadChunk",
                json!({"token":token,"offset":2,"text":"abc"})
            )
            .is_err());
        assert!(manager
            .handle("subscriptions.uploadCommit", json!({"token":token}))
            .is_err());
        manager
            .handle(
                "subscriptions.uploadChunk",
                json!({"token":token,"offset":4,"text":"abc"}),
            )
            .unwrap();
        manager
            .handle("subscriptions.uploadCommit", json!({"token":token}))
            .unwrap();
        let outbound = manager
            .handle(
                "subscriptions.uploadStart",
                json!({"kind":"outbound-tests","bytes":2}),
            )
            .unwrap();
        let draft_token = outbound["token"].as_str().unwrap();
        manager
            .handle(
                "subscriptions.uploadChunk",
                json!({"token":draft_token,"offset":0,"text":"{}"}),
            )
            .unwrap();
        assert_eq!(
            manager
                .handle("subscriptions.uploadCommit", json!({"token":draft_token}))
                .unwrap()["outboundTestToken"],
            draft_token
        );
        assert!(manager.take_source(draft_token).is_err());
        assert!(manager.take_outbound_test_source(token).is_err());
        assert_eq!(manager.take_source(token).unwrap(), "🛰abc");
        assert!(manager.take_source(token).is_err());
        assert_eq!(
            manager.take_outbound_test_source(draft_token).unwrap(),
            "{}"
        );
        assert!(manager.take_outbound_test_source(draft_token).is_err());
    }
    #[test]
    fn cancellation_is_bound_to_the_reserved_run_before_and_after_admission() {
        let manager = manager();
        let a = manager
            .handle("subscriptions.prepareRun", json!({}))
            .unwrap()["job"]
            .as_u64()
            .unwrap();
        let b = manager
            .handle(
                "subscriptions.run",
                json!({"groupId":"a","operation":"refresh"}),
            )
            .unwrap()["job"]
            .as_u64()
            .unwrap();
        manager
            .handle("subscriptions.cancel", json!({"job":a}))
            .unwrap();
        assert_eq!(
            manager
                .handle(
                    "subscriptions.run",
                    json!({"job":a,"groupId":"a","operation":"test"})
                )
                .unwrap_err()
                .code,
            "CANCELLED",
        );
        assert_eq!(
            manager
                .handle("subscriptions.job", json!({"job":a}))
                .unwrap()["error"]["code"],
            "CANCELLED"
        );
        assert_eq!(
            manager
                .handle("subscriptions.job", json!({"job":b}))
                .unwrap()["busy"],
            true
        );
        assert_eq!(manager.state.lock().unwrap().queue.len(), 1);
    }
    #[test]
    fn pool_settings_require_a_readable_owned_vault_after_a_failed_open() {
        let path = manager().path;
        std::fs::write(&path, b"interrupted").unwrap();
        let manager = Manager::open("test-owner", path.clone(), Events::new());
        assert!(manager.pool_device_settings().is_err());
        std::fs::remove_file(&path).unwrap();
        manager.retry_open();
        assert!(manager.pool_device_settings().is_err());

        let mut library = Library::empty("different-owner".into());
        vault::write(&path, &library).unwrap();
        manager.retry_open();
        assert!(manager.pool_device_settings().is_err());

        library.owner_sid = "test-owner".into();
        let mut connection: pool::Connection = serde_json::from_value(json!({
            "source":{"kind":"folder","address":"C:\\Pool","invite":"fixture"},
            "name":"Test Pool","digest":"delivery","checkedAt":1,"refreshMinutes":1440
        }))
        .unwrap();
        connection
            .device_settings
            .loopback
            .push("example_0123456789abc".into());
        connection.device_settings.protection = crate::app_protection::Config {
            enabled: true,
            applications: vec![crate::app_protection::Target::Package {
                value: "example_0123456789abc".into(),
            }],
        };
        connection.device_settings.validate().unwrap();
        library.pool = Some(connection);
        vault::write(&path, &library).unwrap();
        manager.retry_open();
        let settings = manager.pool_device_settings().unwrap();
        assert_eq!(settings.loopback, ["example_0123456789abc"]);
        assert!(settings.protection.enabled);

        library.pool = None;
        manager.commit(library).unwrap();
        assert!(manager.pool_device_settings().unwrap().is_empty());
        std::fs::remove_file(path).unwrap();
    }
    #[test]
    fn a_storage_failure_cannot_prevent_foreground_routing() {
        let manager = manager();
        manager.state.lock().unwrap().error = Some(invalid("Unreadable library"));
        let _reservation = manager.gate.foreground(&AtomicBool::new(false)).unwrap();
        assert!(manager
            .handle("subscriptions.read", json!({"kind":"stash"}))
            .is_err());
        let upload = manager
            .handle(
                "subscriptions.uploadStart",
                json!({"kind":"source","bytes":2}),
            )
            .unwrap();
        manager
            .handle(
                "subscriptions.uploadChunk",
                json!({"token":upload["token"],"offset":0,"text":"{}"}),
            )
            .unwrap();
        manager
            .handle(
                "subscriptions.uploadCommit",
                json!({"token":upload["token"]}),
            )
            .unwrap();
        assert_eq!(
            manager
                .take_source(upload["token"].as_str().unwrap())
                .unwrap(),
            "{}"
        );
        assert!(manager
            .handle(
                "subscriptions.uploadStart",
                json!({"kind":"save","bytes":0})
            )
            .is_err());
    }
    #[test]
    fn only_changed_context_interrupts_an_automatic_scan() {
        let manager = manager();
        let stop = Arc::new(AtomicBool::new(false));
        manager.begin(1, Some("provider".into()), true, stop.clone());
        let submit = |value: Value| {
            let text = value.to_string();
            let upload = manager
                .handle(
                    "subscriptions.uploadStart",
                    json!({"kind":"context","bytes":text.len()}),
                )
                .unwrap();
            manager
                .handle(
                    "subscriptions.uploadChunk",
                    json!({"token":upload["token"],"offset":0,"text":text}),
                )
                .unwrap();
            manager
                .handle(
                    "subscriptions.uploadCommit",
                    json!({"token":upload["token"]}),
                )
                .unwrap();
        };
        let mut context = json!({"draft":"graph","testContext":"uplink"});
        {
            let mut state = manager.state.lock().unwrap();
            let library = Arc::make_mut(&mut state.library);
            library.draft = Some("graph".into());
            library.test_context = "uplink".into();
            context["testUrl"] = json!(library.test_url);
        }
        submit(context.clone());
        assert!(!stop.load(Ordering::Acquire));
        context["draft"] = json!("new references");
        submit(context);
        assert!(stop.load(Ordering::Acquire));
    }

    #[test]
    fn admission_defers_runs_but_allows_library_saves_and_preserves_their_completion() {
        let manager = manager();
        let job = manager
            .handle(
                "subscriptions.run",
                json!({"groupId":"g","operation":"test"}),
            )
            .unwrap()["job"]
            .as_u64()
            .unwrap();
        let reservation = manager.gate.foreground(&AtomicBool::new(false)).unwrap();
        assert!(manager.next_work().is_none());
        manager
            .handle("subscriptions.cancel", json!({"job":job}))
            .unwrap();
        assert_eq!(
            manager
                .handle("subscriptions.job", json!({"job":job}))
                .unwrap()["error"]["code"],
            "CANCELLED"
        );
        let upload = manager
            .handle(
                "subscriptions.uploadStart",
                json!({"kind":"save","bytes":2}),
            )
            .unwrap();
        manager
            .handle(
                "subscriptions.uploadChunk",
                json!({"token":upload["token"],"offset":0,"text":"{}"}),
            )
            .unwrap();
        let saved = manager
            .handle(
                "subscriptions.uploadCommit",
                json!({"token":upload["token"]}),
            )
            .unwrap()["job"]
            .as_u64()
            .unwrap();
        let dispatch = manager.next_work().unwrap();
        assert!(matches!(dispatch.work, Work::Upload { id, .. } if id == saved));
        manager
            .handle("subscriptions.cancel", json!({"job":saved}))
            .unwrap();
        assert!(!dispatch.stop.load(Ordering::Acquire));
        manager.finish(saved, None);
        assert_eq!(
            manager
                .handle("subscriptions.job", json!({"job":saved}))
                .unwrap(),
            json!({"busy":false,"error":null})
        );
        drop(dispatch);
        drop(reservation);
        assert!(manager.gate.background().is_some());
    }
    #[test]
    fn subscription_cursor_and_snapshot_cannot_acknowledge_a_change_they_omit() {
        use std::{sync::mpsc, thread};
        let manager = manager();
        let copy = manager.clone();
        let (ready, waiting) = mpsc::channel();
        let (thread, mut receiver) = manager.synchronized(|view| {
            let thread = thread::spawn(move || {
                ready.send(()).unwrap();
                copy.status("provider", "testing", "1 of 4");
                copy.finish(7, None);
            });
            waiting.recv_timeout(Duration::from_secs(2)).unwrap();
            let (_, sequence, _, _, receiver) = manager.events.subscribe(0, None);
            assert_eq!(sequence, 0);
            assert!(view["statuses"].as_object().unwrap().is_empty());
            (thread, receiver)
        });
        thread.join().unwrap();
        let mut views = Vec::new();
        while let Ok(delivery) = receiver.try_recv() {
            let message = manager.events.resolve(delivery).unwrap();
            if let wayrill_protocol::Message::Event {
                sequence, payload, ..
            } = message.as_ref()
            {
                views.push((*sequence, payload.clone()));
            }
        }
        assert_eq!(views.len(), 2);
        assert_eq!(views[0].0, 1);
        assert_eq!(views[0].1["statuses"]["provider"]["message"], "1 of 4");
        assert_eq!(views[1].0, 2);
        assert_eq!(views[1].1, manager.snapshot());
        assert_eq!(
            manager
                .handle("subscriptions.job", json!({"job":7}))
                .unwrap()["busy"],
            false
        );
    }
    #[test]
    fn observers_receive_started_and_terminal_job_states_without_polling() {
        let manager = manager();
        let (_, _, _, _, mut receiver) = manager.events.subscribe(0, None);
        manager.begin(
            9,
            Some("provider".into()),
            false,
            Arc::new(AtomicBool::new(false)),
        );
        manager.finish(9, Some(worker::cancelled()));
        let started = manager
            .events
            .resolve(receiver.try_recv().unwrap())
            .unwrap();
        let wayrill_protocol::Message::Event {
            payload: started, ..
        } = started.as_ref()
        else {
            panic!("missing start event")
        };
        let finished = manager
            .events
            .resolve(receiver.try_recv().unwrap())
            .unwrap();
        let wayrill_protocol::Message::Event {
            payload: finished, ..
        } = finished.as_ref()
        else {
            panic!("missing terminal event")
        };
        assert_eq!(started["busy"], true);
        assert_eq!(finished["busy"], false);
        assert_eq!(
            manager
                .handle("subscriptions.job", json!({"job":9}))
                .unwrap()["error"]["code"],
            "CANCELLED"
        );
    }
    #[test]
    fn job_identities_do_not_restart_at_one_with_a_new_coordinator() {
        let one = manager();
        let two = manager();
        let a = one
            .handle(
                "subscriptions.run",
                json!({"groupId":"g","operation":"test"}),
            )
            .unwrap()["job"]
            .as_u64()
            .unwrap();
        let b = two
            .handle(
                "subscriptions.run",
                json!({"groupId":"g","operation":"test"}),
            )
            .unwrap()["job"]
            .as_u64()
            .unwrap();
        assert_ne!(a, b);
        assert!(two.handle("subscriptions.job", json!({"job":a})).is_err());
    }
    #[test]
    fn authored_mutations_interrupt_manual_maintenance_but_context_does_not() {
        for kind in ["context", "save", "replace"] {
            for group in [Some("manual".into()), None] {
                let manager = manager();
                let stop = Arc::new(AtomicBool::new(false));
                manager.begin(1, group.clone(), false, stop.clone());
                if kind == "replace" {
                    manager
                        .handle(
                            "subscriptions.replace",
                            json!({"nodeId":"n","groupId":"g","entryId":"e"}),
                        )
                        .unwrap();
                } else {
                    let upload = manager
                        .handle("subscriptions.uploadStart", json!({"kind":kind,"bytes":2}))
                        .unwrap();
                    manager
                        .handle(
                            "subscriptions.uploadChunk",
                            json!({"token":upload["token"],"offset":0,"text":"{}"}),
                        )
                        .unwrap();
                    manager
                        .handle(
                            "subscriptions.uploadCommit",
                            json!({"token":upload["token"]}),
                        )
                        .unwrap();
                }
                assert_eq!(
                    stop.load(Ordering::Acquire),
                    kind != "context" && group.is_some(),
                    "{kind}"
                );
                assert_eq!(manager.state.lock().unwrap().queue.len(), 1);
            }
        }
    }
}
