//! Windows TUN adapters are exclusively created by this service. Reuse and removal
//! require protected ownership records, never names alone. No shared driver deletion.
//! Each adapter has a private packet channel to the same restricted router.
//! The independent keeper owns Windows sharing across router replacements.
#![deny(clippy::significant_drop_tightening)]

pub(crate) mod adapters;
mod attribution;
mod names;
use names::{ensure_name_available, rename_adapter};
mod bootstrap;
mod clients;
mod configuration;
mod egress;
pub(crate) use egress::ProbeEgress;
mod forwarding;
mod inventory;
use inventory::{alias_luid, interface_error, luid_id, Adapters, Interface};
pub(crate) mod keeper;
pub(crate) mod network;
mod notifications;
pub(crate) mod protection;
pub(crate) mod sharing;
mod sharing_guard;
mod update;
mod uplink_guard;
use crate::{
    events::Events,
    native::{self, CoreProcess, Handle},
    resources,
};
use bootstrap::bootstrap;
use serde_json::{json, Value};
use std::{
    collections::BTreeSet,
    ffi::c_void,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, TcpListener},
    path::{Path, PathBuf},
    ptr,
    sync::Arc,
    time::{Duration, Instant},
};
use wayrill_protocol::{ApiError, Result};
use windows_sys::{
    core::GUID,
    Win32::{
        Foundation::*,
        NetworkManagement::{IpHelper::*, Ndis::NET_LUID_LH},
        Networking::WinSock::*,
        Security::*,
        System::{LibraryLoader::*, Threading::*},
    },
};

fn invalid(message: impl Into<String>) -> ApiError {
    ApiError::new("TUN_CONFIG", message)
}
// Both host and ICS capture use the audited private worker: the official
// TUN stack fabricates ICMP responses even for unreachable destinations.
pub(crate) fn worker_executable(service: &Path) -> Result<PathBuf> {
    let worker = service.join("tun-core").join("wayrill-tun.exe");
    let manifest: Value = serde_json::from_str(include_str!("tun-core-manifest.json"))
        .map_err(|_| invalid("Invalid TUN core manifest."))?;
    native::verify_hash(
        &worker,
        manifest["sha256"]
            .as_str()
            .ok_or_else(|| invalid("TUN core has not been built."))?,
    )?;
    native::verify_hash(
        &worker.parent().unwrap().join("wintun.dll"),
        "e5da8447dc2c320edc0fc52fa01885c103de8c118481f683643cacc3220dafce",
    )?;
    Ok(worker)
}
pub(crate) fn random_id() -> Result<String> {
    Ok(random_bytes()?.iter().map(|b| format!("{b:02x}")).collect())
}
pub(crate) fn random_tag_id() -> Result<String> {
    Ok(crate::tags::encode(&random_bytes()?))
}
fn random_bytes() -> Result<[u8; 16]> {
    native::random_bytes().ok_or_else(|| invalid("Could not generate the TUN identity."))
}
type CreateAdapter = unsafe extern "system" fn(*const u16, *const u16, *const GUID) -> *mut c_void;
type CloseAdapter = unsafe extern "system" fn(*mut c_void);
type GetLuid = unsafe extern "system" fn(*mut c_void, *mut NET_LUID_LH);
struct Library(HMODULE);
impl Drop for Library {
    fn drop(&mut self) {
        // SAFETY: Library owns one successful loader reference and releases it once.
        unsafe {
            FreeLibrary(self.0);
        }
    }
}
struct Adapter {
    _library: Library,
    handle: *mut c_void,
    close: CloseAdapter,
    pub name: String,
    pub index: u32,
    luid: u64,
    pub guid: String,
    persistent: Option<adapters::Lease>,
}
// SAFETY: The adapter and loader handles have no thread affinity. The manager
// transfers unique ownership and serializes access.
unsafe impl Send for Adapter {}
impl Adapter {
    fn library(exe: &Path) -> Result<Library> {
        let dll = exe.with_file_name("wintun.dll");
        let dependencies: Value = serde_json::from_str(include_str!("../../dependencies.json"))
            .map_err(|e| ApiError::io("Read compiled TUN pin", e))?;
        native::verify_hash(
            &dll,
            dependencies["wintun"]["dllSha256"]
                .as_str()
                .ok_or_else(|| invalid("The compiled Wintun pin is missing."))?,
        )?;
        // SAFETY: The terminated path identifies the hash-verified Wintun image. Dependencies
        // resolve only in its directory or System32.
        let library = unsafe {
            LoadLibraryExW(
                native::wide(&dll.to_string_lossy()).as_ptr(),
                ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        if library.is_null() {
            return Err(native::os_error("Load packaged Wintun"));
        }
        let library = Library(library);
        // Wintun 0.14.1 queues orphan cleanup from Open/CloseAdapter without
        // retaining its module. Its callbacks can outlive every scoped handle.
        // Pin this verified image until process exit; balance both loader refs
        // normally rather than guessing when native background work has ended.
        let mut resident = ptr::null_mut();
        // SAFETY: library owns a live loader reference. FROM_ADDRESS treats its
        // module base as an address, not a string; resident is a valid out pointer.
        if unsafe {
            GetModuleHandleExW(
                GET_MODULE_HANDLE_EX_FLAG_PIN | GET_MODULE_HANDLE_EX_FLAG_FROM_ADDRESS,
                library.0.cast(),
                &mut resident,
            )
        } == 0
        {
            return Err(native::os_error("Retain packaged Wintun callbacks"));
        }
        drop(Library(resident));
        Ok(library)
    }
    fn from_handle(library: Library, handle: *mut c_void, name: &str) -> Result<Self> {
        // SAFETY: These exports of the verified Wintun ABI match CloseAdapter and GetLuid. The live
        // non-null handle and library move into Adapter before querying its identity. All output
        // slots are distinct.
        unsafe {
            let close: CloseAdapter = std::mem::transmute(
                GetProcAddress(library.0, c"WintunCloseAdapter".as_ptr().cast())
                    .ok_or_else(|| invalid("WintunCloseAdapter is missing."))?,
            );
            let get: GetLuid = std::mem::transmute(
                GetProcAddress(library.0, c"WintunGetAdapterLUID".as_ptr().cast())
                    .ok_or_else(|| invalid("WintunGetAdapterLUID is missing."))?,
            );
            let mut adapter = Self {
                _library: library,
                handle,
                close,
                name: name.into(),
                index: 0,
                luid: 0,
                guid: String::new(),
                persistent: None,
            };
            let mut luid = NET_LUID_LH::default();
            get(handle, &mut luid);
            adapter.luid = luid.Value;
            let code = ConvertInterfaceLuidToIndex(&luid, &mut adapter.index);
            if code != 0 {
                return Err(ApiError::io(
                    "Read owned TUN index",
                    std::io::Error::from_raw_os_error(code as i32),
                ));
            }
            let mut guid = GUID::default();
            let code = ConvertInterfaceLuidToGuid(&luid, &mut guid);
            if code != 0 {
                return Err(ApiError::io(
                    "Read owned TUN GUID",
                    std::io::Error::from_raw_os_error(code as i32),
                ));
            }
            adapter.guid = format!(
                "{:08x}-{:04x}-{:04x}-{:02x}{:02x}-{}",
                guid.data1,
                guid.data2,
                guid.data3,
                guid.data4[0],
                guid.data4[1],
                guid.data4[2..]
                    .iter()
                    .map(|b| format!("{b:02x}"))
                    .collect::<String>()
            );
            Ok(adapter)
        }
    }
    fn create(exe: &Path, name: &str) -> Result<Self> {
        if !adapters::valid_name(name) {
            return Err(invalid("Enter a valid TUN adapter name."));
        }
        ensure_name_available(name, None)?;
        let library = Self::library(exe)?;
        let id = random_id()?;
        let guid = GUID {
            data1: u32::from_str_radix(&id[..8], 16).unwrap(),
            data2: u16::from_str_radix(&id[8..12], 16).unwrap(),
            data3: u16::from_str_radix(&id[12..16], 16).unwrap(),
            data4: std::array::from_fn(|i| {
                u8::from_str_radix(&id[16 + i * 2..18 + i * 2], 16).unwrap()
            }),
        };
        // SAFETY: The verified WintunCreateAdapter export has the CreateAdapter system ABI. The
        // module remains loaded through the call.
        let create: CreateAdapter = unsafe {
            std::mem::transmute(
                GetProcAddress(library.0, c"WintunCreateAdapter".as_ptr().cast())
                    .ok_or_else(|| invalid("WintunCreateAdapter is missing."))?,
            )
        };
        // SAFETY: The two terminated names and GUID remain live until Wintun returns its new
        // adapter handle.
        let handle = unsafe {
            create(
                native::wide(name).as_ptr(),
                native::wide("Wayrill").as_ptr(),
                &guid,
            )
        };
        if handle.is_null() {
            return Err(native::os_error("Create owned TUN adapter"));
        }
        Self::from_handle(library, handle, name)
    }
    fn ensure_driver(exe: &Path) -> Result<()> {
        let library = Self::library(exe)?;
        // SAFETY: The verified WintunGetRunningDriverVersion export takes no arguments and returns
        // a DWORD.
        let version: unsafe extern "system" fn() -> u32 = unsafe {
            std::mem::transmute(
                GetProcAddress(library.0, c"WintunGetRunningDriverVersion".as_ptr().cast())
                    .ok_or_else(|| invalid("Wintun driver version API is missing."))?,
            )
        };
        // SAFETY: The loader reference is still held and version requires no arguments.
        if unsafe { version() } == 0 {
            // A temporary first-install device lets the official signed API
            // install its driver package. It never adopts a foreign adapter.
            let name = format!("Wayrill setup {}", &random_id()?[..12]);
            drop(Self::create(exe, &name)?);
        }
        Ok(())
    }
    fn open_owned(exe: &Path, name: &str, expected: &str) -> Result<Self> {
        let library = Self::library(exe)?;
        // SAFETY: The verified WintunOpenAdapter export takes a UTF-16 name and returns an opaque
        // adapter handle.
        let open: unsafe extern "system" fn(*const u16) -> *mut c_void = unsafe {
            std::mem::transmute(
                GetProcAddress(library.0, c"WintunOpenAdapter".as_ptr().cast())
                    .ok_or_else(|| invalid("WintunOpenAdapter is missing."))?,
            )
        };
        // SAFETY: The loaded export borrows the terminated name only for this call.
        let handle = unsafe { open(native::wide(name).as_ptr()) };
        if handle.is_null() {
            return Err(native::os_error("Open verified owned TUN"));
        }
        let adapter = Self::from_handle(library, handle, name)?;
        if adapter.guid != expected {
            return Err(invalid(
                "The opened TUN does not match the verified owned interface.",
            ));
        }
        Ok(adapter)
    }
    fn park(&self) -> Result<()> {
        if let Some(lease) = &self.persistent {
            return lease.park();
        }
        let row = Interface::Luid(guid_luid(&self.guid)?)
            .link()
            .map_err(|code| interface_error("Verify disposable TUN before parking", code))?;
        if row.InterfaceIndex != self.index {
            return Err(invalid("The owned TUN interface changed before parking."));
        }
        configuration::active(row.InterfaceIndex, false)
    }
    fn disable(&mut self) -> Result<()> {
        if let Some(lease) = &mut self.persistent {
            lease.stop()?;
        }
        Ok(())
    }
    fn prepare_configuration(&mut self, settings: &Value, warm: bool) -> Result<bool> {
        // Inspect the live interface before staging it down. Holding its lease
        // does not prove that addresses, DNS or MTU stayed unchanged outside us.
        let reuse = allows_worker_replacement(settings)
            && (warm
                || self
                    .persistent
                    .as_ref()
                    .is_some_and(|lease| lease.matches(settings)))
            && {
                let mut geometry = settings.clone();
                geometry["autoSystemRoutingTable"] = json!([]);
                configuration::ready(self.index, &geometry)?
            };
        crate::diagnostics::log(
            "tun.adapter",
            "info",
            &format!(
                "Preparing {} (interface {}, retained {}, warm {}, reuse native settings {}).",
                self.name,
                self.index,
                self.persistent.is_some(),
                warm,
                reuse
            ),
        );
        configuration::active(self.index, false)?;
        configuration::retire_unused(self.index, settings)?;
        configuration::reset_forwarding(self.index)?;
        if let Some(lease) = &mut self.persistent {
            lease.remember(None)?;
        }
        Ok(reuse)
    }
    fn track_routes(&mut self, routes: Vec<configuration::CaptureRoute>) -> Result<()> {
        if let Some(lease) = &mut self.persistent {
            lease.track_routes(routes)?;
        }
        Ok(())
    }
    fn remember_configuration(&mut self, settings: &Value) -> Result<()> {
        if let Some(lease) = &mut self.persistent {
            lease.remember(Some(settings))?;
        }
        Ok(())
    }
    fn activate(&self) -> Result<()> {
        configuration::active(self.index, true)
    }
    fn check_name(&self, name: &str) -> Result<()> {
        if !adapters::valid_name(name) {
            return Err(invalid("Enter a valid adapter name."));
        }
        if name != self.name && self.persistent.is_none() {
            return Err(invalid(
                "Stop routing before renaming a disposable TUN adapter.",
            ));
        }
        if !self.identity_ready()? {
            return Err(invalid("The owned adapter identity changed."));
        }
        ensure_name_available(name, Some(&self.guid))
    }
    fn rename(&mut self, name: &str) -> Result<()> {
        self.check_name(name)?;
        if name == self.name {
            return Ok(());
        }
        self.persistent
            .as_mut()
            .ok_or_else(|| invalid("The retained adapter lease is missing."))?
            .rename(name)?;
        self.name = name.into();
        Ok(())
    }
    fn preserve_disabled(&self) -> Result<()> {
        self.persistent
            .as_ref()
            .map_or(Ok(()), |lease| lease.preserve_disabled())
    }
    fn administratively_disabled(&self) -> Result<bool> {
        if self
            .persistent
            .as_ref()
            .map(|lease| lease.disabled())
            .transpose()?
            .unwrap_or(false)
        {
            return Ok(true);
        }
        let row = match Interface::Luid(guid_luid(&self.guid)?).link() {
            Ok(row) => row,
            Err(ERROR_NOT_FOUND | ERROR_FILE_NOT_FOUND) => return Ok(false),
            Err(code) => {
                return Err(interface_error(
                    "Inspect owned TUN administrative state",
                    code,
                ))
            }
        };
        Ok(row.InterfaceIndex == self.index && row.AdminStatus == 2)
    }
    fn identity_ready(&self) -> Result<bool> {
        let luid = guid_luid(&self.guid)?;
        let row = Interface::Luid(luid)
            .link()
            .map_err(|code| interface_error("Verify owned TUN identity", code))?;
        Ok(luid_id(luid) == self.luid
            && row.InterfaceIndex == self.index
            && row.AdminStatus == 1
            && alias(&luid)? == self.name)
    }
}
impl Drop for Adapter {
    fn drop(&mut self) {
        // SAFETY: This adapter uniquely owns the Wintun handle. Its library and close export are
        // still live during Drop.
        unsafe {
            (self.close)(self.handle);
        }
        // Close the API handle before disabling/removing the device. An opened
        // Wintun handle never owns device deletion; the SWD lease does.
        self.persistent = None;
    }
}
fn alias(luid: &NET_LUID_LH) -> Result<String> {
    let mut buf = [0u16; 257];
    // SAFETY: The LUID is borrowed and the output length counts writable UTF-16 units.
    let code = unsafe { ConvertInterfaceLuidToAlias(luid, buf.as_mut_ptr(), buf.len()) };
    if code != 0 {
        return Err(ApiError::io(
            "Find TUN uplink",
            std::io::Error::from_raw_os_error(code as i32),
        ));
    }
    Ok(String::from_utf16_lossy(
        &buf[..buf.iter().position(|c| *c == 0).unwrap_or(buf.len())],
    ))
}
fn socket_address(ip: IpAddr) -> SOCKADDR_INET {
    let mut address = SOCKADDR_INET::default();
    match ip {
        IpAddr::V4(ip) => {
            address.Ipv4 = SOCKADDR_IN {
                sin_family: AF_INET,
                sin_addr: IN_ADDR {
                    S_un: IN_ADDR_0 {
                        S_addr: u32::from_ne_bytes(ip.octets()),
                    },
                },
                ..Default::default()
            }
        }
        IpAddr::V6(ip) => {
            address.Ipv6 = SOCKADDR_IN6 {
                sin6_family: AF_INET6,
                sin6_addr: IN6_ADDR {
                    u: IN6_ADDR_0 { Byte: ip.octets() },
                },
                ..Default::default()
            }
        }
    }
    address
}
pub(crate) fn loopback_interface() -> Result<String> {
    // An explicit VPN/TUN route must not redefine what "local" means.
    let mut table = ptr::null_mut();
    // SAFETY: table is a writable output slot for an IP Helper allocation, adopted on success.
    let code = unsafe { GetIfTable2(&mut table) };
    if code != 0 {
        return Err(ApiError::io(
            "Find loopback interface",
            std::io::Error::from_raw_os_error(code as i32),
        ));
    }
    // SAFETY: the successful query transferred this allocation to us.
    let table = unsafe { native::MibTable::from_raw(table) }.ok_or_else(|| {
        ApiError::new(
            "LOOPBACK_INTERFACE",
            "Windows did not return an interface table.",
        )
    })?;
    let pointer = table.as_ptr();
    // SAFETY: the live allocation contains NumEntries rows. Do not form a
    // reference to the nominal one-row field before accessing the whole tail.
    let rows = unsafe {
        std::slice::from_raw_parts(
            ptr::addr_of!((*pointer).Table).cast::<MIB_IF_ROW2>(),
            (*pointer).NumEntries as usize,
        )
    };
    rows.iter()
        .find(|row| row.Type == IF_TYPE_SOFTWARE_LOOPBACK)
        .map(|row| alias(&row.InterfaceLuid))
        .unwrap_or_else(|| {
            Err(ApiError::new(
                "LOOPBACK_INTERFACE",
                "Windows loopback interface is unavailable.",
            ))
        })
}
fn route_interface(ip: IpAddr) -> Result<NET_LUID_LH> {
    Ok(best_route(ip)?.InterfaceLuid)
}
fn best_route(ip: IpAddr) -> Result<MIB_IPFORWARD_ROW2> {
    let destination = socket_address(ip);
    let mut route = MIB_IPFORWARD_ROW2::default();
    let mut source = SOCKADDR_INET::default();
    // SAFETY: The destination is initialized for its family and the source and route outputs are
    // separate writable structures.
    let code = unsafe {
        GetBestRoute2(
            ptr::null(),
            0,
            ptr::null(),
            &destination,
            0,
            &mut route,
            &mut source,
        )
    };
    if code != 0 {
        return Err(ApiError::io(
            "Find TUN route",
            std::io::Error::from_raw_os_error(code as i32),
        ));
    }
    Ok(route)
}
fn unavailable_uplink(message: impl Into<String>) -> ApiError {
    let mut error = ApiError::new("TUN_UPLINK_UNAVAILABLE", message);
    error.retryable = true;
    error
}
fn usable_uplink(luid: NET_LUID_LH) -> Result<String> {
    let row = Interface::Luid(luid).link().map_err(|code| match code {
        ERROR_NOT_FOUND | ERROR_FILE_NOT_FOUND => {
            unavailable_uplink("The selected uplink disappeared.")
        }
        _ => interface_error("Read TUN uplink", code),
    })?;
    let description = String::from_utf16_lossy(
        &row.Description[..row
            .Description
            .iter()
            .position(|c| *c == 0)
            .unwrap_or(row.Description.len())],
    );
    if description == "Wayrill retained TUN" || description == "Wayrill retained ICS TUN" {
        return Err(invalid(
            "An owned TUN capture interface cannot be its own uplink.",
        ));
    }
    if row.Type == 24 {
        return Err(invalid("Select a non-loopback TUN uplink."));
    }
    if row.OperStatus != 1 {
        return Err(unavailable_uplink(
            "The selected TUN uplink is not active yet.",
        ));
    }
    alias(&luid)
}
fn default_route_key(row: &MIB_IPFORWARD_ROW2, interface_metric: u32) -> Option<(u64, u32)> {
    (row.DestinationPrefix.PrefixLength == 0).then_some((
        u64::from(row.Metric) + u64::from(interface_metric),
        row.InterfaceIndex,
    ))
}
fn default_uplink(family: u16, excluded: Option<u32>) -> Result<Option<String>> {
    let table = native::MibTable::routes(family).map_err(|code| {
        ApiError::io(
            "Read TUN default uplink",
            std::io::Error::from_raw_os_error(code as i32),
        )
    })?;
    let mut candidates = Vec::new();
    for row in table.rows() {
        if row.DestinationPrefix.PrefixLength != 0 || Some(row.InterfaceIndex) == excluded {
            continue;
        }
        if let Ok(interface) = Interface::Luid(row.InterfaceLuid).ip(family) {
            candidates.push((
                default_route_key(row, interface.Metric).unwrap(),
                row.InterfaceLuid,
            ));
        }
    }
    candidates.sort_by_key(|(key, _)| *key);
    Ok(candidates
        .into_iter()
        .filter(|(_, luid)| automatic_interface(*luid))
        .find_map(|(_, luid)| usable_uplink(luid).ok()))
}
fn automatic_interface(luid: NET_LUID_LH) -> bool {
    Interface::Luid(luid).link().is_ok_and(|row| {
        row.InterfaceAndOperStatusFlags._bitfield & 1 != 0
            && row.TunnelType == 0
            && row.Type != IF_TYPE_SOFTWARE_LOOPBACK
    })
}
fn uplink(settings: &Value) -> Result<String> {
    uplink_except(settings, None)
}
fn uplink_except(settings: &Value, excluded: Option<u32>) -> Result<String> {
    let fixed = settings["autoOutboundsInterface"]
        .as_str()
        .unwrap_or("auto");
    if !fixed.is_empty() && fixed != "auto" {
        let luid = alias_luid(fixed).map_err(|_| {
            unavailable_uplink(format!("The selected uplink '{fixed}' is unavailable."))
        })?;
        return usable_uplink(luid);
    }
    // Select the underlying default, not a VPN's more-specific capture routes:
    // sending Xray's outer transport into a VPN carried by Xray would recurse.
    // Explicit interface selection remains authoritative.
    for family in [AF_INET, AF_INET6] {
        if let Ok(Some(name)) = default_uplink(family, excluded) {
            return Ok(name);
        }
    }
    // Networks without a default can still have a usable explicit route.
    for ip in [
        IpAddr::V4(Ipv4Addr::new(1, 1, 1, 1)),
        IpAddr::V6("2606:4700:4700::1111".parse::<Ipv6Addr>().unwrap()),
    ] {
        if let Ok(luid) = route_interface(ip) {
            let mut index = 0;
            // SAFETY: The route supplied a live LUID value. index is a separate writable output.
            if unsafe { ConvertInterfaceLuidToIndex(&luid, &mut index) } != 0
                || Some(index) == excluded
            {
                continue;
            }
            if !automatic_interface(luid) {
                continue;
            }
            if let Ok(name) = usable_uplink(luid) {
                return Ok(name);
            }
        }
    }
    Err(unavailable_uplink(
        "No active uplink is available. Select an outbound interface in the TUN editor.",
    ))
}

fn guid_uplink(id: &str) -> Result<String> {
    usable_uplink(guid_luid(id)?)
}
fn guid_luid(id: &str) -> Result<NET_LUID_LH> {
    if !sharing::valid_guid(id) {
        return Err(invalid("Invalid ICS adapter identity."));
    }
    let text = id.replace('-', "");
    let mut data4 = [0u8; 8];
    for (i, byte) in data4.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[16 + i * 2..18 + i * 2], 16)
            .map_err(|_| invalid("Invalid ICS adapter identity."))?;
    }
    let guid = GUID {
        data1: u32::from_str_radix(&text[..8], 16).unwrap(),
        data2: u16::from_str_radix(&text[8..12], 16).unwrap(),
        data3: u16::from_str_radix(&text[12..16], 16).unwrap(),
        data4,
    };
    let mut luid = NET_LUID_LH::default();
    // SAFETY: The parsed GUID and writable LUID are separate and remain live through conversion.
    if unsafe { ConvertInterfaceGuidToLuid(&guid, &mut luid) } != 0 {
        return Err(unavailable_uplink(
            "The original ICS upstream adapter is unavailable.",
        ));
    }
    Ok(luid)
}

type Prefix = (IpAddr, u8);
fn address_prefix(value: &str) -> Result<Prefix> {
    let (ip, bits) = value.split_once('/').ok_or_else(|| {
        invalid(format!(
            "Invalid TUN prefix '{value}'. Use IP/prefix length."
        ))
    })?;
    let ip = ip
        .parse::<IpAddr>()
        .map_err(|_| invalid(format!("Invalid TUN prefix '{value}'.")))?;
    let bits = bits
        .parse::<u8>()
        .map_err(|_| invalid(format!("Invalid TUN prefix length '{value}'.")))?;
    if bits > if ip.is_ipv4() { 32 } else { 128 } {
        return Err(invalid(format!("Invalid TUN prefix length '{value}'.")));
    }
    Ok((ip, bits))
}
fn prefix(value: &str) -> Result<Prefix> {
    let (ip, bits) = address_prefix(value)?;
    match ip {
        IpAddr::V4(ip) if bits <= 32 => Ok((
            IpAddr::V4(Ipv4Addr::from(
                u32::from(ip) & u32::MAX.checked_shl(32 - u32::from(bits)).unwrap_or(0),
            )),
            bits,
        )),
        IpAddr::V6(ip) if bits <= 128 => Ok((
            IpAddr::V6(Ipv6Addr::from(
                u128::from(ip) & u128::MAX.checked_shl(128 - u32::from(bits)).unwrap_or(0),
            )),
            bits,
        )),
        _ => Err(invalid(format!("Invalid TUN prefix length '{value}'."))),
    }
}
fn prefixes(settings: &Value, key: &str) -> Result<BTreeSet<Prefix>> {
    let Some(values) = settings.get(key) else {
        return Ok(BTreeSet::new());
    };
    let array = values
        .as_array()
        .ok_or_else(|| invalid(format!("TUN {key} must be a list of IP prefixes.")))?;
    array
        .iter()
        .map(|value| {
            value
                .as_str()
                .ok_or_else(|| invalid(format!("TUN {key} must contain IP prefixes.")))
                .and_then(prefix)
        })
        .collect()
}
fn routes_ready(index: u32, expected: &BTreeSet<Prefix>) -> Result<bool> {
    if expected.is_empty() {
        return Ok(true);
    }
    let mut present = BTreeSet::new();
    visit_routes(|row, prefix| {
        if row.InterfaceIndex == index {
            present.insert(prefix);
        }
    })?;
    Ok(expected.is_subset(&present))
}
fn visit_routes(mut visit: impl FnMut(&MIB_IPFORWARD_ROW2, Prefix)) -> Result<()> {
    let table = native::MibTable::routes(AF_UNSPEC).map_err(|code| {
        ApiError::io(
            "Read TUN routes",
            std::io::Error::from_raw_os_error(code as i32),
        )
    })?;
    for row in table.rows() {
        if let Some(ip) = network::ip(&row.DestinationPrefix.Prefix) {
            visit(row, (ip, row.DestinationPrefix.PrefixLength));
        }
    }
    Ok(())
}

fn uses_wfp(settings: &Value) -> bool {
    settings["autoSystemWfpBlockLeak"]
        .as_array()
        .is_some_and(|filters| !filters.is_empty())
}

fn scoped_token(settings: &Value) -> Result<Handle> {
    let mut token = ptr::null_mut();
    // SAFETY: The process pseudo-handle is valid and token is a writable handle slot. Success
    // transfers ownership to Handle.
    if unsafe {
        OpenProcessToken(
            GetCurrentProcess(),
            TOKEN_DUPLICATE
                | TOKEN_QUERY
                | TOKEN_ASSIGN_PRIMARY
                | TOKEN_ADJUST_DEFAULT
                | TOKEN_ADJUST_SESSIONID,
            &mut token,
        )
    } == 0
    {
        return Err(native::os_error("Obtain scoped TUN worker token"));
    }
    if uses_wfp(settings) {
        native::restrict_wfp_adapter_token(Handle(token))
    } else {
        native::restrict_token(Handle(token))
    }
}
fn wait_started(core: &CoreProcess) -> Result<()> {
    let until = Instant::now() + native::XRAY_CONFIG_LOAD_TIMEOUT;
    loop {
        if let Some(code) = core.exit_code()? {
            return Err(ApiError::new(
                "TUN_START_FAILED",
                format!(
                    "TUN adapter exited ({code}). {}",
                    core.lines.lock().unwrap().join("")
                ),
            ));
        }
        if core.started() {
            return Ok(());
        }
        if Instant::now() >= until {
            return Err(ApiError::new(
                "TUN_TIMEOUT",
                "TUN adapter did not become ready.",
            ));
        }
        std::thread::sleep(Duration::from_millis(80));
    }
}
// Split capture routes must yield to a VPN's equally specific routes. A real
// next hop also lets Windows VPN clients expand net_gateway through this TUN,
// rather than publishing an unusable 0.0.0.0 gateway.
const CAPTURE_ROUTE_METRIC: u32 = 10_000;
fn capture_route_metric(bits: u8) -> u32 {
    // A full /0 must still beat the physical /0. Prefer split capture routes
    // for VPN coexistence; those win by specificity and can yield by metric.
    if bits == 0 {
        0
    } else {
        CAPTURE_ROUTE_METRIC
    }
}
fn ipv4_peer(settings: &Value) -> Result<Option<Ipv4Addr>> {
    prefixes(settings, "gateway")?; // Validate, but retain the assigned host bits.
    for gateway in settings["gateway"].as_array().into_iter().flatten() {
        let cidr = gateway
            .as_str()
            .ok_or_else(|| invalid("Invalid TUN gateway."))?;
        let (ip, bits) = address_prefix(cidr)?;
        let IpAddr::V4(ip) = ip else { continue };
        if bits > 31 {
            continue;
        }
        let raw = u32::from(ip);
        let mask = if bits == 0 {
            0
        } else {
            u32::MAX << (32 - bits)
        };
        let network = raw & mask;
        let broadcast = network | !mask;
        let mut peer = raw ^ 1;
        if bits < 31 && (peer == network || peer == broadcast) {
            peer = raw ^ 3;
        }
        let peer = Ipv4Addr::from(peer);
        if !peer.is_unspecified() && !peer.is_multicast() && !peer.is_broadcast() {
            return Ok(Some(peer));
        }
    }
    Ok(None)
}
fn configure_capture_routes(index: u32, routes: &BTreeSet<Prefix>, settings: &Value) -> Result<()> {
    let peer = ipv4_peer(settings)?;
    for &(ip, bits) in routes {
        let mut row =
            configuration::CaptureRoute::on_link(ip, bits, capture_route_metric(bits)).row(index);
        if let Some(peer) = peer.filter(|_| ip.is_ipv4()) {
            let mut old = row;
            // SAFETY: The on-link row has a complete key and is writable during the query.
            let found = unsafe { GetIpForwardEntry2(&mut old) };
            if found != 0 && found != ERROR_NOT_FOUND {
                return Err(ApiError::io(
                    "Read owned TUN route",
                    std::io::Error::from_raw_os_error(found as i32),
                ));
            }
            row.NextHop = socket_address(IpAddr::V4(peer));
            ensure_owned_route(&row, "Add owned TUN peer route")?;
            // Create first: no momentary physical bypass. Both rows are on our
            // newly created adapter; never change a foreign VPN or its routes.
            if found == 0 {
                // SAFETY: The on-link row was returned for this owned adapter and remains live
                // during deletion.
                let code = unsafe { DeleteIpForwardEntry2(&old) };
                if code != 0 {
                    return Err(ApiError::io(
                        "Replace owned on-link TUN route",
                        std::io::Error::from_raw_os_error(code as i32),
                    ));
                }
            }
        } else {
            ensure_owned_route(&row, "Set owned TUN route priority")?;
        }
    }
    Ok(())
}
// This is called only for our verified adapter. Reconcile the exact route key
// (interface, destination and next hop), never an interface-wide route table.
fn ensure_owned_route(row: &MIB_IPFORWARD_ROW2, action: &str) -> Result<()> {
    let mut current = *row;
    // SAFETY: The row contains a complete route key and is exclusively writable until the lookup
    // returns.
    let found = unsafe { GetIpForwardEntry2(&mut current) };
    let code = if found == 0 {
        if current.Metric == row.Metric {
            return Ok(());
        }
        current.Metric = row.Metric;
        // SAFETY: Only the metric changed on the complete row just returned for the owned route.
        unsafe { SetIpForwardEntry2(&current) }
    } else if found == ERROR_NOT_FOUND {
        // SAFETY: The caller supplied a live initialized row with matching destination and next-hop
        // families.
        let created = unsafe { CreateIpForwardEntry2(row) };
        if created == ERROR_OBJECT_ALREADY_EXISTS {
            // Windows can finish publishing a route between lookup and create.
            // Read back that same key before treating the operation as success.
            return ensure_existing_owned_route(row, action);
        }
        created
    } else {
        found
    };
    if code != 0 {
        return Err(ApiError::io(
            action,
            std::io::Error::from_raw_os_error(code as i32),
        ));
    }
    ensure_existing_owned_route(row, action)
}
fn ensure_existing_owned_route(row: &MIB_IPFORWARD_ROW2, action: &str) -> Result<()> {
    let mut current = *row;
    // SAFETY: The row contains a complete route key and is exclusively writable until the lookup
    // returns.
    let mut code = unsafe { GetIpForwardEntry2(&mut current) };
    if code == 0 && current.Metric != row.Metric {
        current.Metric = row.Metric;
        // SAFETY: current is the retrieved route with only its metric updated.
        code = unsafe { SetIpForwardEntry2(&current) };
        if code == 0 {
            // SAFETY: The same owned route key remains valid for immediate readback.
            code = unsafe { GetIpForwardEntry2(&mut current) };
        }
    }
    if code != 0 {
        return Err(ApiError::io(
            action,
            std::io::Error::from_raw_os_error(code as i32),
        ));
    }
    if current.Metric != row.Metric {
        return Err(invalid(
            "Windows did not retain the owned TUN route priority.",
        ));
    }
    Ok(())
}
fn shared_gateway() -> Result<Ipv4Addr> {
    let table = native::MibTable::routes(AF_INET).map_err(|code| {
        ApiError::io(
            "Inspect shared transit address",
            std::io::Error::from_raw_os_error(code as i32),
        )
    })?;
    let used: Vec<_> = table
        .rows()
        .iter()
        .filter(|r| r.DestinationPrefix.PrefixLength > 1)
        .filter_map(|r| match network::ip(&r.DestinationPrefix.Prefix)? {
            IpAddr::V4(ip) => Some((u32::from(ip), r.DestinationPrefix.PrefixLength)),
            IpAddr::V6(_) => None,
        })
        .collect();
    for _ in 0..64 {
        let ip = u32::from(Ipv4Addr::new(198, 18, 0, 0))
            + (u32::from_str_radix(&random_id()?[..6], 16).unwrap() & 0x1ffff);
        if used.iter().all(|&(network, bits)| {
            ip & u32::MAX.checked_shl(32 - u32::from(bits)).unwrap_or(0) != network
        }) {
            return Ok(Ipv4Addr::from(ip));
        }
    }
    Err(invalid(
        "No unused internal IPv4 address is available for ICS.",
    ))
}

pub(super) fn adapter_name(settings: &Value, shared: bool) -> Result<&str> {
    let name = match settings.get("name") {
        None | Some(Value::String(_)) if settings["name"].as_str().is_none_or(str::is_empty) => {
            if shared {
                "Wayrill-ICS"
            } else {
                "Wayrill-TUN"
            }
        }
        Some(Value::String(name)) => name,
        _ => return Err(invalid("TUN adapter name must be text.")),
    };
    if !adapters::valid_name(name) {
        return Err(invalid(
            "Enter a valid adapter name (up to 100 characters).",
        ));
    }
    Ok(name)
}

pub fn validate(config: &Value) -> Result<()> {
    let tuns: Vec<_> = config["inbounds"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|v| v["protocol"] == "tun")
        .collect();
    if tuns.is_empty() {
        return Ok(());
    }
    if tuns.len() > 2 {
        return Err(invalid(
            "Use one host TUN and one ICS TUN per running graph.",
        ));
    }
    if config["dns"]["servers"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|server| {
            server
                .as_str()
                .or_else(|| server["address"].as_str())
                .is_some_and(|address| address.eq_ignore_ascii_case("localhost"))
        })
    {
        return Err(invalid(
            "The Windows system resolver (localhost) can recurse into TUN capture. Select an explicit DNS server in the DNS servers editor.",
        ));
    }
    for input in tuns {
        if config["outbounds"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|outbound| {
                outbound["protocol"] == "loopback"
                    && outbound["settings"]["inboundTag"] == input["tag"]
            })
        {
            return Err(invalid(
                "Loopback reinjection into TUN cannot establish packet ownership. Target a socket inbound instead.",
            ));
        }
        let settings = input["settings"]
            .as_object()
            .ok_or_else(|| invalid("TUN settings must be an object."))?;
        const KEYS: &[&str] = &[
            "name",
            "desc",
            "mtu",
            "gateway",
            "dns",
            "userLevel",
            "autoSystemRoutingTable",
            "autoOutboundsInterface",
            "autoSystemDnsToGateway",
            "autoSystemWfpBlockLeak",
        ];
        if settings.keys().any(|k| !KEYS.contains(&k.as_str())) {
            return Err(invalid(
                "Unknown TUN settings. Use canonical Xray field names.",
            ));
        }
        if settings.get("autoSystemDnsToGateway") == Some(&json!(true)) {
            return Err(invalid(
                "Use adapter DNS servers on Windows; autoSystemDnsToGateway is Linux-only.",
            ));
        }
        if input.get("streamSettings").is_some() {
            return Err(invalid(
                "TUN does not accept listener transport or socket settings.",
            ));
        }
        adapter_name(&input["settings"], false)?;
        prefixes(&input["settings"], "gateway")?;
        prefixes(&input["settings"], "autoSystemRoutingTable")?;
        if let Some(dns) = settings.get("dns") {
            let servers = dns
                .as_array()
                .ok_or_else(|| invalid("TUN adapter DNS must be a list of IP addresses."))?;
            if servers.iter().any(|server| {
                server
                    .as_str()
                    .is_none_or(|ip| ip.parse::<IpAddr>().is_err())
            }) {
                return Err(invalid(
                    "TUN adapter DNS must contain IP addresses, not server URLs or names.",
                ));
            }
        }
        if settings.get("autoOutboundsInterface").is_some_and(|value| {
            value
                .as_str()
                .is_none_or(|name| name.chars().any(|c| c.is_control()))
        }) {
            return Err(invalid(
                "TUN uplink must be an adapter name without control characters.",
            ));
        }
        if input["tag"].as_str().is_none_or(|tag| tag.is_empty()) {
            return Err(invalid("TUN needs a nonempty tag."));
        }
    }
    // Native external lists read only managed DAT resources beside the pinned core.
    fn lists(value: &Value) -> Result<()> {
        match value {
            Value::String(s)
                if s.starts_with("ext:")
                    || s.starts_with("ext-ip:")
                    || s.starts_with("ext-domain:") =>
            {
                let file = s.split(':').nth(1).unwrap_or("");
                if !resources::valid_name(file) {
                    return Err(invalid(
                        "TUN geo resources must use a managed DAT filename.",
                    ));
                }
            }
            Value::Array(a) => {
                for v in a {
                    lists(v)?;
                }
            }
            Value::Object(o) => {
                for v in o.values() {
                    lists(v)?;
                }
            }
            _ => {}
        }
        Ok(())
    }
    lists(&config["routing"])?;
    lists(&config["dns"])?;
    Ok(())
}

// The plan owns these resources until the matching router is ready. Failed
// starts drop both the pending channel and any newly acquired observer.
struct PendingObserver {
    provider: Option<attribution::Provider>,
    metadata: String,
}

fn launch_adapter(
    exe: &Path,
    adapter: &Adapter,
    settings: &Value,
    reuse_settings: bool,
    packets: native::PacketEnds,
    role: native::AdapterRole,
) -> Result<CoreProcess> {
    let assets = exe.parent().unwrap();
    let worker = worker_executable(assets.parent().unwrap())?;
    let mut settings = settings.clone();
    settings["name"] = json!(adapter.name);
    native::spawn_with_token(
        &worker,
        scoped_token(&settings)?,
        &json!({"index": adapter.index,"settings":settings}),
        native::Role::Adapter {
            adapter: role,
            packets: &packets,
            reuse_settings,
            assets,
        },
    )
}

type RoutingAliases = Vec<(String, String)>;

struct AdapterPlan {
    tag: String,
    name: String,
    adapter_settings: Value,
    uplink: String,
    shared_source: bool,
    packets: Option<native::PacketEnds>,
}

impl AdapterPlan {
    fn connect(&mut self) -> Result<native::PacketEnds> {
        let (router, adapter) = native::PacketEnds::pair()?;
        self.packets = Some(adapter);
        Ok(router)
    }

    fn take_packets(&mut self) -> Result<native::PacketEnds> {
        self.packets
            .take()
            .ok_or_else(|| invalid("Missing TUN packet channel."))
    }
}

pub struct Plan {
    pub main: Value,
    primary: AdapterPlan,
    secondary: Option<AdapterPlan>,
    pending: Option<PendingObserver>,
    dns_reservation: Option<TcpListener>,
    resolver_auth: Option<String>,
    applications: Option<Value>,
    priority: Option<String>,
    sharing_options: Option<sharing::Options>,
    network_key: Value,
}
impl Plan {
    fn take_observer(&mut self) -> Result<PendingObserver> {
        self.pending
            .take()
            .ok_or_else(|| invalid("Missing TUN observer."))
    }

    pub(crate) fn resolver_auth(&self) -> Option<&str> {
        self.resolver_auth.as_deref()
    }

    pub fn release_resolver(&mut self) {
        self.dns_reservation = None;
    }
}

// Resolve while the previous routing core is still usable. Only temporary DNS
// hosts cross the activation boundary; saved/exported configuration is unchanged.
pub(crate) fn uses_tun(config: &Value) -> bool {
    config["inbounds"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|i| i["protocol"] == "tun")
}
pub(crate) fn needs_bootstrap(config: &Value) -> Result<bool> {
    Ok(uses_tun(config) && !bootstrap::unresolved_names(config)?.is_empty())
}
pub fn bootstrap_hosts(config: &Value) -> Result<Option<Value>> {
    if !uses_tun(config) {
        return Ok(None);
    }
    let mut runtime = config.clone();
    bootstrap(&mut runtime)?;
    Ok(Some(runtime["dns"]["hosts"].clone()))
}
fn shared_ipv6_host(host: Option<&Value>) -> Result<&Value> {
    let host = host.ok_or_else(|| {
        ApiError::new(
            "ICS_IPV6_TUN",
            "Add or enable a dual-stack host TUN to share IPv6 with ICS clients.",
        )
    })?;
    if !client_ipv6_settings(&host["settings"])? {
        return Err(ApiError::new(
            "ICS_IPV6_TUN",
            "IPv6 sharing requires complete IPv6 capture on the host TUN.",
        ));
    }
    Ok(host)
}
fn preflight_shared_ipv6(host: Option<&Value>, options: Option<&sharing::Options>) -> Result<()> {
    if let Some(o) = options.filter(|o| o.ipv6) {
        shared_ipv6_host(host)?;
        clients::preflight(&o.private_id)?;
        uplink_guard::Guard::preflight(
            &guid_uplink(&o.public_id)?,
            &json!({"autoSystemRoutingTable":["::/0"]}),
            true,
        )?;
    }
    Ok(())
}
struct TunSources<'a> {
    host: Option<(&'a Value, String)>,
    shared: Option<(&'a Value, String)>,
}

fn checked_uplinks<'a>(
    config: &'a Value,
    capture: Option<&crate::capture::Plan>,
    excluded_index: Option<u32>,
) -> Result<TunSources<'a>> {
    let options = capture.and_then(|p| p.tun_sharing.as_ref());
    let inputs = config["inbounds"].as_array().into_iter().flatten();
    let host = inputs
        .clone()
        .find(|i| i["protocol"] == "tun" && options.is_none_or(|o| i["tag"] != o.tag));
    preflight_shared_ipv6(host, options)?;
    let shared = if let Some(options) = options {
        let input = inputs
            .clone()
            .find(|i| i["protocol"] == "tun" && i["tag"] == options.tag)
            .ok_or_else(|| invalid("ICS TUN is missing."))?;
        let upstream = guid_uplink(&options.public_id)?;
        network::require_ready(&upstream)?;
        uplink_guard::Guard::preflight(&upstream, &input["settings"], true)?;
        Some((input, upstream))
    } else {
        None
    };
    let host = if let Some(input) = host {
        let settings = &input["settings"];
        let upstream = uplink_except(settings, excluded_index)?;
        network::require_ready(&upstream)?;
        // Sharing handoff can clear forwarding only on its own public adapter.
        let shared_uplink = shared
            .as_ref()
            .is_some_and(|(_, name)| name.eq_ignore_ascii_case(&upstream));
        uplink_guard::Guard::preflight(&upstream, settings, shared_uplink)?;
        Some((input, upstream))
    } else {
        None
    };
    Ok(TunSources { host, shared })
}

pub fn prepare_with_applications(
    config: &Value,
    fake_dns: bool,
    capture: Option<&crate::capture::Plan>,
    excluded_index: Option<u32>,
) -> Result<Option<Plan>> {
    validate(config)?;
    // The kernel validates authored capture templates before instrumentation.
    let sources = checked_uplinks(config, capture, excluded_index)?;
    prepare_sources(config, fake_dns, capture, sources)
}

fn prepare_sources(
    config: &Value,
    fake_dns: bool,
    capture: Option<&crate::capture::Plan>,
    sources: TunSources<'_>,
) -> Result<Option<Plan>> {
    let options = capture.and_then(|p| p.tun_sharing.as_ref());
    let shared_only = sources.host.is_none();
    let Some((input, uplink)) = sources.host.as_ref().or(sources.shared.as_ref()) else {
        return Ok(None);
    };
    let mut main = config.clone();
    prepare_transport(&mut main, input, uplink, &loopback_interface()?)?;
    let primary = packet_inbound(&mut main, input, uplink, shared_only)?;
    let mut secondary = None;
    if let (Some(options), Some((shared, upstream))) = (options, &sources.shared) {
        if !shared_only {
            secondary = Some(packet_inbound(&mut main, shared, upstream, true)?);
        }
        for outbound in main["outbounds"].as_array_mut().unwrap() {
            if options
                .upstream_tags
                .iter()
                .any(|tag| outbound["tag"] == *tag)
            {
                if !outbound["streamSettings"].is_object() {
                    outbound["streamSettings"] = json!({});
                }
                if !outbound["streamSettings"]["sockopt"].is_object() {
                    outbound["streamSettings"]["sockopt"] = json!({});
                }
                outbound["streamSettings"]["sockopt"]["interface"] = json!(upstream);
            }
        }
    }
    let applications = (!shared_only).then(|| {
        let scope = capture.and_then(|p| p.inputs.iter().find(|scope| scope.tag == primary.tag));
        scope.map_or_else(
            || json!({"predicates":[],"masks":["0"]}),
            |scope| {
                json!({"predicates":scope.predicates,"masks":scope.masks,
                          "ambiguousMask":scope.ambiguous_mask,"natTag":scope.nat_tag})
            },
        )
    });
    // Both adapters use the main DNS client. Only FakeDNS needs private
    // real-address resolution for connections to recovered domain names.
    let (dns_reservation, resolver_auth) = if fake_dns {
        if !main["routing"].is_object() {
            main["routing"] = json!({});
        }
        if !main["routing"]["rules"].is_array() {
            main["routing"]["rules"] = json!([]);
        }
        (
            Some(add_resolver(&mut main)?),
            Some(random_id()? + &random_id()?),
        )
    } else {
        (None, None)
    };
    Ok(Some(Plan {
        main,
        primary,
        secondary,
        pending: None,
        dns_reservation,
        resolver_auth,
        applications,
        sharing_options: options.cloned(),
        priority: capture.and_then(|p| p.priority.as_ref().map(|priority| {
            json!({"rules":priority, "ambiguous":p.inputs.first().and_then(|input| input.ambiguous_mask.as_deref())}).to_string()
        })),
        network_key: update::network_key(config, capture),
    }))
}

fn prepare_transport(main: &mut Value, input: &Value, uplink: &str, loopback: &str) -> Result<()> {
    egress::bind(main, uplink, loopback)?;
    // An explicit TUN DNS scope must never resolve through Windows' captured
    // system resolver. When no resolver was configured, use the adapter preset.
    if main["dns"]["servers"]
        .as_array()
        .is_none_or(|servers| servers.is_empty())
    {
        if !main["dns"].is_object() {
            main["dns"] = json!({});
        }
        let servers = input["settings"]["dns"]
            .as_array()
            .filter(|servers| !servers.is_empty())
            .cloned()
            .unwrap_or_else(|| vec![json!("1.1.1.1")]);
        main["dns"]["servers"] = json!(servers);
    }
    bootstrap(main)
}

fn packet_inbound(
    main: &mut Value,
    input: &Value,
    uplink: &str,
    shared: bool,
) -> Result<AdapterPlan> {
    let tag = input["tag"]
        .as_str()
        .filter(|t| !t.is_empty() && !t.contains('\0'))
        .ok_or_else(|| invalid("TUN needs a nonempty tag."))?;
    let name = adapter_name(&input["settings"], shared)?.to_owned();
    let mut tun = json!({"tag":tag,"protocol":"tun","settings":input["settings"]});
    if let Some(sniffing) = input.get("sniffing") {
        tun["sniffing"] = sniffing.clone();
    }
    tun["settings"]["name"] = json!(name);
    // ICMP uses the adapter's own uplink. Only the primary stack installs
    // the process-wide socket controller.
    tun["settings"]["autoOutboundsInterface"] = json!(uplink);
    tun["settings"]
        .as_object_mut()
        .unwrap()
        .remove("autoSystemDnsToGateway");
    let inbound = main["inbounds"]
        .as_array_mut()
        .unwrap()
        .iter_mut()
        .find(|i| i["tag"] == tag)
        .ok_or_else(|| invalid("TUN input missing."))?;
    *inbound = tun;
    Ok(AdapterPlan {
        tag: tag.into(),
        name,
        uplink: uplink.into(),
        shared_source: shared,
        adapter_settings: input["settings"].clone(),
        packets: None,
    })
}

fn add_resolver(worker: &mut Value) -> Result<TcpListener> {
    let reserved_dns = crate::sockets::reserve_loopback(worker)?;
    let dns_port = reserved_dns
        .local_addr()
        .map_err(|e| ApiError::io("Read TUN resolver", e))?
        .port();
    let dns_tag = format!("wdr-n-{}", random_tag_id()?);
    let dns_out = format!("wdo-{}", random_tag_id()?);
    worker["inbounds"].as_array_mut().unwrap().push(json!({"tag":dns_tag,"protocol":"dokodemo-door","listen":"127.0.0.1","port":dns_port,"settings":{"address":"1.1.1.1","port":53,"network":"tcp"}}));
    worker["outbounds"]
        .as_array_mut()
        .unwrap()
        .push(json!({"tag":dns_out,"protocol":"dns","settings":{}}));
    worker["routing"]["rules"].as_array_mut().unwrap().insert(
        0,
        json!({"type":"field","inboundTag":[dns_tag],"outboundTag":dns_out}),
    );
    Ok(reserved_dns)
}

pub(crate) fn full_ipv6(settings: &Value) -> Result<bool> {
    let routes = prefixes(settings, "autoSystemRoutingTable")?;
    Ok(routes.contains(&(IpAddr::V6(Ipv6Addr::UNSPECIFIED), 0))
        || ["::/1", "8000::/1"]
            .iter()
            .all(|p| routes.contains(&prefix(p).unwrap())))
}
pub(crate) fn client_ipv6_settings(settings: &Value) -> Result<bool> {
    let mtu = match settings.get("mtu") {
        None => 1500,
        Some(value) => match value.as_u64() {
            Some(0) => 1500,
            Some(mtu) => mtu,
            None => return Ok(false),
        },
    };
    Ok(full_ipv6(settings)?
        && (1280..=65535).contains(&mtu)
        && prefixes(settings, "gateway")?.iter().any(|(ip, _)| {
            matches!(ip, IpAddr::V6(v) if !v.is_unicast_link_local() && !v.is_loopback() && !v.is_unspecified() && !v.is_multicast())
        }))
}
/// Detach the replaceable table before allocating any private listeners.
/// Forwarded IPv6 and its log aliases belong to the same rule generation.
pub(crate) fn take_routes(
    config: &mut Value,
    capture: Option<&crate::capture::Plan>,
    session: Option<&mut crate::routing_log::Session>,
) -> Result<Vec<Value>> {
    validate(config)?;
    let mut rules = Vec::new();
    if let Some(options) = capture
        .and_then(|p| p.tun_sharing.as_ref())
        .filter(|s| s.ipv6)
    {
        if !config["routing"]["rules"].is_array() {
            return Err(invalid("Shared IPv6 requires routing rules."));
        }
        let (shared, aliases) = shared_ipv6_rules(config, options)?;
        if let Some(session) = session {
            session.include_shared_aliases(&aliases);
        }
        rules = shared;
    }
    if let Some(authored) = config
        .get_mut("routing")
        .and_then(|routing| routing.get_mut("rules"))
        .and_then(Value::as_array_mut)
    {
        if rules.is_empty() {
            return Ok(std::mem::take(authored));
        }
        rules.append(authored);
    }
    Ok(rules)
}

// Forwarded IPv6 arrives on the host adapter. Project the shared rules into
// that inbound with the original targets, including the selected balancer.
fn shared_ipv6_rules(
    config: &Value,
    options: &sharing::Options,
) -> Result<(Vec<Value>, RoutingAliases)> {
    let host = shared_ipv6_host(
        config["inbounds"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|i| i["protocol"] == "tun" && i["tag"] != options.tag),
    )?;
    let host_tag = &host["tag"];
    let shared_tag = json!(options.tag);
    let private = &options.private_id;
    let scope = json!([format!("{}/64", clients::prefix(private))]);
    let mut rules = Vec::new();
    let mut tags: BTreeSet<String> = config["routing"]["rules"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| r["ruleTag"].as_str().map(str::to_owned))
        .collect();
    let mut aliases = Vec::new();
    for r in config["routing"]["rules"].as_array().into_iter().flatten() {
        if r["inboundTag"]
            .as_array()
            .is_some_and(|tags| !tags.is_empty() && !tags.contains(&shared_tag))
        {
            continue;
        }
        // Source-dependent shared rules were rejected before this private plan.
        if r.get("sourceIP").is_some() || r.get("process").is_some() || r.get("user").is_some() {
            return Err(invalid(
                "Unexpected source predicate on shared IPv6 traffic.",
            ));
        }
        let mut rule = r.clone();
        if let Some(tag) = r["ruleTag"].as_str().filter(|tag| !tag.is_empty()) {
            let base = format!("{tag}-ics6");
            let mut alias = base.clone();
            let mut suffix = 1;
            while !tags.insert(alias.clone()) {
                alias = format!("{base}-{suffix}");
                suffix += 1;
            }
            rule["ruleTag"] = json!(alias);
            aliases.push((alias, tag.to_owned()));
        }
        rule["inboundTag"] = json!([host_tag]);
        rule["sourceIP"] = scope.clone();
        rule["user"] = json!(["wr-ics6"]);
        rules.push(rule);
    }
    let default = config["outbounds"][0]["tag"]
        .as_str()
        .ok_or_else(|| invalid("Shared IPv6 fallback missing."))?;
    rules.push(json!({"type":"field","inboundTag":[host_tag],"sourceIP":scope,"user":["wr-ics6"],"outboundTag":default}));
    Ok((rules, aliases))
}

// The lease can only come from this manager's live, uniquely owned adapter.
// Holding it through a warm restart preserves VPN routes whose next hop is our
// peer; it never discovers, adopts, or copies routes from another adapter.
pub struct RetainedAdapter(Adapter);
impl RetainedAdapter {
    pub fn index(&self) -> u32 {
        self.0.index
    }

    pub(crate) fn park(&self) -> Result<()> {
        self.0.park()
    }
}

// The retained lease, live Apply and ICS keeper must agree about which changes
// require reconfiguring Windows. The alias and live uplink are checked separately.
fn adapter_geometry(settings: &Value) -> Value {
    let mut geometry = settings.clone();
    if let Some(object) = geometry.as_object_mut() {
        object.remove("userLevel");
        object.remove("name");
        object.remove("autoOutboundsInterface");
    }
    geometry
}

fn allows_worker_replacement(settings: &Value) -> bool {
    // WFP protection belongs to the worker's session.
    settings.is_object() && !uses_wfp(settings)
}

fn reusable_settings(previous: &Value, next: &Value) -> bool {
    allows_worker_replacement(previous) && adapter_geometry(previous) == adapter_geometry(next)
}

/// Runtime-only socket selection shared by activation, probes and the interface UI.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct OutboundEgress {
    pub uplink: String,
    pub loopback: String,
    pub captured: bool,
}
impl OutboundEgress {
    pub fn bind(&self, config: &mut Value) -> Result<()> {
        if self.captured {
            egress::bind(config, &self.uplink, &self.loopback)
        } else {
            egress::bind_direct(config, &self.uplink, &self.loopback)
        }
    }
}
pub(crate) fn needs_direct_binding(config: &Value) -> bool {
    egress::needs_direct_binding(config)
}

pub(crate) enum SharingExchange {
    Keeper(keeper::Exchange),
    Windows(PathBuf),
}

pub struct Manager {
    adapters: adapters::Store,
    adapter_recovery_error: Option<ApiError>,
    retirement_pending: Option<crate::lifecycle::SharingExit>,
    core: Option<CoreProcess>,
    adapter: Option<Adapter>,
    adapter_settings: Option<Value>,
    uplink: Option<String>,
    uplink_guard: Option<uplink_guard::Guard>,
    host_attribution: crate::attribution::Host,
    applications: Option<attribution::Provider>,
    sharing: sharing::Manager,
    // A suspended handoff inherited at service startup can have stale IPv4
    // forwarding. A live uplink change must never acquire that permission.
    resume_shared_ipv4: bool,
    keeper: Option<keeper::Client>,
    sharing_poll: Instant,
    running: Option<update::Running>,
}
impl Manager {
    pub fn new(
        data: &Path,
        worker_root: std::path::PathBuf,
        host_attribution: crate::attribution::Host,
    ) -> Result<Self> {
        // Recovery can disable retained host capture. Contain private DNS
        // delivery before removing that protection, even after both owners died.
        // Missing hardware must leave recovery available without retiring any
        // existing capture before its sharing barrier can be reconciled.
        let protection = {
            let _transaction = keeper::mutation_lock()?;
            sharing_guard::set_paused(data, true)
        };
        let adapters = adapters::Store::new(data);
        let adapter_recovery_error = protection
            .and_then(|()| adapters.rehydrate())
            .and_then(|_| adapters.disable(adapters::Kind::Host, None))
            .err();
        let mut manager = Self {
            adapters,
            adapter_recovery_error,
            retirement_pending: None,
            core: None,
            adapter: None,
            adapter_settings: None,
            uplink: None,
            uplink_guard: None,
            host_attribution,
            applications: None,
            sharing: sharing::Manager::new(data, worker_root)?,
            resume_shared_ipv4: sharing_guard::active(data),
            keeper: None,
            sharing_poll: Instant::now(),
            running: None,
        };
        if manager.adapter_recovery_error.is_none() && !manager.sharing.recovery_pending() {
            manager.adapter_recovery_error = manager.disable_shared_adapter().err();
        }
        Ok(manager)
    }
    fn disable_shared_adapter(&mut self) -> Result<()> {
        if !self.adapters.has(adapters::Kind::Ics)? {
            return Ok(());
        }
        let ids = self.adapters.ids()?;
        let snapshot = self.sharing_inspect()?;
        // Preserve native sharing configured outside Wayrill, even if it uses
        // a device originally created by us. Explicit deletion reports why.
        if adapters::assert_unshared(&ids, &snapshot).is_ok() {
            self.adapters.disable(adapters::Kind::Ics, None)?;
        }
        Ok(())
    }
    pub fn adapter_inspect(&self) -> Result<Value> {
        self.adapters.inspect(
            &self.capture_interfaces(),
            self.sharing.recovery_pending() || self.keeper.is_some(),
            |kind| self.adapter_removal_allowed(kind),
        )
    }
    pub fn adapter_preferences(&self) -> Result<adapters::Preferences> {
        self.adapters.preferences()
    }
    pub fn adapter_set(&self, value: adapters::Preferences) -> Result<()> {
        self.adapters.set(value)
    }
    fn adapter_removal_allowed(&self, kind: adapters::Kind) -> bool {
        // Repair permission belongs to the selected resource, not the aggregate
        // core state. An unrelated sharing conflict cannot own an idle host slot.
        let host_idle = self.core.is_none()
            && self.running.is_none()
            && self.applications.is_none()
            && self.adapter.is_none();
        host_idle
            && match kind {
                adapters::Kind::Host => true,
                adapters::Kind::Ics => self.keeper.is_none() && !self.sharing.recovery_pending(),
            }
    }
    pub fn adapter_remove(&mut self, value: adapters::Remove) -> Result<()> {
        if !self.adapter_removal_allowed(value.kind) {
            return Err(invalid(
                "Stop routing and finish sharing recovery before removing adapters.",
            ));
        }
        let ids = self.adapters.removal_ids(value.kind)?;
        adapters::assert_unshared(&ids, &self.sharing_inspect()?)?;
        self.adapters.remove(value)
    }
    pub fn sharing_inspect(&mut self) -> Result<Value> {
        if let Some(keeper) = &mut self.keeper {
            keeper.call("inspect", json!({}))
        } else {
            self.sharing.inspect()
        }
    }
    fn sharing_owner(&mut self) -> Result<&mut keeper::Client> {
        self.keeper.as_mut().ok_or_else(|| {
            ApiError::new(
                "ICS_INACTIVE",
                "Start routing with ICS TUN before checking Internet sharing.",
            )
        })
    }
    pub fn begin_inspection(&mut self) -> Result<SharingExchange> {
        match &mut self.keeper {
            Some(owner) => owner
                .begin("inspect", json!({}), None)
                .map(SharingExchange::Keeper),
            None => self.sharing.inspection_root().map(SharingExchange::Windows),
        }
    }
    pub fn finish_inspection(&self, snapshot: &sharing::Snapshot) -> Result<Value> {
        if self.keeper.is_some() {
            return Err(ApiError::new(
                "ICS_STALE",
                "Sharing changed during inspection.",
            ));
        }
        Ok(self.sharing.inspection(snapshot))
    }
    pub fn begin_health(&mut self, repair: Option<sharing::Repair>) -> Result<keeper::Exchange> {
        match repair {
            Some(request) => self.sharing_owner()?.begin("repair", json!(request), None),
            None => self.sharing_owner()?.begin("health", json!({}), None),
        }
    }
    pub fn finish_sharing(&mut self, observation: keeper::Observation) -> Result<Value> {
        self.sharing_owner()?.finish(observation)
    }
    pub fn has_keeper(&self) -> bool {
        self.keeper.is_some()
    }
    pub fn begin_sharing_poll(&mut self) -> Result<SharingExchange> {
        self.sharing_owner()?
            .begin("status", json!({}), None)
            .map(SharingExchange::Keeper)
    }
    // Before replacing a running graph, automatic selection reuses its known
    // physical uplink instead of mistaking our own active split routes for it.
    pub fn restore_sharing(&mut self) -> Result<()> {
        self.retire(crate::lifecycle::SharingExit::Suspend)?;
        self.sharing.restore_saved()
    }
    pub fn sharing_keep(&mut self, expected: &str) -> Result<()> {
        if self.core.is_some() || self.adapter.is_some() {
            return Err(ApiError::new(
                "ICS_RUNNING",
                "Stop host routing before keeping Windows sharing changes.",
            ));
        }
        if let Some(keeper) = &mut self.keeper {
            keeper.call("keep", json!({"expectedVersion":expected}))?;
            self.keeper = None;
            self.sharing.refresh_after_keeper()?;
            self.disable_shared_adapter()?;
            Ok(())
        } else {
            self.sharing.keep(expected)
        }
    }
    pub fn preflight(
        &mut self,
        config: &Value,
        capture: Option<&crate::capture::Plan>,
    ) -> Result<()> {
        crate::capture::validate(capture, config)?;
        // A previous transition may have parked capture while its native owner
        // drained. Finish that exact retirement before examining a new plan.
        self.finish_retirement()?;
        if self.adapter_recovery_error.is_some() {
            self.pause_sharing()?;
            self.adapters.rehydrate()?;
            self.adapters.disable(adapters::Kind::Host, None)?;
            self.disable_shared_adapter()?;
            self.adapter_recovery_error = None;
        }
        let options = capture.and_then(|p| p.tun_sharing.as_ref());
        if let Some(options) = options {
            // A WiFi link/DHCP delay is a network wait, before native sharing
            // recovery can produce a misleading COM topology failure.
            network::require_ready(&guid_uplink(&options.public_id)?)?;
        }
        let shared_uplink = if let Some(options) = options {
            if let Some(keeper) = &mut self.keeper {
                Some(
                    keeper.call("preflight", serde_json::to_value(options).unwrap())?["uplink"]
                        .as_str()
                        .ok_or_else(|| invalid("Invalid ICS uplink reply."))?
                        .to_string(),
                )
            } else {
                Some(self.sharing.selection(options)?)
            }
        } else {
            None
        };
        let host = config["inbounds"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|i| i["protocol"] == "tun" && options.is_none_or(|o| i["tag"] != o.tag));
        preflight_shared_ipv6(host, options)?;
        let Some(input) = host else {
            return Ok(());
        };
        let settings = &input["settings"];
        let requested = settings["autoOutboundsInterface"]
            .as_str()
            .unwrap_or("auto");
        let name = if requested.is_empty() || requested == "auto" {
            self.uplink
                .clone()
                .or(shared_uplink.clone())
                .map(Ok)
                .unwrap_or_else(|| uplink(settings))?
        } else {
            uplink(settings)?
        };
        if !self.has_capture() {
            self.sharing.preflight(&name, shared_uplink.is_some())?;
        }
        uplink_guard::Guard::preflight(
            &name,
            settings,
            shared_uplink.as_ref() == Some(&name) || capture.is_some_and(|p| p.sharing_disabled),
        )?;
        Ok(())
    }

    pub(crate) fn check_uplinks(
        &self,
        config: &Value,
        capture: Option<&crate::capture::Plan>,
    ) -> Result<()> {
        checked_uplinks(config, capture, self.owned_host_index()).map(|_| ())
    }

    pub(crate) fn worker_egress(&self, cached: Option<&OutboundEgress>) -> Result<OutboundEgress> {
        // A sharing keeper can outlive the main core. During recovery the
        // core's Direct binding may describe a different capture state.
        cached
            .filter(|egress| !egress.captured && !self.has_capture())
            .cloned()
            .map_or_else(|| self.outbound_egress(), Ok)
    }
    pub(crate) fn outbound_egress(&self) -> Result<OutboundEgress> {
        let captured = self.has_capture();
        let name = if captured {
            let selected = self.uplink.as_deref().ok_or_else(|| {
                unavailable_uplink("The active capture has no usable upstream interface.")
            })?;
            uplink(&json!({"autoOutboundsInterface": selected}))?
        } else {
            uplink(&json!({}))?
        };
        Ok(OutboundEgress {
            uplink: name,
            loopback: loopback_interface()?,
            captured,
        })
    }
    pub fn interfaces(&self) -> Result<Value> {
        self.list_interfaces(false)
    }
    pub(crate) fn outbound_interfaces(&self) -> Result<Value> {
        self.list_interfaces(true)
    }
    fn list_interfaces(&self, include_loopback: bool) -> Result<Value> {
        let owned = self.adapters.ids()?;
        let adapters = Adapters::read(GAA_FLAG_SKIP_DNS_SERVER | GAA_FLAG_SKIP_UNICAST)?;
        let mut result = Vec::new();
        for view in adapters.iter() {
            let adapter = view.row();
            let index = view.index();
            let known = owned.iter().any(|guid| {
                guid_luid(guid).is_ok_and(|luid| luid_id(luid) == luid_id(adapter.Luid))
            });
            if !known
                && !self.adapter.as_ref().is_some_and(|a| a.index == index)
                && !self
                    .keeper
                    .as_ref()
                    .is_some_and(|k| k.interface_index() == Some(index))
                && (include_loopback || adapter.IfType != 24)
            {
                if let Ok(name) = alias(&adapter.Luid) {
                    result.push(json!({"name":name,"active":adapter.OperStatus==1}));
                }
            }
        }
        Ok(json!(result))
    }
    pub fn retain_adapter(
        &mut self,
        config: &Value,
        capture: Option<&crate::capture::Plan>,
    ) -> Option<RetainedAdapter> {
        // ICS handoff and native WFP leak filters have separate lifetimes. They
        // require the existing full stop/start path, not this warm host restart.
        if self.core.is_none()
            || self.keeper.is_some()
            || capture.is_some_and(|p| p.tun_sharing.is_some())
        {
            return None;
        }
        let next = config["inbounds"]
            .as_array()?
            .iter()
            .find(|i| i["protocol"] == "tun")?;
        if !reusable_settings(self.adapter_settings.as_ref()?, &next["settings"]) {
            return None;
        }
        self.adapter.take().map(RetainedAdapter)
    }
    pub fn capture_interfaces(&self) -> Vec<String> {
        self.adapter
            .as_ref()
            .map(|a| a.guid.clone())
            .into_iter()
            .chain(
                self.keeper
                    .as_ref()
                    .and_then(|k| k.adapter_id())
                    .map(str::to_owned),
            )
            .collect()
    }
    pub(crate) fn has_capture(&self) -> bool {
        self.core.is_some() || self.keeper.is_some()
    }
    pub(crate) fn host_pid(&self) -> Option<u32> {
        self.core.as_ref().map(|core| core.pid)
    }
    pub(crate) fn shared_pid(&self) -> Option<u32> {
        self.keeper.as_ref()?.core_pid()
    }
    pub(crate) fn sharing_intent(&self) -> sharing::NativeIntent {
        match &self.keeper {
            Some(keeper) => keeper.sharing_intent(),
            None => self.sharing.native_intent(),
        }
    }
    pub fn status(&self) -> Value {
        let keeper = self.keeper.as_ref();
        json!({
            "state": if self.has_capture() { "running" } else { "stopped" },
            "pid": self.host_pid(),
            "name": self.adapter.as_ref().map(|a| &a.name),
            "interfaceIndex": self.adapter.as_ref().map(|a| a.index),
            "uplink": self.uplink,
            "sharing": keeper.map_or_else(|| self.sharing.status(), keeper::Client::sharing_status),
            "adapterRecoveryError": self.adapter_recovery_error,
            "keeperPid": keeper.map(keeper::Client::pid),
            "sharedPid": self.shared_pid(),
            "sharedName": keeper.and_then(keeper::Client::adapter_name),
            "attribution": self.applications.as_ref().map(attribution::Provider::status),
        })
    }
    pub fn start(
        &mut self,
        exe: &Path,
        mut plan: Plan,
        events: Arc<Events>,
        generation: u64,
        retained: Option<RetainedAdapter>,
    ) -> Result<()> {
        self.retire(crate::lifecycle::SharingExit::Suspend)?;
        let key = plan.network_key.clone();
        let application_input = plan.applications.clone();
        let options = plan.sharing_options.take();
        if plan.primary.shared_source {
            let options = options.ok_or_else(|| invalid("ICS sharing selection is missing."))?;
            self.start_shared(
                plan.primary,
                options,
                None,
                forwarding::HostCapture::default(),
            )?;
            self.running = Some(update::Running {
                key,
                host_settings: None,
                applications: None,
                metadata: None,
                uplink: network::snapshot(self.uplink.as_ref().unwrap())?,
            });
            return Ok(());
        }
        let share = options.is_some();
        let shared_uplink = options
            .as_ref()
            .map(|o| guid_uplink(&o.public_id))
            .transpose()?;
        let same_uplink = shared_uplink.as_ref() == Some(&plan.primary.uplink);
        let original_settings = plan.primary.adapter_settings.clone();
        uplink_guard::Guard::preflight(&plan.primary.uplink, &original_settings, same_uplink)?;
        let expected_routes = prefixes(&original_settings, "autoSystemRoutingTable")?;
        let warm = retained.is_some();
        let mut adapter = match retained {
            Some(RetainedAdapter(adapter)) => adapter,
            None => self
                .adapters
                .acquire(exe, adapters::Kind::Host, &plan.primary.name)?,
        };
        // Keep the real prefixes for the adapter's DNS and WFP policy. Only
        // the service installs the routes, after any ICS handoff succeeds.
        let reused = adapter.prepare_configuration(&original_settings, warm)?;
        if share {
            // Retire any retained rows before the Wintun session starts.
            configuration::retire_capture_routes(adapter.index, &original_settings)?;
        }
        adapter.track_routes(configuration::capture_routes(&original_settings)?)?;
        if reused && !share {
            // Stop retires capture routes but retains addresses/DNS/MTU and
            // foreign VPN routes. Recreate only our rows while still disabled.
            configure_capture_routes(adapter.index, &expected_routes, &original_settings)?;
        }
        let pending = plan.take_observer()?;
        let core = launch_adapter(
            exe,
            &adapter,
            &original_settings,
            reused,
            plan.primary.take_packets()?,
            native::AdapterRole::Host { events, generation },
        )?;
        let PendingObserver {
            provider: applications,
            metadata,
        } = pending;
        wait_started(&core)?;
        let index = adapter.index;
        self.applications = applications;
        self.core = Some(core);
        self.adapter = Some(adapter);
        self.adapter_settings = Some(plan.primary.adapter_settings);
        self.uplink = Some(plan.primary.uplink.clone());
        let client_ipv6 = options.as_ref().is_some_and(|o| o.ipv6);
        if let Some(options) = options {
            let shared = plan
                .secondary
                .take()
                .ok_or_else(|| invalid("ICS worker plan is missing."))?;
            self.start_shared(
                shared,
                options,
                Some(index),
                forwarding::HostCapture {
                    resume_ipv4: self.resume_shared_ipv4
                        && same_uplink
                        && expected_routes.iter().any(|(ip, _)| ip.is_ipv4()),
                    ipv6: same_uplink && expected_routes.iter().any(|(ip, _)| ip.is_ipv6())
                        || client_ipv6,
                },
            )?;
        }
        let guard = uplink_guard::Guard::new(&plan.primary.uplink, &original_settings)?;
        if share || !reused {
            configure_capture_routes(index, &expected_routes, &original_settings)?;
        }
        if !routes_ready(index, &expected_routes)? {
            return Err(invalid("Staged TUN capture routes did not become ready."));
        }
        if client_ipv6 {
            let id = self.adapter.as_ref().unwrap().guid.clone();
            let mut row = Interface::Luid(guid_luid(&id)?)
                .ip(AF_INET6)
                .map_err(|code| {
                    invalid(format!("Read owned IPv6 TUN forwarding failed ({code})."))
                })?;
            row.ForwardingEnabled = 1;
            // SAFETY: The same retrieved IPv6 row remains live with only forwarding enabled.
            let code = unsafe { SetIpInterfaceEntry(&mut row) };
            if code != 0 {
                return Err(invalid(format!(
                    "Enable owned IPv6 TUN return routing failed ({code})."
                )));
            }
            self.adapter.as_ref().unwrap().activate()?;
            self.keeper.as_mut().unwrap().call(
                "ipv6.enable",
                json!({"mtu":original_settings["mtu"].as_u64().filter(|m| *m>0).unwrap_or(1500)}),
            )?;
        }
        self.uplink_guard = Some(guard);
        self.adapter.as_ref().unwrap().activate()?;
        self.adapter
            .as_mut()
            .unwrap()
            .remember_configuration(&original_settings)?;
        self.running = Some(update::Running {
            key,
            host_settings: Some(original_settings),
            applications: application_input,
            metadata: Some(metadata),
            uplink: network::snapshot(self.uplink.as_ref().unwrap())?,
        });
        Ok(())
    }
    fn start_shared(
        &mut self,
        mut plan: AdapterPlan,
        options: sharing::Options,
        host_index: Option<u32>,
        host: forwarding::HostCapture,
    ) -> Result<()> {
        let packets = plan.take_packets()?;
        // A timeout is an uncertain native mutation. Keep the client for retirement.
        self.keeper = Some(keeper::Client::spawn()?);
        self.keeper.as_mut().unwrap().attach(
            "start",
            json!({"options":options,"settings":plan.adapter_settings,"hostIndex":host_index,"host":host}),
            packets,
        )?;
        self.resume_shared_ipv4 = false;
        if self.uplink.is_none() {
            self.uplink = Some(plan.uplink);
        }
        Ok(())
    }
    pub fn restore_sharing_intent(&mut self, previous: sharing::NativeIntent) -> Result<()> {
        use sharing::NativeIntent;
        if previous == self.sharing_intent() {
            return Ok(());
        }
        match previous {
            NativeIntent::Restore => self.sharing.restore_intent(),
            NativeIntent::Disabled => self.retire(crate::lifecycle::SharingExit::Disable),
            NativeIntent::NoPair | NativeIntent::Unobserved => Ok(()),
        }
    }
    pub fn request_sharing_handback(
        &mut self,
        sharing: crate::lifecycle::SharingExit,
    ) -> Result<()> {
        self.retirement_pending = Some(sharing);
        self.sharing.request_handback(sharing)
    }
    pub(crate) fn pending_retirement(&self) -> Option<crate::lifecycle::SharingExit> {
        self.retirement_pending
    }
    pub fn finish_retirement(&mut self) -> Result<()> {
        if let Some(sharing) = self.retirement_pending {
            if sharing != crate::lifecycle::SharingExit::Suspend {
                self.sharing.request_handback(sharing)?;
            }
            self.retire(sharing)?;
        }
        Ok(())
    }
    pub fn pause_sharing(&mut self) -> Result<()> {
        self.sharing.pause(true)
    }
    pub fn resume_sharing(&mut self) -> Result<()> {
        if self.keeper.is_some() {
            self.sharing.pause(false)?;
        }
        Ok(())
    }
    pub fn retire_for_rebuild(&mut self) -> Result<()> {
        use crate::lifecycle::SharingExit;
        self.sharing.prepare_rebuild(self.keeper.is_some())?;
        self.retire(SharingExit::Suspend)?;
        self.sharing.finish_rebuild()?;
        if self.adapters.has(adapters::Kind::Host)? || self.adapters.has(adapters::Kind::Ics)? {
            let ids = self.adapters.ids()?;
            adapters::assert_unshared(&ids, &self.sharing_inspect()?)?;
            self.adapters.disable(adapters::Kind::Host, None)?;
            self.adapters.remove_all()?;
        }
        self.adapter_recovery_error = None;
        Ok(())
    }
    pub fn retire(&mut self, sharing: crate::lifecycle::SharingExit) -> Result<()> {
        if sharing != crate::lifecycle::SharingExit::Suspend {
            self.resume_shared_ipv4 = false;
        }
        self.pause_sharing()?;
        self.retirement_pending = Some(sharing);
        // Park capture while retaining its lease AND Wintun handle. A keeper
        // whose response channel died must be able to prove capture release
        // without needing the same exclusive lease that this parent still owns.
        if let Some(adapter) = &self.adapter {
            adapter.park()?;
        }
        if let Some(keeper) = &mut self.keeper {
            if let Err(error) = keeper.prepare_stop() {
                if keeper.draining() {
                    // retire() can acquire the keeper lease only after its
                    // in-flight native operation and EOF handoff have ended.
                    // A failed handback may leave a read-only guardian alive;
                    // guarded journal recovery lets that guardian retire too.
                    return Err(crate::lifecycle::Cleanup::after_failure(
                        error,
                        "sharing owner drain",
                        self.sharing.retire(sharing),
                    ));
                }
                return Err(error);
            }
        }
        // Wintun orphan maintenance can now safely run: the keeper is prepared
        // or confirmed dead. No Wintun handle was closed before this barrier.
        // A dead keeper cannot acknowledge preparation. Its exclusive adapter
        // lease has ended, so park any user-disabled owned device here before
        // closing a Wintun handle. Live/uncertain keepers retain their lease.
        self.adapters.preserve_disabled()?;
        if let Some(adapter) = &self.adapter {
            adapter.preserve_disabled()?;
        }
        let host_result = self.core.take().map_or(Ok(()), |core| core.stop());
        drop(self.applications.take());
        self.running = None;
        let adapter_result = self
            .adapter
            .as_mut()
            .map_or(Ok(()), |adapter| adapter.disable());
        if adapter_result.is_ok() {
            self.adapter = None;
            self.adapter_settings = None;
            self.uplink_guard = None;
        }
        // Even if host retirement fails, attempt sharing handback. The keeper
        // independently proves host capture release before restoring forwarding.
        let sharing_result = self.stop_shared(sharing);
        let mut cleanup = crate::lifecycle::Cleanup::default();
        cleanup.record("host packet worker", host_result);
        cleanup.record("host adapter restoration", adapter_result);
        cleanup.record("sharing handback", sharing_result);
        let result = cleanup.finish();
        if result.is_ok() {
            self.retirement_pending = None;
        }
        result
    }
    fn stop_shared(&mut self, sharing: crate::lifecycle::SharingExit) -> Result<()> {
        // Host retirement first releases capture. The shared
        // adapter and its Direct worker stay alive until sharing is restored.
        if let Some(keeper) = &mut self.keeper {
            keeper.stop(sharing)?;
        }
        self.keeper = None;
        self.sharing.retire(sharing)?;
        // A previous process or Windows restart may have retained the shared
        // vNIC without a live worker. Disable it only after native handback.
        self.disable_shared_adapter()?;
        self.uplink = None;
        Ok(())
    }
    pub fn poll(&mut self) -> Result<()> {
        if self.keeper.is_none() && self.sharing_poll.elapsed() >= Duration::from_secs(2) {
            self.sharing.poll()?;
            self.sharing_poll = Instant::now();
        }
        if let Some(guard) = &self.uplink_guard {
            guard.check().map_err(|mut error| {
                error.message.push_str(" TUN capture has ended; affected applications may use native networking. Automatic recovery is pending; Stop cancels it.");
                error
            })?;
        }
        if let Some(core) = &self.core {
            if let Some(code) = core.exit_code()? {
                return Err(ApiError::new(
                    "TUN_EXITED",
                    format!(
                        "TUN worker exited ({code}). Capture has ended; affected applications may use native networking. Restart to resume."
                    ),
                ));
            }
        }
        Ok(())
    }
}
impl Drop for Manager {
    fn drop(&mut self) {
        let _ = self.retire(crate::lifecycle::SharingExit::Suspend);
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn missing_private_adapter_keeps_recovery_available_and_retries_explicit_handback() {
        use super::*;
        let data =
            std::env::temp_dir().join(format!("wayrill-missing-private-{}", random_id().unwrap()));
        std::fs::create_dir_all(&data).unwrap();
        let guard = data.join("tun-sharing-barrier.json");
        crate::storage::write(
            &guard,
            &json!({
                "private":"11111111-1111-4111-8111-111111111111",
                "capture":"22222222-2222-4222-8222-222222222222",
                "release":null
            }),
        )
        .unwrap();
        let mut manager = Manager::new(
            &data,
            data.clone(),
            crate::attribution::Host::new(data.clone()),
        )
        .expect("Missing hardware must not prevent the service from opening its recovery API");
        assert_eq!(
            manager.status()["adapterRecoveryError"]["code"],
            "TUN_UPLINK_UNAVAILABLE"
        );
        assert_eq!(
            manager.preflight(&json!({}), None).unwrap_err().code,
            "TUN_UPLINK_UNAVAILABLE"
        );
        assert_eq!(sharing_guard::requested(&data).unwrap(), None);

        // A full/unwritable state volume can interrupt explicit Stop before it
        // records handback. Preserve that exact intent for the next retry.
        for sharing in [
            crate::lifecycle::SharingExit::Native,
            crate::lifecycle::SharingExit::Disable,
        ] {
            let temporary = guard.with_extension("tmp");
            std::fs::create_dir(&temporary).unwrap();
            assert!(manager.request_sharing_handback(sharing).is_err());
            std::fs::remove_dir(&temporary).unwrap();
            assert_eq!(
                manager.finish_retirement().unwrap_err().code,
                "TUN_UPLINK_UNAVAILABLE"
            );
            assert_eq!(sharing_guard::requested(&data).unwrap(), Some(sharing));
            assert_eq!(manager.retirement_pending, Some(sharing));
        }
        drop(manager);
        std::fs::remove_dir_all(data).unwrap();
    }

    #[test]
    fn native_loopback_selection_resolves_to_the_software_loopback_interface() {
        use super::*;
        let name = loopback_interface().unwrap();
        let row = Interface::Luid(alias_luid(&name).unwrap()).link().unwrap();
        assert_eq!(row.Type, IF_TYPE_SOFTWARE_LOOPBACK);
    }

    #[test]
    fn adapter_aliases_validate_before_native_mutation_and_keep_custom_unicode() {
        use super::*;
        assert_eq!(adapter_name(&json!({}), false).unwrap(), "Wayrill-TUN");
        assert_eq!(
            adapter_name(&json!({"name":""}), true).unwrap(),
            "Wayrill-ICS"
        );
        assert_eq!(
            adapter_name(&json!({"name":"Wayrill · ТВ 🌐"}), true).unwrap(),
            "Wayrill · ТВ 🌐"
        );
        assert!(adapter_name(&json!({"name":"🌐".repeat(50)}), true).is_ok());
        for name in [
            json!(42),
            json!(null),
            json!("   "),
            json!("bad/name"),
            json!("bad:name"),
            json!("🌐".repeat(51)),
        ] {
            let settings = json!({"name":name});
            assert!(adapter_name(&settings, true).is_err(), "{settings}");
            assert!(validate(
                &json!({"inbounds":[{"tag":"tun","protocol":"tun","settings":settings}]})
            )
            .is_err());
        }
    }
    #[test]
    fn warm_restart_requires_unchanged_adapter_settings() {
        assert_eq!(capture_route_metric(0), 0);
        assert_eq!(capture_route_metric(1), 10_000);
        assert_eq!(capture_route_metric(32), 10_000);

        let settings = json!({"name":"WayrillTUN", "gateway":["10.90.0.1/30"],
            "dns":["1.1.1.1"], "autoSystemRoutingTable":["0.0.0.0/1","128.0.0.0/1"],
            "autoOutboundsInterface":"auto"});
        assert!(reusable_settings(&settings, &settings));
        let mut level = settings.clone();
        level["userLevel"] = json!(2);
        assert!(reusable_settings(&settings, &level));
        for (field, value) in [
            ("gateway", json!(["10.91.0.1/30"])),
            ("dns", json!(["8.8.8.8"])),
            ("mtu", json!(1400)),
            ("autoSystemRoutingTable", json!(["0.0.0.0/0"])),
            ("autoSystemWfpBlockLeak", json!(["dns"])),
        ] {
            let mut changed = settings.clone();
            changed[field] = value;
            assert!(!reusable_settings(&settings, &changed), "{field}");
        }
        let mut wfp = settings.clone();
        wfp["autoSystemWfpBlockLeak"] = json!(["dns"]);
        assert!(!reusable_settings(&wfp, &wfp));
        assert!(!reusable_settings(&Value::Null, &Value::Null));
    }

    use super::*;
    #[test]
    fn shared_ipv6_preflight_rejects_missing_or_incomplete_host_before_native_checks() {
        assert_eq!(shared_ipv6_host(None).unwrap_err().code, "ICS_IPV6_TUN");
        for settings in [
            json!({}),
            json!({"gateway":["fd90::1/64"],"autoSystemRoutingTable":["::/1"]}),
            json!({"gateway":["fd90::1/64"],"autoSystemRoutingTable":["::/0"],"mtu":1200}),
        ] {
            assert_eq!(
                shared_ipv6_host(Some(&json!({"settings":settings})))
                    .unwrap_err()
                    .code,
                "ICS_IPV6_TUN"
            );
        }
        assert!(shared_ipv6_host(Some(&json!({"settings":{"gateway":["fd90::1/64"],"autoSystemRoutingTable":["::/0"],"mtu":1420}}))).is_ok());
    }
    #[test]
    fn bootstrap_hosts_are_runtime_only_and_skip_non_tun_configs() {
        let mut config = json!({"inbounds":[{"protocol":"tun"}],"outbounds":[{"settings":{"address":"peer.example"}}],"dns":{"hosts":{"full:peer.example":"192.0.2.1"},"servers":["1.1.1.1"]}});
        let original = config.clone();
        assert_eq!(
            bootstrap_hosts(&config).unwrap(),
            Some(config["dns"]["hosts"].clone())
        );
        assert_eq!(config, original);
        config["inbounds"][0]["protocol"] = json!("socks");
        assert_eq!(bootstrap_hosts(&config).unwrap(), None);
    }
    #[test]
    fn capture_only_needs_retirement_for_unresolved_tun_endpoints() {
        let mut config = json!({"inbounds":[{"protocol":"tun"}],"outbounds":[{"settings":{"address":"unresolvable.invalid"}}],"dns":{"servers":["1.1.1.1"]}});
        assert!(needs_bootstrap(&config).unwrap());
        config["dns"]["hosts"] = json!({"full:unresolvable.invalid":["192.0.2.2"]});
        assert!(!needs_bootstrap(&config).unwrap());
    }

    fn config() -> Value {
        json!({"inbounds":[{"tag":"tun","protocol":"tun","settings":{"gateway":["10.90.0.1/24"],"autoSystemRoutingTable":["0.0.0.0/1"]}}],"outbounds":[{"tag":"direct","protocol":"freedom"}],"routing":{"rules":[]}})
    }

    // Plan tests must be independent of whether the machine is sharing its uplink.
    fn host_plan(config: &Value, fake_dns: bool) -> Plan {
        validate(config).unwrap();
        let sources = TunSources {
            host: Some((&config["inbounds"][0], "uplink".into())),
            shared: None,
        };
        prepare_sources(config, fake_dns, None, sources)
            .unwrap()
            .unwrap()
    }
    #[test]
    fn vpn_next_hop_is_a_distinct_usable_peer_in_the_owned_subnet() {
        for (gateway, expected) in [
            ("10.90.0.1/24", "10.90.0.2"),
            ("10.90.0.254/24", "10.90.0.253"),
            ("10.90.0.1/30", "10.90.0.2"),
            ("10.90.0.0/31", "10.90.0.1"),
            ("10.90.0.1/31", "10.90.0.0"),
        ] {
            let settings = json!({"gateway":["fd90::1/64",gateway]});
            let original = settings.clone();
            assert_eq!(
                ipv4_peer(&settings).unwrap(),
                Some(expected.parse().unwrap()),
                "{gateway}"
            );
            assert_eq!(settings, original);
        }
        assert_eq!(
            ipv4_peer(&json!({"gateway":["10.90.0.1/32"]})).unwrap(),
            None
        );
        assert_eq!(ipv4_peer(&json!({"gateway":["fd90::1/64"]})).unwrap(), None);
        assert!(ipv4_peer(&json!({"gateway":["invalid"]})).is_err());
    }
    #[test]
    fn automatic_uplink_ignores_split_capture_routes_and_weights_full_defaults() {
        let mut row = MIB_IPFORWARD_ROW2 {
            InterfaceIndex: 7,
            Metric: 20,
            ..Default::default()
        };
        row.DestinationPrefix.PrefixLength = 1;
        assert_eq!(default_route_key(&row, 0), None);
        row.DestinationPrefix.PrefixLength = 0;
        assert_eq!(default_route_key(&row, 5), Some((25, 7)));
        row.Metric = u32::MAX;
        assert_eq!(
            default_route_key(&row, u32::MAX),
            Some((2 * u64::from(u32::MAX), 7))
        );
    }
    #[test]
    fn rejects_invalid_native_prefixes_and_dns_before_start() {
        for (key, value) in [
            ("gateway", json!(["10.90.0.1/33"])),
            ("gateway", json!(["fd90::1/129"])),
            ("autoSystemRoutingTable", json!(["0.0.0.0"])),
            ("dns", json!(["https://dns.example/dns-query"])),
            ("autoOutboundsInterface", json!("Ethernet\0hidden")),
        ] {
            let mut c = config();
            c["inbounds"][0]["settings"][key] = value;
            assert!(validate(&c).is_err(), "{key}");
        }
        assert_eq!(
            prefix("10.90.0.1/24").unwrap(),
            ("10.90.0.0".parse().unwrap(), 24)
        );
        assert_eq!(
            prefix("fd90::1/64").unwrap(),
            ("fd90::".parse().unwrap(), 64)
        );
        assert_eq!(
            prefix("192.0.2.1/0").unwrap(),
            ("0.0.0.0".parse().unwrap(), 0)
        );
        assert_eq!(
            prefix("2001:db8::1/128").unwrap(),
            ("2001:db8::1".parse().unwrap(), 128)
        );
    }
    #[test]
    fn empty_input_configs_do_not_panic_and_loopback_is_not_an_uplink() {
        assert!(prepare_with_applications(&json!({}), false, None, None)
            .unwrap()
            .is_none());
        let luid = route_interface(IpAddr::V4(Ipv4Addr::LOCALHOST)).unwrap();
        assert!(usable_uplink(luid).is_err());
        assert!(
            routes_ready(0, &BTreeSet::from([prefix("203.0.113.0/24").unwrap()]))
                .is_ok_and(|ready| !ready)
        );
    }
    #[test]
    fn rejects_unmanaged_files_and_platform_noop() {
        let mut c = config();
        c["routing"]["rules"] =
            json!([{"domain":["ext:../../secret.dat:test"],"outboundTag":"direct"}]);
        assert!(validate(&c).is_err());
        c["routing"]["rules"] = json!([]);
        c["inbounds"][0]["settings"]["autoSystemDnsToGateway"] = json!(true);
        assert!(validate(&c).is_err());
    }
    #[test]
    fn accepts_shared_fakedns_and_rejects_tun_stream_transports() {
        let mut c = config();
        c["fakedns"] = json!({"ipPool":"198.18.0.0/24","poolSize":128});
        assert!(validate(&c).is_ok());
        c.as_object_mut().unwrap().remove("fakedns");
        c["inbounds"][0]["streamSettings"] = json!({});
        assert!(validate(&c).is_err());
    }
    #[test]
    fn rejects_loopback_reinjection_into_tun() {
        let mut c = config();
        c["outbounds"] =
            json!([{"tag":"loop","protocol":"loopback","settings":{"inboundTag":"tun"}}]);
        assert!(validate(&c).is_err());
        c["outbounds"][0]["settings"]["inboundTag"] = json!("socket-input");
        assert!(validate(&c).is_ok());
    }
    #[test]
    fn packet_inbound_keeps_configured_user_policy() {
        let mut c = config();
        c["inbounds"][0]["settings"]["userLevel"] = json!(7);
        c["policy"] = json!({"levels":{"7":{"connIdle":37,"bufferSize":32}}});
        let plan = host_plan(&c, false);
        assert_eq!(plan.main["policy"], c["policy"]);
        assert_eq!(plan.main["inbounds"][0]["settings"]["userLevel"], 7);
    }
    #[test]
    fn host_resolves_locally_and_only_exposes_authenticated_dns_when_needed() {
        let mut c = config();
        c["dns"] = json!({"tag":"resolver","disableFallback":true,"queryStrategy":"UseIPv4","hosts":{"example.net":"192.0.2.4"},"servers":[{"address":"tcp+local://192.0.2.53:53","domains":["full:inside.example"],"timeoutMs":4500},"1.1.1.1"]});
        let plan = host_plan(&c, false);
        assert_eq!(plan.main["dns"], c["dns"]);
        assert!(plan.dns_reservation.is_none());
        let shared = host_plan(&c, true);
        assert_eq!(shared.main["dns"], c["dns"]);
        assert!(shared.resolver_auth().is_some());
        assert!(shared.dns_reservation.is_some());
        c["dns"]["servers"] = json!(["localhost"]);
        assert!(validate(&c).is_err());
    }
    #[test]
    fn ordinary_graph_is_unaffected() {
        assert!(validate(&json!({"inbounds":[{"protocol":"mixed"}],"routing":{"rules":[{"domain":["ext:c:/old.dat:x"]}]}})).is_ok());
    }
    #[test]
    fn packet_router_preserves_terminal_selection_without_elevating_remote_settings() {
        let mut c = config();
        c["outbounds"] = json!([{"tag":"direct","protocol":"freedom"},{"tag":"remote","protocol":"vless","settings":{"address":"192.0.2.1","port":443,"id":"secret-account"},"streamSettings":{"security":"tls","tlsSettings":{"certificates":[{"keyFile":"private.key"}]}}}]);
        c["routing"] = json!({"domainStrategy":"AsIs","balancers":[{"tag":"pool","selector":["remote"]}],"rules":[{"type":"field","inboundTag":["tun"],"process":["work.exe"],"sourceIP":["10.0.0.0/8"],"balancerTag":"pool"},{"type":"field","inboundTag":["tun"],"port":"53","outboundTag":"remote"}]});
        let original = c.clone();
        let plan = host_plan(&c, false);
        assert_eq!(c, original);
        assert_eq!(plan.primary.adapter_settings, c["inbounds"][0]["settings"]);
        assert_eq!(plan.main["inbounds"][0]["protocol"], "tun");
        assert_eq!(plan.main["routing"], c["routing"]);
        assert_eq!(
            plan.main["outbounds"][1]["settings"],
            c["outbounds"][1]["settings"]
        );
        assert_eq!(
            plan.main["outbounds"][1]["streamSettings"]["tlsSettings"],
            c["outbounds"][1]["streamSettings"]["tlsSettings"]
        );
    }
    #[test]
    fn dual_capture_shares_one_router_preserving_explicit_egress() {
        let mut c = config();
        c["outbounds"][0]["streamSettings"] = json!({"sockopt":{"interface":"Explicit adapter"}});
        c["inbounds"].as_array_mut().unwrap().push(json!({"protocol":"tun","tag":"ics","settings":{"name":"shared","autoSystemRoutingTable":[],"autoOutboundsInterface":"auto"}}));
        let mut capture: crate::capture::Plan = serde_json::from_value(json!({"version":2,"inputs":[],"tunSharing":{"tag":"ics","expectedVersion":"a".repeat(64),"publicId":"22944640-3598-4b5d-aa13-06ea38f26fb0","privateId":"830b3b6e-fa82-4103-8ff5-66f93d1dafa4","ipv6":false,"upstreamTags":[]}})).unwrap();
        let sources = || TunSources {
            host: Some((&c["inbounds"][0], "host".into())),
            shared: Some((&c["inbounds"][1], "uplink".into())),
        };
        let a = prepare_sources(&c, false, Some(&capture), sources())
            .unwrap()
            .unwrap();
        assert_eq!(a.main["inbounds"].as_array().unwrap().len(), 2);
        assert_eq!(a.main["inbounds"][1]["protocol"], "tun");
        assert_eq!(
            a.main["inbounds"][1]["settings"]["autoOutboundsInterface"],
            "uplink"
        );
        assert_eq!(
            a.main["inbounds"][0]["settings"]["autoOutboundsInterface"],
            "host"
        );
        assert!(a.dns_reservation.is_none());
        capture
            .tun_sharing
            .as_mut()
            .unwrap()
            .upstream_tags
            .push("direct".into());
        let rebound = prepare_sources(&c, false, Some(&capture), sources())
            .unwrap()
            .unwrap();
        assert_eq!(
            rebound.main["outbounds"][0]["streamSettings"]["sockopt"]["interface"],
            "uplink"
        );
        assert_eq!(
            a.main["outbounds"][0]["streamSettings"]["sockopt"]["interface"],
            "Explicit adapter"
        );
    }
}

#[cfg(test)]
mod shared_ipv6_tests {
    use super::*;
    #[test]
    fn shared_ipv6_keeps_balancer_and_precedes_host_without_copying_unrelated_rules() {
        let mut config = host();
        config["routing"]["rules"] = json!([
            {"ruleTag":"match-ics6","inboundTag":["host"],"outboundTag":"host"},
            {"ruleTag":"match","inboundTag":["shared"],"domain":["domain:media.example"],"balancerTag":"shared-group"},
            {"inboundTag":["dns"],"outboundTag":"resolver"}
        ]);
        let options = sharing::Options {
            tag: "shared".into(),
            private_id: "22944640-3598-4b5d-aa13-06ea38f26fb0".into(),
            ipv6: true,
            public_id: String::new(),
            expected_version: String::new(),
            upstream_tags: vec![],
        };
        let (rules, aliases) = shared_ipv6_rules(&config, &options).unwrap();
        assert_eq!(
            aliases,
            vec![("match-ics6-1".to_owned(), "match".to_owned())]
        );
        assert_eq!(rules.len(), 2);
        assert_eq!(rules[0]["user"], json!(["wr-ics6"]));
        assert_eq!(rules[0]["inboundTag"], json!(["host"]));
        assert_eq!(rules[0]["sourceIP"].as_array().unwrap().len(), 1);
        assert_eq!(rules[0]["balancerTag"], "shared-group");
        assert_eq!(rules[1]["outboundTag"], "default");
        let capture = crate::capture::Plan {
            version: 2,
            inputs: vec![],
            tun_sharing: Some(options),
            sharing_disabled: false,
            priority: None,
        };
        let mut authored = config.clone();
        let projected = take_routes(&mut authored, Some(&capture), None).unwrap();
        assert_eq!(projected[..2], rules);
        assert_eq!(
            projected[2..],
            config["routing"]["rules"].as_array().unwrap()[..]
        );
        assert_eq!(authored["routing"]["rules"], json!([]));
    }
    fn host() -> Value {
        json!({"inbounds":[{"tag":"host","protocol":"tun","settings":{"gateway":["fd90::1/64"],"autoSystemRoutingTable":["::/1","8000::/1"],"mtu":1420}}],"outbounds":[{"tag":"default","protocol":"blackhole"}]})
    }
    #[test]
    fn requires_complete_ipv6_capture_gateway_and_ipv6_mtu() {
        let mut h = host();
        assert!(client_ipv6_settings(&h["inbounds"][0]["settings"]).unwrap());
        h["inbounds"][0]["settings"]["autoSystemRoutingTable"] = json!(["2001:db8::/32"]);
        assert!(!client_ipv6_settings(&h["inbounds"][0]["settings"]).unwrap());
        h["inbounds"][0]["settings"]["autoSystemRoutingTable"] = json!(["::/0"]);
        assert!(client_ipv6_settings(&h["inbounds"][0]["settings"]).unwrap());
        h["inbounds"][0]["settings"]["mtu"] = json!(1000);
        assert!(!client_ipv6_settings(&h["inbounds"][0]["settings"]).unwrap());
        h["inbounds"][0]["settings"]["mtu"] = json!(0);
        assert!(client_ipv6_settings(&h["inbounds"][0]["settings"]).unwrap());
        h["inbounds"][0]["settings"]["mtu"] = json!(100000);
        assert!(!client_ipv6_settings(&h["inbounds"][0]["settings"]).unwrap());
        h["inbounds"][0]["settings"]["mtu"] = json!(1500);
        h["inbounds"][0]["settings"]["gateway"] = json!(["fe80::1/64"]);
        assert!(!client_ipv6_settings(&h["inbounds"][0]["settings"]).unwrap());
    }
}
