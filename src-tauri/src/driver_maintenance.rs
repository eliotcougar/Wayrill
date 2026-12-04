use tauri::{Manager, WebviewWindow};
use tokio::sync::oneshot;
use wayrill_protocol::windivert::{
    service_name, REGISTRATION_CHANGED, REMOVAL_PENDING, REMOVE_EXTERNAL_FLAG,
};
use windows_sys::Win32::UI::WindowsAndMessaging::SW_HIDE;

#[tauri::command]
pub async fn uninstall_external_windivert(
    window: WebviewWindow,
    name: String,
    expected_version: String,
) -> Result<bool, String> {
    if window.label() != "main"
        || !service_name(&name)
        || expected_version.len() != 64
        || !expected_version
            .bytes()
            .all(|byte| byte.is_ascii_hexdigit())
    {
        return Err("Invalid external WinDivert registration.".into());
    }
    // The installer places this helper in the desktop's resource directory.
    // The renderer supplies only a constrained service name and revision hash.
    let helper = window
        .path()
        .resource_dir()
        .map_err(|e| e.to_string())?
        .join("Service/wayrill-service.exe");
    if !helper.is_file() {
        return Err("The installed Wayrill service executable is unavailable.".into());
    }
    let arguments = format!("{REMOVE_EXTERNAL_FLAG} {name} {expected_version}");
    let (started, process) = oneshot::channel();
    window
        .clone()
        .run_on_main_thread(move || {
            let result = window
                .hwnd()
                .map_err(|_| "Could not find the Wayrill window.".into())
                .and_then(|hwnd| {
                    crate::elevated_process::launch(hwnd.0, &helper, &arguments, SW_HIDE)
                });
            let _ = started.send(result);
        })
        .map_err(|_| "Could not start WinDivert maintenance.")?;
    let process = process
        .await
        .map_err(|_| "Could not start WinDivert maintenance.")??;
    let code = tauri::async_runtime::spawn_blocking(move || {
        crate::elevated_process::wait_for_exit(process)
    })
    .await
    .map_err(|_| "Could not check the WinDivert uninstall result.")?
    .map_err(|e| format!("Could not check the WinDivert uninstall result. {e}"))?;
    match code {
        0 => Ok(false),
        REMOVAL_PENDING => Ok(true),
        REGISTRATION_CHANGED => Err("The selected WinDivert registration changed. Check the refreshed list before trying again.".into()),
        _ => Err("Windows could not uninstall the selected WinDivert registration.".into()),
    }
}
