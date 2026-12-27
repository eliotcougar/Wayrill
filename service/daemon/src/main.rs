mod activation;
mod activity;
mod app_protection;
mod attribution;
mod browser_timezone;
mod capture;
mod diagnostics;
mod display_names;
mod events;
mod fakedns;
#[path = "../../file_move.rs"]
pub mod file_move;
mod geodata;
#[path = "../../http_source_url.rs"]
mod http_source_url;
mod kernel;
mod lifecycle;
mod live;
mod loopback;
mod native;
mod observation;
mod operation_gate;
mod operation_receipts;
mod outbound_tests;
#[path = "../../pool_access.rs"]
mod pool_access;
mod pool_device;
mod private_forwarding;
mod proxy;
mod recovery;
mod resource_download;
mod resource_rules;
mod resources;
mod routing_diagnostics;
mod routing_log;
mod sockets;
mod startup;
mod storage;
mod subscription_engine;
#[path = "../../subscription_http.rs"]
mod subscription_http;
mod subscriptions;
mod system_native;
mod system_settings;
mod tags;
mod timezone_startup;
mod traffic;
mod tun;
mod upgrade;
#[path = "../../win_size.rs"]
mod win_size;
#[path = "../../winhttp.rs"]
mod winhttp;
use serde::Deserialize;
use serde_json::json;
use std::{
    ffi::OsString,
    os::windows::io::AsRawHandle,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, OnceLock,
    },
    time::Duration,
};
use tokio::{
    io::BufReader,
    net::windows::named_pipe::{NamedPipeServer, ServerOptions},
    sync::{watch, Semaphore},
};
use wayrill_protocol::{ApiError, Message, Request, Result, PIPE_NAME, SERVICE_NAME};
use windows_service::{
    define_windows_service,
    service::{
        PowerEventParam, ServiceControl, ServiceControlAccept, ServiceExitCode, ServiceState,
        ServiceStatus, ServiceType,
    },
    service_control_handler::{self, ServiceControlHandlerResult},
    service_dispatcher,
};
static OWNER: OnceLock<String> = OnceLock::new();
static STOPPING: AtomicBool = AtomicBool::new(false);
static WINDOWS_SHUTDOWN: AtomicBool = AtomicBool::new(false);
static WINDOWS_RESUMED: AtomicBool = AtomicBool::new(false);
const MAX_PIPE_CLIENTS: usize = 16;
const MAX_KERNEL_REQUESTS: usize = MAX_PIPE_CLIENTS / 2;
define_windows_service!(ffi_service_main, service_main);
fn main() {
    let args: Vec<String> = std::env::args().collect();
    if args.len() == 2 && args[1] == "--subscription-worker" {
        use std::io::Read;
        let mut bytes = Vec::new();
        let result = std::io::stdin()
            .take(256 * 1024 * 1024 + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| ApiError::io("Read subscription task", e))
            .and_then(|_| {
                if bytes.len() > 256 * 1024 * 1024 {
                    return Err(ApiError::new("LIMIT", "Subscription task is too large."));
                }
                let input: serde_json::Value = serde_json::from_slice(&bytes)
                    .map_err(|e| ApiError::io("Decode subscription task", e))?;
                if input["operation"] == "poolDownload" {
                    wayrill_protocol::params(input["source"].clone())
                        .and_then(|source| {
                            pool_access::download_if_changed(&source, input["etag"].as_str())
                        })
                        .map(|result| serde_json::json!(result))
                } else if input["operation"] == "download" {
                    #[derive(Deserialize)]
                    #[serde(rename_all = "camelCase", deny_unknown_fields)]
                    struct Download {
                        operation: String,
                        url: String,
                        allow_http: bool,
                        user_agent: String,
                        headers: std::collections::BTreeMap<String, String>,
                        proxy_port: Option<u16>,
                    }
                    let request: Download = wayrill_protocol::params(input)?;
                    if request.operation != "download" {
                        return Err(ApiError::new(
                            "INVALID_PARAMS",
                            "Invalid download operation.",
                        ));
                    }
                    subscription_http::fetch_with_policy(
                        &request.url,
                        request.allow_http,
                        &request.user_agent,
                        &request.headers,
                        request.proxy_port,
                        false,
                    )
                    .and_then(|reply| {
                        reply
                            .text
                            .ok_or_else(|| "Subscription server returned no document.".into())
                    })
                    .map(serde_json::Value::String)
                    .map_err(|message| ApiError::new("SUBSCRIPTION_DOWNLOAD", message))
                } else {
                    subscription_engine::execute(&input)
                }
            });
        println!(
            "{}",
            match result {
                Ok(value) => serde_json::json!({"ok":true,"result":value}),
                Err(error) => serde_json::json!({"ok":false,"error":error}),
            }
        );
        return;
    }
    if args.len() == 2 && args[1] == "--configure-service" {
        // Configure only our installed service. sc.exe has no preshutdown
        // command on supported Windows 10 builds; use SCM's native API.
        use windows_service::{service::ServiceAccess, service_manager::*};
        let configured =
            ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
                .and_then(|manager| {
                    manager.open_service(SERVICE_NAME, ServiceAccess::CHANGE_CONFIG)
                })
                .and_then(|service| service.set_preshutdown_timeout(Duration::from_secs(120)));
        if let Err(error) = configured {
            crate::diagnostics::error!("Configure Wayrill shutdown allowance: {error}");
            std::process::exit(1);
        }
        return;
    }
    if args.get(1).map(String::as_str) == Some("--version") {
        println!("Wayrill Service {} (API 1)", env!("CARGO_PKG_VERSION"));
        return;
    }
    if args.get(1).map(String::as_str) == Some("--proxy-helper") {
        match proxy::helper() {
            Ok(value) => println!("{value}"),
            Err(error) => {
                println!("{}", serde_json::to_string(&error).unwrap());
                std::process::exit(1);
            }
        }
        return;
    }
    if args.get(1).map(String::as_str) == Some("--system-settings-helper") {
        match system_native::user_helper() {
            Ok(value) => println!("{value}"),
            Err(error) => {
                println!("{}", serde_json::to_string(&error).unwrap());
                std::process::exit(1);
            }
        }
        return;
    }
    if args.len() == 2 && args[1] == "--clear-app-protection" {
        if let Err(error) = app_protection::clear_installed() {
            crate::diagnostics::error!("Release app protection: {}", error.message);
            std::process::exit(1);
        }
        return;
    }
    if args.len() == 2 && args[1] == "--prepare-upgrade-protection" {
        if let Err(error) = app_protection::prepare_installed_upgrade() {
            crate::diagnostics::error!("Prepare app protection: {}", error.message);
            std::process::exit(1);
        }
        return;
    }
    if args.len() == 2
        && matches!(
            args[1].as_str(),
            "--prepare-sharing-upgrade" | "--stop-sharing"
        )
    {
        let result = if args[1] == "--prepare-sharing-upgrade" {
            tun::sharing::prepare_installed_upgrade()
        } else {
            tun::sharing::stop_installed()
        };
        if let Err(error) = result {
            crate::diagnostics::error!("Sharing protection: {}", error.message);
            std::process::exit(1);
        }
        return;
    }
    if args.len() == 2 && args[1] == "--remove-tun-adapters" {
        if let Err(error) = tun::adapters::uninstall() {
            crate::diagnostics::error!("Remove owned TUN adapters: {}", error.message);
            std::process::exit(1);
        }
        return;
    }
    if args.len() == 3 && args[1] == "--clear-pool-loopback" {
        let result = if valid_owner(&args[2]) {
            pool_device::uninstall_loopback(&args[2])
        } else {
            Err(ApiError::new(
                "INVALID_PARAMS",
                "Invalid installation owner SID.",
            ))
        };
        if let Err(error) = result {
            crate::diagnostics::error!("Remove Pool Loopback exemptions: {}", error.message);
            std::process::exit(1);
        }
        return;
    }
    if args.len() == 2 && args[1] == "--clear-timezones" {
        if let Err(error) = timezone_startup::uninstall() {
            crate::diagnostics::error!("Remove startup timezone settings: {}", error.message);
            std::process::exit(1);
        }
        return;
    }
    if args.len() == 2 && args[1] == "--ics-keeper" {
        diagnostics::initialize("sharing");
        diagnostics::log("sharing", "info", "Sharing keeper starting.");
        if let Err(e) = tun::keeper::run() {
            crate::diagnostics::error!("ICS keeper: {}", e.message);
            std::process::exit(1);
        }
        return;
    }
    let owner = if args.len() == 3 && args[1] == "--owner-sid" {
        args[2].clone()
    } else {
        crate::diagnostics::error!("Install this component with service/scripts/Install-Service.ps1; it runs through Windows SCM.");
        std::process::exit(2);
    };
    if !valid_owner(&owner) {
        crate::diagnostics::error!("Invalid owner SID.");
        std::process::exit(2);
    }
    diagnostics::initialize("service");
    let _ = OWNER.set(owner);
    if let Err(error) = service_dispatcher::start(SERVICE_NAME, ffi_service_main) {
        crate::diagnostics::error!("SCM dispatcher: {error}");
        std::process::exit(1);
    }
}
fn valid_owner(owner: &str) -> bool {
    (owner.starts_with("S-1-5-21-") || owner.starts_with("S-1-12-1-"))
        && owner.len() < 184
        && owner
            .bytes()
            .all(|b| b.is_ascii_digit() || b == b'-' || b == b'S')
}
fn status(state: ServiceState, code: u32) -> ServiceStatus {
    ServiceStatus {
        service_type: ServiceType::OWN_PROCESS,
        current_state: state,
        controls_accepted: if state == ServiceState::Running {
            // ICS must be handed back while Windows sharing/network services
            // are still running. Ordinary SHUTDOWN has no dependency ordering.
            ServiceControlAccept::STOP
                | ServiceControlAccept::PRESHUTDOWN
                | ServiceControlAccept::POWER_EVENT
        } else {
            ServiceControlAccept::empty()
        },
        exit_code: if code == 0 {
            ServiceExitCode::Win32(0)
        } else {
            ServiceExitCode::ServiceSpecific(code)
        },
        checkpoint: if matches!(
            state,
            ServiceState::StartPending | ServiceState::StopPending
        ) {
            1
        } else {
            0
        },
        wait_hint: if matches!(
            state,
            ServiceState::StartPending | ServiceState::StopPending
        ) {
            Duration::from_secs(120)
        } else {
            Duration::ZERO
        },
        process_id: None,
    }
}
fn service_main(_: Vec<OsString>) {
    diagnostics::log("service", "info", "Windows service starting.");
    let (stop_tx, stop_rx) = watch::channel(false);
    let handle = match service_control_handler::register(SERVICE_NAME, move |control| match control
    {
        ServiceControl::Stop | ServiceControl::Preshutdown => {
            WINDOWS_SHUTDOWN.store(
                matches!(control, ServiceControl::Preshutdown),
                Ordering::SeqCst,
            );
            STOPPING.store(true, Ordering::SeqCst);
            diagnostics::log("service", "info", "Windows requested service shutdown.");
            let _ = stop_tx.send(true);
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::PowerEvent(event) => {
            if event == PowerEventParam::ResumeAutomatic {
                WINDOWS_RESUMED.store(true, Ordering::Release);
            }
            ServiceControlHandlerResult::NoError
        }
        ServiceControl::Interrogate => ServiceControlHandlerResult::NoError,
        _ => ServiceControlHandlerResult::NotImplemented,
    }) {
        Ok(h) => h,
        Err(_) => return,
    };
    let _ = handle.set_service_status(status(ServiceState::StartPending, 0));
    let result = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        .enable_all()
        .build()
        .map_err(|e| ApiError::io("Create service runtime", e))
        .and_then(|runtime| runtime.block_on(serve(OWNER.get().unwrap().clone(), handle, stop_rx)));
    if let Err(error) = &result {
        diagnostics::log(
            "service",
            "error",
            &format!("{}: {}", error.code, error.message),
        );
        let data = PathBuf::from(
            std::env::var("ProgramData").unwrap_or_else(|_| "C:\\ProgramData".into()),
        )
        .join("Wayrill");
        let _ = storage::write(&data.join("last-service-error.json"), error);
    }
    diagnostics::log("service", "info", "Windows service stopped.");
    diagnostics::flush();
    let _ = handle.set_service_status(status(
        ServiceState::Stopped,
        if result.is_ok() { 0 } else { 1 },
    ));
}
fn listener(owner: &str, first: bool) -> Result<NamedPipeServer> {
    let descriptor = native::SecurityDescriptor::pipe(owner)?;
    let mut attributes = descriptor.attributes();
    // SAFETY: Both SECURITY_ATTRIBUTES and its backing descriptor remain live until synchronous
    // pipe creation returns.
    unsafe {
        ServerOptions::new()
            .first_pipe_instance(first)
            .reject_remote_clients(true)
            .max_instances(32)
            .create_with_security_attributes_raw(
                PIPE_NAME,
                (&mut attributes as *mut windows_sys::Win32::Security::SECURITY_ATTRIBUTES).cast(),
            )
            .map_err(|e| ApiError::io("Create protected local pipe", e))
    }
}
async fn serve(
    owner: String,
    status_handle: windows_service::service_control_handler::ServiceStatusHandle,
    stop: watch::Receiver<bool>,
) -> Result<()> {
    let base = std::env::current_exe()
        .map_err(|e| ApiError::io("Service location", e))?
        .parent()
        .unwrap()
        .to_path_buf();
    let data =
        PathBuf::from(std::env::var("ProgramData").unwrap_or_else(|_| "C:\\ProgramData".into()))
            .join("Wayrill");
    if !data.is_dir() {
        return Err(ApiError::new(
            "NOT_INSTALLED",
            "Protected data directory is missing. Run the installer.",
        ));
    }
    let events = events::Events::new();
    let init_owner = owner.clone();
    let init_events = events.clone();
    let kernel = pending_task(
        status_handle,
        ServiceState::StartPending,
        tokio::task::spawn_blocking(move || {
            kernel::Kernel::new(init_owner, base, data, init_events)
        }),
    )
    .await?;
    let kernel = Arc::new(Mutex::new(kernel));
    let requested_stop = stop.clone();
    let result = run_service(owner, status_handle, stop, kernel.clone(), events).await;
    let reason = if *requested_stop.borrow() {
        if WINDOWS_SHUTDOWN.load(Ordering::SeqCst) {
            lifecycle::ServiceExit::WindowsShutdown
        } else {
            lifecycle::ServiceExit::Stop
        }
    } else {
        lifecycle::ServiceExit::Unexpected
    };
    // All exits, including accept/listener/monitor errors, use the same drain.
    STOPPING.store(true, Ordering::SeqCst);
    let _ = status_handle.set_service_status(status(ServiceState::StopPending, 0));
    let cleanup = pending_task(
        status_handle,
        ServiceState::StopPending,
        tokio::task::spawn_blocking(move || {
            // Poisoned state is used solely to close owned jobs and recover journals;
            // no more commands may run against a partially completed transition.
            kernel::Kernel::drain_sharing(&kernel).shutdown(reason)
        }),
    )
    .await;
    result.and(cleanup)
}
// SCM needs increasing checkpoints while native handoff/recovery is pending.
async fn pending_task<T>(
    handle: windows_service::service_control_handler::ServiceStatusHandle,
    state: ServiceState,
    mut task: tokio::task::JoinHandle<Result<T>>,
) -> Result<T> {
    let mut progress = tokio::time::interval(Duration::from_secs(10));
    let mut checkpoint = 1;
    loop {
        tokio::select! {
            result = &mut task => return result.map_err(|_| ApiError::new("SERVICE_FAULT", "Service lifecycle task failed."))?,
            _ = progress.tick() => {
                checkpoint += 1;
                let mut value = status(state, 0);
                value.checkpoint = checkpoint;
                // Do not abandon a blocking initialization/restore if SCM
                // reporting fails: it still owns native mutations and must drain.
                if let Err(error) = handle.set_service_status(value) {
                    crate::diagnostics::error!("Report service lifecycle progress: {error}");
                }
            }
        }
    }
}
fn lock_state<T>(state: &Mutex<T>) -> Result<std::sync::MutexGuard<'_, T>> {
    state.lock().map_err(|_| {
        ApiError::new(
            "SERVICE_FAULT",
            "Service state failed; the coordinator must restart.",
        )
    })
}
async fn run_service(
    owner: String,
    status_handle: windows_service::service_control_handler::ServiceStatusHandle,
    mut stop: watch::Receiver<bool>,
    kernel: Arc<Mutex<kernel::Kernel>>,
    events: Arc<events::Events>,
) -> Result<()> {
    let server = listener(&owner, true)?;
    status_handle
        .set_service_status(status(ServiceState::Running, 0))
        .map_err(|e| ApiError::io("Report running service", e))?;
    // Successful initialization supersedes a previous startup failure.
    let error_path = std::env::var("ProgramData").unwrap_or_else(|_| "C:\\ProgramData".into());
    if let Err(error) =
        storage::remove(&PathBuf::from(error_path).join("Wayrill/last-service-error.json"))
    {
        diagnostics::log(
            "service",
            "warning",
            &format!(
                "Could not clear the previous startup diagnostic: {}",
                error.message
            ),
        );
    }
    let reads = {
        let state = lock_state(&kernel)?;
        state.changed("service.ready");
        Arc::new(ReadView {
            subscriptions: state.subscriptions.clone(),
            hello: state.hello(),
        })
    };
    // Optional app presentation remains independent of routing activation and
    // recovery. Its actor never acquires the routing kernel lock.
    let (timezone, attribution) = {
        let state = lock_state(&kernel)?;
        (
            state.browser_timezone.clone(),
            state.host_attribution.clone(),
        )
    };
    let timezone_root = std::env::current_exe()
        .map_err(|e| ApiError::io("Locate timezone adapter", e))?
        .parent()
        .unwrap()
        .to_path_buf();
    let _timezone = timezone
        .start(timezone_root, attribution)
        .inspect_err(|error| {
            diagnostics::log("timezone", "warning", &error.message);
        })
        .ok();
    let manager = reads.subscriptions.clone();
    let gate = manager.gate.clone();
    // Serve lock-free activity queries while native startup holds the kernel.
    // JoinSet owns the listener, including every early-return startup failure.
    let mut listeners = tokio::task::JoinSet::new();
    listeners.spawn(serve_clients(
        server,
        owner,
        kernel.clone(),
        events.clone(),
        gate,
        reads,
        stop.clone(),
    ));
    let boot_kernel = kernel.clone();
    tokio::task::spawn_blocking(move || -> Result<()> {
        if !STOPPING.load(Ordering::SeqCst) {
            let mut kernel = lock_state(&boot_kernel)?;
            let observed = kernel.events.clone();
            activity::with_events(observed, || {
                if !kernel.resume_upgrade() {
                    kernel.resume_routing();
                }
            });
        }
        Ok(())
    })
    .await
    .map_err(|_| ApiError::new("SERVICE_FAULT", "Startup task failed."))??;
    let subscriptions = subscriptions::Actor::start(kernel.clone(), manager)?;
    // Resource updates cannot race boot validation.
    let monitor_kernel = kernel.clone();
    let mut monitor_stop = stop.clone();
    let mut monitor = tokio::spawn(async move {
        let mut interval = tokio::time::interval(traffic::SAMPLE_INTERVAL);
        let mut sharing = tokio::task::JoinSet::<Result<()>>::new();
        // Lifecycle work can delay the monitor. Missed polls are not measurements
        // and must not be replayed in a burst against cumulative counters.
        interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        loop {
            tokio::select! {
                _ = monitor_stop.changed() => return Ok::<(), ApiError>(()),
                Some(result) = sharing.join_next(), if !sharing.is_empty() => {
                    result.map_err(|_| ApiError::new("SERVICE_FAULT", "Sharing monitor failed."))??;
                }
                _ = events.runtime_exit.notified() => {
                    // Wake protection and recovery without waiting for the next
                    // traffic sample. A late exit can belong to a retired job.
                    let k = monitor_kernel.clone();
                    tokio::task::spawn_blocking(move || -> Result<()> {
                        let mut k = lock_state(&k)?;
                        if !STOPPING.load(Ordering::SeqCst) {
                            activity::with_events(k.events.clone(), || k.check_runtime());
                        }
                        Ok(())
                    }).await.map_err(|_| ApiError::new("SERVICE_FAULT", "Runtime health check failed."))??;
                }
                _ = interval.tick() => {
                    let k = monitor_kernel.clone();
                    let (request, poll) = tokio::task::spawn_blocking(move || -> Result<_> {
                        let mut k = lock_state(&k)?;
                        if STOPPING.load(Ordering::SeqCst) { return Ok((None, false)); }
                        let observed = k.events.clone();
                        activity::with_events(observed, || {
                            if WINDOWS_RESUMED.swap(false, Ordering::AcqRel) {
                                k.system_resumed();
                            }
                            k.tick();
                        });
                        Ok((k.traffic_request(), k.needs_sharing_poll()))
                    }).await.map_err(|_| ApiError::new("SERVICE_FAULT", "Lifecycle monitor failed."))??;
                    // Poll after maintenance so a second timer cannot repeatedly
                    // preempt recovery. A slow keeper must not stall the next tick.
                    if poll && sharing.is_empty() {
                        let k = monitor_kernel.clone();
                        sharing.spawn_blocking(move || kernel::Kernel::poll_sharing(&k));
                    }
                    // Statistics faults remain independent of traffic routing.
                    let sample = if let Some(request) = request {
                        tokio::task::spawn_blocking(move || request.read()).await.ok()
                    } else { None };
                    let k = monitor_kernel.clone();
                    tokio::task::spawn_blocking(move || -> Result<()> {
                        let mut k = lock_state(&k)?;
                        if !STOPPING.load(Ordering::SeqCst) {
                            if let Some(sample) = sample { k.accept_traffic(sample); }
                            k.events.publish_snapshot(k.snapshot());
                        }
                        Ok(())
                    }).await.map_err(|_| ApiError::new("SERVICE_FAULT", "Snapshot monitor failed."))??;
                }
            }
        }
    });
    let mut subscription_health = tokio::time::interval(Duration::from_secs(1));
    let result = async {
        loop {
            if *stop.borrow() { return Ok(()); }
            tokio::select! {
                _ = subscription_health.tick() => {
                    if subscriptions.failed(){return Err(ApiError::new("SERVICE_FAULT","Subscription maintenance ended unexpectedly; the coordinator must restart."));}
                },
                _ = stop.changed() => return Ok(()),
                result = &mut monitor => return result.map_err(|_| ApiError::new("SERVICE_FAULT", "Service monitor failed."))?,
                result = listeners.join_next() => return result
                    .ok_or_else(|| ApiError::new("SERVICE_FAULT", "Service listener ended unexpectedly."))?
                    .map_err(|_| ApiError::new("SERVICE_FAULT", "Service listener failed."))?,
            }
        }
    }.await;
    STOPPING.store(true, Ordering::SeqCst);
    drop(listeners);
    monitor.abort();
    drop(subscriptions);
    result
}
struct ReadView {
    subscriptions: subscriptions::Manager,
    hello: serde_json::Value,
}
fn starting_snapshot() -> ApiError {
    let mut error = ApiError::new("BUSY", "The first service snapshot is not published yet.");
    error.retryable = true;
    error
}
async fn serve_clients(
    mut server: NamedPipeServer,
    owner: String,
    kernel: Arc<Mutex<kernel::Kernel>>,
    events: Arc<events::Events>,
    gate: operation_gate::Gate,
    reads: Arc<ReadView>,
    mut stop: watch::Receiver<bool>,
) -> Result<()> {
    let slots = Arc::new(Semaphore::new(MAX_PIPE_CLIENTS));
    // Kernel work may wait for a slow native transition after its observer has
    // timed out. Keep that work bounded without consuming every connection:
    // lock-free activity queries must remain reachable during recovery.
    let requests = Arc::new(Semaphore::new(MAX_KERNEL_REQUESTS));
    loop {
        if *stop.borrow() {
            return Ok(());
        }
        tokio::select! {
            _ = stop.changed() => return Ok(()),
            connected = server.connect() => {
                connected.map_err(|e| ApiError::io("Accept local client", e))?;
                let next = listener(&owner, false)?;
                let connected = std::mem::replace(&mut server, next);
                if let Ok(slot) = slots.clone().try_acquire_owned() {
                    let (k,e,o,g,r) = (kernel.clone(), events.clone(), owner.clone(), gate.clone(), requests.clone());
                    let reads = reads.clone();
                    tokio::spawn(async move { let _slot = slot; let _ = client(connected,o,k,e,g,r,reads).await; });
                }
            }
        }
    }
}
fn reserve_request(
    method: &str,
    requests: &Arc<Semaphore>,
) -> Result<Option<tokio::sync::OwnedSemaphorePermit>> {
    if matches!(
        method,
        "service.activity" | "service.status" | "service.sync" | "events.subscribe"
    ) {
        return Ok(None);
    }
    static CATALOG_REQUESTS: std::sync::LazyLock<Arc<Semaphore>> =
        std::sync::LazyLock::new(|| Arc::new(Semaphore::new(2)));
    static SHARING_READS: std::sync::LazyLock<Arc<Semaphore>> =
        std::sync::LazyLock::new(|| Arc::new(Semaphore::new(4)));
    let requests = match method {
        "windows.catalog" => &*CATALOG_REQUESTS,
        "tun.sharing.get" | "tun.sharing.health" => &*SHARING_READS,
        _ => requests,
    };
    requests.clone().try_acquire_owned().map(Some).map_err(|_| {
        let mut error = ApiError::new(
            "BUSY",
            "The service is busy. Wait for the current operation to finish.",
        );
        error.retryable = true;
        error
    })
}
#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Subscribe {
    after_sequence: u64,
    #[serde(default)]
    after_instance_id: Option<String>,
}
async fn client(
    pipe: NamedPipeServer,
    owner: String,
    kernel: Arc<Mutex<kernel::Kernel>>,
    events: Arc<events::Events>,
    gate: operation_gate::Gate,
    requests: Arc<Semaphore>,
    reads: Arc<ReadView>,
) -> Result<()> {
    let raw = pipe.as_raw_handle() as usize;
    let mut pipe = BufReader::new(pipe);
    let mut first = true;
    loop {
        let frame = tokio::time::timeout(
            Duration::from_secs(if first { 10 } else { 120 }),
            wayrill_ipc::read_frame(&mut pipe),
        )
        .await
        .map_err(|_| ApiError::new("TIMEOUT", "Idle client timed out."))??;
        let Some(frame) = frame else {
            return Ok(());
        };
        if STOPPING.load(Ordering::SeqCst) {
            return Err(ApiError::new(
                "SERVICE_STOPPING",
                "The service is shutting down.",
            ));
        }
        if first {
            native::authorize_pipe(raw as windows_sys::Win32::Foundation::HANDLE, &owner)?;
            first = false;
        }
        let mut request: Request = match serde_json::from_slice(&frame) {
            Ok(r) => r,
            Err(_) => {
                wayrill_ipc::write_message(
                    pipe.get_mut(),
                    &Message::response(
                        0,
                        Err(ApiError::new(
                            "INVALID_REQUEST",
                            "Invalid request envelope.",
                        )),
                    ),
                )
                .await?;
                return Ok(());
            }
        };
        if let Err(error) = wayrill_protocol::check_request(&request) {
            wayrill_ipc::write_message(pipe.get_mut(), &Message::response(request.id, Err(error)))
                .await?;
            continue;
        }
        let fast_reply = match request.method.as_str() {
            "service.status" => Some((|| {
                let _: kernel::Empty = wayrill_protocol::params(request.params.clone())?;
                Ok(events
                    .published()
                    .ok_or_else(starting_snapshot)?
                    .snapshot()
                    .clone())
            })()),
            "service.sync" => Some(
                match wayrill_protocol::params::<kernel::Empty>(request.params.clone()) {
                    Ok(_) => {
                        let reads = reads.clone();
                        let events = events.clone();
                        tokio::task::spawn_blocking(move || {
                        let (view, subscriptions) = reads.subscriptions.synchronized(|subscriptions| (events.published(), subscriptions));
                        let view = view.ok_or_else(starting_snapshot)?;
                        Ok(json!({"snapshot":view.snapshot(),"profile":&*view.profile,
                            "hello":reads.hello,"subscriptions":subscriptions,"sequence":view.sequence}))
                    }).await.map_err(|error| ApiError::io("Read service state", error))?
                    }
                    Err(error) => Err(error),
                },
            ),
            "service.operationPrepare" => Some(
                events
                    .receipts
                    .prepare_routing(request.params.clone(), &events.instance_id),
            ),
            "service.operationGet" => Some(events.receipts.get_routing(request.params.clone())),
            "routing.diagnosticPrepare" => {
                Some(events.receipts.prepare_diagnostic(request.params.clone()))
            }
            "routing.diagnosticGet" | "routing.diagnosticCancel" => {
                match events.receipts.diagnostic(&request.method, &request.params) {
                    Ok(reply) => reply.map(Ok),
                    Err(error) => Some(Err(error)),
                }
            }
            _ => None,
        };
        if let Some(result) = fast_reply {
            wayrill_ipc::write_message(pipe.get_mut(), &Message::response(request.id, result))
                .await?;
            continue;
        }
        let slot = match reserve_request(&request.method, &requests) {
            Ok(slot) => slot,
            Err(error) => {
                wayrill_ipc::write_message(
                    pipe.get_mut(),
                    &Message::response(request.id, Err(error)),
                )
                .await?;
                continue;
            }
        };
        if request.method == "service.activity" {
            let result = if request.params == json!({}) {
                Ok(events.activity())
            } else {
                Err(ApiError::new(
                    "INVALID_PARAMS",
                    "Progress query takes no parameters.",
                ))
            };
            wayrill_ipc::write_message(pipe.get_mut(), &Message::response(request.id, result))
                .await?;
            continue;
        }
        if request.method == "events.subscribe" {
            let p: Subscribe = match wayrill_protocol::params(request.params) {
                Ok(p) => p,
                Err(error) => {
                    wayrill_ipc::write_message(
                        pipe.get_mut(),
                        &Message::response(request.id, Err(error)),
                    )
                    .await?;
                    continue;
                }
            };
            // Pair the immutable runtime view and stream cursor with the current
            // library status. Neither read acquires the routing lifecycle lock.
            let subscriptions = reads.subscriptions.clone();
            let stream = events.clone();
            let ((view, sequence, gap, replay, mut receiver), subscriptions) =
                tokio::task::spawn_blocking(move || {
                    subscriptions.synchronized(|status| {
                        (
                            stream.subscribe(p.after_sequence, p.after_instance_id.as_deref()),
                            status,
                        )
                    })
                })
                .await
                .map_err(|error| ApiError::io("Read service events", error))?;
            let view = view.ok_or_else(starting_snapshot)?;
            wayrill_ipc::write_message(
                pipe.get_mut(),
                &Message::response(
                    request.id,
                    Ok(json!({"instanceId":events.instance_id,"sequence":sequence,"replayGap":gap,"snapshot":view.snapshot(),"subscriptions":subscriptions})),
                ),
            )
            .await?;
            for message in replay {
                wayrill_ipc::write_message(pipe.get_mut(), &message).await?;
            }
            loop {
                match receiver.recv().await {
                    Ok(delivery) => {
                        if let Some(message) = events.resolve(delivery) {
                            wayrill_ipc::write_message(pipe.get_mut(), &message).await?;
                        }
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(_)) => {
                        return Err(ApiError::new(
                            "EVENT_GAP",
                            "Slow event subscriber disconnected. Reconnect and refresh status.",
                        ))
                    }
                    Err(_) => return Ok(()),
                }
            }
        }
        let admission = match events.receipts.admit(&request.method, &mut request.params) {
            Ok(admission) => admission,
            Err(error) => {
                wayrill_ipc::write_message(
                    pipe.get_mut(),
                    &Message::response(request.id, Err(error)),
                )
                .await?;
                continue;
            }
        };
        let id = request.id;
        let command_name = request.method.clone();
        let command_started = std::time::Instant::now();
        let k = kernel.clone();
        let gate = gate.clone();
        let catalog_owner = (request.method == "windows.catalog").then(|| owner.clone());
        // Bounded latest-value channel: a slow/disconnected observer cannot
        // block the native operation or grow an unbounded progress queue.
        let (progress, mut activities) = tokio::sync::watch::channel(None);
        let mut operation = tokio::task::spawn_blocking(move || {
            // The permit follows the operation, not the response observer. A
            // disconnected client cannot make uncertain work stop counting.
            let _slot = slot;
            let result = (|| {
                // Admission must precede the kernel lock: draining a background
                // probe or commit can itself need the kernel.
                let command = operation_gate::Command::from(request.method.as_str());
                let reservation = command
                    .requires_foreground()
                    .then(|| gate.foreground(&STOPPING))
                    .transpose()?;
                let state = lock_state(&k)?;
                if STOPPING.load(Ordering::SeqCst) {
                    Err(ApiError::new(
                        "SERVICE_STOPPING",
                        "The service is shutting down; queued commands were not executed.",
                    ))
                } else {
                    if let Some(owner) = catalog_owner {
                        let _: kernel::Empty = wayrill_protocol::params(request.params)?;
                        let root = state.attribution_root();
                        drop(state);
                        return capture::Worker::spawn_attribution(&root)?
                            .call("catalog", json!({"ownerSid":owner}));
                    }
                    if request.method == "subscriptions.timezoneChoices" {
                        let subscriptions = state.subscriptions.clone();
                        drop(state);
                        return subscriptions.timezone_choices(request.params);
                    }
                    activity::observe(
                        move |a| {
                            progress.send_replace(Some(a));
                        },
                        || {
                            kernel::Kernel::dispatch(
                                &k,
                                state,
                                command,
                                request.params,
                                reservation,
                                admission.as_ref(),
                            )
                        },
                    )
                }
            })();
            if let Some(admission) = &admission {
                admission.finish(result.as_ref().map(|_| ()).map_err(Clone::clone));
            }
            result
        });
        let result = loop {
            tokio::select! {
                result = &mut operation => break result.map_err(|e| ApiError::io("Service operation", e))?,
                Ok(()) = activities.changed() => {
                    let activity = activities.borrow_and_update().clone();
                    if let Some(activity) = activity {
                        wayrill_ipc::write_message(pipe.get_mut(), &Message::Progress { api_version: wayrill_protocol::API_VERSION, id, activity }).await?;
                    }
                }
            }
        };
        if let Err(error) = &result {
            diagnostics::log(
                "command",
                "error",
                &format!(
                    "{command_name} failed after {} ms: {}: {}",
                    command_started.elapsed().as_millis(),
                    error.code,
                    error.message
                ),
            );
        }
        wayrill_ipc::write_message(pipe.get_mut(), &Message::response(id, result)).await?;
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slow_windows_reads_leave_routing_request_capacity_available() {
        let requests = Arc::new(Semaphore::new(1));
        let first = reserve_request("windows.catalog", &requests).unwrap();
        let _second = reserve_request("windows.catalog", &requests).unwrap();
        let saturation = reserve_request("windows.catalog", &requests).unwrap_err();
        let _sharing: Vec<_> = (0..4)
            .map(|_| reserve_request("tun.sharing.health", &requests).unwrap())
            .collect();
        assert_eq!(
            reserve_request("tun.sharing.get", &requests)
                .unwrap_err()
                .code,
            "BUSY"
        );
        assert_eq!(saturation.code, "BUSY");
        assert!(saturation.retryable);
        let _stop = reserve_request("core.stop", &requests).unwrap().unwrap();
        drop(first);
        assert!(reserve_request("windows.catalog", &requests).is_ok());
    }
    #[test]
    fn saturated_request_admission_rejects_kernel_dispatch_but_keeps_progress_available() {
        let requests = Arc::new(Semaphore::new(MAX_KERNEL_REQUESTS));
        let held: Vec<_> = (0..MAX_KERNEL_REQUESTS)
            .map(|_| reserve_request("config.get", &requests).unwrap().unwrap())
            .collect();
        for method in ["config.get", "config.applyAndStart", "core.stop"] {
            let error = reserve_request(method, &requests).unwrap_err();
            assert_eq!(error.code, "BUSY");
            assert!(error.retryable);
        }
        for method in [
            "service.activity",
            "service.status",
            "service.sync",
            "events.subscribe",
        ] {
            assert!(reserve_request(method, &requests).unwrap().is_none());
        }
        assert_eq!(requests.available_permits(), 0);
        drop(held);
        assert!(reserve_request("config.get", &requests).unwrap().is_some());
    }
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn disconnected_observer_cannot_admit_more_blocked_kernel_work() {
        let requests = Arc::new(Semaphore::new(MAX_KERNEL_REQUESTS));
        let clients = Arc::new(Semaphore::new(MAX_PIPE_CLIENTS));
        let mut waiting = Vec::new();
        let mut connections = Vec::new();
        for _ in 1..MAX_KERNEL_REQUESTS {
            waiting.push(reserve_request("config.get", &requests).unwrap());
            connections.push(clients.clone().try_acquire_owned().unwrap());
        }
        let permit = reserve_request("config.get", &requests).unwrap();
        let connection = clients.clone().try_acquire_owned().unwrap();
        let (release, released) = std::sync::mpsc::channel();
        let (started, entered) = tokio::sync::oneshot::channel();
        let (finished, done) = tokio::sync::oneshot::channel();
        let operation = tokio::task::spawn_blocking(move || {
            let slot = permit;
            started.send(()).unwrap();
            released.recv().unwrap();
            drop(slot);
            finished.send(()).unwrap();
        });
        let observer = tokio::spawn(async move {
            let _connection = connection;
            operation.await.unwrap();
        });
        entered.await.unwrap();
        observer.abort();
        assert!(observer.await.unwrap_err().is_cancelled());
        for _ in 0..MAX_PIPE_CLIENTS * 2 {
            // Reconnecting readers are rejected before spawning more blocking
            // work. Their response does not need the occupied kernel lock.
            let _connection = clients.clone().try_acquire_owned().unwrap();
            assert_eq!(
                reserve_request("config.get", &requests).unwrap_err().code,
                "BUSY"
            );
        }
        assert_eq!(
            clients.available_permits(),
            MAX_PIPE_CLIENTS - MAX_KERNEL_REQUESTS + 1
        );
        assert_eq!(requests.available_permits(), 0);
        release.send(()).unwrap();
        done.await.unwrap();
        assert!(reserve_request("config.get", &requests).is_ok());
        drop(waiting);
        assert_eq!(requests.available_permits(), MAX_KERNEL_REQUESTS);
    }
    #[tokio::test]
    async fn kernel_admission_is_released_after_operation_error_or_panic() {
        let requests = Arc::new(Semaphore::new(1));
        for panic in [false, true] {
            let slot = reserve_request("config.get", &requests).unwrap();
            let operation = tokio::task::spawn_blocking(move || -> Result<()> {
                let _slot = slot;
                assert!(!panic, "test worker panic");
                Err(ApiError::new("TEST_FAILURE", "test operation error"))
            });
            if panic {
                assert!(operation.await.unwrap_err().is_panic());
            } else {
                assert_eq!(operation.await.unwrap().unwrap_err().code, "TEST_FAILURE");
            }
            assert!(reserve_request("config.get", &requests).is_ok());
        }
    }
    #[test]
    fn poisoned_state_is_rejected_instead_of_reused() {
        let state = Mutex::new(0);
        let _ = std::panic::catch_unwind(|| {
            let _guard = state.lock().unwrap();
            panic!("test transition");
        });
        assert_eq!(lock_state(&state).unwrap_err().code, "SERVICE_FAULT");
    }
    #[test]
    fn owner_sid_is_not_sddl_injection() {
        assert!(valid_owner("S-1-5-21-1-2-3-1001"));
        assert!(!valid_owner("S-1-5-21-1)(A;;GA;;;WD)"));
        assert!(!valid_owner("S-1-5-18"));
    }
    #[test]
    fn networking_restoration_precedes_ordinary_windows_service_shutdown() {
        let controls = status(ServiceState::Running, 0).controls_accepted;
        assert!(controls.contains(ServiceControlAccept::STOP | ServiceControlAccept::PRESHUTDOWN));
        assert!(!controls.contains(ServiceControlAccept::SHUTDOWN));
        assert!(status(ServiceState::StopPending, 0)
            .controls_accepted
            .is_empty());
    }
}
