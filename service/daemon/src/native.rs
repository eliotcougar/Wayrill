mod launch;
use crate::events::Events;
pub(crate) use launch::{AdapterRole, Role};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    cell::OnceCell,
    fs::File,
    io::{BufRead, BufReader, Read, Write},
    os::windows::{
        fs::OpenOptionsExt,
        io::{AsRawHandle, FromRawHandle},
    },
    path::Path,
    ptr,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex,
    },
    time::{Duration, Instant},
};
use wayrill_protocol::{ApiError, Result};
use windows_sys::Win32::{
    Foundation::*,
    Security::{Authorization::*, *},
    System::{JobObjects::*, Pipes::*, RemoteDesktop::*, Threading::*},
};
pub(crate) fn random_bytes<const N: usize>() -> Option<[u8; N]> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).ok()?;
    Some(bytes)
}

pub fn wide(text: &str) -> Vec<u16> {
    text.encode_utf16().chain(Some(0)).collect()
}

/// # Safety
/// A non-null pointer must remain readable through the first NUL or
/// `limit` UTF-16 units, whichever comes first.
pub(crate) unsafe fn read_wide(pointer: *const u16, limit: usize) -> String {
    if pointer.is_null() {
        return String::new();
    }
    let mut len = 0;
    // SAFETY: Check the bound before every read. Only the scanned prefix
    // belongs to the slice, even when the allocation is shorter than limit.
    unsafe {
        while len < limit && *pointer.add(len) != 0 {
            len += 1;
        }
        String::from_utf16_lossy(std::slice::from_raw_parts(pointer, len))
    }
}

/// # Safety
/// As for `read_wide`. The caller transfers ownership of a nullable
/// GlobalFree allocation returned by WinINet or WinHTTP.
pub(crate) unsafe fn take_global_string(pointer: *mut u16, limit: usize) -> String {
    // SAFETY: The string is copied before releasing the allocation exactly once.
    unsafe {
        let text = read_wide(pointer, limit);
        if !pointer.is_null() {
            GlobalFree(pointer.cast());
        }
        text
    }
}

pub fn os_error(context: &str) -> ApiError {
    ApiError::io(context, std::io::Error::last_os_error())
}
/// An offline installer may reconcile native ownership after the service exits.
pub(crate) fn require_offline_installer() -> Result<()> {
    use windows_service::{
        service::{ServiceAccess, ServiceState},
        service_manager::{ServiceManager, ServiceManagerAccess},
    };
    let invalid = |message| ApiError::new("INSTALLER_STATE", message);
    let mut token = ptr::null_mut();
    // SAFETY: The current process pseudo-handle is valid and token receives a new handle.
    if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
        return Err(os_error("Identify installer caller"));
    }
    let token = Handle(token);
    let mut elevation = TOKEN_ELEVATION::default();
    let mut size = 0;
    // SAFETY: The live query token selects TokenElevation and the output size is that of
    // TOKEN_ELEVATION.
    if unsafe {
        GetTokenInformation(
            token.0,
            TokenElevation,
            (&mut elevation as *mut TOKEN_ELEVATION).cast(),
            crate::win_size::of_val(&elevation),
            &mut size,
        )
    } == 0
        || elevation.TokenIsElevated == 0
    {
        return Err(invalid("Run this cleanup from an Administrator installer."));
    }
    let scm_error =
        |error: windows_service::Error| ApiError::new("INSTALLER_STATE", error.to_string());
    let services = ServiceManager::local_computer(None::<&str>, ServiceManagerAccess::CONNECT)
        .map_err(scm_error)?;
    match services.open_service(wayrill_protocol::SERVICE_NAME, ServiceAccess::QUERY_STATUS) {
        Ok(service)
            if service.query_status().map_err(scm_error)?.current_state
                != ServiceState::Stopped =>
        {
            Err(invalid(
                "Stop the Wayrill service before running offline cleanup.",
            ))
        }
        Ok(_) => Ok(()),
        Err(windows_service::Error::Winapi(error))
            if error.raw_os_error() == Some(ERROR_SERVICE_DOES_NOT_EXIST as i32) =>
        {
            Ok(())
        }
        Err(error) => Err(scm_error(error)),
    }
}

pub struct Handle(pub HANDLE);
// SAFETY: This wrapper owns process-wide kernel handles with no thread affinity.
unsafe impl Send for Handle {}
// SAFETY: Shared access does not transfer ownership. Drop requires exclusive access and Windows
// synchronizes kernel handle operations.
unsafe impl Sync for Handle {}
impl Drop for Handle {
    fn drop(&mut self) {
        // SAFETY: Only owned kernel handles are closed here, once, excluding both failure
        // sentinels.
        unsafe {
            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                CloseHandle(self.0);
            }
        }
    }
}
/// Owns a table allocated by the Windows IP Helper APIs.
pub(crate) struct MibTable<T>(ptr::NonNull<T>);
impl<T> MibTable<T> {
    /// # Safety
    /// A non-null pointer must be a uniquely owned allocation returned by an IP
    /// Helper table query and must not be freed or adopted elsewhere.
    pub(crate) unsafe fn from_raw(pointer: *mut T) -> Option<Self> {
        ptr::NonNull::new(pointer).map(Self)
    }
    pub(crate) fn as_ptr(&self) -> *mut T {
        self.0.as_ptr()
    }
}
impl<T> Drop for MibTable<T> {
    fn drop(&mut self) {
        // SAFETY: from_raw transfers exactly one live IP Helper allocation.
        unsafe {
            windows_sys::Win32::NetworkManagement::IpHelper::FreeMibTable(self.0.as_ptr().cast());
        }
    }
}
pub fn verify_hash(path: &Path, expected: &str) -> Result<()> {
    let f = File::open(path).map_err(|e| ApiError::io("Open bundled dependency", e))?;
    verify_file_hash(&f, expected)
}

fn verify_file_hash(mut f: &File, expected: &str) -> Result<()> {
    let mut hash = Sha256::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = f
            .read(&mut buf)
            .map_err(|e| ApiError::io("Hash dependency", e))?;
        if n == 0 {
            break;
        }
        hash.update(&buf[..n]);
    }
    if crate::system_native::hex(&hash.finalize()) != expected.to_lowercase() {
        return Err(ApiError::new(
            "BINARY_INTEGRITY",
            "Bundled dependency SHA-256 does not match this service build.",
        ));
    }
    Ok(())
}
pub const XRAY_VERSION: &str = env!("WAYRILL_XRAY_VERSION");
pub const XRAY_SHA: &str = env!("WAYRILL_XRAY_SHA");
pub const XRAY_CONFIG_LOAD_TIMEOUT: Duration = Duration::from_secs(60);
pub fn token_sid(token: HANDLE) -> Result<String> {
    // SAFETY: The token is queried synchronously. The DWORD-sized byte count bounds the aligned
    // storage and the returned SID is copied while that storage is live.
    unsafe {
        let mut bytes = 0;
        GetTokenInformation(token, TokenUser, ptr::null_mut(), 0, &mut bytes);
        if bytes < crate::win_size::of::<TOKEN_USER>() {
            return Err(os_error("Size token identity"));
        }
        let mut storage = vec![0u64; (bytes as usize).div_ceil(8)];
        if GetTokenInformation(
            token,
            TokenUser,
            storage.as_mut_ptr().cast(),
            bytes,
            &mut bytes,
        ) == 0
        {
            return Err(os_error("Read token identity"));
        }
        let user = &*(storage.as_ptr().cast::<TOKEN_USER>());
        let mut text = ptr::null_mut();
        if ConvertSidToStringSidW(user.User.Sid, &mut text) == 0 {
            return Err(os_error("Format identity"));
        }
        let result = read_wide(text, usize::MAX);
        LocalFree(text.cast());
        Ok(result)
    }
}
pub fn authorize_pipe(pipe: HANDLE, owner: &str) -> Result<()> {
    // SAFETY: The server owns the connected pipe. Impersonation and the thread token query stay on
    // this thread until the revert guard runs.
    unsafe {
        if ImpersonateNamedPipeClient(pipe) == 0 {
            return Err(os_error("Identify pipe client"));
        }
        struct Revert;
        impl Drop for Revert {
            fn drop(&mut self) {
                // SAFETY: Created only after successful impersonation, this local guard never
                // crosses a thread boundary.
                unsafe {
                    if RevertToSelf() == 0 {
                        std::process::abort();
                    }
                }
            }
        }
        let _revert = Revert;
        let mut token = ptr::null_mut();
        if OpenThreadToken(GetCurrentThread(), TOKEN_QUERY, 1, &mut token) == 0 {
            return Err(os_error("Read client token"));
        }
        let token = Handle(token);
        let sid = token_sid(token.0)?;
        if sid != owner && sid != "S-1-5-18" {
            return Err(ApiError::new(
                "UNAUTHORIZED",
                "Only the installation's authorized user and LocalSystem may call this service.",
            ));
        }
        Ok(())
    }
}
pub struct SecurityDescriptor(*mut std::ffi::c_void);
impl SecurityDescriptor {
    pub fn pipe(owner: &str) -> Result<Self> {
        // SAFETY: The SDDL string is terminated. On success p receives a new local allocation owned
        // by Self.
        unsafe {
            let mut p = ptr::null_mut();
            let sddl = format!("D:P(A;;GA;;;SY)(A;;GA;;;BA)(A;;0x12019b;;;{owner})");
            if ConvertStringSecurityDescriptorToSecurityDescriptorW(
                wide(&sddl).as_ptr(),
                SDDL_REVISION_1,
                &mut p,
                ptr::null_mut(),
            ) == 0
            {
                return Err(os_error("Create pipe permissions"));
            }
            Ok(Self(p))
        }
    }
    pub fn attributes(&self) -> SECURITY_ATTRIBUTES {
        SECURITY_ATTRIBUTES {
            nLength: crate::win_size::of::<SECURITY_ATTRIBUTES>(),
            lpSecurityDescriptor: self.0,
            bInheritHandle: 0,
        }
    }
}
impl Drop for SecurityDescriptor {
    fn drop(&mut self) {
        // SAFETY: The converted descriptor is uniquely owned and released with its matching
        // allocator.
        unsafe {
            LocalFree(self.0);
        }
    }
}

/// Select an unprivileged core identity without storing account credentials.
#[derive(Clone, Copy)]
pub enum CoreIdentity<'a> {
    Owner(&'a str),
    LocalService,
}
impl CoreIdentity<'_> {
    pub(crate) fn token(self) -> Result<Handle> {
        match self {
            Self::Owner(owner) => owner_token(owner),
            // SAFETY: Account and domain are terminated and live for LogonUserW. The successful
            // token is immediately adopted by Handle.
            Self::LocalService => unsafe {
                let mut token = ptr::null_mut();
                if LogonUserW(
                    wide("LocalService").as_ptr(),
                    wide("NT AUTHORITY").as_ptr(),
                    ptr::null(),
                    LOGON32_LOGON_SERVICE,
                    LOGON32_PROVIDER_DEFAULT,
                    &mut token,
                ) == 0
                {
                    return Err(os_error("Obtain LocalService token"));
                }
                let token = Handle(token);
                if token_sid(token.0)? != "S-1-5-19" {
                    return Err(ApiError::new(
                        "TOKEN_IDENTITY",
                        "Unexpected boot core identity.",
                    ));
                }
                restrict_token(token)
            },
        }
    }
}
/// Obtain the configured owner's logged-on token and restrict it to session 0.
fn owner_token(owner: &str) -> Result<Handle> {
    owner_token_in_session(owner, None)
}
fn owner_token_in_session(owner: &str, desktop: Option<u32>) -> Result<Handle> {
    // SAFETY: WTS returns count session entries. Each successful token is independently owned, and
    // no borrowed session data survives WTSFreeMemory.
    unsafe {
        let mut sessions = ptr::null_mut();
        let mut count = 0;
        if WTSEnumerateSessionsW(ptr::null_mut(), 0, 1, &mut sessions, &mut count) == 0 {
            return Err(os_error("List user sessions"));
        }
        let list = if count == 0 {
            &[]
        } else {
            std::slice::from_raw_parts(sessions, count as usize)
        };
        let mut found = None;
        for session in list {
            if desktop.is_some_and(|id| id != session.SessionId) {
                continue;
            }
            let mut token = ptr::null_mut();
            if WTSQueryUserToken(session.SessionId, &mut token) != 0 {
                let token = Handle(token);
                if token_sid(token.0).ok().as_deref() == Some(owner) {
                    found = Some(token);
                    break;
                }
            }
        }
        WTSFreeMemory(sessions.cast());
        let token = found.ok_or_else(|| {
            ApiError::new(
                "OWNER_NOT_LOGGED_ON",
                "The authorized user must be logged on before Xray can be validated or started.",
            )
        })?;
        restricted_token(
            token,
            if desktop.is_some() {
                TokenScope::Desktop
            } else {
                TokenScope::Worker
            },
        )
    }
}
// Both identities get the same privilege stripping and noninteractive containment.
pub(crate) fn restrict_token(token: Handle) -> Result<Handle> {
    restricted_token(token, TokenScope::Worker)
}

// The fixed adapter command opens a dynamic Windows Filtering Platform
// session only when leak protection is configured. BFE checks Administrators
// membership for write transactions. Still strip privileges and use session 0.
pub(crate) fn restrict_wfp_adapter_token(token: Handle) -> Result<Handle> {
    restricted_token(token, TokenScope::WfpAdapter)
}

enum TokenScope {
    Desktop,
    Worker,
    WfpAdapter,
}

fn restricted_token(token: Handle, scope: TokenScope) -> Result<Handle> {
    // SAFETY: The SID allocation outlives the single optional disabled group. Both token handles
    // stay live for the calls and the session buffer is one DWORD.
    unsafe {
        let mut admin = ptr::null_mut();
        if ConvertStringSidToSidW(wide("S-1-5-32-544").as_ptr(), &mut admin) == 0 {
            return Err(os_error("Administrator SID"));
        }
        let group = SID_AND_ATTRIBUTES {
            Sid: admin,
            Attributes: 0,
        };
        let mut restricted = ptr::null_mut();
        let ok = CreateRestrictedToken(
            token.0,
            DISABLE_MAX_PRIVILEGE,
            u32::from(!matches!(scope, TokenScope::WfpAdapter)),
            &group,
            0,
            ptr::null(),
            0,
            ptr::null(),
            &mut restricted,
        );
        let failure = (ok == 0).then(|| os_error("Restrict Xray token"));
        LocalFree(admin);
        if let Some(error) = failure {
            return Err(error);
        }
        let restricted = Handle(restricted);
        let session: u32 = 0;
        if !matches!(scope, TokenScope::Desktop)
            && SetTokenInformation(
                restricted.0,
                TokenSessionId,
                (&session as *const u32).cast(),
                4,
            ) == 0
        {
            return Err(os_error("Set noninteractive Xray session"));
        }
        Ok(restricted)
    }
}
pub(crate) fn limited_job(processes: u32, memory: usize) -> Result<Handle> {
    // SAFETY: Default security, no name. The job owns the returned kernel handle.
    let job = Handle(unsafe { CreateJobObjectW(ptr::null(), ptr::null()) });
    if job.0.is_null() {
        return Err(os_error("Create worker job"));
    }
    let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
    limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
        | JOB_OBJECT_LIMIT_ACTIVE_PROCESS
        | JOB_OBJECT_LIMIT_JOB_MEMORY;
    limits.BasicLimitInformation.ActiveProcessLimit = processes;
    limits.JobMemoryLimit = memory;
    // SAFETY: The information class and byte count match limits. Windows copies
    // the limits synchronously and job stays open for the call.
    if unsafe {
        SetInformationJobObject(
            job.0,
            JobObjectExtendedLimitInformation,
            (&limits as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            crate::win_size::of_val(&limits),
        )
    } == 0
    {
        return Err(os_error("Set worker job limits"));
    }
    Ok(job)
}

fn pipe_pair(size: u32, inherit: bool) -> Result<(Handle, Handle)> {
    // SAFETY: The initialized security attributes last through CreatePipe and the two independent
    // output slots transfer ownership only on success.
    unsafe {
        let mut read = ptr::null_mut();
        let mut write = ptr::null_mut();
        let sa = SECURITY_ATTRIBUTES {
            nLength: crate::win_size::of::<SECURITY_ATTRIBUTES>(),
            lpSecurityDescriptor: ptr::null_mut(),
            bInheritHandle: inherit.into(),
        };
        if CreatePipe(&mut read, &mut write, &sa, size) == 0 {
            return Err(os_error("Create core pipes"));
        }
        Ok((Handle(read), Handle(write)))
    }
}
/// One read end and one write end per process. No named endpoint to discover
/// or reconnect to, and no handles survive in the service after activation.
pub(crate) struct PacketEnds {
    rx: Handle,
    tx: Handle,
}
impl PacketEnds {
    pub fn pair() -> Result<(Self, Self)> {
        let (rx, peer_tx) = pipe_pair(256 * 1024, false)?;
        let (peer_rx, tx) = pipe_pair(256 * 1024, false)?;
        Ok((
            Self { rx, tx },
            Self {
                rx: peer_rx,
                tx: peer_tx,
            },
        ))
    }
    // During warm replacement the keeper already exists. Give that exact
    // child only its adapter ends, never a handle to the service itself.
    pub fn send_to(&self, keeper: &std::process::Child) -> Result<[usize; 2]> {
        let child = keeper.as_raw_handle();
        let rx = duplicate_pipe(&self.rx, child, false)?;
        // SAFETY: The child is still owned by keeper. Its first duplicate has not been published,
        // so only this error path can close it.
        let tx = duplicate_pipe(&self.tx, child, false).inspect_err(|_| unsafe {
            // No request has been sent. Retract the first copy on partial failure.
            DuplicateHandle(
                child,
                rx,
                ptr::null_mut(),
                ptr::null_mut(),
                0,
                0,
                DUPLICATE_CLOSE_SOURCE,
            );
        })?;
        Ok([rx as usize, tx as usize])
    }

    // Handle numbers arrive exclusively on the keeper's private stdin.
    pub fn received([rx, tx]: [usize; 2]) -> Result<Self> {
        use windows_sys::Win32::Storage::FileSystem::{GetFileType, FILE_TYPE_PIPE};
        if rx == tx
            || [rx, tx]
                .iter()
                // SAFETY: The private handoff supplies process-local handle values. GetFileType
                // only queries them and rejects invalid handles.
                .any(|&h| unsafe { GetFileType(h as HANDLE) } != FILE_TYPE_PIPE)
        {
            return Err(ApiError::new(
                "ICS_KEEPER",
                "Invalid adapter packet channel.",
            ));
        }
        Ok(Self {
            rx: Handle(rx as HANDLE),
            tx: Handle(tx as HANDLE),
        })
    }
}

fn duplicate_pipe(source: &Handle, target: HANDLE, inherit: bool) -> Result<HANDLE> {
    let mut copy = ptr::null_mut();
    // SAFETY: The source is borrowed for the call. The target process receives an independent
    // handle whose value is written to copy.
    if unsafe {
        DuplicateHandle(
            GetCurrentProcess(),
            source.0,
            target,
            &mut copy,
            0,
            inherit.into(),
            DUPLICATE_SAME_ACCESS,
        )
    } == 0
    {
        return Err(os_error("Duplicate packet pipe"));
    }
    Ok(copy)
}

pub(crate) fn file_pipe() -> Result<(File, File)> {
    let (read, write) = pipe_pair(0, false)?;
    Ok((file(read), file(write)))
}

fn file(handle: Handle) -> File {
    let raw = handle.0;
    std::mem::forget(handle);
    // SAFETY: The owned pipe end was removed from its closing wrapper and is transferred to File
    // exactly once.
    unsafe { File::from_raw_handle(raw) }
}
pub struct CoreProcess {
    pub pid: u32,
    pub user_sid: String,
    child: Arc<Child>,
    report_job: Option<&'static str>,
    pub lines: Arc<Mutex<Vec<String>>>,
    output: Arc<CoreOutput>,
}
struct Child {
    process: Handle,
    job: Handle,
}
impl Child {
    fn exit_code(&self) -> Result<Option<u32>> {
        let mut code = 0;
        // SAFETY: The process handle remains owned and code points to writable DWORD storage.
        if unsafe { GetExitCodeProcess(self.process.0, &mut code) } == 0 {
            return Err(os_error("Read Xray process state"));
        }
        Ok((code != STILL_ACTIVE as u32).then_some(code))
    }
}
impl CoreProcess {
    pub(crate) fn private_reply(&self) -> Result<Option<Value>> {
        self.output.decode_reply("SUBSCRIPTION_WORKER")
    }

    /// Windows settings helpers return the requested value on success or an
    /// ApiError on failure. Exit and stdout EOF can arrive in either order.
    pub(crate) fn settings_reply<T: serde::de::DeserializeOwned>(
        &self,
        timeout: Duration,
        error_code: &str,
    ) -> Result<T> {
        let deadline = Instant::now() + timeout;
        loop {
            if let Some(code) = self.exit_code()? {
                if code == 0 {
                    if let Some(value) = self.output.decode_reply(error_code)? {
                        return Ok(value);
                    }
                } else if let Some(error) = self.output.decode_reply(error_code)? {
                    return Err(error);
                }
            }
            if Instant::now() >= deadline {
                return Err(ApiError::new(
                    "TIMEOUT",
                    "Windows settings helper timed out.",
                ));
            }
            std::thread::sleep(Duration::from_millis(15));
        }
    }
    pub fn started(&self) -> bool {
        self.output.started.load(Ordering::Acquire)
    }
    pub fn mark_started(&self) {
        self.output.mark_started();
    }
    pub fn exit_code(&self) -> Result<Option<u32>> {
        self.child.exit_code()
    }
    pub fn stop(&self) -> Result<()> {
        // SAFETY: The shared child keeps both handles alive through termination and the synchronous
        // wait.
        unsafe {
            if self.exit_code()?.is_some() {
                return Ok(());
            }
            if TerminateJobObject(self.child.job.0, 0) == 0 {
                return Err(os_error("Stop owned Xray job"));
            }
            match WaitForSingleObject(self.child.process.0, 5000) {
                WAIT_OBJECT_0 => {}
                WAIT_TIMEOUT => {
                    return Err(ApiError::new("TIMEOUT", "Owned Xray process did not exit."))
                }
                _ => return Err(os_error("Wait for owned Xray process")),
            }
            Ok(())
        }
    }
}
impl Drop for CoreProcess {
    fn drop(&mut self) {
        // Wait for job termination before callers release adapters or other
        // resources the worker can still be configuring, including startup errors.
        let _ = self.stop();
        if let Some(label) = self.report_job {
            crate::diagnostics::job(
                label,
                self.pid,
                &self.child.job,
                self.exit_code().ok().flatten().map(|v| v as i32),
            );
        }
    }
}
/// Keep bounded output chunks without splitting a UTF-8 character or trimming
/// spaces inside a helper's JSON. Retain at most three incomplete trailing bytes.
pub(crate) fn read_output(input: impl Read, mut emit: impl FnMut(String)) -> std::io::Result<()> {
    let mut reader = BufReader::new(input);
    let mut bytes = Vec::new();
    loop {
        let capacity = 8192 - bytes.len();
        if (&mut reader)
            .take(capacity as u64)
            .read_until(b'\n', &mut bytes)?
            == 0
        {
            if !bytes.is_empty() {
                emit(String::from_utf8_lossy(&bytes).into_owned());
            }
            return Ok(());
        }
        let pending = (1..=3.min(bytes.len()))
            .find(|&n| {
                std::str::from_utf8(&bytes[bytes.len() - n..])
                    .is_err_and(|e| e.valid_up_to() == 0 && e.error_len().is_none())
            })
            .unwrap_or(0);
        let end = bytes.len() - pending;
        if end != 0 {
            emit(String::from_utf8_lossy(&bytes[..end]).into_owned());
            bytes.drain(..end);
        }
    }
}

#[derive(Default, Clone, Copy)]
enum OutputMode {
    #[default]
    Core,
    // FakeDNS announces readiness while its pipe is still open.
    Private,
    // One JSON document on stdout, published at EOF. Never mix in stderr.
    Reply(usize),
}
fn read_reply(input: impl Read, limit: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    input
        .take(limit as u64 + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| ApiError::io("Read private worker reply", e))?;
    if bytes.len() > limit {
        return Err(ApiError::new(
            "LIMIT",
            "Private worker response is too large.",
        ));
    }
    Ok(bytes)
}

// Xray reports these failures at Info alongside its ordinary traffic logs.
fn outbound_failure(text: &str) -> bool {
    let Some((_, mut message)) = text.split_once("[Info] ") else {
        return false;
    };
    if let Some((_, body)) = message
        .strip_prefix('[')
        .and_then(|rest| rest.split_once("] "))
        .filter(|(id, _)| !id.is_empty() && id.bytes().all(|byte| byte.is_ascii_digit()))
    {
        message = body;
    }
    let component = "app/proxyman/outbound: ";
    let Some(message) = message.strip_prefix(component) else {
        return false;
    };
    let message = message.strip_prefix(component).unwrap_or(message);
    message.starts_with("failed to process outbound traffic > ")
        || message.starts_with("failed to process mux outbound traffic > ")
        || message.starts_with("failed to resolve ip for target ")
}

#[derive(Default)]
struct CoreOutput {
    reply: std::sync::OnceLock<Result<Vec<u8>>>,
    lines: Arc<Mutex<Vec<String>>>,
    started: AtomicBool,
    mode: OutputMode,
    origin: u32,
    source: &'static str,
}
impl CoreOutput {
    fn decode_reply<T: serde::de::DeserializeOwned>(&self, error_code: &str) -> Result<Option<T>> {
        let Some(reply) = self.reply.get() else {
            return Ok(None);
        };
        let bytes = reply.as_deref().map_err(Clone::clone)?;
        serde_json::from_slice(bytes)
            .map(Some)
            .map_err(|_| ApiError::new(error_code, "Invalid private worker response."))
    }

    fn remember(&self, text: String) {
        let mut out = self.lines.lock().unwrap();
        if out.len() == 64 {
            out.remove(0);
        }
        out.push(text);
    }

    fn mark_started(&self) {
        if !self.started.swap(true, Ordering::AcqRel) {
            crate::diagnostics::process(self.source, self.origin);
        }
    }
    fn observe(&self, text: String, events: Option<&Events>, generation: u64) {
        if !matches!(self.mode, OutputMode::Core) {
            return self.remember(text);
        }
        if (text.contains("core: Xray ") && text.trim_end().ends_with(" started"))
            || text.trim_end() == "Wayrill TUN adapter ready"
        {
            self.mark_started();
        }
        let level = wayrill_diagnostics::xray_level(&text);
        let failed_outbound = level == Some("info") && outbound_failure(&text);
        if !failed_outbound && level == Some("info") && events.is_some() {
            return;
        }
        if failed_outbound
            || (level != Some("info")
                && !text.contains(" accepted ")
                && !text.contains(" rejected "))
        {
            crate::diagnostics::log(self.source, level.unwrap_or("info"), text.trim());
        }
        if let Some(e) = events {
            let message = text.trim();
            if !message.is_empty() {
                e.publish(
                    "core.log",
                    json!({"generation":generation,"message":message}),
                );
            }
        }
        self.remember(text);
    }
}
fn collect_output(
    input: File,
    output: Arc<CoreOutput>,
    events: Option<Arc<Events>>,
    generation: u64,
    monitor: Option<CoreMonitor>,
) -> Result<()> {
    std::thread::Builder::new()
        .name("wayrill-core-output".into())
        .spawn(move || {
            let mut trace = crate::diagnostics::core::FatalTrace::default();
            let _ = read_output(input, |text| {
                if monitor.is_some() && trace.consume(&text) {
                    return;
                }
                output.observe(text, events.as_deref(), generation)
            });
            if let Some(monitor) = monitor {
                // The OS can close stderr just before signaling the process.
                // Wait only on the reader thread, never in the lifecycle lock.
                // SAFETY: The monitor retains the process handle for the entire bounded wait.
                unsafe { WaitForSingleObject(monitor.child.process.0, 1000) };
                let exit = monitor.child.exit_code().ok().flatten();
                let started = output.started.load(Ordering::Acquire);
                if started && exit != Some(0) {
                    if let Some(events) = events {
                        events.runtime_exit.notify_one();
                    }
                }
                trace.finish(
                    monitor.component,
                    output.origin,
                    &monitor.child.job,
                    exit,
                    started,
                    monitor.soft_limit,
                );
            }
        })
        .map_err(|e| ApiError::io("Start core output reader", e))?;
    Ok(())
}

struct CoreMonitor {
    child: Arc<Child>,
    component: &'static str,
    soft_limit: Option<usize>,
}

const MIB: usize = 1024 * 1024;
const DEFAULT_JOB_BYTES: usize = 768 * MIB;

// A routing core can hold thousands of independent sessions. Keep the existing
// baseline on small machines, and allow bounded bursts only with commit room.
fn routing_budget(physical: usize, commit_free: usize) -> usize {
    (physical / 8)
        .min(commit_free / 4)
        .clamp(DEFAULT_JOB_BYTES, 2048 * MIB)
}

pub(crate) fn spawn_desktop(
    exe: &Path,
    owner: &str,
    session: u32,
    input: &Value,
) -> Result<CoreProcess> {
    spawn_with_token(
        exe,
        owner_token_in_session(owner, Some(session))?,
        input,
        Role::ManagedApply,
    )
}

pub(crate) fn spawn_owned(
    exe: &Path,
    owner: &str,
    input: &Value,
    role: Role<'_>,
) -> Result<CoreProcess> {
    spawn_with_token(exe, owner_token(owner)?, input, role)
}

#[derive(Default)]
pub(crate) struct DnsIpc<'a> {
    pub fakedns: Option<&'a str>,
    pub resolver_auth: Option<&'a str>,
}
pub(crate) fn spawn_with_token(
    exe: &Path,
    token: Handle,
    input: &Value,
    role: Role<'_>,
) -> Result<CoreProcess> {
    let directory = exe
        .parent()
        .ok_or_else(|| ApiError::new("PATH", "Missing executable directory."))?;
    let routing = matches!(&role, Role::Routing { .. });
    let launch::Launch {
        arguments,
        mode,
        processes,
        memory,
        desktop: interactive,
        component,
        report_job,
        events,
        assets,
        packets,
        sharing,
        metadata,
        priority,
        dns: DnsIpc {
            fakedns,
            resolver_auth,
        },
        reuse_settings,
    } = role.prepare(directory);
    let (events, generation) =
        events.map_or((None, 0), |(events, generation)| (Some(events), generation));
    let user_sid = token_sid(token.0)?;
    // Reserve space for native allocations and temporary overshoot. Scale
    // with the job so a large live set doesn't force continuous collection.
    let soft_limit = component.map(|_| memory / 4 * 3);
    let job = limited_job(processes, memory)?;
    let (stdin_read, stdin_write) = pipe_pair(0, true)?;
    let (stdout_read, stdout_write) = pipe_pair(0, true)?;
    let (stderr_read, stderr_write) = pipe_pair(0, true)?;
    // Only the routing process receives the write end of a one-way observation pipe.
    let decisions = if routing && events.is_some() {
        pipe_pair(0, true).ok()
    } else {
        None
    };
    for handle in [&stdin_write, &stdout_read, &stderr_read]
        .into_iter()
        .chain(decisions.as_ref().map(|(read, _)| read))
    {
        // SAFETY: Each borrowed service pipe end stays live while its inheritance bit changes.
        if unsafe { SetHandleInformation(handle.0, HANDLE_FLAG_INHERIT, 0) } == 0 {
            return Err(os_error("Restrict pipe inheritance"));
        }
    }
    let mut inherited = vec![stdin_read.0, stdout_write.0, stderr_write.0];
    let mut packet_environment = String::new();
    if let Some(priority) = priority {
        packet_environment.push_str(&format!("WAYRILL_TUN_PRIORITY={priority}\0"));
    }
    if let Some((_, write)) = &decisions {
        inherited.push(write.0);
        packet_environment.push_str(&format!("WAYRILL_DECISIONS={}\0", write.0 as usize));
    }
    // Only these short-lived copies can be inherited. Original pipe ends
    // may remain staged while the service starts other helpers.
    let mut packet_handles = Vec::new();
    for (prefix, ends) in [
        ("WAYRILL_PACKET", packets),
        ("WAYRILL_ICS", sharing.map(|s| &s.1)),
    ] {
        if let Some(ends) = ends {
            for (suffix, source) in [("RX", &ends.rx), ("TX", &ends.tx)] {
                // SAFETY: The current-process pseudo-handle is borrowed only to duplicate into this process.
                let copy = Handle(duplicate_pipe(
                    source,
                    unsafe { GetCurrentProcess() },
                    true,
                )?);
                inherited.push(copy.0);
                packet_environment.push_str(&format!("{prefix}_{suffix}={}\0", copy.0 as usize));
                packet_handles.push(copy);
            }
        }
    }
    if let Some((tag, _)) = sharing {
        if tag.is_empty() || tag.contains('\0') {
            return Err(ApiError::new("TUN_CONFIG", "Invalid ICS inbound tag."));
        }
        packet_environment.push_str(&format!("WAYRILL_ICS_TAG={tag}\0"));
    }
    let mut size = 0;
    // SAFETY: A null list requests only the byte count for one attribute.
    unsafe { InitializeProcThreadAttributeList(ptr::null_mut(), 1, 0, &mut size) };
    if size == 0 {
        return Err(os_error("Size inherited-handle list"));
    }
    let mut attrs = vec![0usize; size.div_ceil(std::mem::size_of::<usize>())];
    let attr = attrs.as_mut_ptr().cast();
    // SAFETY: attr is pointer-aligned and holds the requested byte count.
    if unsafe { InitializeProcThreadAttributeList(attr, 1, 0, &mut size) } == 0 {
        return Err(os_error("Create inherited-handle list"));
    }
    // SAFETY: The initialized list borrows the exact array of live, inheritable
    // handles. No element is changed before DeleteProcThreadAttributeList.
    if unsafe {
        UpdateProcThreadAttribute(
            attr,
            0,
            PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
            inherited.as_ptr().cast(),
            std::mem::size_of_val(inherited.as_slice()),
            ptr::null_mut(),
            ptr::null(),
        )
    } == 0
    {
        let error = os_error("Limit inherited handles");
        // SAFETY: The list was initialized and will not be used after this error.
        unsafe { DeleteProcThreadAttributeList(attr) };
        return Err(error);
    }
    let mut startup = STARTUPINFOEXW::default();
    startup.StartupInfo.cb = crate::win_size::of::<STARTUPINFOEXW>();
    startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
    let mut desktop = wide("winsta0\\default");
    if interactive {
        startup.StartupInfo.lpDesktop = desktop.as_mut_ptr();
    }
    startup.StartupInfo.hStdInput = stdin_read.0;
    startup.StartupInfo.hStdOutput = stdout_write.0;
    startup.StartupInfo.hStdError = stderr_write.0;
    startup.lpAttributeList = attr;
    let app = wide(&exe.to_string_lossy());
    let dir = wide(&directory.to_string_lossy());
    let mut command = wide(&format!("\"{}\" {arguments}", exe.display()));
    // A minimal service-owned environment avoids inherited Xray asset/config overrides.
    let system_root = std::env::var("SystemRoot").unwrap_or_else(|_| "C:\\Windows".into());
    let real_dns = fakedns
        .and_then(|_| input["inbounds"].as_array())
        .and_then(|inputs| {
            inputs
                .iter()
                .find(|i| i["tag"].as_str().is_some_and(|t| t.starts_with("wdr-n-")))
                .and_then(|i| i["port"].as_u64())
                .map(|port| format!("wayrill-dns://127.0.0.1:{port}"))
        })
        .unwrap_or_default();
    let gc_environment = soft_limit
        .map(|limit| format!("GOMEMLIMIT={limit}\0"))
        .unwrap_or_default();
    let mut environment: Vec<u16> = format!(
            "{gc_environment}{packet_environment}SystemRoot={system_root}\0XRAY_LOCATION_ASSET={}\0WAYRILL_TUN_METADATA={}\0WAYRILL_TUN_REUSE_SETTINGS={}\0WAYRILL_FAKEDNS={}\0WAYRILL_RESOLVER_AUTH={}\0WAYRILL_REAL_DNS={real_dns}\0\0",
            assets.display(),
            metadata.unwrap_or(""),
            if reuse_settings { "1" } else { "0" },
            fakedns.unwrap_or(""),
            resolver_auth.unwrap_or("")
        )
        .encode_utf16()
        .collect();
    let mut info = PROCESS_INFORMATION::default();
    // SAFETY: The extended startup structure, handle list and token are live.
    // Command is writable, paths terminated, and the environment ends with two NULs.
    let ok = unsafe {
        CreateProcessAsUserW(
            token.0,
            app.as_ptr(),
            command.as_mut_ptr(),
            ptr::null(),
            ptr::null(),
            1,
            CREATE_SUSPENDED
                | CREATE_NO_WINDOW
                | CREATE_UNICODE_ENVIRONMENT
                | EXTENDED_STARTUPINFO_PRESENT,
            environment.as_mut_ptr().cast(),
            dir.as_ptr(),
            &startup.StartupInfo,
            &mut info,
        )
    };
    let create_error = std::io::Error::last_os_error();
    // SAFETY: Process creation has finished using this initialized list.
    unsafe { DeleteProcThreadAttributeList(attr) };
    if ok == 0 {
        return Err(ApiError::io("Launch unprivileged Xray", create_error));
    }
    let process = Handle(info.hProcess);
    let thread = Handle(info.hThread);
    // SAFETY: The newly created suspended process and thread have live owned
    // handles. Resume only after assigning the process to the job.
    unsafe {
        if AssignProcessToJobObject(job.0, process.0) == 0 {
            let error = os_error("Contain Xray process");
            TerminateProcess(process.0, 1);
            return Err(error);
        }
        if ResumeThread(thread.0) == u32::MAX {
            return Err(os_error("Resume Xray"));
        }
    }
    drop(thread);
    drop(stdin_read);
    drop(stdout_write);
    drop(stderr_write);
    let output = Arc::new(CoreOutput {
        origin: info.dwProcessId,
        mode,
        source: component.unwrap_or("Xray"),
        ..Default::default()
    });
    let core = CoreProcess {
        pid: info.dwProcessId,
        user_sid,
        child: Arc::new(Child { process, job }),
        report_job,
        lines: output.lines.clone(),
        output: output.clone(),
    };
    if let (Some((read, write)), Some(events)) = (decisions, events.clone()) {
        drop(write);
        let pid = core.pid;
        let _ = std::thread::Builder::new()
            .name("wayrill-decisions".into())
            .spawn(move || {
                events.routing.consume(generation, pid, file(read));
            });
    }
    if let OutputMode::Reply(limit) = output.mode {
        let stdout = file(stdout_read);
        let reader = output.clone();
        std::thread::Builder::new()
            .name("wayrill-helper-reply".into())
            .spawn(move || {
                let _ = reader.reply.set(read_reply(stdout, limit));
            })
            .map_err(|e| ApiError::io("Start helper reply reader", e))?;
    } else {
        collect_output(
            file(stdout_read),
            output.clone(),
            events.clone(),
            generation,
            None,
        )?;
    }
    let monitor = component.map(|component| CoreMonitor {
        child: core.child.clone(),
        component,
        soft_limit,
    });
    collect_output(file(stderr_read), output, events, generation, monitor)?;
    let bytes =
        serde_json::to_vec(input).map_err(|e| ApiError::io("Serialize process input", e))?;
    std::thread::Builder::new()
        .name("wayrill-core-input".into())
        .spawn(move || {
            let _ = file(stdin_write).write_all(&bytes);
        })
        .map_err(|e| ApiError::io("Start core input writer", e))?;
    Ok(core)
}
/// Scoped to a single launch batch. Keep the verified executable open without
/// write or delete sharing until the last child has been created.
pub(crate) struct CoreLauncher<'a> {
    exe: &'a Path,
    image: OnceCell<Result<File>>,
}

impl<'a> CoreLauncher<'a> {
    pub fn new(exe: &'a Path) -> Self {
        Self {
            exe,
            image: OnceCell::new(),
        }
    }

    fn open_image(&self) -> Result<File> {
        let file = File::options()
            .read(true)
            .share_mode(windows_sys::Win32::Storage::FileSystem::FILE_SHARE_READ)
            .open(self.exe)
            .map_err(|e| ApiError::io("Open bundled dependency", e))?;
        verify_file_hash(&file, XRAY_SHA)?;
        Ok(file)
    }

    pub fn spawn(
        &self,
        identity: CoreIdentity<'_>,
        config: &Value,
        role: Role<'_>,
    ) -> Result<CoreProcess> {
        crate::sockets::validate_udp_buffers(config)?;
        self.image
            .get_or_init(|| self.open_image())
            .as_ref()
            .map_err(Clone::clone)?;
        spawn_with_token(self.exe, identity.token()?, config, role)
    }
}

pub(crate) struct PacketRouter {
    pub priority: Option<String>,
    pub host: Option<PacketEnds>,
    pub sharing: Option<(String, PacketEnds)>,
    pub metadata: Option<String>,
}

pub fn spawn_routing(
    exe: &Path,
    identity: CoreIdentity<'_>,
    config: &Value,
    role: Role<'_>,
) -> Result<CoreProcess> {
    if !matches!(
        role,
        Role::Routing {
            router: Some(_),
            ..
        }
    ) {
        return CoreLauncher::new(exe).spawn(identity, config, role);
    }
    crate::sockets::validate_udp_buffers(config)?;
    let binary = crate::tun::worker_executable(exe.parent().unwrap().parent().unwrap())?;
    spawn_with_token(&binary, identity.token()?, config, role)
}

pub fn validate_core(
    exe: &Path,
    identity: CoreIdentity<'_>,
    projection: &crate::resource_rules::Projection,
) -> Result<()> {
    let core = CoreLauncher::new(exe).spawn(
        identity,
        &projection.config,
        Role::Validate {
            assets: &projection.assets,
        },
    )?;
    let deadline = Instant::now() + XRAY_CONFIG_LOAD_TIMEOUT;
    loop {
        if let Some(code) = core.exit_code()? {
            if code == 0 {
                return Ok(());
            }
            return Err(ApiError::new(
                "XRAY_CONFIG_INVALID",
                format!(
                    "Xray rejected the configuration (exit {code}). {}",
                    core.lines.lock().unwrap().join("")
                ),
            ));
        }
        if Instant::now() >= deadline {
            return Err(ApiError::new(
                "TIMEOUT",
                format!(
                    "Xray validation exceeded {} seconds.",
                    XRAY_CONFIG_LOAD_TIMEOUT.as_secs()
                ),
            ));
        }
        std::thread::sleep(Duration::from_millis(30));
    }
}

#[cfg(test)]
mod output_tests {
    use super::*;
    #[test]
    fn embedded_core_identity_matches_the_release_pin() {
        let pin: Value = serde_json::from_str(include_str!("../../dependencies.json")).unwrap();
        assert_eq!(XRAY_VERSION, pin["xray"]["version"].as_str().unwrap());
        assert_eq!(
            XRAY_SHA,
            pin["xray"]["executableSha256"]
                .as_str()
                .unwrap()
                .to_lowercase()
        );
    }

    #[test]
    fn helper_replies_stay_private_even_when_the_payload_resembles_core_output() {
        let dir = Path::new(".");
        for role in [
            Role::Proxy,
            Role::SystemSettings,
            Role::FakeDns,
            Role::ManagedApply,
            Role::Control { assets: dir },
            Role::Diagnose { assets: dir },
            Role::ResolveZone,
            Role::Subscription,
        ] {
            let output = CoreOutput {
                mode: role.prepare(dir).mode,
                ..Default::default()
            };
            let events = Events::new();
            let reply = "2026/10/21 12:00:00 [Warning] core: Xray example started";
            output.observe(reply.into(), Some(&events), 1);
            output.observe("{\"privateReply\":true}".into(), Some(&events), 1);
            assert_eq!(output.lines.lock().unwrap()[0], reply);
            assert_eq!(output.lines.lock().unwrap().len(), 2);
            assert!(!output.started.load(Ordering::Acquire));
            assert_eq!(events.sequence(), 0);
        }
    }

    #[test]
    fn private_json_waits_for_stdout_and_ignores_diagnostics() {
        let output = CoreOutput {
            mode: Role::SystemSettings.prepare(Path::new(".")).mode,
            ..Default::default()
        };
        let events = Events::new();
        output.observe("unrelated stderr".into(), Some(&events), 1);
        assert!(output
            .decode_reply::<Value>("SETTINGS_ERROR")
            .unwrap()
            .is_none());
        let data = json!({"value":"🪟".repeat(4096)});
        let bytes = serde_json::to_vec(&data).unwrap();
        output
            .reply
            .set(read_reply(bytes.as_slice(), bytes.len()))
            .unwrap();
        assert_eq!(
            output.decode_reply::<Value>("SETTINGS_ERROR").unwrap(),
            Some(data)
        );
        assert_eq!(events.sequence(), 0);
        assert_eq!(
            read_reply(bytes.as_slice(), bytes.len() - 1)
                .unwrap_err()
                .code,
            "LIMIT"
        );
    }

    #[test]
    fn readiness_survives_a_full_diagnostic_tail() {
        let output = CoreOutput::default();
        output.observe(
            "2026/10/13 12:01:02 [Warning] core: Xray 26.9.30 started\r\n".into(),
            None,
            1,
        );
        for _ in 0..128 {
            output.observe("accepted tcp:127.0.0.1:1234\r\n".into(), None, 1);
        }
        assert_eq!(output.lines.lock().unwrap().len(), 64);
        assert!(!output
            .lines
            .lock()
            .unwrap()
            .iter()
            .any(|s| s.contains("started")));
        assert!(output.started.load(Ordering::Acquire));
    }
    #[test]
    fn recognizes_xray_outbound_failures_without_matching_ordinary_traffic() {
        let failed = "2026/11/15 23:38:39.017711 [Info] [722217465] app/proxyman/outbound: app/proxyman/outbound: failed to process outbound traffic > proxy/vless/outbound: failed to find an available destination";
        assert!(outbound_failure("[Info] [132] app/proxyman/outbound: app/proxyman/outbound: failed to process mux outbound traffic > common/mux: connection refused"));
        assert!(outbound_failure("[Info] app/proxyman/outbound: failed to resolve ip for target example.invalid > app/dns: empty response"));
        assert!(!outbound_failure("[Info] [132] app/dispatcher: Hit route rule: [wrr-demo] so taking detour [demo] for [tcp:example.invalid:443]"));
        assert!(!outbound_failure(
            "[Info] app/proxyman/outbound: target: example.invalid resolved to: 192.0.2.1"
        ));
        assert!(!outbound_failure("[Info] proxy/socks: unexpected text [Info] app/proxyman/outbound: failed to process outbound traffic > example"));

        let events = Events::new();
        events.routing.begin(crate::routing_log::instrument(
            &mut json!({"outbounds":[{"tag":"proxy"}]}),
            &Default::default(),
            1,
            1,
        ));
        let output = CoreOutput::default();
        output.observe(
            "[Info] proxy/vless/outbound: ordinary traffic".into(),
            Some(&events),
            1,
        );
        output.observe(failed.into(), Some(&events), 1);
        let (_, _, _, replay, _) = events.subscribe(0, None);
        assert!(
            matches!(replay.first().map(Arc::as_ref), Some(wayrill_protocol::Message::Event { kind, payload, .. })
            if kind == "core.log" && payload["message"] == failed)
        );
        assert_eq!(replay.len(), 1);
    }
    fn chunks(bytes: &[u8]) -> Vec<String> {
        let mut out = Vec::new();
        read_output(bytes, |text| out.push(text)).unwrap();
        assert!(out.iter().all(|text| text.len() <= 8192));
        out
    }
    #[test]
    fn utf8_characters_survive_every_chunk_boundary() {
        for name in ["Имя", "中文", "نام", "日本語", "🌍"] {
            for offset in 0..=4 {
                let text = format!(
                    "{}{}{}\r\nnext",
                    "x".repeat(8192 - offset),
                    name,
                    name.repeat(8192)
                );
                assert_eq!(chunks(text.as_bytes()).concat(), text);
            }
        }
    }
    #[test]
    fn helper_json_preserves_spaces_and_unicode_inside_long_strings() {
        let value =
            json!({"bypass": format!("{} 中文 نام 🌍 ", "x".repeat(8190)), "next": " Имя "});
        let text = serde_json::to_string_pretty(&value).unwrap();
        let restored = chunks(text.as_bytes()).concat();
        assert_eq!(restored, text);
        assert_eq!(serde_json::from_str::<Value>(&restored).unwrap(), value);
        assert_eq!(chunks(b"\r\n \t\r\n").concat(), "\r\n \t\r\n");
    }
    #[test]
    fn incomplete_and_invalid_utf8_still_produces_bounded_diagnostics() {
        for input in [b"error: \xf0\x9f\x8c".as_slice(), b"\xfferror\r\n", b"\xd0"] {
            assert_eq!(chunks(input).concat(), String::from_utf8_lossy(input));
        }
        assert!(chunks(b"").is_empty());
    }
}
