#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

use serde_json::Value;
use std::sync::{
    atomic::{AtomicBool, AtomicU64, Ordering},
    Arc, Mutex,
};
mod aquifer;
mod companion;
mod diagnostics;
mod editor_memory;
mod elevated_process;
mod export;
#[path = "../../service/http_source_url.rs"]
mod http_source_url;
mod picker;
mod pool_open;
#[allow(dead_code)]
mod pool_transfer;
mod release_page;
mod release_update;
mod routing_source;
mod shutdown;
mod tray;
mod vault;

#[tauri::command]
async fn export_json(
    window: tauri::WebviewWindow,
    name: String,
    text: String,
) -> Result<bool, String> {
    let owner = window.hwnd().map_err(|_| "Cannot find the app window.")?.0 as usize;
    tauri::async_runtime::spawn_blocking(move || export::save(owner, &name, &text))
        .await
        .map_err(|_| "Export task failed.")?
}

use tauri::Manager;
struct VaultLock {
    write: Mutex<()>,
    // Held for the process lifetime, including across Windows sessions.
    _lease: std::fs::File,
}

#[tauri::command]
async fn protected_read(
    app: tauri::AppHandle,
    key: String,
    lock: tauri::State<'_, Arc<VaultLock>>,
) -> Result<Option<String>, vault::ReadError> {
    if key == "pools" {
        return Err(vault::ReadError::invalid(
            "Pool settings are managed in Wayrill Pool.",
        ));
    }
    let base = app
        .path()
        .app_local_data_dir()
        .map_err(|_| vault::ReadError::invalid("Cannot find app storage."))?;
    let lock = lock.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _guard = lock
            .write
            .lock()
            .map_err(|_| vault::ReadError::invalid("Storage is unavailable."))?;
        vault::read(&base, &key)
    })
    .await
    .map_err(|_| vault::ReadError::invalid("Storage task failed."))?
}
#[tauri::command]
async fn protected_write(
    app: tauri::AppHandle,
    key: String,
    text: String,
    companion_request: Option<u32>,
    lock: tauri::State<'_, Arc<VaultLock>>,
) -> Result<(), String> {
    if key == "pools" {
        return Err("Pool settings are managed in Wayrill Pool.".into());
    }
    let base = app
        .path()
        .app_local_data_dir()
        .map_err(|_| "Cannot find app storage.")?;
    let lock = lock.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _guard = lock.write.lock().map_err(|_| "Storage is busy.")?;
        match companion_request {
            Some(id) if key == "workspace" => {
                app.state::<companion::Requests>()
                    .finish_with(id, |active| {
                        if active {
                            return vault::write(&base, &key, &text);
                        }
                        // The saved workspace proves a completed write if its reply
                        // was lost. Never overwrite a newer draft for a stale request.
                        if vault::read(&base, &key)?.as_deref() == Some(text.as_str()) {
                            Ok(())
                        } else {
                            Err("The Companion request has already changed.".into())
                        }
                    })
            }
            Some(_) => Err("Companion requests can only save the workspace.".into()),
            None => vault::write(&base, &key, &text),
        }
    })
    .await
    .map_err(|_| "Storage task failed.")?
}
#[tauri::command]
async fn protected_finish_restore(
    app: tauri::AppHandle,
    lock: tauri::State<'_, Arc<VaultLock>>,
) -> Result<(), String> {
    let base = app
        .path()
        .app_local_data_dir()
        .map_err(|_| "Cannot find app storage.")?;
    let lock = lock.inner().clone();
    tauri::async_runtime::spawn_blocking(move || {
        let _guard = lock.write.lock().map_err(|_| "Storage is busy.")?;
        // Remove the intent first. Interrupted cleanup can only leave inert files.
        let (intent, _) = vault::slot("restore")?;
        match std::fs::remove_file(base.join(intent)) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(_) => return Err("Cannot finish backup restoration.".into()),
        }
        for key in ["restore-workspace", "restore-stash", "restore-base"] {
            let (name, _) = vault::slot(key)?;
            let _ = std::fs::remove_file(base.join(name));
        }
        Ok(())
    })
    .await
    .map_err(|_| "Storage task failed.")?
}

use wayrill_protocol::{ApiError, Message};

#[tauri::command]
async fn service_request(method: String, params: Value) -> Result<Value, ApiError> {
    let result = wayrill_ipc::windows::request(&method, params).await;
    if let Err(error) = &result {
        wayrill_diagnostics::log(
            "ipc",
            "error",
            &format!("{method}: {}: {}", error.code, error.message),
        );
    }
    if method == "system.capture.setScope" && result.is_ok() {
        wayrill_ipc::windows::notify_proxy_scope();
    }
    if result.is_ok()
        && ((method.starts_with("system.capture.") && method != "system.capture.diagnose")
            || method == "core.stop"
            || method == "core.restart"
            || method == "config.applyAndStart"
            || method == "config.rebuildRouting"
            || method == "config.refreshOutbounds")
    {
        wayrill_ipc::windows::refresh_environment();
    }
    if (method.starts_with("system.capture.") && method != "system.capture.diagnose")
        || method == "core.stop"
        || method == "core.restart"
        || method == "config.applyAndStart"
        || method == "config.rebuildRouting"
        || method == "config.refreshOutbounds"
    {
        wayrill_ipc::windows::refresh_proxy_cache();
    }
    result
}
#[tauri::command]
fn service_events_start(app: tauri::AppHandle, worker: tauri::State<shutdown::Shutdown>) {
    worker.start_events(|| {
        tauri::async_runtime::spawn(async move {
            let sequence = Arc::new(AtomicU64::new(0));
            let instance = Arc::new(Mutex::new(None::<String>));
            let mut delay = 1;
            loop {
                let cursor = sequence.load(Ordering::SeqCst);
                let previous_instance = instance.lock().unwrap().clone();
                let event_app = app.clone();
                let event_sequence = sequence.clone();
                let event_instance = instance.clone();
                let established = Arc::new(AtomicBool::new(false));
                let event_established = established.clone();
                let result =
                    wayrill_ipc::windows::subscribe(cursor, previous_instance, move |message| {
                        match &message {
                            Message::Event { sequence, kind, .. } => {
                                event_sequence.fetch_max(*sequence, Ordering::SeqCst);
                                if kind == "system.captureScopeChanged" {
                                    wayrill_ipc::windows::notify_proxy_scope();
                                }
                                if kind.starts_with("system.capture") || kind == "core.state" {
                                    wayrill_ipc::windows::refresh_environment();
                                    wayrill_ipc::windows::refresh_proxy_cache();
                                }
                            }
                            Message::Response {
                                ok: true, result, ..
                            } => {
                                let next = result["instanceId"].as_str().map(String::from);
                                let mut last = event_instance.lock().unwrap();
                                if *last != next || result["replayGap"] == true {
                                    event_sequence.store(0, Ordering::SeqCst);
                                }
                                *last = next;
                                event_established.store(true, Ordering::SeqCst);
                                wayrill_ipc::windows::refresh_environment();
                                wayrill_ipc::windows::refresh_proxy_cache();
                            }
                            _ => {}
                        }
                        editor_memory::forward(&event_app, message);
                    })
                    .await;
                if established.load(Ordering::SeqCst) {
                    delay = 1;
                }
                editor_memory::disconnected(&app, result.err());
                tokio::time::sleep(std::time::Duration::from_secs(delay)).await;
                delay = (delay * 2).min(10);
            }
        })
    });
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum WindowRestore {
    Normal,
    Maximized,
    Minimized,
    Tray,
}

impl WindowRestore {
    fn from_args(args: &[String]) -> Option<Self> {
        args.iter().skip(1).find_map(|arg| match arg.as_str() {
            "--restore-window=normal" => Some(Self::Normal),
            "--restore-window=maximized" => Some(Self::Maximized),
            "--restore-window=minimized" => Some(Self::Minimized),
            "--restore-window=tray" => Some(Self::Tray),
            _ => None,
        })
    }
}

fn main() {
    let initial_args: Vec<String> = std::env::args().collect();
    let exit_only = initial_args.iter().skip(1).any(|arg| arg == "--exit");
    let restore = WindowRestore::from_args(&initial_args);
    let mut context = tauri::generate_context!();
    if exit_only {
        context.config_mut().app.windows.clear();
    } else if let Some(window) = context.config_mut().app.windows.first_mut() {
        match restore {
            Some(WindowRestore::Tray | WindowRestore::Minimized) => {
                window.visible = false;
                window.focus = false;
            }
            Some(WindowRestore::Maximized) => window.maximized = true,
            _ => {}
        }
    }
    tauri::Builder::default()
        .manage(companion::Requests::default())
        .manage(editor_memory::EditorMemory::default())
        .plugin(tauri_plugin_single_instance::init(|app, args, _| {
            if args.iter().skip(1).any(|arg| arg == "--exit") {
                let interactive = !args.iter().skip(1).any(|arg| arg == "--silent");
                if let Err(error) = shutdown::request_exit(app.clone(), interactive) {
                    wayrill_diagnostics::log("shutdown", "error", &error);
                }
            } else if WindowRestore::from_args(&args).is_none() {
                companion::receive(app, &args);
                tray::show(app);
            }
        }))
        .setup(move |app| {
            // Installer shutdown must also be harmless if the old desktop
            // exited between process enumeration and this launch.
            if exit_only {
                app.handle().exit(0);
                return Ok(());
            }
            // The plugin activates the existing window in the usual session.
            // The file lease also prevents concurrent vault writers in another
            // session or during the plugin's first-window startup race.
            diagnostics::initialize(app.handle());
            let base = app.path().app_local_data_dir()?;
            app.manage(Arc::new(VaultLock {
                write: Mutex::new(()),
                _lease: vault::lock_workspace(&base)?,
            }));
            if let Some(window) = app.get_webview_window("main") {
                let dependencies: Value =
                    serde_json::from_str(include_str!("../../service/dependencies.json"))?;
                let core_version = dependencies["xray"]["version"]
                    .as_str()
                    .ok_or("Missing embedded Xray version")?;
                window.set_title(&format!(
                    "Wayrill {} · Xray {core_version}",
                    app.package_info().version
                ))?;
                if restore.is_none() {
                    if let (Ok(Some(monitor)), Ok(size)) =
                        (window.current_monitor(), window.outer_size())
                    {
                        let available = monitor.work_area().size;
                        // The configured logical size can exceed a scaled laptop work area.
                        if size.width > available.width || size.height > available.height {
                            let _ = window.maximize();
                        }
                    }
                }
            }
            let tray = tray::install(app.handle());
            if let Err(error) = &tray {
                // Keep normal close/save available if the notification area
                // cannot be initialized; never hide an inaccessible app.
                wayrill_diagnostics::log("desktop", "error", &format!("Tray unavailable: {error}"));
            }
            if let Some(window) = app.get_webview_window("main") {
                match restore {
                    Some(WindowRestore::Minimized) => {
                        window.minimize()?;
                        window.show()?;
                        editor_memory::refresh(&window);
                    }
                    Some(WindowRestore::Tray) if tray.is_ok() => editor_memory::refresh(&window),
                    Some(WindowRestore::Tray) => tray::show(app.handle()),
                    _ => {}
                }
            }
            companion::receive(app.handle(), &initial_args);
            Ok(())
        })
        .manage(shutdown::Shutdown::default())
        .on_window_event(|window, event| match event {
            tauri::WindowEvent::CloseRequested { api, .. } if window.label() == "main" => {
                api.prevent_close();
                if window.app_handle().tray_by_id(tray::ID).is_some() {
                    if let Err(error) = window.hide() {
                        wayrill_diagnostics::log("desktop", "error", &error.to_string());
                    } else if let Some(editor) = window.app_handle().get_webview_window("main") {
                        editor_memory::refresh(&editor);
                    }
                } else if let Err(error) = shutdown::desktop_exit(window.app_handle().clone()) {
                    wayrill_diagnostics::log("shutdown", "error", &error);
                }
            }
            tauri::WindowEvent::Resized(_) | tauri::WindowEvent::Focused(_)
                if window.label() == "main" =>
            {
                if let Some(editor) = window.app_handle().get_webview_window("main") {
                    editor_memory::refresh(&editor);
                }
            }
            tauri::WindowEvent::Destroyed if window.label() == "main" => {
                window.state::<shutdown::Shutdown>().stop();
                wayrill_diagnostics::log("shutdown", "info", "Desktop window closed.");
            }
            _ => {}
        })
        .invoke_handler(tauri::generate_handler![
            aquifer::aquifer_open,
            release_page::open_release_page,
            release_update::install_update,
            release_update::cancel_update_download,
            pool_open::pool_open,
            pool_open::pool_send,
            companion::companion_status,
            companion::companion_register,
            companion::companion_unregister,
            companion::companion_open,
            companion::companion_rule_request,
            service_request,
            service_events_start,
            tray::tray_quick_switch,
            shutdown::desktop_close_complete,
            shutdown::desktop_exit,
            shutdown::desktop_ready,
            protected_read,
            protected_write,
            protected_finish_restore,
            export_json,
            picker::process_picker,
            routing_source::routing_source_file,
            routing_source::routing_source_download,
            routing_source::routing_source_download_cancel,
            diagnostics::diagnostics_read,
            diagnostics::diagnostics_open,
            diagnostics::diagnostics_record
        ])
        .build(context)
        .expect("could not start Wayrill")
        .run(|app, event| {
            if matches!(event, tauri::RunEvent::Exit) {
                app.state::<shutdown::Shutdown>().stop();
                wayrill_diagnostics::flush();
            }
        });
}
