use std::sync::atomic::{AtomicBool, Ordering};
use tauri::{AppHandle, Emitter, Manager, WebviewWindow};

const EVENT: &str = "wayrill-installer-exit";

#[derive(Default)]
pub struct InstallerExit(AtomicBool);

pub fn requested(args: &[String]) -> bool {
    args.iter().skip(1).any(|arg| arg == "--installer-exit")
}

pub fn request(app: &AppHandle) {
    app.state::<InstallerExit>()
        .0
        .store(true, Ordering::Relaxed);
    let _ = app.emit_to("main", EVENT, ());
}

// A request can arrive while the renderer is still starting. Register the
// listener first, then check whether there is already a pending request.
#[tauri::command]
pub fn installer_exit_pending(window: WebviewWindow) -> bool {
    window.label() == "main" && window.state::<InstallerExit>().0.load(Ordering::Relaxed)
}

#[tauri::command]
pub fn installer_exit_reply(window: WebviewWindow, safe: bool) {
    if window.label() == "main"
        && window
            .state::<InstallerExit>()
            .0
            .swap(false, Ordering::Relaxed)
        && safe
    {
        window.app_handle().exit(0);
    }
}
