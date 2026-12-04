//! Bundled driver maintenance and administrator-approved external deregistration.
use crate::{
    native::{os_error, verify_hash, wide},
    system_settings::version,
};
use serde::Serialize;
use serde_json::{json, Value};
use std::{
    mem::{size_of, size_of_val},
    path::{Component, Path, PathBuf, Prefix},
    ptr, slice,
    time::{Duration, Instant},
};
use wayrill_protocol::{windivert::service_name, ApiError, Result};
use windows_sys::Win32::{
    Foundation::{
        GetLastError, ERROR_INSUFFICIENT_BUFFER, ERROR_MORE_DATA, ERROR_SERVICE_DOES_NOT_EXIST,
        ERROR_SERVICE_MARKED_FOR_DELETE,
    },
    Storage::FileSystem::DELETE,
    System::{Environment::ExpandEnvironmentStringsW, Services::*},
};
const SYS_SHA: &str = "8da085332782708d8767bcace5327a6ec7283c17cfb85e40b03cd2323a90ddc2";
const BUNDLED_NAME: &str = "WinDivert";
struct Sc(SC_HANDLE);
impl Drop for Sc {
    fn drop(&mut self) {
        unsafe {
            CloseServiceHandle(self.0);
        }
    }
}
fn manager(access: u32) -> Result<Sc> {
    let h = unsafe { OpenSCManagerW(ptr::null(), ptr::null(), SC_MANAGER_CONNECT | access) };
    if h.is_null() {
        Err(os_error("Open driver service manager"))
    } else {
        Ok(Sc(h))
    }
}
fn open(manager: &Sc, name: &str, access: u32) -> Result<Option<Sc>> {
    let h = unsafe { OpenServiceW(manager.0, wide(name).as_ptr(), access) };
    if h.is_null() {
        match unsafe { GetLastError() } {
            ERROR_SERVICE_DOES_NOT_EXIST => Ok(None),
            ERROR_SERVICE_MARKED_FOR_DELETE => Err(ApiError::new(
                "DRIVER_REMOVING",
                "WinDivert registration removal is pending.",
            )),
            error => Err(ApiError::io(
                "Open WinDivert registration",
                std::io::Error::from_raw_os_error(error as i32),
            )),
        }
    } else {
        Ok(Some(Sc(h)))
    }
}
fn image_path(image: &str) -> Option<PathBuf> {
    let text = image.trim().trim_matches('"');
    let text = text.strip_prefix("\\??\\").unwrap_or(text);
    if text.contains('"') || text.contains('\0') {
        return None;
    }
    // Expand SCM forms such as %ProgramFiles%; resolving them before comparing
    // ownership keeps another registration of the bundled file protected.
    if text.contains('%') {
        let input = wide(text);
        let size = unsafe { ExpandEnvironmentStringsW(input.as_ptr(), ptr::null_mut(), 0) };
        if !(1..=32768).contains(&size) {
            return None;
        }
        let mut expanded = vec![0; size as usize];
        if unsafe { ExpandEnvironmentStringsW(input.as_ptr(), expanded.as_mut_ptr(), size) } != size
        {
            return None;
        }
        return Some(PathBuf::from(
            String::from_utf16(&expanded[..expanded.len() - 1]).ok()?,
        ));
    }
    Some(PathBuf::from(text))
}
fn same_path(image: &str, bundled: &Path) -> bool {
    let Some(path) = image_path(image) else {
        return false;
    };
    if path
        .to_string_lossy()
        .eq_ignore_ascii_case(&bundled.to_string_lossy())
    {
        return true;
    }
    // Relative and device paths are never canonicalized against the service's CWD.
    if !path.is_absolute()
        || !matches!(
            path.components().next(),
            Some(Component::Prefix(prefix)) if matches!(prefix.kind(), Prefix::Disk(_) | Prefix::VerbatimDisk(_))
        )
    {
        return false;
    }
    match (path.canonicalize(), bundled.canonicalize()) {
        (Ok(a), Ok(b)) => a
            .to_string_lossy()
            .eq_ignore_ascii_case(&b.to_string_lossy()),
        _ => false,
    }
}

fn invalid_inventory() -> ApiError {
    ApiError::new("DRIVER_STATE", "Invalid WinDivert registration inventory.")
}

fn inventory_string(buffer: &[u64], address: *const u16) -> Result<String> {
    let offset = (address as usize)
        .checked_sub(buffer.as_ptr() as usize)
        .filter(|offset| offset.is_multiple_of(2) && *offset < size_of_val(buffer))
        .ok_or_else(invalid_inventory)?;
    // The range lies within the initialized SCM output allocation.
    let words = unsafe { slice::from_raw_parts(address, (size_of_val(buffer) - offset) / 2) };
    let end = words
        .iter()
        .position(|word| *word == 0)
        .ok_or_else(invalid_inventory)?;
    String::from_utf16(&words[..end]).map_err(|_| invalid_inventory())
}

#[derive(Serialize)]
struct Registration {
    image: String,
    service_type: u32,
    start: u32,
    state: u32,
}

impl Registration {
    fn read(service: &Sc) -> Result<Self> {
        let mut required = 0;
        unsafe { QueryServiceConfigW(service.0, ptr::null_mut(), 0, &mut required) };
        if unsafe { GetLastError() } != ERROR_INSUFFICIENT_BUFFER
            || (required as usize) < size_of::<QUERY_SERVICE_CONFIGW>()
            || required > 65536
        {
            return Err(invalid_inventory());
        }
        let mut buffer = vec![0u64; (required as usize).div_ceil(8)];
        let config = buffer.as_mut_ptr().cast::<QUERY_SERVICE_CONFIGW>();
        if unsafe { QueryServiceConfigW(service.0, config, required, &mut required) } == 0 {
            return Err(os_error("Read WinDivert registration"));
        }
        let config = unsafe { &*config };
        let mut status = SERVICE_STATUS::default();
        if unsafe { QueryServiceStatus(service.0, &mut status) } == 0 {
            return Err(os_error("Read WinDivert driver state"));
        }
        Ok(Self {
            image: inventory_string(&buffer, config.lpBinaryPathName)?,
            service_type: config.dwServiceType,
            start: config.dwStartType,
            state: status.dwCurrentState,
        })
    }

    fn state_label(&self) -> &'static str {
        match self.state {
            SERVICE_RUNNING => "running",
            SERVICE_STOPPED => "stopped",
            _ => "transitioning",
        }
    }

    fn external(&self, bundled: &Path) -> bool {
        self.service_type == SERVICE_KERNEL_DRIVER
            && image_path(&self.image).is_some_and(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| {
                        ["WinDivert.sys", "WinDivert32.sys", "WinDivert64.sys"]
                            .iter()
                            .any(|file| name.eq_ignore_ascii_case(file))
                    })
            })
            && !same_path(&self.image, bundled)
    }
}
pub struct Driver {
    root: PathBuf,
}
impl Driver {
    pub fn new(root: PathBuf) -> Self {
        Self { root }
    }
    fn image(&self) -> PathBuf {
        self.root.join("WinDivert64.sys")
    }
    pub fn status(&self) -> Result<Value> {
        let manager = manager(0)?;
        let registration = match open(
            &manager,
            BUNDLED_NAME,
            SERVICE_QUERY_CONFIG | SERVICE_QUERY_STATUS,
        ) {
            Err(error) if error.code == "DRIVER_REMOVING" => {
                return Ok(
                    json!({"registered":true,"state":"removing","owned":false,"version":version(&json!({"removing":true}))}),
                )
            }
            result => result?,
        };
        let Some(service) = registration else {
            return Ok(
                json!({"registered":false,"state":"absent","owned":false,"version":version(&json!({"registered":false}))}),
            );
        };
        let registration = Registration::read(&service)?;
        let owned = registration.service_type == SERVICE_KERNEL_DRIVER
            && same_path(&registration.image, &self.image())
            && verify_hash(&self.image(), SYS_SHA).is_ok();
        Ok(
            json!({"registered":true,"state":registration.state_label(),"owned":owned,"version":version(&registration)}),
        )
    }

    pub fn maintenance_status(&self) -> Result<Value> {
        let mut status = self.status()?;
        match self.external_registrations() {
            Ok(entries) => status["external"] = json!(entries),
            Err(error) => status["externalError"] = json!(error.message),
        }
        Ok(status)
    }

    fn external_registrations(&self) -> Result<Vec<Value>> {
        let manager = manager(SC_MANAGER_ENUMERATE_SERVICE)?;
        let bundled = self.image();
        let mut resume = 0;
        let mut buffer = vec![0u64; 256 * 1024 / 8];
        let mut found = Vec::new();
        loop {
            let (mut required, mut count) = (0, 0);
            let rows = buffer.as_mut_ptr().cast::<ENUM_SERVICE_STATUSW>();
            let complete = unsafe {
                EnumServicesStatusW(
                    manager.0,
                    SERVICE_KERNEL_DRIVER,
                    SERVICE_STATE_ALL,
                    rows,
                    size_of_val(buffer.as_slice()) as u32,
                    &mut required,
                    &mut count,
                    &mut resume,
                )
            } != 0;
            if !complete && unsafe { GetLastError() } != ERROR_MORE_DATA {
                return Err(os_error("List Windows driver registrations"));
            }
            if count as usize > size_of_val(buffer.as_slice()) / size_of::<ENUM_SERVICE_STATUSW>() {
                return Err(invalid_inventory());
            }
            // Both the rows and their strings are contained in the SCM output buffer.
            for row in unsafe { slice::from_raw_parts(rows, count as usize) } {
                let name = inventory_string(&buffer, row.lpServiceName)?;
                if !service_name(&name) {
                    continue;
                }
                let service =
                    match open(&manager, &name, SERVICE_QUERY_CONFIG | SERVICE_QUERY_STATUS) {
                        Ok(Some(service)) => service,
                        Ok(None) => continue,
                        Err(error) if error.code == "DRIVER_REMOVING" => continue,
                        Err(error) => return Err(error),
                    };
                let entry = Registration::read(&service)?;
                if entry.external(&bundled) {
                    found.push(json!({"name":name,"image":&entry.image,"state":entry.state_label(),"version":version(&(&name, &entry))}));
                }
            }
            if complete {
                found.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
                return Ok(found);
            }
            if count == 0 || resume == 0 {
                return Err(invalid_inventory());
            }
        }
    }

    /// Call from the explicitly elevated CLI only. SCM checks the caller's DELETE
    /// access. Keep the original handle from revalidation through deregistration.
    pub fn uninstall_external(&self, name: &str, expected: &str) -> Result<bool> {
        let changed = || ApiError::new("DRIVER_CONFLICT", "Driver registration changed; refresh.");
        if !service_name(name) {
            return Err(changed());
        }
        let manager = manager(0)?;
        let Some(service) = open(
            &manager,
            name,
            SERVICE_QUERY_CONFIG | SERVICE_QUERY_STATUS | DELETE,
        )?
        else {
            return Err(changed());
        };
        let entry = Registration::read(&service)?;
        if !entry.external(&self.image())
            || version(&(name, &entry)) != expected
            || !matches!(entry.state, SERVICE_RUNNING | SERVICE_STOPPED)
        {
            return Err(changed());
        }
        // DeleteService marks an active registration for deletion. It never
        // stops the driver or deletes its image.
        if unsafe { DeleteService(service.0) } == 0 {
            return Err(os_error("Uninstall external WinDivert registration"));
        }
        drop(service);
        match open(&manager, name, SERVICE_QUERY_STATUS) {
            Ok(None) => Ok(false),
            Ok(Some(_)) => Ok(true),
            Err(error) if error.code == "DRIVER_REMOVING" => Ok(true),
            // Windows accepted deletion already. The next inventory refresh
            // can report any independent verification problem.
            Err(_) => Ok(true),
        }
    }
    pub fn install(&self, expected: &str) -> Result<Value> {
        let current = self.status()?;
        if current["version"] != expected {
            return Err(ApiError::new(
                "DRIVER_CONFLICT",
                "Driver registration changed; refresh.",
            ));
        }
        if current["registered"] == true {
            if current["owned"] == true {
                return Ok(current);
            }
            return Err(ApiError::new(
                "WINDIVERT_CONFLICT",
                "A foreign WinDivert registration exists. It was preserved.",
            ));
        }
        verify_hash(&self.image(), SYS_SHA)?;
        let manager = manager(SC_MANAGER_CREATE_SERVICE)?;
        // SCM kernel-driver paths are file paths, not executable command lines.
        let path = self.image().to_string_lossy().into_owned();
        let h = unsafe {
            CreateServiceW(
                manager.0,
                wide(BUNDLED_NAME).as_ptr(),
                wide(BUNDLED_NAME).as_ptr(),
                SERVICE_QUERY_STATUS,
                SERVICE_KERNEL_DRIVER,
                SERVICE_DEMAND_START,
                SERVICE_ERROR_NORMAL,
                wide(&path).as_ptr(),
                ptr::null(),
                ptr::null_mut(),
                ptr::null(),
                ptr::null(),
                ptr::null(),
            )
        };
        if h.is_null() {
            return Err(os_error("Register bundled WinDivert driver"));
        }
        let _service = Sc(h);
        self.status() // Registration alone never loads the driver or captures packets.
    }
    pub fn uninstall(&self, expected: &str) -> Result<Value> {
        let current = self.status()?;
        if current["version"] != expected {
            return Err(ApiError::new(
                "DRIVER_CONFLICT",
                "Driver registration changed; refresh.",
            ));
        }
        if current["registered"] == false {
            return Ok(current);
        }
        if current["owned"] != true {
            return Err(ApiError::new("WINDIVERT_CONFLICT","Only this installation's pinned WinDivert registration can be removed. Foreign registration was preserved."));
        }
        let manager = manager(0)?;
        let Some(service) = open(
            &manager,
            BUNDLED_NAME,
            SERVICE_QUERY_CONFIG | SERVICE_QUERY_STATUS | SERVICE_STOP | DELETE,
        )?
        else {
            return self.status();
        };
        // Recheck on the object about to be stopped, not a previous name lookup.
        let entry = Registration::read(&service)?;
        if version(&entry) != expected
            || entry.service_type != SERVICE_KERNEL_DRIVER
            || !same_path(&entry.image, &self.image())
        {
            return Err(ApiError::new(
                "DRIVER_CONFLICT",
                "Driver registration changed; refresh.",
            ));
        }
        let mut state: SERVICE_STATUS = unsafe { std::mem::zeroed() };
        if unsafe { QueryServiceStatus(service.0, &mut state) } == 0 {
            return Err(os_error("Read driver maintenance state"));
        }
        if state.dwCurrentState != SERVICE_STOPPED {
            if state.dwCurrentState != SERVICE_RUNNING {
                return Err(ApiError::new(
                    "DRIVER_BUSY",
                    "Wait for the driver state to settle.",
                ));
            }
            if unsafe { ControlService(service.0, SERVICE_CONTROL_STOP, &mut state) } == 0 {
                return Err(os_error("Stop idle bundled WinDivert driver"));
            }
            let until = Instant::now() + Duration::from_secs(6);
            while state.dwCurrentState != SERVICE_STOPPED {
                if Instant::now() >= until {
                    return Err(ApiError::new(
                        "DRIVER_BUSY",
                        "Driver did not stop; registration was preserved.",
                    ));
                }
                std::thread::sleep(Duration::from_millis(25));
                if unsafe { QueryServiceStatus(service.0, &mut state) } == 0 {
                    return Err(os_error("Observe driver stop"));
                }
            }
        }
        if unsafe { DeleteService(service.0) } == 0
            && unsafe { GetLastError() } != ERROR_SERVICE_MARKED_FOR_DELETE
        {
            return Err(os_error("Remove bundled WinDivert registration"));
        }
        // The driver can mark its registration for deletion while stopping.
        // Release our handle before verifying, so we do not retain that record.
        drop(service);
        let until = Instant::now() + Duration::from_secs(6);
        loop {
            let status = self.status()?;
            if status["state"] != "removing" || Instant::now() >= until {
                return Ok(status);
            }
            std::thread::sleep(Duration::from_millis(25));
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn registration_paths_require_exact_existing_bundled_file() {
        // A real existing file makes the positive and quoted-path cases
        // meaningful without installing or inspecting any Windows driver.
        let bundled = std::env::current_exe().unwrap();
        let image = bundled.to_str().unwrap();
        assert!(same_path(image, &bundled));
        assert!(same_path(&format!("\"{image}\""), &bundled));
        assert!(!same_path(
            bundled.parent().unwrap().to_str().unwrap(),
            &bundled
        ));
        assert!(!same_path(&format!("\"{image}\" --arg"), &bundled));
        assert!(!same_path(&format!("{image}.missing"), &bundled));
    }
}
