use std::{
    io,
    os::windows::{
        ffi::OsStrExt,
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
    },
    path::Path,
};
use windows_sys::Win32::{
    Foundation::{ERROR_CANCELLED, HWND, WAIT_OBJECT_0},
    System::{
        SystemInformation::GetSystemDirectoryW,
        Threading::{GetExitCodeProcess, WaitForSingleObject, INFINITE},
    },
    UI::Shell::{
        ShellExecuteExW, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SEE_MASK_NOCLOSEPROCESS,
        SHELLEXECUTEINFOW,
    },
};

pub fn launch(hwnd: HWND, path: &Path, arguments: &str, show: i32) -> Result<OwnedHandle, String> {
    let executable: Vec<u16> = path.as_os_str().encode_wide().chain(Some(0)).collect();
    let parameters: Vec<u16> = arguments.encode_utf16().chain(Some(0)).collect();
    let mut working_directory = [0u16; 260];
    let length = unsafe {
        GetSystemDirectoryW(
            working_directory.as_mut_ptr(),
            working_directory.len() as u32,
        )
    };
    if length == 0 || length as usize >= working_directory.len() {
        return Err("Could not locate the Windows system directory.".into());
    }
    let mut info = SHELLEXECUTEINFOW {
        cbSize: std::mem::size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS | SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI,
        hwnd,
        lpVerb: windows::core::w!("runas").as_ptr(),
        lpFile: executable.as_ptr(),
        lpParameters: parameters.as_ptr(),
        lpDirectory: working_directory.as_ptr(),
        nShow: show,
        ..Default::default()
    };
    // The shell reads these terminated strings synchronously and transfers hProcess.
    if unsafe { ShellExecuteExW(&mut info) } == 0 {
        let error = io::Error::last_os_error();
        return Err(if error.raw_os_error() == Some(ERROR_CANCELLED as i32) {
            "Administrator approval was cancelled.".into()
        } else {
            format!("Windows could not start the elevated process. {error}")
        });
    }
    if info.hProcess.is_null() {
        return Err("Windows did not return an elevated process handle.".into());
    }
    Ok(unsafe { OwnedHandle::from_raw_handle(info.hProcess) })
}

pub fn wait_for_exit(process: OwnedHandle) -> io::Result<u32> {
    let process = process.as_raw_handle();
    let mut code = 0;
    // The OwnedHandle lives through the wait, and code is a writable DWORD.
    if unsafe {
        WaitForSingleObject(process, INFINITE) != WAIT_OBJECT_0
            || GetExitCodeProcess(process, &mut code) == 0
    } {
        return Err(io::Error::last_os_error());
    }
    Ok(code)
}
